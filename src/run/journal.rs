//! What happened in a run so far, and how the next agent is told: the same words that agent-fab uses.

use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::{Map, Value};

use crate::runs::{cut, cut_start};

#[derive(Serialize)]
pub struct Stage {
    pub node: String,
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub visit: u32,
    /// How often it was tried, as agent-fab retries one that could not do its work
    #[serde(skip)]
    pub attempts: u32,
    /// running, or how it ended
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub seconds: f64,
    /// When it began and ended, in ms since 1970, as the board has them
    #[serde(skip)]
    pub started_at: f64,
    #[serde(skip)]
    pub ended_at: Option<f64>,
    /// Why it went where it went, as agent-fab says it, where the run is followed
    #[serde(skip)]
    pub route: Option<String>,
    /// And where that is, none where the run ends there
    #[serde(skip)]
    pub next: Option<Option<String>>,
    /// What ended the run in it
    #[serde(skip)]
    pub error: Option<String>,
    /// The model it asked, where its node names one
    #[serde(skip)]
    pub model: Option<String>,
}

/// Now, in ms since 1970
pub fn now_ms() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_millis() as f64)
}

/// What the run is about; does not change
pub struct About {
    pub id: String,
    pub workflow: String,
    pub goal: String,
    pub branch: String,
    pub base: String,
}

/// A version that a run published: a tag of its branch
#[derive(Serialize)]
pub struct Version {
    pub n: usize,
    pub tag: String,
    pub commit: String,
    pub node: String,
    /// Since the run began
    pub seconds: f64,
    /// When, in ms since 1970
    #[serde(skip)]
    pub at: f64,
}

#[derive(Default, Serialize)]
pub struct Journal {
    pub stages: Vec<Stage>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub versions: Vec<Version>,
    /// What the stages left for those after them
    pub context: Map<String, Value>,
    #[serde(skip)]
    visits: BTreeMap<String, u32>,
    /// The tokens and the cost of the run so far, as agent-fab counts them: of each session that it has, and
    /// of those it had before under the same name
    #[serde(skip)]
    pub stats: (f64, f64),
    #[serde(skip)]
    earlier: (f64, f64),
    #[serde(skip)]
    sessions: indexmap::IndexMap<String, (f64, f64)>,
    /// The sessions that nodes share, by their thread
    #[serde(skip)]
    pub threads: indexmap::IndexMap<String, ThreadInfo>,
    /// The last model that a node named as the agent was asked
    #[serde(skip)]
    pub model: Option<String>,
    /// Whether an agent was asked
    #[serde(skip)]
    pub asked: bool,
}

/// A session that nodes share, as the board keeps it
pub struct ThreadInfo {
    pub resume: Option<String>,
    /// Its last stage, by its place in the history; -1 for none
    pub last_index: i64,
    pub stats: Option<(f64, f64)>,
}

/// Not among the context an agent is shown: it is there anyway, or only for the workflow
const HIDDEN: [&str; 7] = ["internal.", "current", "graph.", "thread.", "response.", "command.output", "last_response"];

impl Journal {
    /// The journal of a run that goes on where it stopped, as the board saved it: its total is what its threads
    /// used and what earlier sessions did
    #[expect(clippy::too_many_arguments, reason = "all that a run has")]
    pub fn resumed(
        stages: Vec<Stage>,
        versions: Vec<Version>,
        context: Map<String, Value>,
        visits: BTreeMap<String, u32>,
        stats: (f64, f64),
        threads: indexmap::IndexMap<String, ThreadInfo>,
        model: Option<String>,
        asked: bool,
    ) -> Journal {
        let mut earlier = stats;
        let mut sessions = indexmap::IndexMap::new();
        for (key, info) in &threads {
            if let Some((tokens, cost)) = info.stats {
                sessions.insert(key.clone(), (tokens, cost));
                earlier.0 -= tokens;
                earlier.1 -= cost;
            }
        }
        Journal { stages, versions, context, visits, stats, earlier, sessions, threads, model, asked }
    }

