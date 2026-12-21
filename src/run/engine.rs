//! The run of a workflow, from node to node as agent-fab's runner goes (run() in src/engine/runner.ts): each
//! stage is tried as often as its node says, and what it gave back chooses the edge to the next, as agent-fab's
//! model chooses it. The steps of the nodes are in steps.rs and gate.rs.

use serde_json::Value;

use crate::workflow::select::select_next;
use crate::workflow::{Edge, Node, boolean, text};

use super::gate;
use super::journal::{Journal, now_ms};
use super::routing::Directive;
use super::steps::{End, Run, State, Trouble, int};

/// How a run ended
pub(super) enum Ending {
    Succeeded,
    Cancelled,
    Failed(String),
}

/// How often a node with one of these is tried (RETRY_PRESETS in agent-fab's runner.ts)
const RETRY_PRESETS: [(&str, u32); 5] =
    [("none", 1), ("standard", 5), ("aggressive", 5), ("linear", 3), ("patient", 3)];

/// Goes through the workflow from where the run is to its end. at: the node where a run that stopped goes on,
/// and the edge that led there; else from the start. The stage that is left running when it ends ends with it,
/// as markRunningStage has it
pub(super) async fn go(run: &Run, state: &mut State, at: Option<String>, incoming: Option<Edge>) -> Ending {
    let ending = walk(run, state, at, incoming).await;
    let (status, error) = match &ending {
        Ending::Succeeded => return ending,
        Ending::Cancelled => ("cancelled", None),
        Ending::Failed(why) => ("failed", Some(why.clone())),
    };
    let last = state.journal.stages.last_mut().filter(|stage| matches!(stage.status.as_str(), "running" | "waiting"));
    if let Some(stage) = last {
        stage.status = status.into();
        stage.ended_at = Some(now_ms());
        stage.seconds = (now_ms() - stage.started_at).max(0.0) / 1000.0;
        stage.error = error;
    }
    run.changed(&state.journal);
    ending
}

async fn walk(run: &Run, state: &mut State, at: Option<String>, mut incoming: Option<Edge>) -> Ending {
    // prepare: what the run's context has from the start
    let context = &mut state.journal.context;
    context.insert("graph.goal".into(), run.about.goal.as_str().into());
    context.insert("internal.run_id".into(), run.about.id.as_str().into());
    context.insert("internal.work_dir".into(), run.worktree.path.to_string_lossy().into());
    run.times(context, state.journal.versions.len());
    if let Err(why) = &run.stylesheet {
        return Ending::Failed(why.clone());
    }
    let start = run.workflow.nodes.values().find(|node| node.kind == "start" && node.scope.is_none());
    let Some(mut current) = at.or_else(|| start.map(|node| node.id.clone())) else {
        return Ending::Failed("Workflow has no start node".into());
    };
    loop {
        if run.cancel.is_done() {
            return Ending::Cancelled;
        }
        let Some(node) = run.workflow.nodes.get(&current) else {
            return Ending::Failed(format!("Node \"{current}\" does not exist"));
        };
        if node.kind == "exit" {
            if let Some(unmet) = unmet_goal_gate(run, &state.journal) {
                let target = retry_target(run, unmet).filter(|target| run.workflow.nodes[target].kind != "exit");
                // a retry target at the exit, or none, cannot meet the gate
                let Some(target) = target else { return Ending::Failed(format!("Goal gate \"{unmet}\" not met")) };
                run.say(&format!("  goal gate {unmet} not met, continuing at {target}"));
                current = target;
                incoming = None;
                continue;
            }
            if let Some(why) = visit_limit(run, &state.journal, node) {
                return Ending::Failed(why);
            }
            let at = begin(run, state, node);
            let stage = &mut state.journal.stages[at];
            stage.status = "succeeded".into();
            stage.ended_at = Some(now_ms());
            run.changed(&state.journal);
            return Ending::Succeeded;
        }

        // an error in the update, such as a visit limit, says which one failed
        let housed = |why: String| match &node.scope {
            Some(house) => format!("{}: {why}", run.attached_failure(house)),
            None => why,
        };
        if let Some(why) = visit_limit(run, &state.journal, node) {
            return Ending::Failed(housed(why));
        }
        let at = begin(run, state, node);
        let changes = matches!(node.kind, "agent" | "prompt" | "command");
        let before = changes.then(|| run.worktree.head()).flatten();
        let ended = match with_retries(run, state, node, incoming.as_ref(), at).await {
            Ok(ended) => ended,
            Err(ending) => return ending,
        };
        let after = changes.then(|| run.worktree.head()).flatten();
        let context = &mut state.journal.context;
        // with it the edge of a review sends the run back to the checks when the review changed files
        let changed = before.is_some() && after.is_some() && before != after;
        context.insert("internal.stage_changed".into(), changed.into());
        let End { verdict, mut summary, context: updates, model } = ended;
        context.extend(updates);
        let outcome = verdict.outcome.clone().unwrap_or_else(|| "succeeded".into());
        let ok = matches!(outcome.as_str(), "succeeded" | "partially_succeeded");
        if ok && boolean(&node.attrs, "version") == Some(true) {
            let version = run.publish(&state.journal.versions, &node.id);
            if let Some(version) = version {
                state.journal.context.insert("version".into(), version.n.into());
                summary = Some(summary.map_or(format!("v{}", version.n), |s| format!("{s} · v{}", version.n)));
                state.journal.versions.push(version);
            }
        }
        run.times(&mut state.journal.context, state.journal.versions.len());
        let said = match (&verdict.reason, &summary) {
            (Some(text), _) | (None, Some(text)) => format!(": {text}"),
            _ => String::new(),
        };
        if node.kind != "start" || node.scope.is_some() {
            run.say(&format!("    {outcome}{said}"));
        }
        // a failed update ends the run; it falls back to no retry target of the workflow
        if node.kind == "stack.manager_loop" && outcome == "failed" {
            state.journal.stages[at].summary = summary;
            let reason = verdict.reason.as_ref().map(|reason| format!(": {reason}")).unwrap_or_default();
            return Ending::Failed(format!("{}{reason}", run.attached_failure(&node.id)));
        }
        let journal = &mut state.journal;
        let label = verdict.label.as_deref();
        let selection = select_next(&run.workflow, &node.id, &outcome, label, &verdict.next, &journal.context);
        if node.kind != "conditional" {
            journal.context.insert("outcome".into(), selection.status.as_str().into());
            match label {
                Some(label) => drop(journal.context.insert("preferred_label".into(), label.into())),
                None => drop(journal.context.shift_remove("preferred_label")),
            }
        }
        // for an edge further on that depends on this verdict, e.g. of the first of two reviews
        let key = format!("internal.label.{}", node.id);
        match label {
            Some(label) => drop(journal.context.insert(key, run.label(&node.id, label).into())),
            None => drop(journal.context.shift_remove(&key)),
        }
        let stage = &mut journal.stages[at];
        stage.route = Some(selection.reason.clone());
        stage.summary = summary.clone();
        stage.model = model;
        stage.next = Some(selection.next.clone());
        stage.status = selection.status.clone();
        stage.reason = verdict.reason.clone();
        stage.ended_at = Some(now_ms());
        stage.seconds = (now_ms() - stage.started_at).max(0.0) / 1000.0;
        run.changed(journal);

        let Some(next) = selection.next else {
            let why = match selection.status.as_str() {
                "failed" => {
                    let reason = verdict.reason.map(|reason| format!(": {reason}")).unwrap_or_default();
                    format!("\"{}\" failed{reason} ({})", node.id, selection.reason)
                }
                _ => format!("No matching edge from \"{}\" ({})", node.id, selection.reason),
            };
            return Ending::Failed(housed(why));
        };
        incoming = selection.edge;
        current = next;
    }
}

