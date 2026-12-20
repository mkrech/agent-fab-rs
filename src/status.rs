//! agent-fab status: the boards that run, with their runs and the autopilot.

use std::path::{Path, PathBuf};

use chrono::{DateTime, Local};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::boards::{BoardInfo, board_labels, socket_dir, socket_path, sockets};
use crate::client::{Client, Error};
use crate::{JSON_FORMAT, Outcome};

struct Found {
    path: PathBuf,
    /// As the board sent it: passed on in the JSON with all it has
    raw: Value,
    info: BoardInfo,
}

struct Board {
    name: String,
    raw: Value,
    info: BoardInfo,
    runs: Value,
    autopilot: Value,
}

/// The board of a repo, or every board on this machine
pub fn status(repo: Option<&str>, as_json: bool) -> Result<Outcome, String> {
    let dir = socket_dir()?;
    let found = match repo {
        Some(repo) => match hello(&socket_path(repo, &dir)) {
            Ok(board) => vec![board],
            Err(Error::NotListening) => vec![],
            Err(e) => return Err(e.to_string()),
        },
        None => find_boards(&dir),
    };
    let names = board_labels(found.iter().map(|b| &b.info));
    let mut notes = Vec::new();
    let mut boards = Vec::new();
    for (board, state) in each(found, |b| runs_and_passes(&b.path)) {
        let repo_path = &board.info.repo;
        match state {
            Ok((runs, autopilot)) => {
                let name = names.get(repo_path).unwrap_or(&board.info.repo_name).clone();
                boards.push(Board { name, raw: board.raw, info: board.info, runs, autopilot });
            }
            // one board that hangs or just stopped does not hide the others
            Err(e) if repo.is_none() => notes.push(format!("{repo_path}: {e}")),
            Err(e) => return Err(e.to_string()),
        }
    }
    let ok = !boards.is_empty();
    if !ok {
        notes.push(repo.map_or("No agent-fab is running.".to_string(), |repo| format!("No agent-fab daemon runs for {repo}.")));
    }
    let out = if as_json {
        let boards: Vec<Value> =
            boards.into_iter().map(|b| json!({ "name": b.name, "info": b.raw, "runs": b.runs, "autopilot": b.autopilot })).collect();
        serde_json::to_string_pretty(&json!({ "format": JSON_FORMAT, "boards": boards })).map_err(|e| e.to_string())?
    } else {
        boards.iter().map(as_text).collect::<Result<Vec<_>, _>>()?.join("\n")
    };
    Ok(Outcome { out, notes, ok })
}

fn hello(path: &Path) -> Result<Found, Error> {
    let raw = Client::connect(path)?.request("hello")?;
    let info = BoardInfo::deserialize(&raw).map_err(|e| Error::Other(format!("{}: {e}", path.display())))?;
    Ok(Found { path: path.to_path_buf(), raw, info })
}

/// Every board that answers. agent-fab also removes sockets nobody listens on; this only reads
fn find_boards(dir: &Path) -> Vec<Found> {
    each(sockets(dir), |path| hello(path)).into_iter().filter_map(|(_, board)| board.ok()).collect()
}

fn runs_and_passes(path: &Path) -> Result<(Value, Value), Error> {
    let mut client = Client::connect(path)?;
    let runs = client.request("list")?;
    // a board without the autopilot does not know the request
    let passes = client.request("auto_list").unwrap_or_else(|_| json!([]));
    Ok((runs, shown_passes(passes)))
}

/// Does work on all items at once, so boards that hang cost their time only once; keeps the order
fn each<T: Send + Sync, R: Send>(items: Vec<T>, work: impl Fn(&T) -> R + Sync) -> Vec<(T, R)> {
    let results: Vec<R> = std::thread::scope(|scope| {
        let threads: Vec<_> = items.iter().map(|item| scope.spawn(|| work(item))).collect();
        threads.into_iter().map(|t| t.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic))).collect()
    });
    items.into_iter().zip(results).collect()
}

/// The open passes, or the last closed one when none is open (they come newest first)
fn shown_passes(passes: Value) -> Value {
    let Value::Array(mut passes) = passes else { return json!([]) };
    if passes.iter().any(is_open) {
        passes.retain(is_open);
    } else {
        passes.truncate(1);
    }
    Value::Array(passes)
}

fn is_open(pass: &Value) -> bool {
    pass.get("closed").is_none_or(Value::is_null)
}

// ---------------------------------------------------------------- As text

#[derive(Deserialize)]
struct Run {
    id: String,
    title: String,
    status: String,
    question: Option<Question>,
}

