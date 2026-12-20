//! agent-fab tool, as the plugins of pi and opencode call it. tools.json is what agent-fab itself gives for
//! the boards in repo.json and second.json (scripts/record.mjs).
#![cfg(unix)]

mod common;

use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::{output, program, serve, serve_and_note, sockets, spawn, text};
use serde_json::{Value, json};
use tempfile::TempDir;

fn fixtures() -> [Value; 2] {
    [include_str!("fixtures/repo.json"), include_str!("fixtures/second.json")].map(|b| serde_json::from_str(b).unwrap())
}

/// What the call gives, and its exit code
fn call(command: &mut Command, input: &str) -> (Value, i32) {
    let mut child = spawn(command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()));
    let _ = child.stdin.take().unwrap().write_all(input.as_bytes());
    let output = child.wait_with_output().unwrap();
    assert_eq!(text(&output.stderr), "");
    let out = text(&output.stdout);
    assert_eq!(out.lines().count(), 1, "{out}");
    (serde_json::from_str(out).unwrap(), output.status.code().unwrap())
}

#[test]
fn gives_the_same_as_agent_fab() {
    let told: [Arc<Mutex<Vec<Value>>>; 2] = Default::default();
    // without a board, with the first, and with both
    let dirs = [0, 1, 2].map(|running| {
        let dir = sockets();
        for (i, board) in fixtures().into_iter().enumerate().take(running) {
            serve_and_note(&dir.path().join(format!("{i}.sock")), board, told[i].clone());
        }
        dir
    });
    let calls: Vec<Value> = serde_json::from_str(include_str!("fixtures/tools.json")).unwrap();
    assert!(calls.len() > 400);
    let mut wrong = vec![];
    for expected in calls {
        let (boards, name, input) = (&expected["boards"], &expected["name"], &expected["input"]);
        let dir = &dirs[boards.as_u64().unwrap() as usize];
        let (out, code) = call(&mut program(dir, &["tool", name.as_str().unwrap()]), &input.to_string());
        // what it told the boards to do, too
        let told = told.each_ref().map(|t| std::mem::take(&mut *t.lock().unwrap()));
        let got = json!({ "boards": boards, "name": name, "input": input, "out": out, "code": code, "told": told });
        if got != expected {
            wrong.push(format!(
                "{name} {boards} {input}\n     got {out} {told:?}\nexpected {} {}",
                expected["out"], expected["told"]
            ));
        }
    }
    assert!(wrong.is_empty(), "{} differ:\n{}", wrong.len(), wrong.join("\n"));
}

