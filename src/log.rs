//! agent-fab log: a run's stages, its last agent response and its last command output.

use std::time::SystemTime;

use chrono::DateTime;
use serde::Deserialize;
use serde_json::json;

use crate::repo::{Repo, connect};
use crate::runs::{Run, filled, run_lines};
use crate::{Outcome, pretty};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Details {
    run: Run,
    goal: String,
    workflow_path: String,
    history: Vec<Stage>,
    last_response: Option<Response>,
    command_output: Option<String>,
    active_ms: f64,
    budget_ms: Option<f64>,
    #[serde(default)]
    resumes: u64,
    #[serde(default)]
    versions: Vec<Version>,
    finished_at: Option<f64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Stage {
    node_id: String,
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    label: String,
    visit: u64,
    status: String,
    started_at: f64,
    ended_at: Option<f64>,
    model: Option<String>,
    summary: Option<String>,
    next: Option<String>,
    error: Option<String>,
    attempts: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Response {
    node_id: String,
    text: String,
}

#[derive(Deserialize)]
struct Version {
    n: u64,
    tag: String,
}

pub fn log(repo: &Repo, id: &str, stages: usize, as_json: bool) -> Result<Outcome, String> {
    let (mut client, info) = connect(repo)?;
    let details =
        client.request_with("run", json!({ "run": id }), crate::client::TIMEOUT).map_err(|e| e.to_string())?;
    if as_json {
        return Ok(Outcome::found(pretty(&details)?));
    }
    let details = Details::deserialize(&details).map_err(|e| format!("{}: {e}", info.repo))?;
    Ok(Outcome::found(as_text(&info.repo_name, &details, stages)))
}

pub fn as_text(name: &str, details: &Details, stages: usize) -> String {
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0.0, |d| d.as_millis() as f64);
    let run = &details.run;
    let mut lines = vec![format!("agent-fab {name}")];
    lines.extend(run_lines(run, true));
    lines.push(format!("     goal: {}", details.goal));
    lines.push(format!("     workflow: {}", details.workflow_path));

    let budget = details.budget_ms.map(|ms| format!(" of a {} budget", duration(ms))).unwrap_or_default();
    let mut time = vec![format!("{} active{budget}", duration(details.active_ms))];
    if details.resumes > 0 {
        time.push(format!("resumed {}×", details.resumes));
    }
    if let Some(at) = details.finished_at.and_then(|ms| DateTime::from_timestamp_millis(ms as i64)) {
        time.push(format!("finished {} UTC", at.format("%Y-%m-%d %H:%M")));
    }
    let tokens = match run.tokens {
        n if n >= 1000.0 => format!("{}k", round(n / 1000.0)),
        n => n.to_string(),
    };
    lines.push(format!("     time: {} · cost ${}, {tokens} tokens", time.join(", "), cents(run.cost)));
    if !details.versions.is_empty() {
        let versions: Vec<String> = details.versions.iter().map(|v| format!("v{} ({})", v.n, v.tag)).collect();
        lines.push(format!("     versions: {}", versions.join(", ")));
    }

    let all = details.history.len();
    let shown = &details.history[all.saturating_sub(stages)..];
    lines.push(String::new());
    lines.push(match shown.len() {
        n if n < all => format!("Stages (the last {n} of {all}):"),
        _ => format!("Stages ({all}):"),
    });
    lines.extend(shown.iter().flat_map(|stage| stage_lines(stage, now)));
    if let Some(response) = &details.last_response {
        lines.extend([String::new(), format!("Last agent response ({}):", response.node_id), response.text.clone()]);
    }
    if let Some(output) = filled(&details.command_output) {
        lines.extend([String::new(), "Last command output:".into(), output.into()]);
    }
    lines.join("\n")
}

/// One line, two with an error
fn stage_lines(stage: &Stage, now: f64) -> Vec<String> {
    let icon = match stage.status.as_str() {
        "succeeded" => "✓",
        "partially_succeeded" => "◐",
        "failed" => "✗",
        "skipped" => "↷",
        "running" => "▶",
        "waiting" => "?",
        "cancelled" => "⊘",
        _ => "·",
    };
    let name = match stage.label.as_str() {
        label if label.is_empty() || label == stage.node_id => stage.node_id.clone(),
        label => format!("{} ({label})", stage.node_id),
    };
    let attempt = stage.attempts.filter(|n| *n > 1).map(|n| format!(", attempt {n}")).unwrap_or_default();
    let mut facts = vec![
        stage.kind.clone(),
        format!("visit {}{attempt}", stage.visit),
        duration(stage.ended_at.unwrap_or(now) - stage.started_at),
    ];
    facts.extend(filled(&stage.model).map(String::from));
    let summary = filled(&stage.summary).map(|s| format!(": {s}")).unwrap_or_default();
    let next = filled(&stage.next).map(|n| format!(" → {n}")).unwrap_or_default();
    let mut lines = vec![format!("  {icon} {name} — {}{summary}{next}", facts.join(", "))];
    lines.extend(filled(&stage.error).map(|e| format!("      error: {e}")));
    lines
}

/// "45s", "3m 20s", "1h 5m": rounded, and without days, unlike in status
fn duration(ms: f64) -> String {
    let s = round(ms / 1000.0);
    let m = s / 60;
    match s {
        ..60 => format!("{s}s"),
        60..3600 => format!("{m}m {}s", s % 60),
        _ => format!("{}h {}m", m / 60, m % 60),
    }
}

/// As JavaScript rounds: a half goes up
fn round(n: f64) -> i64 {
    (n + 0.5).floor() as i64
}

/// "0.13" for 0.125 as in JavaScript; Rust takes the even neighbour of a number right in the middle
fn cents(cost: f64) -> String {
    let in_the_middle = (cost * 8.0) % 2.0 == 1.0;
    format!("{:.2}", if in_the_middle { cost + 0.001 } else { cost })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounds_as_agent_fab_does() {
        let costs =
            [(0.0, "0.00"), (0.125, "0.13"), (0.375, "0.38"), (1.625, "1.63"), (0.005, "0.01"), (1.005, "1.00")];
        for (cost, text) in costs {
            assert_eq!(cents(cost), text, "{cost}");
        }
        let durations = [(499.0, "0s"), (500.0, "1s"), (59_500.0, "1m 0s"), (3_599_499.0, "59m 59s"), (90e6, "25h 0m")];
        for (ms, text) in durations {
            assert_eq!(duration(ms), text, "{ms}");
        }
    }

    #[test]
    fn counts_a_stage_that_runs_up_to_now() {
        let stage = json!({ "nodeId": "work", "type": "agent", "visit": 1, "status": "running", "startedAt": 1000 });
        assert_eq!(stage_lines(&Stage::deserialize(stage).unwrap(), 66_000.0), ["  ▶ work — agent, visit 1, 1m 5s"]);
    }
}
