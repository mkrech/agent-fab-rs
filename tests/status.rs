//! The program against boards that answer from tests/fixtures/boards.json. status.json next to it is
//! what agent-fab itself gives for them (scripts/record.mjs).
#![cfg(unix)]

mod common;

use std::os::unix::net::UnixListener;
use std::process::Output;
use std::time::{Duration, Instant};

use common::{boards, output, program, serve, sockets, text};
use serde_json::json;
use tempfile::TempDir;

fn recorded() -> TempDir {
    let dir = sockets();
    for (i, board) in boards().into_iter().enumerate() {
        serve(&dir.path().join(format!("{i}.sock")), board);
    }
    dir
}

fn run(dir: &TempDir, args: &[&str]) -> Output {
    output(&mut program(dir, args))
}

#[test]
fn gives_the_same_json_as_agent_fab() {
    let output = run(&recorded(), &["status", "--all", "--json"]);
    assert_eq!(text(&output.stdout), include_str!("fixtures/status.json"));
    assert_eq!((output.status.code(), text(&output.stderr)), (Some(0), ""));
}

#[test]
fn shows_runs_and_passes_as_text() {
    let output = run(&recorded(), &["status", "--all"]);
    let out = text(&output.stdout);
    for line in [
        "agent-fab 0.19.1 daemon for /home/me/work/app, PID 4711, since 2025-12-20 14:00:00, agent pi",
        "  autopilot:",
        "    pass p3 calc: running, 1 merged on auto/calc-p3, 1 skipped",
        "      only 01, 02, 03",
        "      ends after 10 ticket(s) or at 22:00:00",
        "      01 Ticket 01: merged in 1h 05m",
        "      02 Ticket 02: skipped: blocked by 04",
        "      03 Ticket 03: running as #a1b2c3",
        "      Ticket 05: checks red",
        "      05 Ticket 05: failed: checks red in 59s",
        "agent-fab 0.19.1 board without a daemon for /home/me/private/app, PID 4711, since 2025-12-20 14:00:00, agent pi",
        "  no runs",
        "    pass q2 calc: delivered as https://example.com/pull/7, 0 merged on auto/calc-q2",
        "agent-fab ? board without a daemon for /tmp/x/demo-a, PID 1, since 1970-01-01 00:00:00",
    ] {
        assert!(out.lines().any(|l| l == line), "{line}\nis not in\n{out}");
    }
    assert!(out.contains("(waits: Where should --verbose print to?)"), "{out}");
    assert!(!out.contains("pass p1") && !out.contains("pass q1"), "{out}");
}

#[test]
fn says_when_no_board_runs() {
    let dir = sockets();
    // left over from a board that crashed
    drop(UnixListener::bind(dir.path().join("old.sock")).unwrap());
    let output = run(&dir, &["status", "--all", "--json"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(text(&output.stdout), "{\n  \"format\": 1,\n  \"boards\": []\n}\n");
    assert_eq!(text(&output.stderr), "No agent-fab is running.\n");
    assert!(dir.path().join("old.sock").exists());
}

#[test]
fn a_board_that_hangs_does_not_hide_the_others() {
    let dir = recorded();
    let info = json!({ "repo": "/home/me/stuck", "repoName": "stuck", "pid": 1, "startedAt": 0 });
    for i in 0..3 {
        serve(&dir.path().join(format!("hello{i}.sock")), json!({ "hello": "hangs" }));
        serve(&dir.path().join(format!("list{i}.sock")), json!({ "hello": info, "list": "hangs" }));
    }
    let start = Instant::now();
    let output = run(&dir, &["status", "--all"]);
    assert!(start.elapsed() < Duration::from_secs(9), "{:?}", start.elapsed());
    assert_eq!(output.status.code(), Some(0));
    assert!(text(&output.stdout).contains("/home/me/work/app"));
    assert_eq!(text(&output.stderr), "/home/me/stuck: agent-fab did not answer list in time\n".repeat(3));
}

#[test]
fn refuses_wrong_arguments() {
    let dir = sockets();
    for args in [
        &["status", "a", "--all"][..],
        &["status", "a", "--repo", "b"],
        &["status", "a", "b"],
        &["status", "--nope"],
        &["status", "--until-eof"],
        &["watch", "a", "--all"],
        &["log"],
        &["log", "a", "--stages", "0"],
        &["diff", "a", "b"],
    ] {
        assert_eq!(run(&dir, args).status.code(), Some(2), "{args:?}");
    }
    let nowhere = run(&dir, &["status", dir.path().to_str().unwrap()]);
    assert_eq!(nowhere.status.code(), Some(1));
    assert!(text(&nowhere.stderr).starts_with("Not a git repo: "));
}
