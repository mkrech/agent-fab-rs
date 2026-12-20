//! agent-fab start and auto: start a ticket's run, or the autopilot over a feature. They do not ask, as
//! the person typed them; with --wait they end with the run or the pass, and say how by the exit code.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{Value, json};

use crate::client::{Client, Error, TIMEOUT};
use crate::passes::{Pass, Plan, pass_lines, plan_lines};
use crate::repo::{Repo, connect};
use crate::{Outcome, exit, note, pretty};

/// Starting a run may check the models first, which waits up to a minute for an answer
pub const START_TIMEOUT: Duration = Duration::from_secs(120);
const PLAN_TIMEOUT: Duration = Duration::from_secs(15);

const POLL: Duration = Duration::from_secs(2);

/// A daemon that does not answer this long is taken for hung
const SILENCE: Duration = Duration::from_secs(10 * 60);

#[derive(Deserialize)]
struct Run {
    id: String,
    title: String,
    status: String,
    node: Option<String>,
    error: Option<String>,
    question: Option<Question>,
}

#[derive(Deserialize)]
struct Question {
    title: String,
}

#[derive(Deserialize)]
struct Ticket {
    id: String,
    title: String,
}

pub fn start(repo: &Repo, ticket: &str, wait: bool, as_json: bool) -> Result<Outcome, String> {
    let (mut client, _) = connect(repo)?;
    let mut started = client
        .request_with("start_ticket", json!({ "ticket": ticket }), START_TIMEOUT)
        .map_err(|e| e.to_string())?;
    let ticket: Ticket = read(&started["ticket"]).map_err(|e| e.to_string())?;
    let mut last = started["run"].take();
    let id = read::<Run>(&last).map_err(|e| e.to_string())?.id;
    let only_waiting = if wait { "; ^C ends only the waiting" } else { "" };
    note(&format!("Started run {id} for ticket {} ({}){only_waiting}", ticket.id, ticket.title));

    let mut code = exit::OK;
    if wait {
        let mut node = None;
        code = until(&mut client, |client| {
            let Some(now) = run_of(client, &id)? else {
                return Err(Error::Other(format!("Run {id} is no longer on the board")));
            };
            let run: Run = read(&now)?;
            last = now;
            match run.status.as_str() {
                "waiting" => return Ok(Some(waits(&run))),
                "running" => {}
                "succeeded" => return Ok(Some(exit::OK)),
                _ => return Ok(Some(exit::FAILED)),
            }
            if run.node.is_some() && run.node != node {
                note(&format!("  {}", run.node.as_deref().unwrap_or_default()));
                node = run.node;
            }
            Ok(None)
        })?;
    }
    let out = if as_json {
        pretty(&last)?
    } else {
        let run: Run = read(&last).map_err(|e| e.to_string())?;
        let error = run.error.map(|e| format!(" ({e})")).unwrap_or_default();
        format!("run {} {}: {}{error}", run.id, run.title, run.status)
    };
    Ok(Outcome { code, ..Outcome::found(out) })
}

pub struct Limits {
    pub only: Option<Vec<String>>,
    pub max: Option<u32>,
    pub hours: Option<f64>,
}