/// A stage begins at the node: enterNode and beginStage in agent-fab's runner.ts
fn begin(run: &Run, state: &mut State, node: &Node) -> usize {
    if !(node.kind == "start" && node.scope.is_none()) && node.kind != "exit" {
        run.say(&format!("  {}", node.id));
    }
    let journal = &mut state.journal;
    let at = journal.begin(&node.id, node.kind);
    let visit = journal.stages[at].visit;
    journal.context.insert("current_node".into(), node.id.as_str().into());
    journal.context.insert("internal.node_visit_count".into(), visit.into());
    run.times(&mut journal.context, journal.versions.len());
    run.changed(journal);
    at
}

/// Why the run cannot enter a node once more: visitLimitError
fn visit_limit(run: &Run, journal: &Journal, node: &Node) -> Option<String> {
    let own = int(&node.attrs, "max_visits");
    let graph = || if node.scope.is_some() { None } else { int(&run.workflow.attrs, "max_node_visits") };
    let limit = own.or_else(graph).unwrap_or(0);
    let visits = i64::from(journal.visits(&node.id)) + 1;
    if limit <= 0 || visits <= limit {
        return None;
    }
    let of = if own.is_some() { "node" } else { "graph" };
    Some(format!("Node \"{}\" visited {}× ({of} limit {limit}); the run is stuck in a loop", node.id, visits - 1))
}

/// How often a node is tried: maxAttempts
fn max_attempts(run: &Run, node: &Node) -> u32 {
    let preset = text(&node.attrs, "retry_policy");
    if let Some((_, n)) = RETRY_PRESETS.iter().find(|(name, _)| Some(*name) == preset.as_deref()) {
        return *n;
    }
    let graph = || if node.scope.is_some() { None } else { int(&run.workflow.attrs, "default_max_retries") };
    let retries = int(&node.attrs, "max_retries").or_else(graph).unwrap_or(0);
    u32::try_from(retries.clamp(0, i64::from(u32::MAX - 1))).unwrap_or(0) + 1
}