#[derive(Deserialize)]
struct Question {
    title: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Pass {
    id: String,
    feature: String,
    branch: String,
    from: String,
    max_tickets: f64,
    deadline: f64,
    status: String,
    reason: Option<String>,
    tickets: Vec<Ticket>,
    closed: Option<String>,
    pr_url: Option<String>,
    only: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Ticket {
    number: String,
    title: String,
    result: String,
    run: Option<String>,
    reason: Option<String>,
    started_at: Option<f64>,
    ended_at: Option<f64>,
    worked_ms: Option<f64>,
}

fn as_text(board: &Board) -> Result<String, String> {
    let bad = |e: serde_json::Error| format!("{}: {e}", board.info.repo);
    let runs = Vec::<Run>::deserialize(&board.runs).map_err(bad)?;
    let passes = Vec::<Pass>::deserialize(&board.autopilot).map_err(bad)?;
    let info = &board.info;
    let agent = info.agent.as_ref().map(|a| format!(", agent {a}")).unwrap_or_default();
    let mut lines = vec![format!(
        "agent-fab {} {} for {}, PID {}, since {}{agent}",
        info.version.as_deref().unwrap_or("?"),
        if info.daemon { "daemon" } else { "board without a daemon" },
        info.repo,
        info.pid,
        local_time(info.started_at as f64, "%Y-%m-%d %H:%M:%S"),
    )];
    if runs.is_empty() {
        lines.push("  no runs".into());
    }
    for run in runs {
        let waits = run.question.map(|q| format!("  (waits: {})", q.title)).unwrap_or_default();
        lines.push(format!("  {}  {:<11} {}{waits}", run.id, run.status, run.title));
    }
    if !passes.is_empty() {
        lines.push("  autopilot:".into());
    }
    lines.extend(passes.iter().flat_map(pass_lines).map(|line| format!("  {line}")));
    Ok(lines.join("\n"))
}

fn pass_lines(pass: &Pass) -> Vec<String> {
    let count = |result: &str| pass.tickets.iter().filter(|t| t.result == result).count();
    let state = match pass.closed.as_deref() {
        Some("merged") => format!("merged into {}", pass.from),
        Some("delivered") => format!("delivered as {}", pass.pr_url.as_deref().unwrap_or("a pull request")),
        Some(closed) => closed.to_string(),
        None => pass.status.clone(),
    };
    let skipped = match count("skipped") {
        0 => String::new(),
        n => format!(", {n} skipped"),
    };
    let mut lines = vec![format!("  pass {} {}: {state}, {} merged on {}{skipped}", pass.id, pass.feature, count("merged"), pass.branch)];
    if let (Some(reason), None) = (&pass.reason, &pass.closed) {
        lines.push(format!("    {reason}"));
    }
    if let Some(only) = &pass.only {
        let numbers: Vec<&str> = only.iter().map(|id| id.rsplit('/').next().unwrap_or(id)).collect();
        lines.push(format!("    only {}", numbers.join(", ")));
    }
    if pass.status == "running" {
        lines.push(format!("    ends after {} ticket(s) or at {}", pass.max_tickets, local_time(pass.deadline, "%H:%M:%S")));
    }
    for ticket in &pass.tickets {
        let what = match (ticket.result.as_str(), &ticket.reason) {
            ("running", _) => format!("running as #{}", ticket.run.as_deref().unwrap_or("?")),
            (result, Some(reason)) => format!("{result}: {reason}"),
            (result, None) => result.to_string(),
        };
        let took = ticket.worked_ms.or_else(|| Some(ticket.ended_at? - ticket.started_at?));
        let took = took.map(|ms| format!(" in {}", duration(ms))).unwrap_or_default();
        lines.push(format!("    {} {}: {what}{took}", ticket.number, ticket.title));
    }
    lines
}

fn local_time(ms: f64, format: &str) -> String {
    DateTime::from_timestamp_millis(ms as i64).map_or_else(|| "?".into(), |t| t.with_timezone(&Local).format(format).to_string())
}

/// "45s", "3m 20s", "1h 05m", "2d 3h"
fn duration(ms: f64) -> String {
    let s = (ms / 1000.0).max(0.0) as u64;
    let (m, h) = (s / 60, s / 3600);
    match s {
        0..60 => format!("{s}s"),
        60..3600 => format!("{m}m {:02}s", s % 60),
        3600..86400 => format!("{h}h {:02}m", m % 60),
        _ => format!("{}d {}h", h / 24, h % 24),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shows_the_open_passes_or_the_last_closed_one() {
        let [a, b, c] = [json!({ "id": "a", "closed": "merged" }), json!({ "id": "b" }), json!({ "id": "c", "closed": "discarded" })];
        assert_eq!(shown_passes(json!([a, b, c])), json!([b]));
        assert_eq!(shown_passes(json!([a, c])), json!([a]));
        assert_eq!(shown_passes(json!([])), json!([]));
    }

    #[test]
    fn writes_durations_as_agent_fab_does() {
        let cases = [(-5.0, "0s"), (59_999.0, "59s"), (60_000.0, "1m 00s"), (3_900_000.0, "1h 05m"), (183_600_000.0, "2d 3h")];
        for (ms, text) in cases {
            assert_eq!(duration(ms), text);
        }
    }
}