pub fn auto(
    repo: &Repo,
    feature: &str,
    limits: &Limits,
    dry_run: bool,
    wait: bool,
    as_json: bool,
) -> Result<Outcome, String> {
    let (mut client, _) = connect(repo)?;
    let mut params = json!({ "feature": feature });
    if let Some(max) = limits.max {
        params["maxTickets"] = max.into();
    }
    if let Some(hours) = limits.hours {
        params["hours"] = hours.into();
    }
    if let Some(only) = &limits.only {
        params["tickets"] = only.clone().into();
    }
    let (raw, plan) = preview(&mut client, &params)?;
    if dry_run {
        return Ok(Outcome::found(if as_json { pretty(&raw)? } else { plan_lines(&plan).join("\n") }));
    }
    note(&plan_lines(&plan).join("\n"));
    // no branch for nothing. No failure either, as a job that runs every night has such nights, unless
    // the tickets were named
    if plan.order.is_empty() {
        let code = if plan.only.is_some() { exit::FAILED } else { exit::OK };
        let out = if as_json { "null".into() } else { String::new() };
        return Ok(Outcome { out, notes: vec!["No ticket to run.".into()], code });
    }

    let mut last = client.request_with("auto_start", params, START_TIMEOUT).map_err(no_autopilot)?;
    let id = read::<Pass>(&last).map_err(|e| e.to_string())?.id;
    note(&format!("Started pass {id}{}", if wait { "; ^C ends only the waiting" } else { "" }));
    let mut code = exit::OK;
    if wait {
        let mut told = HashSet::new();
        code = until(&mut client, |client| {
            let passes = client.request("auto_list")?;
            let Some(now) = passes.as_array().into_iter().flatten().find(|p| p["id"] == id.as_str()) else {
                return Err(Error::Other(format!("Pass {id} is gone")));
            };
            last = now.clone();
            let pass: Pass = read(now)?;
            for ticket in &pass.tickets {
                let line = format!("  {} {}: {}", ticket.number, ticket.title, ticket.result);
                if !told.contains(&line) {
                    note(&line);
                    told.insert(line);
                }
            }
            if pass.status != "running" {
                return Ok(Some(if did_all(&pass) { exit::OK } else { exit::FAILED }));
            }
            let Some(current) = &pass.current else { return Ok(None) };
            let Some(run) = run_of(client, current)? else { return Ok(None) };
            let run: Run = read(&run)?;
            Ok((run.status == "waiting").then(|| waits(&run)))
        })?;
    }
    let out = if as_json {
        pretty(&last)?
    } else {
        let pass: Pass = read(&last).map_err(|e| e.to_string())?;
        let lines: Vec<String> = pass_lines(&pass).iter().map(|l| l.strip_prefix("  ").unwrap_or(l).into()).collect();
        lines.join("\n")
    };
    Ok(Outcome { code, ..Outcome::found(out) })
}

/// What a pass would do, as the daemon gives it and as it is read here
pub fn preview(client: &mut Client, params: &Value) -> Result<(Value, Plan), String> {
    let raw = client.request_with("auto_preview", params.clone(), PLAN_TIMEOUT).map_err(no_autopilot)?;
    let plan: Plan = read(&raw).map_err(|e| e.to_string())?;
    if params.get("tickets").is_some() && plan.only.is_none() {
        // a daemon that does not know chosen tickets would run every ready one
        return Err("The daemon of this repo is too old to run only chosen tickets: \
                    restart it (agent-fab stop, then agent-fab) and try again"
            .into());
    }
    Ok((raw, plan))
}

/// It finished, and a ticket that was named did not stay behind (e.g. because it is blocked)
fn did_all(pass: &Pass) -> bool {
    let merged = |id: &String| pass.tickets.iter().any(|t| t.result == "merged" && t.id == *id);
    pass.status == "finished" && pass.only.iter().flatten().all(merged)
}

/// A daemon from before the autopilot says that it does not know the request
pub fn no_autopilot(error: Error) -> String {
    match error.to_string() {
        unknown if unknown.starts_with("Unknown method: auto_") => {
            "This board's daemon runs an agent-fab without the autopilot: \
             agent-fab stop (once no run is active), then agent-fab, to start the current one"
                .into()
        }
        other => other,
    }
}

fn read<T: for<'a> Deserialize<'a>>(value: &Value) -> Result<T, Error> {
    T::deserialize(value).map_err(|e| Error::Other(format!("agent-fab's answer is not understood: {e}")))
}

fn run_of(client: &mut Client, id: &str) -> Result<Option<Value>, Error> {
    let runs = client.request_with("list", Value::Null, TIMEOUT)?;
    Ok(runs.as_array().into_iter().flatten().find(|r| r["id"] == id).cloned())
}

/// Nobody else gives the answer, so waiting on would never end
fn waits(run: &Run) -> u8 {
    let question = run.question.as_ref().map_or("see the board", |q| &q.title);
    note(&format!("Run {} waits for an answer: {question}. Answer it on the board (agent-fab).", run.id));
    exit::QUESTION
}

/// Asks the board until done gives an exit code. A daemon that stops ends it, too; one that is busy for a
/// while does not: a wait may last all night, and the machine may sleep in between
fn until(client: &mut Client, mut done: impl FnMut(&mut Client) -> Result<Option<u8>, Error>) -> Result<u8, String> {
    let mut silent_since = None;
    loop {
        match done(client) {
            Ok(Some(code)) => return Ok(code),
            Ok(None) => silent_since = None,
            Err(Error::Closed) => {
                return Err("The agent-fab daemon of this repo stopped; what ran is saved as interrupted".into());
            }
            Err(Error::NoAnswer(_)) if silent_since.get_or_insert_with(Instant::now).elapsed() < SILENCE => {}
            Err(e) => return Err(e.to_string()),
        }
        std::thread::sleep(POLL);
    }
}
