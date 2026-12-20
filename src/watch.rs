//! agent-fab watch: the boards and their runs now and after every change, until nobody reads it any
//! more. A thread for each board waits for what it sends; the main thread keeps the state and writes.

use std::collections::HashSet;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{RecvTimeoutError, SyncSender, sync_channel};
use std::thread;
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{Value, json};

use crate::JSON_FORMAT;
use crate::boards::{BoardInfo, board_labels, socket_dir, socket_path, sockets};
use crate::client::{Client, Error};

/// How often to look for boards that started
const SCAN_INTERVAL: Duration = Duration::from_secs(3);

/// What waits for the main thread; when that cannot write, the boards are read no further either
const QUEUE: usize = 16;

pub struct Options<'a> {
    /// Only the board of this repo; without, every board on this machine
    pub repo: Option<&'a str>,
    pub json: bool,
    /// End with stdin, too
    pub until_eof: bool,
}

enum Message {
    /// A board said who it is; its runs are still unknown
    Board { path: PathBuf, raw: Value, info: BoardInfo },
    Runs { path: PathBuf, runs: Value },
    /// A board stopped, or the socket has none
    Gone { path: PathBuf },
    /// stdin ended
    End,
}

struct Watched {
    path: PathBuf,
    raw: Value,
    info: BoardInfo,
    /// Until the board sent them they are unknown, not none
    runs: Option<Value>,
}

pub fn watch(options: &Options) -> Result<(), String> {
    if !cfg!(unix) {
        return Err("agent-fab does not run on this system yet".into());
    }
    if ["AGENT_FAB", "PI_FAB"].iter().any(|name| std::env::var_os(name).is_some_and(|v| v == "1")) {
        return Err("The agent of a run cannot use the board it runs on".into());
    }
    let dir = socket_dir()?;
    let scan = || match options.repo {
        Some(repo) => vec![socket_path(repo, &dir)],
        None => sockets(&dir),
    };
    let (sender, messages) = sync_channel(QUEUE);
    if options.until_eof {
        let sender = sender.clone();
        thread::spawn(move || {
            wait_for_eof();
            let _ = sender.send(Message::End);
        });
    }

    let mut boards: Vec<Watched> = Vec::new();
    // sockets with a thread, and those of the first scan that did not say yet what they have
    let mut followed = HashSet::new();
    let mut unsettled = HashSet::new();
    let mut last: Option<String> = None;
    let mut ending = false;
    let mut first_scan = true;
    let mut next_scan = Instant::now();
    loop {
        let now = Instant::now();
        if now >= next_scan {
            next_scan = now + SCAN_INTERVAL;
            for path in scan() {
                if followed.insert(path.clone()) {
                    if first_scan {
                        unsettled.insert(path.clone());
                    }
                    let sender = sender.clone();
                    thread::spawn(move || follow(path, &sender));
                }
            }
            first_scan = false;
        }
        if unsettled.is_empty() {
            // nothing changed yet when no board runs: say that, too
            if last.is_none() && !show(&boards, options, &mut last)? {
                return Ok(());
            }
            if ending {
                return Ok(());
            }
        }
        let changed = match messages.recv_timeout(next_scan.saturating_duration_since(Instant::now())) {
            Ok(Message::Board { path, raw, info }) => {
                boards.push(Watched { path, raw, info, runs: None });
                false
            }
            Ok(Message::Runs { path, runs }) => {
                unsettled.remove(&path);
                if let Some(board) = boards.iter_mut().find(|b| b.path == path) {
                    board.runs = Some(runs);
                }
                true
            }
            Ok(Message::Gone { path }) => {
                unsettled.remove(&path);
                followed.remove(&path);
                let before = boards.len();
                boards.retain(|b| b.path != path);
                boards.len() < before
            }
            Ok(Message::End) => {
                ending = true;
                false
            }
            Err(RecvTimeoutError::Timeout) => false,
            Err(RecvTimeoutError::Disconnected) => unreachable!("a sender is kept here"),
        };
        if changed && !show(&boards, options, &mut last)? {
            return Ok(());
        }
    }
}

fn wait_for_eof() {
    let mut stdin = std::io::stdin().lock();
    let mut buffer = [0; 1024];
    loop {
        match stdin.read(&mut buffer) {
            Ok(0) => return,
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return,
        }
    }
}