/// executeWithRetries: tries a node again only when it could not do its work, not when it failed; the model
/// that could not be asked ends the run, as the next agent could not ask it either
async fn with_retries(
    run: &Run,
    state: &mut State,
    node: &Node,
    incoming: Option<&Edge>,
    at: usize,
) -> Result<End, Ending> {
    let attempts = max_attempts(run, node);
    let mut last = (String::new(), false);
    for attempt in 1..=attempts {
        if attempt > 1 {
            state.journal.stages[at].attempts = attempt;
            run.changed(&state.journal);
        }
        match execute(run, state, node, incoming, at).await {
            Ok(ended) => return Ok(ended),
            Err(Trouble::Cancelled) => return Err(Ending::Cancelled),
            Err(Trouble::Stopped) => {
                run.cancel.now();
                return Err(Ending::Cancelled);
            }
            Err(Trouble::Failed(why)) => last = (why, false),
            Err(Trouble::Model(why)) => last = (why, true),
        }
        if run.cancel.is_done() {
            return Err(Ending::Cancelled);
        }
        if attempt < attempts {
            run.say(&format!("    {} – retrying", last.0));
            let pause = std::time::Duration::from_millis((500u64 << (attempt - 1).min(4)).min(5000));
            tokio::select! {
                () = tokio::time::sleep(pause) => {}
                () = run.cancel.done() => return Err(Ending::Cancelled),
            }
        }
    }
    let (why, model) = last;
    if model {
        return Err(Ending::Failed(why));
    }
    state.journal.stages[at].error = Some(why.clone());
    let status = if boolean(&node.attrs, "allow_partial") == Some(true) { "partially_succeeded" } else { "failed" };
    let verdict = Directive { outcome: Some(status.into()), reason: Some(why), ..Default::default() };
    Ok(End { verdict, summary: Some("error".into()), ..Default::default() })
}

/// executeNode
async fn execute(
    run: &Run,
    state: &mut State,
    node: &Node,
    incoming: Option<&Edge>,
    at: usize,
) -> Result<End, Trouble> {
    match node.kind {
        "start" => match &node.scope {
            // where the run enters a workflow hung on: enterSubflow
            Some(house) => {
                let name = run.workflow.subflows.get(house).map_or(house.as_str(), |sub| sub.name.as_str());
                Ok(End::succeeded(Some(name.into())))
            }
            None => Ok(End::default()),
        },
        "stack.manager_loop" => Ok(finish_subflow(run, &state.journal, node)),
        "conditional" => {
            // as Fabro has it: the conditions of the diamond see the outcome of the stage before
            let context = &state.journal.context;
            let outcome = context.get("outcome").and_then(Value::as_str).unwrap_or("succeeded");
            let label = context.get("preferred_label").and_then(Value::as_str).map(String::from);
            let verdict = Directive { outcome: Some(outcome.into()), label, ..Default::default() };
            Ok(End { verdict, ..Default::default() })
        }
        "command" => {
            let visit = state.journal.stages[at].visit;
            run.command(node, &state.journal.context, visit).await
        }
        "human" => gate::gate(run, node, &state.journal, at).await,
        "agent" => run.agent(node, incoming, state, at).await,
        other => Err(Trouble::Failed(format!("Node type \"{other}\" is not supported"))),
    }
}

/// The house node after the workflow hung on there: like a run, it fails when it reached its exit over a failed
/// stage (finishSubflow)
fn finish_subflow(run: &Run, journal: &Journal, node: &Node) -> End {
    let name = run.workflow.subflows.get(&node.id).map_or(node.id.as_str(), |sub| sub.name.as_str());
    let inside = format!("{}/", node.id);
    let last = journal.stages.iter().rev().find(|stage| stage.node.starts_with(&inside));
    match last.filter(|stage| stage.status == "failed") {
        Some(stage) => {
            let said = stage.summary.as_ref().map(|summary| format!(": {summary}")).unwrap_or_default();
            let reason = format!("ended after failed {}{said}", stage.node);
            End { summary: Some(format!("{name} ✗ {reason}")), ..End::failed(reason, "") }
        }
        None => End::succeeded(Some(format!("{name} ✓"))),
    }
}

/// A goal gate of the workflow whose last stage did not succeed: unmetGoalGate. Those hung on have none
fn unmet_goal_gate<'a>(run: &'a Run, journal: &Journal) -> Option<&'a str> {
    let gates =
        run.workflow.nodes.values().filter(|n| n.scope.is_none() && boolean(&n.attrs, "goal_gate") == Some(true));
    gates.map(|node| node.id.as_str()).find(|id| {
        let last = journal.stages.iter().rev().find(|stage| stage.node == *id);
        !last.is_some_and(|stage| matches!(stage.status.as_str(), "succeeded" | "partially_succeeded"))
    })
}

/// Where a run goes when a node is not done: its own retry target, then the graph's (retryTarget)
fn retry_target(run: &Run, node: &str) -> Option<String> {
    let node = run.workflow.nodes.get(node)?;
    let own = |key: &str| text(&node.attrs, key);
    let graph = |key: &str| run.graph_text(node, key);
    let targets =
        [own("retry_target"), own("fallback_retry_target"), graph("retry_target"), graph("fallback_retry_target")];
    targets.into_iter().flatten().find(|id| run.workflow.nodes.contains_key(id))
}
