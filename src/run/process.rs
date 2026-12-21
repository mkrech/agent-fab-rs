//! Where the processes of a run start: in its worktree, with its environment, each in a process group of its
//! own, and all behind the same fence. This is the one to replace for a run in a container.

use std::collections::BTreeMap;
use std::os::unix::process::ExitStatusExt;
use std::process::Stdio;
use std::time::Duration;

use rustix::process::{Pid, Signal, kill_process_group};
use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::mpsc;
use tokio::time::Instant;

/// Between SIGTERM and SIGKILL
pub const GRACE: Duration = Duration::from_secs(5);
/// The longest line that is kept whole; what is longer loses its end
const LINE_CAP: usize = 1024 * 1024;
/// Enough for a process that prints a lot while the one who reads is busy
const LINES: usize = 256;

#[derive(Clone)]
pub struct Place {
    pub worktree: String,
    pub env: BTreeMap<String, String>,
    /// What goes before every command
    pub fence: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Stream {
    Stdout,
    Stderr,
}

/// A line that a process printed, without its line break
pub struct Line {
    pub stream: Stream,
    pub line: String,
    /// Whether it ended with a line break: only the last of a stream may not
    pub terminated: bool,
}

pub type Lines = mpsc::Receiver<Line>;

/// How a process ended
#[derive(Clone, Copy)]
pub struct Exit {
    pub code: Option<i32>,
    pub signal: Option<i32>,
}

impl Exit {
    pub fn is_success(&self) -> bool {
        self.code == Some(0) && self.signal.is_none()
    }
}

impl Place {
    /// A process in the worktree; stdin: whether it reads what it is sent
    pub fn spawn(&self, program: &str, args: &[&str], stdin: bool) -> Result<Running, String> {
        let mut words = self.fence.iter().map(String::as_str).chain([program]);
        let mut command = Command::new(words.next().unwrap_or_default());
        command.args(words).args(args);
        command.current_dir(&self.worktree);
        command.envs(&self.env);
        // last, so that nothing overrides it: what a run starts must not control runs
        command.env("AGENT_FAB", "1").env("PI_FAB", "1");
        command.stdin(if stdin { Stdio::piped() } else { Stdio::null() });
        command.stdout(Stdio::piped()).stderr(Stdio::piped()).process_group(0);
        let mut child = command.spawn().map_err(|e| format!("{program}: {e}"))?;
        let group = child.id().and_then(|id| Pid::from_raw(id as i32)).ok_or("no process")?;
        let (tx, lines) = mpsc::channel(LINES);
        if let Some(out) = child.stdout.take() {
            tokio::spawn(pump(out, Stream::Stdout, tx.clone()));
        }
        if let Some(err) = child.stderr.take() {
            tokio::spawn(pump(err, Stream::Stderr, tx));
        }
        Ok(Running { child, group, lines: Some(lines) })
    }
}

/// One stream, line by line. What a line has beyond LINE_CAP is counted, not kept, so that one without an
/// end takes no more memory than that
async fn pump(reader: impl AsyncRead + Unpin, stream: Stream, tx: mpsc::Sender<Line>) {
    let mut reader = BufReader::new(reader);
    loop {
        let (mut buf, mut dropped, mut terminated) = (Vec::new(), 0, false);
        // the \r at its end, which go with the line break
        let mut returns = 0;
        loop {
            let Ok(chunk) = reader.fill_buf().await else { return };
            if chunk.is_empty() {
                break;
            }
            let (taken, ends) = match chunk.iter().position(|b| *b == b'\n') {
                Some(at) => (at + 1, true),
                None => (chunk.len(), false),
            };
            let room = LINE_CAP.saturating_sub(buf.len());
            let piece = &chunk[..taken - usize::from(ends)];
            buf.extend_from_slice(&piece[..piece.len().min(room)]);
            dropped += piece.len().saturating_sub(room);
            let ending = piece.iter().rev().take_while(|b| **b == b'\r').count();
            returns = if ending == piece.len() { returns + ending } else { ending };
            reader.consume(taken);
            if ends {
                terminated = true;
                break;
            }
        }
        if buf.is_empty() && dropped == 0 && !terminated {
            return;
        }
        // as if they were not there, also where they are beyond the cap
        let beyond = returns.min(dropped);
        dropped -= beyond;
        buf.truncate(buf.len() - (returns - beyond).min(buf.len()));
        let mut line = String::from_utf8_lossy(&buf).into_owned();
        if dropped > 0 {
            line.push_str(&format!(" …[line truncated: {dropped} bytes dropped]"));
        }
        if tx.send(Line { stream, line, terminated }).await.is_err() || !terminated {
            return;
        }
    }
}

pub struct Running {
    child: Child,
    group: Pid,
    lines: Option<Lines>,
}

impl Running {
    pub fn lines(&mut self) -> Option<Lines> {
        self.lines.take()
    }

    pub fn stdin(&mut self) -> Option<ChildStdin> {
        self.child.stdin.take()
    }

    pub async fn wait(&mut self) -> Result<Exit, String> {
        let status = self.child.wait().await.map_err(|e| e.to_string())?;
        Ok(Exit { code: status.code(), signal: status.signal() })
    }

    /// To all of its group; none left is fine
    fn signal(&self, kill: bool) {
        let _ = kill_process_group(self.group, if kill { Signal::KILL } else { Signal::TERM });
    }
}

impl Drop for Running {
    /// Nothing a run started outlives it
    fn drop(&mut self) {
        self.signal(true);
    }
}

/// Ends a process and what it started: asks first, and kills what is left after the grace period
pub async fn end(process: &mut Running, lines: &mut Lines) {
    end_with(process, lines, |_| {}).await;
}

/// The same, with what it still prints meanwhile
pub async fn end_with(process: &mut Running, lines: &mut Lines, mut keep: impl FnMut(Line)) {
    let until = Instant::now() + GRACE;
    process.signal(false);
    let _ = tokio::time::timeout_at(until, process.wait()).await;
    // what still runs mostly has the output open
    let _ = tokio::time::timeout_at(until, async {
        while let Some(line) = lines.recv().await {
            keep(line);
        }
    })
    .await;
    process.signal(true);
    let _ = process.wait().await;
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn lines_of(bytes: Vec<u8>) -> Vec<(String, bool)> {
        let (tx, mut lines) = mpsc::channel(LINES);
        pump(&bytes[..], Stream::Stdout, tx).await;
        let mut all = vec![];
        while let Some(line) = lines.recv().await {
            all.push((line.line, line.terminated));
        }
        all
    }

    #[tokio::test]
    async fn keeps_lines_up_to_their_cap() {
        let said = lines_of(b"a\r\r\nb\n\nc".to_vec()).await;
        let lines = [("a", true), ("b", true), ("", true), ("c", false)].map(|(l, t)| (l.to_string(), t));
        assert_eq!(said, lines);
        let mut long = vec![b'x'; LINE_CAP + 10];
        long.extend_from_slice(b"\nnext\n");
        let said = lines_of(long).await;
        assert_eq!(said.len(), 2);
        assert!(said[0].0.ends_with("x …[line truncated: 10 bytes dropped]") && said[0].1);
        assert_eq!(said[0].0.len(), LINE_CAP + " …[line truncated: 10 bytes dropped]".len());
        assert_eq!(said[1], ("next".to_string(), true));
        // the \r of a line break beyond the cap is no dropped byte
        let mut long = vec![b'x'; LINE_CAP + 3];
        long.extend_from_slice(b"\r\n");
        assert!(lines_of(long).await[0].0.ends_with("x …[line truncated: 3 bytes dropped]"));
    }
}
