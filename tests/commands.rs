//! What asks the board of one repo. commands.json is what agent-fab itself writes for the board in
//! repo.json (scripts/record.mjs).
#![cfg(unix)]

mod common;
// for the name of a repo's socket
#[allow(dead_code)]
#[path = "../src/boards.rs"]
mod boards;

use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::{output, program, serve, serve_and_note, sockets, spawn, text};
use serde_json::{Value, json};
use tempfile::TempDir;

/// A git repo in the directory, as git names it
fn repo(dir: &TempDir) -> PathBuf {
    let repo = dir.path().canonicalize().unwrap().join("app");
    assert!(output(Command::new("git").args(["init", "-q"]).arg(&repo)).status.success());
    repo
}

fn served(board: Value) -> (TempDir, PathBuf) {
    let dir = sockets();
    let repo = repo(&dir);
    serve(&boards::socket_path(repo.to_str().unwrap(), dir.path()), board);
    (dir, repo)
}

fn recorded() -> Value {
    serde_json::from_str(include_str!("fixtures/repo.json")).unwrap()
}

#[test]
fn writes_the_same_as_agent_fab() {
    let dir = sockets();
    let repo = repo(&dir);
    let told = Arc::new(Mutex::new(vec![]));
    serve_and_note(&boards::socket_path(repo.to_str().unwrap(), dir.path()), recorded(), told.clone());
    let commands: Vec<Value> = serde_json::from_str(include_str!("fixtures/commands.json")).unwrap();
    assert!(commands.len() > 400);
    let mut wrong = vec![];
    for expected in commands {
        let args: Vec<&str> = expected["command"].as_array().unwrap().iter().map(|a| a.as_str().unwrap()).collect();
        let output = output(program(&dir, &args).arg("--repo").arg(&repo).stdin(Stdio::null()));
        let got = json!({
            "command": args,
            "out": text(&output.stdout),
            "err": text(&output.stderr),
            "code": output.status.code(),
            // what it told the board to do, too
            "told": std::mem::take(&mut *told.lock().unwrap()),
        });
        if got != expected {
            wrong.push(format!("{args:?}\n     got {got}\nexpected {expected}"));
        }
    }
    assert!(wrong.is_empty(), "{} differ:\n{}", wrong.len(), wrong.join("\n"));
}

#[test]
fn takes_the_repo_it_is_started_in() {
    let (dir, repo) = served(recorded());
    let inside = repo.join("sub");
    std::fs::create_dir(&inside).unwrap();
    let output = output(program(&dir, &["tickets", "docs"]).current_dir(inside));
    assert_eq!(text(&output.stdout).lines().count(), 2);
}

/// Puts a script in the place of the agent-fab that is installed
fn install(dir: &TempDir, script: &str) -> String {
    let bin = dir.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let file = bin.join("agent-fab");
    std::fs::write(&file, format!("#!/bin/sh\n{script}\n")).unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
    format!("{}:{}", bin.display(), std::env::var("PATH").unwrap())
}

#[test]
fn has_agent_fab_start_the_daemon_when_none_runs() {
    let dir = sockets();
    let repo = repo(&dir);
    let socket = boards::socket_path(repo.to_str().unwrap(), dir.path());
    let args = dir.path().join("args");
    // returns once the daemon listens
    let script = format!(
        "printf '%s\\n' \"$@\" > '{0}.new'; mv '{0}.new' '{0}'\nuntil [ -S '{1}' ]; do sleep 0.01; done",
        args.display(),
        socket.display()
    );
    let path = install(&dir, &script);
    let command = ["tickets", "docs", "--agent", "opencode", "--pi", "/x/pi", "--worktrees", "../w t"];
    let child = spawn(program(&dir, &command).current_dir(&repo).env("PATH", path).stdout(Stdio::piped()));
    let start = Instant::now();
    while !args.exists() {
        assert!(start.elapsed() < Duration::from_secs(20), "agent-fab was not called");
        std::thread::sleep(Duration::from_millis(5));
    }
    serve(&socket, recorded());
    let output = child.wait_with_output().unwrap();
    let options = "--pi\n/x/pi\n--agent\nopencode\n--worktrees\n../w t\n";
    let expected = format!("tickets\n--json\n--repo\n{}\n{options}", repo.display());
    assert_eq!(std::fs::read_to_string(args).unwrap(), expected);
    assert_eq!(text(&output.stdout).lines().count(), 2);
}

