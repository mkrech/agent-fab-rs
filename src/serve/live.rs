//! The state of a run that this daemon runs, as agent-fab's board keeps it: createRunState in
//! src/engine/state.ts, and what WorkflowRunner in src/engine/runner.ts changes as the run goes. The run
//! itself keeps a journal of its own; this writes it as agent-fab's RunState, with the keys in the order
//! that agent-fab adds them, so that its clients and its files see the same.

use indexmap::IndexMap;
use serde_json::{Map, Value, json};

use crate::node::number_value;
use crate::run::journal::Journal;
use crate::workflow::{self, Workflow};

/// What the board puts into the context of a run before it starts
const BOARD_KEYS: [&str; 8] = [
    "graph.goal",
    "internal.run_id",
    "internal.work_dir",
    "internal.elapsed_min",
    "internal.remaining_min",
    "internal.budget_exhausted",
    "internal.stop_requested",
    "internal.version_count",
];

/// Phases that a node can name, as agent-fab knows them
const PHASES: [&str; 3] = ["plan", "work", "verify"];

/// What the board shows of the nodes of a workflow
pub struct Shape {
    /// By node: its label, its type and its phase
    nodes: IndexMap<String, (String, String, Option<String>)>,
    /// The nodes that make a version
    versions: Vec<String>,
    pub workflow: Workflow,
}

impl Shape {
    pub fn of(workflow: Workflow) -> Shape {
        let nodes = workflow
            .nodes
            .iter()
            .map(|(id, node)| {
                let label = workflow::text(&node.attrs, "label").unwrap_or_else(|| id.clone());
                let phase = workflow::text(&node.attrs, "phase").filter(|p| PHASES.contains(&p.as_str()));
                (id.clone(), (label, node.kind.to_string(), phase))
            })
            .collect();
        let versions = workflow.nodes.values().filter(|n| workflow::boolean(&n.attrs, "version") == Some(true));
        let versions = versions.map(|node| node.id.clone()).collect();
        Shape { nodes, versions, workflow }
    }

    fn label(&self, node: &str) -> String {
        self.nodes.get(node).map_or_else(|| node.to_string(), |(label, _, _)| label.clone())
    }

    fn kind<'a>(&'a self, node: &str, journal: &'a str) -> &'a str {
        self.nodes.get(node).map_or(journal, |(_, kind, _)| kind.as_str())
    }

    fn phase(&self, node: &str) -> Option<&str> {
        self.nodes.get(node).and_then(|(_, _, phase)| phase.as_deref())
    }
}

/// What a run is about, when it is created
pub struct New<'a> {
    pub id: &'a str,
    pub title: &'a str,
    pub workflow_path: &'a str,
    pub workflow_name: &'a str,
    pub repo: &'a str,
    pub repo_name: &'a str,
    pub worktree: &'a str,
    pub branch: &'a str,
    pub base: &'a str,
    pub ticket: &'a str,
    pub goal: &'a str,
    pub now: f64,
}

/// A new run, as createRunState makes it
pub fn created(new: &New) -> Map<String, Value> {
    let now = number_value(new.now);
    let state = json!({
        "id": new.id,
        "title": new.title,
        "workflowPath": new.workflow_path,
        "workflowName": new.workflow_name,
        "repo": new.repo,
        "repoName": new.repo_name,
        "worktree": new.worktree,
        "branch": new.branch,
        "baseBranch": new.base,
        "inputs": { "task": new.title, "ticket": new.ticket },
        "goal": new.goal,
        "status": "running",
        "verifyStarted": false,
        "history": [],
        "visits": {},
        "context": {},
        "stats": { "tokens": 0, "cost": 0 },
        "createdAt": now,
        "updatedAt": now,
    });
    let Value::Object(state) = state else { unreachable!() };
    state
}

