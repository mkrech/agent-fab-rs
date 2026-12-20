//! Where the processes of a run start: in its worktree, with its environment, each in a process group of its
//! own, and all behind the same fence. Petri has the steps of a workflow ask for this place, so this is the
//! one to replace for a run in a container.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use runtime::executor::lines::{LINE_CHANNEL_CAPACITY, pump};
use runtime::executor::{
    AcquireContext, EnvError, EnvHandle, ExecEnv, Executor, ExitStatus, LineStream, OutputMode, ProcessHandle,
    ProcessSpec, ReleaseReport, ScopeOutcome, ScopeSpec, Sig, StdinMode, StdinWriter,
};
use runtime::ir::{LogStream, SandboxInstance};
use rustix::process::{Pid, Signal, kill_process_group};
use tokio::process::{Child, Command};
use tokio::time::Instant;

/// Between SIGTERM and SIGKILL
pub const GRACE: Duration = Duration::from_secs(5);

#[derive(Clone)]
pub struct Place {
    pub worktree: String,
    pub env: BTreeMap<String, String>,
    /// What goes before every command
    pub fence: Vec<String>,
}

#[async_trait]
impl Executor for Place {
    async fn acquire(&self, scope: &ScopeSpec, _: &AcquireContext) -> Result<EnvHandle, EnvError> {
        let sandbox = SandboxInstance {
            provider: "worktree".into(),
            instance: self.worktree.as_str().into(),
            image: None,
            snapshot: None,
            working_directory: self.worktree.as_str().into(),
        };
        Ok(EnvHandle::new(scope.id, self.worktree.as_str().into(), sandbox, Arc::new(self.clone()), ()))
    }

    /// The worktree stays, for its changes to be merged
    async fn release(&self, _: EnvHandle, _: ScopeOutcome) -> ReleaseReport {
        ReleaseReport::default().kept(&self.worktree)
    }
}

fn failed(doing: &str, why: impl std::fmt::Display) -> EnvError {
    EnvError::backend("worktree", doing, why.to_string())
}

#[async_trait]
impl ExecEnv for Place {
    async fn spawn(&self, spec: ProcessSpec) -> Result<Box<dyn ProcessHandle>, EnvError> {
        if spec.timeout.is_some() || spec.output != OutputMode::Lines {
            return Err(failed("spawn", "a time limit and output as bytes are not built"));
        }
        let mut words = self.fence.iter().map(String::as_str).chain([spec.program.as_str()]);
        let mut command = Command::new(words.next().unwrap_or_default());
        command.args(words).args(spec.args.iter().map(|a| a.as_str()));
        command.current_dir(spec.cwd.as_deref().unwrap_or(Path::new(&self.worktree)));
        command.envs(&self.env).envs(spec.env.iter().map(|(name, value)| (name.as_str(), value.as_str())));
        // last, so that nothing overrides it: what a run starts must not control runs
        command.env("AGENT_FAB", "1").env("PI_FAB", "1");
        command.stdin(if spec.stdin == StdinMode::Piped { Stdio::piped() } else { Stdio::null() });
        command.stdout(Stdio::piped()).stderr(Stdio::piped()).process_group(0);
        let mut child = command.spawn().map_err(|e| failed("spawn", format!("{}: {e}", spec.program)))?;
        let group = child.id().and_then(|id| Pid::from_raw(id as i32)).ok_or_else(|| failed("spawn", "no process"))?;
        let (tx, lines) = tokio::sync::mpsc::channel(LINE_CHANNEL_CAPACITY);
        if let Some(out) = child.stdout.take() {
            tokio::spawn(pump(out, LogStream::Stdout, tx.clone()));
        }
        if let Some(err) = child.stderr.take() {
            tokio::spawn(pump(err, LogStream::Stderr, tx));
        }
        Ok(Box::new(Running { child, group, lines: Some(lines) }))
    }

    fn workspace_path(&self) -> &str {
        &self.worktree
    }

    // an agent may have put a link there, so only its own processes, behind the fence, read and write files
    async fn read_file(&self, _: &Path) -> Result<Option<Vec<u8>>, EnvError> {
        Err(failed("read", "not built"))
    }
    async fn write_file(&self, _: &Path, _: &[u8]) -> Result<(), EnvError> {
        Err(failed("write", "not built"))
    }

    fn grace(&self) -> Duration {
        GRACE
    }

    fn shares_host_filesystem(&self) -> bool {
        true
    }
}

struct Running {
    child: Child,
    group: Pid,
    lines: Option<LineStream>,
}

#[async_trait]
impl ProcessHandle for Running {
    fn lines(&mut self) -> Option<LineStream> {
        self.lines.take()
    }

    fn stdin(&mut self) -> Option<StdinWriter> {
        self.child.stdin.take().map(|stdin| Box::new(stdin) as StdinWriter)
    }

    async fn wait(&mut self) -> Result<ExitStatus, EnvError> {
        self.child.wait().await.map(ExitStatus::from).map_err(|e| failed("wait", e))
    }

    /// To all of its group; none left is fine
    async fn signal(&mut self, sig: Sig) -> Result<(), EnvError> {
        let _ = kill_process_group(self.group, if sig == Sig::Term { Signal::TERM } else { Signal::KILL });
        Ok(())
    }
}

impl Drop for Running {
    /// Nothing a run started outlives it
    fn drop(&mut self) {
        let _ = kill_process_group(self.group, Signal::KILL);
    }
}

/// Ends a process and what it started: asks first, and kills what is left after the grace period
pub async fn end(process: &mut dyn ProcessHandle, lines: &mut LineStream) {
    let until = Instant::now() + GRACE;
    let _ = process.signal(Sig::Term).await;
    let _ = tokio::time::timeout_at(until, process.wait()).await;
    // what still runs mostly has the output open
    let _ = tokio::time::timeout_at(until, async { while lines.recv().await.is_some() {} }).await;
    let _ = process.signal(Sig::Kill).await;
    let _ = process.wait().await;
}
