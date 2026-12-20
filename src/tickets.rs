//! agent-fab tickets: the open tickets of the repo's backlog.

use serde::Deserialize;
use serde_json::Value;

use crate::repo::{Repo, connect};
use crate::{Outcome, pretty};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Ticket {
    pub id: String,
    pub title: String,
    status: String,
    state: String,
    blocked_by: Vec<String>,
    criteria: Criteria,
    pub workflow: Option<String>,
    uncommitted: bool,
    warnings: Vec<String>,
    run: Option<Run>,
    pub start_blocker: Option<String>,
    pub path: String,
    /// Only when the board was asked for this ticket
    pub text: Option<String>,
}

#[derive(Deserialize)]
struct Criteria {
    done: u64,
    total: u64,
}

#[derive(Deserialize)]
struct Run {
    id: String,
    status: String,
}

pub fn tickets(repo: &Repo, feature: Option<&str>, as_json: bool) -> Result<Outcome, String> {
    let (mut client, info) = connect(repo)?;
    let Value::Array(mut tickets) = client.request("backlog").map_err(|e| e.to_string())? else {
        return Err(format!("{}: its backlog is no list", info.repo));
    };
    if let Some(feature) = feature {
        tickets.retain(|t| t["feature"] == feature);
    }
    if as_json {
        return Ok(Outcome::found(pretty(&Value::Array(tickets))?));
    }
    let lines: Vec<String> = tickets
        .iter()
        .map(|t| Ticket::deserialize(t).map(|t| as_text(&t)).map_err(|e| format!("{}: {e}", info.repo)))
        .collect::<Result<_, _>>()?;
    let none = format!("No open tickets{}.", feature.map(|f| format!(" in {f}")).unwrap_or_default());
    Ok(Outcome { notes: if lines.is_empty() { vec![none] } else { vec![] }, ..Outcome::found(lines.join("\n")) })
}

/// How it stands, in a few words
pub fn state(ticket: &Ticket) -> String {
    match &ticket.run {
        Some(run) => format!("run #{} {}", run.id, run.status),
        None if ticket.state == "blocked" => format!("blocked by {}", ticket.blocked_by.join(", ")),
        None if ticket.status.is_empty() => "no status".into(),
        None => ticket.status.clone(),
    }
}

pub fn as_text(ticket: &Ticket) -> String {
    let state = state(ticket);
    let mut notes = Vec::new();
    // ready, yet not startable for a reason its state does not show: e.g. merged in an autopilot pass
    if let Some(blocker) = &ticket.start_blocker
        && ticket.state == "ready"
        && ticket.run.is_none()
        && !ticket.uncommitted
    {
        notes.push(reason(blocker).to_string());
    }
    notes.extend(ticket.workflow.clone());
    if ticket.criteria.total > 0 {
        notes.push(format!("criteria {}/{}", ticket.criteria.done, ticket.criteria.total));
    }
    if ticket.uncommitted {
        notes.push("not committed".into());
    }
    notes.extend(ticket.warnings.iter().cloned());
    notes.retain(|n| !n.is_empty());
    let startable = if ticket.start_blocker.is_none() { ", startable" } else { "" };
    let notes = if notes.is_empty() { String::new() } else { format!(" — {}", notes.join(", ")) };
    format!("ticket {} {} ({state}{startable}){notes}", ticket.id, ticket.title)
}

/// "Ticket 03 is merged in pass p1" → "merged in pass p1", and "Ticket 03: no workflow" → "no workflow"
fn reason(blocker: &str) -> &str {
    let short = || {
        let (ticket, rest) = blocker.strip_prefix("Ticket ")?.split_once(' ')?;
        if ticket.len() > 1 && ticket.ends_with(':') { Some(rest) } else { rest.strip_prefix("is ") }
    };
    short().unwrap_or(blocker)
}

#[cfg(test)]
mod tests {
    use super::reason;

    #[test]
    fn leaves_out_which_ticket_it_is() {
        let cases = [
            ("Ticket 03 is merged in pass p1", "merged in pass p1"),
            ("Ticket 03: no workflow x", "no workflow x"),
            ("Ticket 03 has a run", "Ticket 03 has a run"),
            ("Commit it first", "Commit it first"),
        ];
        for (blocker, short) in cases {
            assert_eq!(reason(blocker), short);
        }
    }
}
