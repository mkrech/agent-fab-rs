//! watch against boards that start, change and stop. watch.json is what agent-fab itself writes for each
//! board in boards.json (scripts/record.mjs).
#![cfg(unix)]

mod common;

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Child, ExitStatus, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::{Duration, Instant};

use common::{boards, output, program, runs, serve, sockets, spawn, text};
use serde_json::{Value, json};
use tempfile::TempDir;

/// Longer than a scan takes to come around, also on a busy machine
const SOON: Duration = Duration::from_secs(20);

struct Watch {
    child: Child,
    lines: Receiver<String>,
}

impl Watch {
    fn start(dir: &TempDir, args: &[&str]) -> Watch {
        let mut child = spawn(program(dir, args).stdin(Stdio::piped()).stdout(Stdio::piped()));
        let (sender, lines) = channel();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        std::thread::spawn(move || stdout.lines().map_while(Result::ok).try_for_each(|line| sender.send(line)));
        Watch { child, lines }
    }

    fn line(&self) -> String {
        self.lines.recv_timeout(SOON).expect("no line came")
    }

    /// Of the next line: each board's name with the ids of its runs
    fn boards(&self) -> Value {
        let line: Value = serde_json::from_str(&self.line()).unwrap();
        assert_eq!(line["format"], 1);
        let boards = line["boards"].as_array().unwrap().iter();
        boards
            .map(|b| json!([b["name"], b["runs"].as_array().unwrap().iter().map(|r| &r["id"]).collect::<Vec<_>>()]))
            .collect()
    }

    /// The lines until it knows as many boards; they come in the order they answer
    fn until_boards(&self, count: usize) -> Value {
        loop {
            let boards = self.boards();
            if boards.as_array().unwrap().len() == count {
                return boards;
            }
        }
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn exit(child: &mut Child) -> ExitStatus {
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        assert!(start.elapsed() < SOON, "it did not end");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn board(repo: &str, list: Value) -> Value {
    let name = repo.rsplit('/').next();
    json!({ "hello": { "repo": repo, "repoName": name, "pid": 1, "startedAt": 0, "daemon": true }, "list": list })
}

fn send(mut stream: &UnixStream, list: Value) {
    writeln!(stream, "{}", runs(&list)).unwrap();
}

/// The board is gone: its socket, and the connection
fn stop(path: &Path, stream: &UnixStream) {
    std::fs::remove_file(path).unwrap();
    stream.shutdown(std::net::Shutdown::Both).unwrap();
}

#[test]
fn writes_the_same_as_agent_fab() {
    let recorded: Vec<Value> = serde_json::from_str(include_str!("fixtures/watch.json")).unwrap();
    assert_eq!(recorded.len(), boards().len());
    for (board, expected) in boards().into_iter().zip(recorded) {
        let dir = sockets();
        serve(&dir.path().join("b.sock"), board);
        for (args, expected) in [(&["--json"][..], &expected["json"]), (&[], &expected["text"])] {
            // an empty stdin: it still writes what there is
            let args = [&["watch", "--all", "--until-eof"], args].concat();
            let output = output(program(&dir, &args).stdin(Stdio::null()));
            assert_eq!((text(&output.stdout), text(&output.stderr)), (expected.as_str().unwrap(), ""));
            assert!(output.status.success());
        }
    }
}

#[test]
fn follows_boards_from_before_they_start_until_after_they_stopped() {
    let dir = sockets();
    let watch = Watch::start(&dir, &["watch", "--all", "--json"]);
    assert_eq!(watch.boards(), json!([]));

    let path = dir.path().join("a.sock");
    let first = serve(&path, board("/me/work/app", json!([]))).recv_timeout(SOON).unwrap();
    assert_eq!(watch.boards(), json!([["app", []]]));
    send(&first, json!([{ "id": "r1" }]));
    assert_eq!(watch.boards(), json!([["app", ["r1"]]]));
    // the same again is no change
    send(&first, json!([{ "id": "r1" }]));
    send(&first, json!([{ "id": "r1" }, { "id": "r2" }]));
    assert_eq!(watch.boards(), json!([["app", ["r1", "r2"]]]));

    let second = serve(&dir.path().join("b.sock"), board("/me/private/app", json!([]))).recv_timeout(SOON).unwrap();
    assert_eq!(watch.boards(), json!([["work/app", ["r1", "r2"]], ["private/app", []]]));
    stop(&path, &first);
    assert_eq!(watch.boards(), json!([["app", []]]));

    // the same board, started again
    let _again = serve(&path, board("/me/work/app", json!([{ "id": "r3" }]))).recv_timeout(SOON).unwrap();
    assert_eq!(watch.boards(), json!([["private/app", []], ["work/app", ["r3"]]]));
    send(&second, json!([{ "id": "r4" }]));
    assert_eq!(watch.boards(), json!([["private/app", ["r4"]], ["work/app", ["r3"]]]));
}

#[test]
fn says_that_no_board_runs_yet() {
    let dir = sockets();
    let watch = Watch::start(&dir, &["watch", "--all"]);
    assert_eq!(watch.line(), "No agent-fab runs; waiting for one");
}

#[test]
fn boards_that_hang_do_not_hide_the_others() {
    let dir = sockets();
    serve(&dir.path().join("a.sock"), json!({ "hello": "hangs" }));
    serve(&dir.path().join("b.sock"), board("/me/stuck", json!("hangs")));
    serve(&dir.path().join("c.sock"), board("/me/app", json!([])));
    let watch = Watch::start(&dir, &["watch", "--all", "--json"]);
    assert_eq!(watch.until_boards(1), json!([["app", []]]));
}

#[test]
fn ends_with_its_stdin_only_when_asked_to() {
    let dir = sockets();
    let _runs = serve(&dir.path().join("a.sock"), board("/me/app", json!([])));
    let mut with = Watch::start(&dir, &["watch", "--all", "--json", "--until-eof"]);
    let mut without = Watch::start(&dir, &["watch", "--all", "--json"]);
    for watch in [&with, &without] {
        assert_eq!(watch.boards(), json!([["app", []]]));
    }
    with.child.stdin.as_mut().unwrap().write_all(b"input is not the end\n").unwrap();
    assert_eq!(with.lines.recv_timeout(Duration::from_millis(300)), Err(RecvTimeoutError::Timeout));
    drop(without.child.stdin.take());
    drop(with.child.stdin.take());
    assert!(exit(&mut with.child).success());
    assert_eq!(without.child.try_wait().unwrap(), None);
}

#[test]
fn ends_when_nobody_reads_it_any_more() {
    let dir = sockets();
    let subscribers = serve(&dir.path().join("a.sock"), board("/me/app", json!([])));
    let mut child = spawn(program(&dir, &["watch", "--all", "--json"]).stdout(Stdio::piped()).stderr(Stdio::piped()));
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    stdout.read_line(&mut String::new()).unwrap();
    drop(stdout);
    // the next change is the one it cannot write
    send(&subscribers.recv_timeout(SOON).unwrap(), json!([{ "id": "r1" }]));
    assert!(exit(&mut child).success());
    assert_eq!(std::io::read_to_string(child.stderr.unwrap()).unwrap(), "");
}

#[test]
fn is_not_for_the_agent_of_a_run() {
    let dir = sockets();
    for name in ["AGENT_FAB", "PI_FAB"] {
        let output = output(program(&dir, &["watch", "--all"]).env(name, "1"));
        assert_eq!(output.status.code(), Some(1));
        assert_eq!(text(&output.stderr), "The agent of a run cannot use the board it runs on\n");
    }
}
