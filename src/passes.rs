//! The autopilot's passes over the tickets of a feature, and their texts.

use chrono::{DateTime, Local};
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Pass {
    pub id: String,
    pub feature: String,
    pub branch: String,
    pub from: String,
    pub max_tickets: f64,
    pub deadline: f64,
    pub status: String,
    /// The run of the ticket in progress
    pub current: Option<String>,
    pub reason: Option<String>,
    pub tickets: Vec<Ticket>,
    pub closed: Option<String>,
    pub pr_url: Option<String>,
    pub only: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Ticket {
    pub id: String,
    pub number: String,
    pub title: String,
    pub result: String,
    pub run: Option<String>,
    pub reason: Option<String>,
    pub started_at: Option<f64>,
    pub ended_at: Option<f64>,
    pub worked_ms: Option<f64>,
}

/// What a pass would do, before it starts
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Plan {
    pub feature: String,
    pub from: String,
    pub max_tickets: f64,
    pub hours: f64,
    /// As if each ticket merges
    pub order: Vec<Planned>,
    pub skipped: Vec<Skipped>,
    /// Ready too, but over the limit
    #[serde(default)]
    beyond: Vec<String>,
    /// The open pass that merged no ticket: starting discards it first
    replaces: Option<Replaced>,
    /// The chosen tickets, if the pass runs only these
    pub only: Option<Vec<String>>,
}

#[derive(Deserialize)]
pub struct Planned {
    number: String,
    title: String,
    workflow: Option<String>,
}

#[derive(Deserialize)]
pub struct Skipped {
    pub number: String,
    pub title: String,
    pub reason: String,
}

#[derive(Deserialize)]
struct Replaced {
    id: String,
    branch: String,
}

/// More are only counted
const MOST: usize = 10;

pub fn plan_lines(plan: &Plan) -> Vec<String> {
    let Plan { feature, from, max_tickets, hours, .. } = plan;
    let only = plan.only.as_ref().map(|o| format!(", only the {} chosen ticket(s)", o.len())).unwrap_or_default();
    let mut lines = vec![format!("Autopilot over {feature}{only}, one ticket after another (if each succeeds):")];
    for ticket in &plan.order {
        let workflow = ticket.workflow.as_ref().map(|w| format!(" · {w}")).unwrap_or_default();
        lines.push(format!("  {} {}{workflow}", ticket.number, ticket.title));
    }
    if !plan.skipped.is_empty() {
        lines.push("Not run:".into());
        lines.extend(plan.skipped.iter().take(MOST).map(|s| format!("  {} {}: {}", s.number, s.title, s.reason)));
        if plan.skipped.len() > MOST {
            lines.push(format!("  and {} more", plan.skipped.len() - MOST));
        }
    }
    if !plan.beyond.is_empty() {
        let first = plan.beyond[..plan.beyond.len().min(MOST)].join(", ");
        let more = match plan.beyond.len().saturating_sub(MOST) {
            0 => String::new(),
            n => format!(" and {n} more"),
        };
        lines.push(format!("Over the limit of {max_tickets}, not run either: {first}{more}"));
    }
    if let Some(Replaced { id, branch }) = &plan.replaces {
        lines.push(format!("Pass {id} merged no ticket: it is discarded first (its branch {branch} is deleted)."));
    }
    lines.push(format!(
        "Each run that resolves its ticket is merged into a new branch auto/{feature}-<date> made from {from}; \
         {from} and the checkout stay as they are."
    ));
    lines.push(format!(
        "It halts at the first failure and ends after {max_tickets} ticket(s) or {hours} h. \
         Afterwards the branch is merged into {from} or dropped, on your word."
    ));
    lines
}

/// As status and auto show a pass: its head, why it ended, and a line for each ticket
pub fn pass_lines(pass: &Pass) -> Vec<String> {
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
    let mut lines = vec![format!(
        "  pass {} {}: {state}, {} merged on {}{skipped}",
        pass.id,
        pass.feature,
        count("merged"),
        pass.branch
    )];
    if let (Some(reason), None) = (&pass.reason, &pass.closed) {
        lines.push(format!("    {reason}"));
    }
    if let Some(only) = &pass.only {
        let numbers: Vec<&str> = only.iter().map(|id| id.rsplit('/').next().unwrap_or(id)).collect();
        lines.push(format!("    only {}", numbers.join(", ")));
    }
    if pass.status == "running" {
        lines.push(format!(
            "    ends after {} ticket(s) or at {}",
            pass.max_tickets,
            local_time(pass.deadline, "%H:%M:%S")
        ));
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

pub fn local_time(ms: f64, format: &str) -> String {
    DateTime::from_timestamp_millis(ms as i64)
        .map_or_else(|| "?".into(), |t| t.with_timezone(&Local).format(format).to_string())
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
    fn writes_durations_as_agent_fab_does() {
        let cases =
            [(-5.0, "0s"), (59_999.0, "59s"), (60_000.0, "1m 00s"), (3_900_000.0, "1h 05m"), (183_600_000.0, "2d 3h")];
        for (ms, text) in cases {
            assert_eq!(duration(ms), text);
        }
    }
}