    /// A session that a stage opened, not one it goes on with: what one before it under the name used counts
    /// on its own
    pub fn opened(&mut self, key: &str) {
        if let Some((tokens, cost)) = self.sessions.shift_remove(key) {
            self.earlier.0 += tokens;
            self.earlier.1 += cost;
        }
    }

    /// What a session used so far
    pub fn used(&mut self, key: &str, stats: (f64, f64)) {
        self.sessions.insert(key.into(), stats);
        if let Some(thread) = self.threads.get_mut(key) {
            thread.stats = Some(stats);
        }
        let (mut tokens, mut cost) = self.earlier;
        for (t, c) in self.sessions.values() {
            tokens += t;
            cost += c;
        }
        self.stats = (tokens, cost);
    }

    /// How often the run was in a node
    pub fn visits(&self, node: &str) -> u32 {
        self.visits.get(node).copied().unwrap_or(0)
    }

    /// Gives the stage's place in the history
    pub fn begin(&mut self, node: &str, kind: &'static str) -> usize {
        let visits = self.visits.entry(node.into()).or_default();
        *visits += 1;
        let visit = *visits;
        let status = "running".into();
        let started_at = now_ms();
        let stage = Stage {
            node: node.into(),
            kind,
            visit,
            attempts: 1,
            status,
            summary: None,
            reason: None,
            seconds: 0.0,
            started_at,
            ended_at: None,
            route: None,
            next: None,
            error: None,
            model: None,
        };
        self.stages.push(stage);
        self.stages.len() - 1
    }

    fn line(stage: &Stage) -> String {
        let summary = stage.summary.as_ref().map(|s| format!(" – {s}")).unwrap_or_default();
        format!("- {} ({}): {}{summary}", stage.node, stage.kind, stage.status)
    }

    /// The last answer of each agent in these stages
    fn answers(&self, stages: &[Stage], title: &str) -> Vec<String> {
        let mut nodes: Vec<&str> = vec![];
        for stage in stages.iter().rev().filter(|s| s.kind == "agent") {
            if !nodes.contains(&stage.node.as_str()) {
                nodes.push(&stage.node);
            }
        }
        let said = nodes.iter().rev().filter_map(|node| {
            let answer = self.context.get(&format!("response.{node}"))?.as_str()?.trim();
            let fenced = || ["".into(), format!("{title} {node}:"), "```".into(), clip_middle(answer), "```".into()];
            (!answer.is_empty()).then(fenced)
        });
        said.flatten().collect()
    }

    /// The end of what the last command among these stages printed
    fn output(&self, stages: &[Stage], title: impl Fn(&Stage) -> String) -> Vec<String> {
        let command = stages.iter().rfind(|s| s.kind == "command");
        let output = self.context.get("command.output").and_then(Value::as_str).unwrap_or_default().trim();
        match command {
            Some(command) if !output.is_empty() => {
                vec!["".into(), title(command), "```".into(), clip_start(output, 3000), "```".into()]
            }
            _ => vec![],
        }
    }

    /// For an agent that knows nothing yet. missed: from where on its thread, whose session is lost, has not
    /// seen the answers of others
    /// sub: the name and goal of the workflow hung on that the agent's node is in
    pub fn preamble(&self, about: &About, sub: Option<(&str, &str)>, missed: Option<usize>) -> String {
        let About { id, workflow, goal, branch, base } = about;
        let mut lines = vec![
            format!("## Context from the run so far (agent-fab, workflow {workflow}, run {id})"),
            format!("Goal: {goal}"),
        ];
        lines.extend(sub.map(|(name, goal)| format!("Sub-workflow {name}, its goal: {goal}")));
        lines.push(format!("Working directory: separate git worktree on branch {branch} (base: {base})"));
        let done = &self.stages[..self.stages.len().saturating_sub(1)];
        if !done.is_empty() {
            lines.extend(["".into(), "Stages so far:".into()]);
            lines.extend(done.iter().map(Self::line));
        }
        let shown: Vec<_> = self.context.iter().filter(|(key, _)| !HIDDEN.iter().any(|h| key.starts_with(h))).collect();
        if !shown.is_empty() {
            lines.extend(["".into(), "Context:".into()]);
            lines.extend(shown.iter().map(|(key, value)| format!("- {key}: {}", on_one_line(value))));
        }
        let title = "Last response from";
        let mut answers = missed.and_then(|at| done.get(at..)).map(|s| self.answers(s, title)).unwrap_or_default();
        if answers.is_empty() {
            let last = done.iter().rposition(|s| s.kind == "agent");
            answers = last.map(|at| self.answers(&done[at..=at], title)).unwrap_or_default();
        }
        lines.extend(answers);
        lines.extend(self.output(done, |command| {
            format!("Output of {} ({}, tail):", command.node, command.summary.as_ref().unwrap_or(&command.status))
        }));
        lines.join("\n")
    }