/// Passes on what the board on a socket sends, until it stops
fn follow(path: PathBuf, sender: &SyncSender<Message>) {
    // why it ended does not matter: the next scan tries again
    let _ = read_board(&path, sender);
    let _ = sender.send(Message::Gone { path });
}

fn read_board(path: &Path, sender: &SyncSender<Message>) -> Result<(), Error> {
    let stopped = |_| Error::Other("nobody watches any more".into());
    let mut client = Client::connect(path)?;
    let raw = client.request("hello")?;
    let info = BoardInfo::deserialize(&raw).map_err(|e| Error::Other(e.to_string()))?;
    sender.send(Message::Board { path: path.into(), raw, info }).map_err(stopped)?;
    client.request("subscribe")?;
    loop {
        let mut event = client.event()?;
        if event["event"] == "runs" {
            sender.send(Message::Runs { path: path.into(), runs: event["runs"].take() }).map_err(stopped)?;
        }
    }
}

/// Writes the boards when that is not what it wrote last; false when nobody reads it any more
fn show(boards: &[Watched], options: &Options, last: &mut Option<String>) -> Result<bool, String> {
    let names = board_labels(boards.iter().map(|b| &b.info));
    let known = boards.iter().filter_map(|b| Some((&names[&b.info.repo], b, b.runs.as_ref()?)));
    let text = if options.json {
        let boards: Vec<Value> =
            known.map(|(name, board, runs)| json!({ "name": name, "info": board.raw, "runs": runs })).collect();
        json!({ "format": JSON_FORMAT, "boards": boards }).to_string()
    } else {
        let boards = known.map(|(name, board, runs)| as_text(name, &board.info, runs)).collect::<Result<Vec<_>, _>>()?;
        match (boards.is_empty(), options.repo) {
            (false, _) => boards.join("\n"),
            (true, None) => "No agent-fab runs; waiting for one".into(),
            (true, Some(repo)) => format!("No agent-fab runs for {repo}; waiting for one"),
        }
    };
    if last.as_ref() == Some(&text) {
        return Ok(true);
    }
    let written = writeln!(std::io::stdout(), "{text}").is_ok();
    *last = Some(text);
    Ok(written)
}

// ---------------------------------------------------------------- As text

#[derive(Deserialize)]
struct Run {
    id: String,
    title: String,
    status: String,
    column: String,
    node: Option<String>,
    question: Option<Question>,
}

#[derive(Deserialize)]
struct Question {
    title: String,
    options: Vec<Choice>,
    freeform: bool,
}

#[derive(Deserialize)]
struct Choice {
    key: Option<String>,
    text: String,
}

/// One line per run, waiting runs first with their question
fn as_text(name: &str, info: &BoardInfo, runs: &Value) -> Result<String, String> {
    let runs = Vec::<Run>::deserialize(runs).map_err(|e| format!("{}: {e}", info.repo))?;
    let count = |status: &str| runs.iter().filter(|r| r.status == status).count();
    let mut lines = vec![format!(
        "agent-fab {name} · {} · {} run(s), {} running, {} waiting",
        if info.demo { "simulated runs" } else { &info.repo },
        runs.len(),
        count("running"),
        count("waiting"),
    )];
    if runs.is_empty() {
        lines.push("  (no runs)".into());
    }
    for run in &runs {
        if let Some(question) = &run.question {
            lines.push(format!("  ? #{} {}: {}  {}", run.id, run.title, question.title, choices(question)));
        }
    }
    for run in runs.iter().filter(|r| r.question.is_none()) {
        let state = match &run.node {
            Some(node) if run.status == "running" => format!("running: {node}"),
            _ => run.status.clone(),
        };
        lines.push(format!("    #{} {}  ({}, {state})", run.id, run.title, column_title(&run.column)));
    }
    Ok(lines.join("\n"))
}

fn choices(question: &Question) -> String {
    let mut choices: Vec<String> = question
        .options
        .iter()
        .map(|o| match &o.key {
            Some(key) => format!("[{key}] {}", o.text),
            None => o.text.clone(),
        })
        .collect();
    if question.freeform {
        choices.push(if choices.is_empty() { "free text" } else { "or free text" }.into());
    }
    choices.join(", ")
}

fn column_title(column: &str) -> &str {
    match column {
        "working" => "Working",
        "pending" => "Pending",
        "verify" => "Verify",
        "merge" => "Merge",
        other => other,
    }
}