#[test]
fn says_why_the_daemon_did_not_start() {
    let dir = sockets();
    let repo = repo(&dir);
    let path = install(&dir, "echo 'no Node here' >&2; exit 1");
    for args in [&["tickets"][..], &["merge", "a", "--yes"]] {
        let output = output(program(&dir, args).current_dir(&repo).env("PATH", &path));
        assert_eq!((output.status.code(), text(&output.stderr)), (Some(1), "no Node here\n"));
    }
    // these two start none
    let status = output(program(&dir, &["status"]).current_dir(&repo).env("PATH", &path));
    assert_eq!(text(&status.stderr), format!("No agent-fab daemon runs for {}.\n", repo.display()));
}

#[test]
fn starts_no_daemon_when_that_is_switched_off() {
    let dir = sockets();
    let repo = repo(&dir);
    let path = install(&dir, "echo called >&2; exit 1");
    for name in ["AGENT_FAB_DAEMON", "PI_FAB_DAEMON", "AGENT_FAB_CONTROL"] {
        let output = output(program(&dir, &["tickets"]).current_dir(&repo).env("PATH", &path).env(name, "0"));
        let why = "and none is started: AGENT_FAB_DAEMON or AGENT_FAB_CONTROL is 0";
        assert_eq!(text(&output.stderr), format!("No agent-fab runs for {}, {why}\n", repo.display()));
        assert_eq!(output.status.code(), Some(1));
    }
    // one that runs is used
    serve(&boards::socket_path(repo.to_str().unwrap(), dir.path()), recorded());
    let output = output(program(&dir, &["tickets"]).current_dir(&repo).env("AGENT_FAB_DAEMON", "0"));
    assert!(output.status.success());
}

/// What the program shows in a terminal where this is typed once it asks, and its exit code
fn in_a_terminal(command: &mut Command, typed: Option<&str>) -> (String, i32) {
    use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
    let here = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY).unwrap();
    // the program would hold the terminal open itself
    rustix::io::fcntl_setfd(&here, rustix::io::FdFlags::CLOEXEC).unwrap();
    grantpt(&here).unwrap();
    unlockpt(&here).unwrap();
    let name = ptsname(&here, Vec::new()).unwrap().into_string().unwrap();
    let there = std::fs::File::options().read(true).write(true).open(name).unwrap();
    let mut here = std::fs::File::from(here);
    command.stdin(there.try_clone().unwrap()).stderr(there).stdout(Stdio::piped());
    let child = spawn(command);
    // ours of the other end, or it would never end
    command.stdin(Stdio::null()).stderr(Stdio::null());
    let mut shown = Vec::new();
    let mut byte = [0];
    while !shown.ends_with(b" [y/N] ") {
        here.read_exact(&mut byte).expect("the question");
        shown.push(byte[0]);
    }
    match typed {
        Some(typed) => {
            here.write_all(typed.as_bytes()).unwrap();
            // ends with an error on Linux, once the other end is closed
            let _ = here.read_to_end(&mut shown);
        }
        // the terminal is closed
        None => drop(here),
    }
    let output = child.wait_with_output().unwrap();
    let all = String::from_utf8(shown).unwrap().replace("\r\n", "\n") + text(&output.stdout);
    (all, output.status.code().unwrap())
}