/// What the runner sets as it begins, before the first stage: prepare in runner.ts
/// budget: the workflow's, in ms
pub fn prepared(state: &mut Map<String, Value>, budget: Option<u64>, now: f64) {
    for (key, value) in [("graph.goal", "goal"), ("internal.run_id", "id"), ("internal.work_dir", "worktree")] {
        let value = state_text(state, value);
        object(state, "context").insert(key.into(), value.into());
    }
    state.entry("threads").or_insert(json!({}));
    state.entry("versions").or_insert(json!([]));
    state.entry("activeMs").or_insert(json!(0));
    state.insert("activeSince".into(), number_value(now));
    if let Some(budget) = budget.filter(|_| !state.contains_key("budgetMs")) {
        state.insert("budgetMs".into(), budget.into());
    }
    times(state, 0, now);
    state.insert("status".into(), json!("running"));
    state.insert("updatedAt".into(), number_value(now));
}

fn state_text(state: &Map<String, Value>, key: &str) -> String {
    state.get(key).and_then(Value::as_str).unwrap_or_default().to_string()
}

fn object<'a>(state: &'a mut Map<String, Value>, key: &str) -> &'a mut Map<String, Value> {
    let value = state.entry(key).or_insert(json!({}));
    if !value.is_object() {
        *value = json!({});
    }
    value.as_object_mut().unwrap()
}

/// The budget, version and stop values of the context, as updateBudgetContext sets them
fn times(state: &mut Map<String, Value>, versions: usize, now: f64) {
    let active = state.get("activeMs").and_then(Value::as_f64).unwrap_or(0.0);
    let since = state.get("activeSince").and_then(Value::as_f64);
    let elapsed = active + since.map_or(0.0, |since| (now - since).max(0.0));
    let budget = state.get("budgetMs").and_then(Value::as_f64);
    let context = object(state, "context");
    context.insert("internal.elapsed_min".into(), number_value(round_tenth(elapsed / 60_000.0)));
    match budget {
        None => {
            context.shift_remove("internal.remaining_min");
            context.insert("internal.budget_exhausted".into(), json!(false));
        }
        Some(budget) => {
            let remaining = (budget - elapsed).max(0.0);
            context.insert("internal.remaining_min".into(), number_value(round_tenth(remaining / 60_000.0)));
            context.insert("internal.budget_exhausted".into(), json!(remaining == 0.0));
        }
    }
    context.insert("internal.stop_requested".into(), json!(false));
    context.insert("internal.version_count".into(), json!(versions));
}

/// Math.round(x * 10) / 10
fn round_tenth(x: f64) -> f64 {
    (x * 10.0 + 0.5).floor() / 10.0
}

