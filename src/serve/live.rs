//! The state of a run that this daemon runs, as agent-fab's board keeps it: createRunState in
//! src/engine/state.ts, and what WorkflowRunner in src/engine/runner.ts changes as the run goes. The run
//! itself keeps a journal of its own; this writes it as agent-fab's RunState, with the keys in the order
//! that agent-fab adds them, so that its clients and its files see the same.

use indexmap::IndexMap;
use serde_json::{Map, Value, json};

use crate::node::number_value;
use std::collections::BTreeMap;

use crate::run::Before;
use crate::run::journal::{Journal, Stage, ThreadInfo, Version};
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
    prepare(state, budget, now, false);
}

/// A run that stopped goes on: prepare() of a resuming runner
pub fn resumed(state: &mut Map<String, Value>, budget: Option<u64>, now: f64) {
    prepare(state, budget, now, true);
}

/// A run that goes into the workflow hung on at this house node, the update, afresh: its visits and threads
/// in there start over, and so does the exit's, the budget and a stop asked for go (prepareUpdate and
/// restartAttached in agent-fab's runner.ts)
pub fn housed(state: &mut Map<String, Value>, house: &str, exit: &str, now: f64) {
    prepare(state, None, now, false);
    let base = state_text(state, "baseBranch");
    let context = object(state, "context");
    context.insert("internal.update_node".into(), house.into());
    context.insert("update_base".into(), base.into());
    let inside = |id: &str| id == house || id.strip_prefix(house).is_some_and(|rest| rest.starts_with('/'));
    object(state, "visits").retain(|id, _| !inside(id) && id != exit);
    object(state, "threads").retain(|key, _| !key.strip_prefix(house).is_some_and(|rest| rest.starts_with('/')));
    for key in ["stopRequested", "budgetMs", "error", "finishedAt", "pending", "baseStatus"] {
        state.shift_remove(key);
    }
    let versions = state.get("versions").and_then(Value::as_array).map_or(0, Vec::len);
    times(state, versions, now);
}