#[test]
fn asks_in_a_terminal_and_acts_only_on_a_yes() {
    let dir = sockets();
    let repo = repo(&dir);
    let told = Arc::new(Mutex::new(vec![]));
    serve_and_note(&boards::socket_path(repo.to_str().unwrap(), dir.path()), recorded(), told.clone());
    // ^D is the end of the input
    let answers = [("y\n", true), ("Ja\n", true), ("n\n", false), ("\n", false), ("yy\n", false), ("\u{4}", false)];
    for (typed, yes) in answers {
        let (shown, code) = in_a_terminal(program(&dir, &["merge", "778899"]).current_dir(&repo), Some(typed));
        assert!(shown.starts_with("app: #778899 Run 778899\nMerge run/778899 into main"), "{shown}");
        assert!(shown.contains("\nMerge run? [y/N] "), "{shown}");
        let merged = std::mem::take(&mut *told.lock().unwrap());
        if yes {
            assert_eq!(merged, [json!({ "method": "call", "params": { "name": "merge", "args": ["778899"] } })]);
            assert!(shown.contains("Merged run/778899 of #778899"), "{shown}");
        } else {
            assert!(merged.is_empty() && shown.ends_with("Nothing done.\n"), "{typed:?}: {shown}");
        }
        assert_eq!(code, if yes { 0 } else { 1 }, "{typed:?}");
    }
    let (_, code) = in_a_terminal(program(&dir, &["merge", "778899"]).current_dir(&repo), None);
    assert_eq!(code, 1);
    assert!(told.lock().unwrap().is_empty());
}

#[test]
fn does_not_take_a_board_that_hangs_for_one_without_a_pass() {
    let mut board = recorded();
    board["auto_list"] = "hangs".into();
    let (dir, repo) = served(board);
    let output = output(program(&dir, &["auto-discard", "--yes"]).current_dir(repo));
    assert_eq!(text(&output.stderr), "agent-fab did not answer auto_list in time\n");
    assert_eq!(output.status.code(), Some(1));
}

#[test]
fn stops_waiting_when_the_daemon_stops() {
    let mut board = recorded();
    board["list"] = json!("closes");
    let (dir, repo) = served(board);
    let output = output(program(&dir, &["start", "calc/01", "--wait"]).current_dir(repo));
    assert_eq!(output.status.code(), Some(1));
    let message = "The agent-fab daemon of this repo stopped; what ran is saved as interrupted\n";
    assert!(text(&output.stderr).ends_with(message), "{}", text(&output.stderr));
}

#[test]
fn acts_on_the_only_pass_it_applies_to() {
    let mut board = recorded();
    board["auto_list"].as_array_mut().unwrap().retain(|p| p["id"] == "p3");
    let (dir, repo) = served(board.clone());
    let run = |args: &[&str]| output(program(&dir, args).arg("--dry-run").current_dir(&repo));
    assert!(text(&run(&["auto-discard"]).stdout).contains("Delete auto/p3;"));
    let none = run(&["auto-stop"]);
    assert_eq!(text(&none.stderr), "No running autopilot pass on board \"app\"\n");
}

#[test]
fn refuses_wrong_arguments_before_anything_else() {
    let dir = sockets();
    let wrong = "start|start a b|merge|merge a b|merge a --yes --dry-run|merge a --delivered|discard|answer a|steer a\
                 |new|new a b|auto|auto a --only ,|auto a --max 0|auto a --hours 0|auto a --hours x|auto a --yes\
                 |auto-stop a b|merge a --json=x|tickets --agent x|nope";
    for command in wrong.split('|') {
        let args: Vec<&str> = command.split(' ').collect();
        assert_eq!(output(&mut program(&dir, &args)).status.code(), Some(2), "{command}");
    }
    for args in [&["answer", "a", "--text", " "][..], &["merge", " "], &["new", ""], &["steer", "a", " "]] {
        assert_eq!(output(&mut program(&dir, args)).status.code(), Some(2), "{args:?}");
    }
}

#[test]
fn needs_a_daemon_for_the_diff() {
    let mut board = recorded();
    board["hello"]["daemon"] = json!(false);
    let (dir, repo) = served(board);
    let output = output(program(&dir, &["diff", "d4e5f6"]).current_dir(repo));
    assert_eq!(output.status.code(), Some(1));
    assert!(text(&output.stderr).starts_with("This board runs without a daemon"));
}

#[test]
fn is_not_for_the_agent_of_a_run() {
    let (dir, repo) = served(recorded());
    for args in [&["tickets"][..], &["log", "a"], &["diff", "a"], &["start", "a"], &["merge", "a", "--yes"]] {
        let output = output(program(&dir, args).current_dir(&repo).env("AGENT_FAB", "1"));
        assert_eq!(output.status.code(), Some(1));
        assert_eq!(text(&output.stderr), "The agent of a run cannot use the board it runs on\n");
    }
}