/// The run as its journal has it now
pub fn follow(state: &mut Map<String, Value>, journal: &Journal, shape: &Shape, now: f64) {
    let mut visits: IndexMap<String, u32> = IndexMap::new();
    let mut verify = state.get("verifyStarted").and_then(Value::as_bool).unwrap_or(false);
    let mut history = vec![];
    for (at, stage) in journal.stages.iter().enumerate() {
        *visits.entry(stage.node.clone()).or_default() += 1;
        let kind = shape.kind(&stage.node, stage.kind);
        verify |= match shape.phase(&stage.node) {
            Some(phase) => phase == "verify",
            None => kind == "command",
        };
        let mut record = json!({
            "nodeId": stage.node,
            "type": kind,
            "label": shape.label(&stage.node),
            "visit": stage.visit,
            "status": stage.status,
            "startedAt": number_value(stage.started_at),
        });
        if kind != "exit" {
            record["attempts"] = 1.into();
        }
        // a version is published before the edge is chosen, and with it its summary
        let ok = matches!(stage.status.as_str(), "succeeded" | "partially_succeeded");
        let summary_first = ok && shape.versions.contains(&stage.node);
        let summary = |record: &mut Value| {
            if let Some(summary) = &stage.summary {
                record["summary"] = summary.as_str().into();
            }
        };
        if summary_first {
            summary(&mut record);
        }
        if let Some(route) = &stage.route {
            record["route"] = route.as_str().into();
        }
        if !summary_first {
            summary(&mut record);
        }
        if let Some(model) = &stage.model {
            record["model"] = model.as_str().into();
        }
        // where it went: where its route says, else the stage after it, once that began
        let after = || journal.stages.get(at + 1).filter(|_| stage.ended_at.is_some()).map(|next| next.node.clone());
        if let Some(next) = stage.next.clone().unwrap_or_else(after) {
            record["next"] = next.into();
        }
        if let Some(ended) = stage.ended_at {
            record["endedAt"] = number_value(ended);
        }
        if let Some(error) = &stage.error {
            record["error"] = error.as_str().into();
        }
        history.push(record);
    }
    state.insert("history".into(), Value::Array(history));
    let visits: Map<String, Value> = visits.into_iter().map(|(node, n)| (node, json!(n))).collect();
    state.insert("visits".into(), Value::Object(visits));
    // the run's context, beside what the board gave it at the start; a key it dropped goes, and comes
    // back at the end, as in agent-fab's object
    let context = object(state, "context");
    context.retain(|key, _| BOARD_KEYS.contains(&key.as_str()) || journal.context.contains_key(key));
    for (key, value) in &journal.context {
        context.insert(key.clone(), value.clone());
    }
    // as agent-fab notes them when it asks an agent: the last model that a node named, and the agent
    if let Some(model) = &journal.model {
        state.insert("model".into(), model.as_str().into());
    }
    if journal.asked {
        state.insert("agent".into(), "pi".into());
    }
    if let Some(last) = journal.stages.last() {
        let kind = shape.kind(&last.node, last.kind).to_string();
        state.insert("currentNode".into(), last.node.as_str().into());
        state.insert("currentType".into(), kind.into());
        match shape.phase(&last.node) {
            Some(phase) => drop(state.insert("currentPhase".into(), phase.into())),
            None => drop(state.shift_remove("currentPhase")),
        }
    }
    state.insert("verifyStarted".into(), verify.into());
    let used = |(tokens, cost): (f64, f64)| json!({ "tokens": number_value(tokens), "cost": number_value(cost) });
    let threads: Map<String, Value> = journal
        .threads
        .iter()
        .map(|(key, info)| {
            let mut thread = Map::new();
            if let Some(resume) = &info.resume {
                thread.insert("resume".into(), resume.as_str().into());
            }
            thread.insert("lastIndex".into(), info.last_index.into());
            if let Some(stats) = info.stats {
                thread.insert("stats".into(), used(stats));
            }
            (key.clone(), Value::Object(thread))
        })
        .collect();
    state.insert("threads".into(), Value::Object(threads));
    state.insert("stats".into(), used(journal.stats));
    let versions: Vec<Value> = journal
        .versions
        .iter()
        .map(|v| {
            json!({ "n": v.n, "tag": v.tag, "commit": v.commit, "nodeId": v.node, "at": number_value(v.at),
                    "elapsedMs": number_value((v.seconds * 1000.0).round()) })
        })
        .collect();
    state.insert("versions".into(), Value::Array(versions));
    times(state, journal.versions.len(), now);
    state.insert("updatedAt".into(), number_value(now));
}

/// The run has ended: finish in runner.ts, and markRunningStage before it
pub fn ended(state: &mut Map<String, Value>, status: &str, error: Option<&str>, now: f64) {
    if let Some(Value::Array(history)) = state.get_mut("history")
        && let Some(Value::Object(last)) = history.last_mut()
        && matches!(last.get("status").and_then(Value::as_str), Some("running" | "waiting"))
    {
        last.insert("status".into(), status.into());
        last.insert("endedAt".into(), number_value(now));
        if let Some(error) = error {
            last.insert("error".into(), error.into());
        }
    }
    state.shift_remove("pending");
    if let Some(error) = error {
        state.insert("error".into(), error.into());
    }
    let active = state.get("activeMs").and_then(Value::as_f64).unwrap_or(0.0);
    let since = state.get("activeSince").and_then(Value::as_f64);
    let elapsed = active + since.map_or(0.0, |since| (now - since).max(0.0));
    state.insert("activeMs".into(), number_value(elapsed));
    state.shift_remove("activeSince");
    state.insert("status".into(), status.into());
    state.insert("finishedAt".into(), number_value(now));
    state.insert("updatedAt".into(), number_value(now));
}