fn prepare(state: &mut Map<String, Value>, budget: Option<u64>, now: f64, resuming: bool) {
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
    let versions = state.get("versions").and_then(Value::as_array).map_or(0, Vec::len);
    times(state, versions, now);
    if resuming {
        let resumes = state.get("resumes").and_then(Value::as_f64).unwrap_or(0.0);
        state.insert("resumes".into(), number_value(resumes + 1.0));
        for key in ["error", "finishedAt", "pending"] {
            state.shift_remove(key);
        }
    }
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

/// The run as its journal has it now. kept: its stages before it went on where it stopped, which stay as the
/// board has them, as agent-fab's runner keeps its history
/// asking: what the run asks the person now, and the stage that asks it
pub fn follow(
    state: &mut Map<String, Value>,
    journal: &Journal,
    shape: &Shape,
    kept: usize,
    asking: Option<(&Value, usize)>,
    now: f64,
) {
    // the visits the run had, as agent-fab keeps them: an update counts those in it afresh, after the others
    let had = state.get("visits").and_then(Value::as_object).into_iter().flatten();
    let mut visits: IndexMap<String, u32> =
        had.map(|(node, n)| (node.clone(), n.as_f64().map_or(0, |n| n as u32))).collect();
    let mut verify = state.get("verifyStarted").and_then(Value::as_bool).unwrap_or(false);
    let before = state.get("history").and_then(Value::as_array).cloned().unwrap_or_default();
    let mut history = vec![];
    for (at, stage) in journal.stages.iter().enumerate() {
        if let Some(record) = before.get(at).filter(|_| at < kept) {
            history.push(record.clone());
            continue;
        }
        // a stage counts as a visit, but the one a run stopped in, which it does again
        *visits.entry(stage.node.clone()).or_default() = stage.visit;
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
            record["attempts"] = stage.attempts.into();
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
    // a run waits while it asks, and so does the stage that asks: ask in agent-fab's runner.ts
    if let Some((_, at)) = asking
        && let Some(Value::Object(stage)) = history.get_mut(at)
    {
        stage.insert("status".into(), "waiting".into());
    }
    state.insert("history".into(), Value::Array(history));
    match asking {
        Some((pending, _)) => {
            state.insert("pending".into(), pending.clone());
            state.insert("status".into(), "waiting".into());
        }
        None => {
            if state.shift_remove("pending").is_some() || state.get("status").is_some_and(|s| s == "waiting") {
                state.insert("status".into(), "running".into());
            }
        }
    }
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

/// What a run that stopped had, for it to go on at the node it stopped in, as prepareResume in agent-fab's
/// runner.ts takes it: that node's visit does not count, and a thread whose last stage was the one that stopped
/// goes back to its stage before, so that it is told again what happened since
pub fn before(state: &Map<String, Value>, shape: &Shape) -> Before {
    let at = state.get("currentNode").and_then(Value::as_str).unwrap_or_default().to_string();
    let empty = vec![];
    let history = state.get("history").and_then(Value::as_array).unwrap_or(&empty);
    let text = |record: &Value, key: &str| record.get(key).and_then(Value::as_str).map(String::from);
    let number = |record: &Value, key: &str| record.get(key).and_then(Value::as_f64);
    let stages: Vec<Stage> = history
        .iter()
        .map(|record| {
            let node = text(record, "nodeId").unwrap_or_default();
            // as the board had it, whatever the workflow says now
            let typed = record.get("type").and_then(Value::as_str);
            let known = workflow::TYPES.iter().map(|(kind, _)| *kind).find(|kind| Some(*kind) == typed);
            let kind = known.or_else(|| shape.workflow.nodes.get(&node).map(|n| n.kind)).unwrap_or("agent");
            let started_at = number(record, "startedAt").unwrap_or(0.0);
            let ended_at = number(record, "endedAt");
            Stage {
                kind,
                visit: number(record, "visit").map_or(1, |v| v as u32),
                attempts: number(record, "attempts").map_or(1, |n| n as u32),
                status: text(record, "status").unwrap_or_default(),
                summary: text(record, "summary"),
                reason: None,
                seconds: ended_at.map_or(0.0, |end| (end - started_at) / 1000.0),
                started_at,
                ended_at,
                route: text(record, "route"),
                // as it was: none for one that went nowhere
                next: Some(text(record, "next")),
                error: text(record, "error"),
                model: text(record, "model"),
                node,
            }
        })
        .collect();
    let mut visits: BTreeMap<String, u32> = state
        .get("visits")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .map(|(node, n)| (node.clone(), n.as_f64().map_or(0, |n| n as u32)))
        .collect();
    if let Some(visit) = visits.get_mut(&at) {
        *visit = visit.saturating_sub(1);
    }
    let versions: Vec<Version> = state
        .get("versions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|v| Version {
            n: number(v, "n").map_or(0, |n| n as usize),
            tag: text(v, "tag").unwrap_or_default(),
            commit: text(v, "commit").unwrap_or_default(),
            node: text(v, "nodeId").unwrap_or_default(),
            seconds: number(v, "elapsedMs").unwrap_or(0.0) / 1000.0,
            at: number(v, "at").unwrap_or(0.0),
        })
        .collect();
    let used =
        |value: Option<&Value>| value.map(|v| (number(v, "tokens").unwrap_or(0.0), number(v, "cost").unwrap_or(0.0)));
    let last = i64::try_from(stages.len()).unwrap_or(0) - 1;
    let mut threads = IndexMap::new();
    for (key, info) in state.get("threads").and_then(Value::as_object).into_iter().flatten() {
        let mut last_index = number(info, "lastIndex").map_or(-1, |i| i as i64);
        if last_index == last {
            let earlier = (0..stages.len().saturating_sub(1)).rev().find(|i| {
                stages[*i].status != "cancelled" && thread_of(shape, &stages[*i].node).as_deref() == Some(key)
            });
            last_index = earlier.map_or(-1, |i| i as i64);
        }
        let resume = text(info, "resume");
        threads.insert(key.clone(), ThreadInfo { resume, last_index, stats: used(info.get("stats")) });
    }
    let context = state.get("context").and_then(Value::as_object).cloned().unwrap_or_default();
    let stats = used(state.get("stats")).unwrap_or_default();
    let model = state.get("model").and_then(Value::as_str).map(String::from);
    let asked = state.contains_key("agent");
    let journal = Journal::resumed(stages, versions, context, visits, stats, threads, model, asked);
    let active_ms = state.get("activeMs").and_then(Value::as_f64).map_or(0, |ms| ms.max(0.0) as u64);
    Before { at, journal, active_ms }
}

/// The thread of a node, by its own attributes, as threadKeyOf in agent-fab's runner.ts
fn thread_of(shape: &Shape, node: &str) -> Option<String> {
    let node = shape.workflow.nodes.get(node).filter(|n| n.kind == "agent")?;
    // the nodes of the update take nothing from the run's graph (graphAttrs in agent-fab's model.ts)
    let none = workflow::Attrs::new();
    let graph = if node.scope.is_some() { &none } else { &shape.workflow.attrs };
    let fidelity = workflow::text(&node.attrs, "fidelity").or_else(|| workflow::text(graph, "default_fidelity"));
    if fidelity.as_deref() != Some("full") {
        return None;
    }
    let thread = workflow::text(&node.attrs, "thread_id").or_else(|| workflow::text(graph, "default_thread"));
    // the run's own thread, or that of the workflow hung on that the node is in (runThread)
    let run = || node.scope.as_ref().map_or_else(|| "__run__".into(), |house| format!("{house}/__run__"));
    Some(thread.unwrap_or_else(run))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn goes_on_with_what_the_run_had() {
        let text = "digraph W {\n  graph [default_fidelity=full]\n  start [shape=Mdiamond]\n  exit [shape=Msquare]\n  \
                    plan [prompt=p]\n  impl [prompt=i]\n  start -> plan -> impl -> exit\n}\n";
        let workflow = crate::workflow::load(text, std::path::Path::new("w.dot"), &[]).unwrap().workflow.unwrap();
        let shape = Shape::of(workflow);
        let stage = |node: &str, kind: &str, status: &str| json!({ "nodeId": node, "type": kind, "visit": 1, "status": status, "startedAt": 1000, "endedAt": 3000 });
        let state = json!({
            "status": "interrupted",
            "currentNode": "impl",
            "error": "agent-fab was quit while the run was active",
            "finishedAt": 9000,
            "history": [stage("start", "start", "succeeded"), stage("plan", "agent", "succeeded"), stage("impl", "agent", "cancelled")],
            "visits": { "start": 1, "plan": 1, "impl": 1 },
            "threads": { "__run__": { "resume": "s.jsonl", "lastIndex": 2, "stats": { "tokens": 5, "cost": 0.5 } } },
            "stats": { "tokens": 8, "cost": 1 },
            "activeMs": 3_000_000,
            "resumes": 1,
        });
        let Value::Object(mut state) = state else { unreachable!() };
        let before = super::before(&state, &shape);
        // the time it had, the visit that it does again, and the thread back at its stage before
        assert_eq!((before.at.as_str(), before.active_ms), ("impl", 3_000_000));
        let mut journal = before.journal;
        let thread = &journal.threads["__run__"];
        assert_eq!((thread.last_index, thread.resume.as_deref()), (1, Some("s.jsonl")));
        assert_eq!((journal.stages[2].seconds, journal.stages[2].next.clone()), (2.0, Some(None)));
        journal.begin("impl", "agent");
        assert_eq!(journal.stages.last().map(|stage| stage.visit), Some(1));
        resumed(&mut state, Some(60 * 60_000), 10_000.0);
        assert_eq!(
            (&state["status"], &state["resumes"], &state["activeMs"]),
            (&json!("running"), &json!(2), &json!(3_000_000))
        );
        assert!(["error", "finishedAt"].iter().all(|key| !state.contains_key(*key)));
        // 50 of 60 minutes are gone
        assert_eq!(state["context"]["internal.remaining_min"], json!(10));
    }
}