    /// For an agent whose session goes on: what happened since its last stage
    pub fn news(&self, since: usize) -> Option<String> {
        let between = &self.stages[..self.stages.len().saturating_sub(1)];
        let between = between.get(since..).filter(|stages| !stages.is_empty())?;
        let mut lines = vec!["## New since your last stage".to_string()];
        lines.extend(between.iter().map(Self::line));
        lines.extend(self.output(between, |command| format!("Output of {} (tail):", command.node)));
        lines.extend(self.answers(between, "Response from"));
        Some(lines.join("\n"))
    }
}

/// What an agent whose answer decides the way is asked for
pub fn routing_contract(labels: &[String], nodes: &[String]) -> String {
    let mut lines = vec![
        "## Routing".to_string(),
        "End your final response with exactly one JSON object (as the last object in the text) with at least one of these fields:".into(),
        "- \"outcome\": \"succeeded\" | \"failed\" | \"partially_succeeded\" | \"skipped\"".into(),
        "- \"preferred_next_label\": label of the desired next edge".into(),
        "- \"suggested_next_ids\": list of node IDs in order of preference".into(),
        "- \"failure_reason\": reason when \"failed\"".into(),
        "- \"context_updates\": object with values for the run context".into(),
    ];
    if !labels.is_empty() {
        let labels: Vec<String> = labels.iter().map(|l| Value::from(l.as_str()).to_string()).collect();
        lines.push(format!("Possible labels: {}", labels.join(", ")));
    }
    if !nodes.is_empty() {
        lines.push(format!("Possible next nodes: {}", nodes.join(", ")));
    }
    lines.push("Example: {\"outcome\": \"succeeded\", \"preferred_next_label\": \"Approve\"}".into());
    lines.join("\n")
}

/// The start of a text, as long as agent-fab has it
pub fn first(text: &str, max: usize) -> String {
    cut(text, max).unwrap_or_else(|| text.into())
}

pub fn last(text: &str, max: usize) -> String {
    cut_start(text, max).unwrap_or_else(|| text.into())
}

fn clip_start(text: &str, max: usize) -> String {
    cut_start(text, max).map_or_else(|| text.into(), |tail| format!("…{tail}"))
}

/// An answer ends with what it decided
fn clip_middle(text: &str) -> String {
    const MAX: usize = 4000;
    match cut(text, MAX) {
        Some(_) => format!("{}\n[…]\n{}", first(text, MAX / 4), last(text, MAX * 3 / 4)),
        None => text.into(),
    }
}

fn on_one_line(value: &Value) -> String {
    let text = value.as_str().map_or_else(|| value.to_string(), String::from);
    let mut line = String::new();
    for c in text.chars() {
        match c.is_whitespace() {
            true if line.ends_with(' ') => {}
            true => line.push(' '),
            false => line.push(c),
        }
    }
    match cut(&line, 4000) {
        Some(head) => format!("{head}…"),
        None => line,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cuts_between_characters() {
        assert_eq!((first("äöü", 2), last("äöü", 2)), ("äö".into(), "öü".into()));
        assert_eq!([first("äöü", 3), last("äöü", 3), last("äöü", 9)], ["äöü"; 3]);
        assert_eq!(clip_start("äöü", 1), "…ü");
        assert_eq!(clip_start("ö😀", 2), "…😀");
        assert_eq!(on_one_line(&Value::from("a \n\t b  c")), "a b c");
    }
}