#[test]
fn answers_in_json_whatever_comes() {
    let dir = sockets();
    for (args, input) in [
        (&["tool"][..], "{}"),
        (&["tool", "board_status", "more"], "{}"),
        (&["tool", "board_status"], "{"),
        (&["tool", "board_status"], "[1"),
        (&["tool", "board_status"], r#"{"params":{"run":5}}"#),
        (&["tool", "board_merge"], r#"{"params":{}}"#),
        (&["tool", "board_merge"], ""),
        (&["tool", "board_start_ticket"], r#"{"params":{"ticket":""}}"#),
    ] {
        let (out, code) = call(&mut program(&dir, args), input);
        assert_eq!((&out["format"], code), (&json!(1), 1), "{args:?} {input}");
        assert!(!out["error"].as_str().unwrap().is_empty(), "{args:?} {input}");
    }
    let (out, code) = call(&mut program(&dir, &["tool", "board_status"]), " \n");
    assert!(out["result"].as_str().unwrap().starts_with("No agent-fab is running."));
    assert_eq!(code, 0);
}

#[test]
fn is_not_for_the_agent_of_a_run() {
    let dir = sockets();
    serve(&dir.path().join("a.sock"), fixtures()[0].clone());
    for marker in ["AGENT_FAB", "PI_FAB"] {
        let (out, code) = call(program(&dir, &["tool", "board_status"]).env(marker, "1"), "{}");
        assert_eq!(out, json!({ "format": 1, "error": "The agent of a run cannot use the board it runs on" }));
        assert_eq!(code, 1);
    }
}

#[test]
fn shows_the_other_boards_when_one_hangs() {
    let dir = sockets();
    let [first, mut second] = fixtures();
    second["list"] = "hangs".into();
    serve(&dir.path().join("0.sock"), first);
    serve(&dir.path().join("1.sock"), second);
    let (out, _) = call(&mut program(&dir, &["tool", "board_status"]), r#"{"params":{"compact":true}}"#);
    let text = out["result"].as_str().unwrap();
    assert!(text.contains("#d4e5f6"), "{text}");
    assert!(text.ends_with("agent-fab old/app: agent-fab did not answer list in time"), "{text}");
}

/// A repo that is set up for agent-fab, and a PATH with a script in the place of agent-fab
fn set_up(dir: &TempDir, script: &str) -> (PathBuf, String) {
    let root = dir.path().canonicalize().unwrap();
    let repo = root.join("app");
    assert!(output(Command::new("git").args(["init", "-q"]).arg(&repo)).status.success());
    std::fs::create_dir_all(repo.join(".board")).unwrap();
    let bin = root.join("bin");
    std::fs::create_dir(&bin).unwrap();
    std::fs::write(bin.join("agent-fab"), format!("#!/bin/sh\n{script}\n")).unwrap();
    std::fs::set_permissions(bin.join("agent-fab"), std::fs::Permissions::from_mode(0o755)).unwrap();
    (repo, format!("{}:{}", bin.display(), std::env::var("PATH").unwrap()))
}

#[test]
fn has_agent_fab_start_the_daemon_of_the_agents_repo() {
    let dir = sockets();
    let (root, socket) = (dir.path().canonicalize().unwrap(), dir.path().join("a.sock"));
    let seen = root.join("seen");
    // returns once the daemon listens
    let script = format!(
        "echo \"$@\" > '{0}.new'; mv '{0}.new' '{0}'\nuntil [ -S '{1}' ]; do sleep 0.01; done",
        seen.display(),
        socket.display()
    );
    let (repo, path) = set_up(&dir, &script);
    let mut board = fixtures()[0].clone();
    board["hello"]["repo"] = repo.to_str().unwrap().into();
    let serving = std::thread::spawn({
        let seen = seen.clone();
        move || {
            let start = Instant::now();
            while !seen.exists() {
                assert!(start.elapsed() < Duration::from_secs(20), "agent-fab was not called");
                std::thread::sleep(Duration::from_millis(5));
            }
            serve(&socket, board);
        }
    });
    let input = json!({ "params": { "ticket": "calc/01" }, "cwd": repo, "canAsk": true });
    let mut first = program(&dir, &["tool", "board_start_ticket"]);
    let (out, _) = call(first.env("PATH", &path), &input.to_string());
    serving.join().unwrap();
    let repo = repo.to_str().unwrap();
    assert_eq!(out["notes"], json!([format!("agent-fab: started the daemon for {repo}")]));
    assert_eq!(out["question"]["title"], "Start ticket?");
    // agent-fab 0.19.1 has no tool command, but this
    assert_eq!(std::fs::read_to_string(seen).unwrap(), format!("tickets --json --repo {repo}\n"));
}

#[test]
fn starts_no_daemon_that_is_not_wanted() {
    let dir = sockets();
    let (repo, path) = set_up(&dir, "echo called >&2; exit 1");
    let status = |params: Value, cwd: &str, vars: &[(&str, &str)]| {
        let mut command = program(&dir, &["tool", "board_status"]);
        let input = json!({ "params": params, "cwd": cwd }).to_string();
        let (out, _) = call(command.env("PATH", &path).envs(vars.iter().copied()), &input);
        out["error"] == "called"
    };
    let cwd = repo.to_str().unwrap();
    std::fs::create_dir(repo.join("sub")).unwrap();
    assert!(status(json!({}), cwd, &[]));
    assert!(status(json!({ "board": "App" }), &format!("{cwd}/sub"), &[]));
    // another board, switched off, no repo, and not set up for agent-fab
    assert!(!status(json!({ "board": "lib" }), cwd, &[]));
    assert!(!status(json!({}), cwd, &[("AGENT_FAB_AUTOSTART", "0")]));
    assert!(!status(json!({}), cwd, &[("PI_FAB_AUTOSTART", "0")]));
    assert!(!status(json!({}), cwd, &[("AGENT_FAB_DAEMON", "0")]));
    assert!(status(json!({}), cwd, &[("PI_FAB_AUTOSTART", "0"), ("AGENT_FAB_AUTOSTART", "1")]));
    assert!(!status(json!({}), dir.path().to_str().unwrap(), &[]));
    std::fs::remove_dir(repo.join(".board")).unwrap();
    assert!(!status(json!({}), cwd, &[]));
}
