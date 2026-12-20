//! agent-fab-rs run: the run of a ticket without agent-fab's daemon, in this process. Petri goes through the
//! workflow; worktree, commits, pi and isolation are from here.

mod backlog;
mod isolation;
mod journal;
mod pi;
mod process;
mod routing;
mod steps;
mod worktree;

use std::collections::{BTreeMap, HashMap};
use std::hash::{BuildHasher, Hasher};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use runtime::engine::RunError;
use runtime::frontend::{CompileInputs, MapFiles};
use runtime::ir::{CancelScopeId, Graph, RunStatus, TimeoutPolicy};
use runtime::{RunOptions, Runtime};
use serde::Serialize;
use serde_json::Value;
use tokio::signal::unix::{SignalKind, signal};

use crate::boards::fab_env;
use crate::repo::{NOT_FOR_RUNS, Repo, started_by_fab};
use crate::{JSON_FORMAT, Outcome, exit, note, pretty};
pub use isolation::Isolation;
use isolation::Srt;
use journal::{About, Journal};
use process::Place;
use steps::{AgentStep, CommandStep, Run, StageStep, State};
use worktree::{Worktree, current_branch, git};

pub const WORKFLOWS: [&str; 1] = ["implement-ticket"];

/// The files of the workflows, by their names there
fn file(name: &str) -> Option<&'static str> {
    Some(match name {
        "implement-ticket.dot" => include_str!("../../workflows/implement-ticket.dot"),
        "prompts/ticket/implement.md" => include_str!("../../workflows/prompts/ticket/implement.md"),
        "scripts/check.sh" => include_str!("../../workflows/scripts/check.sh"),
        "scripts/ticket/resolve.sh" => include_str!("../../workflows/scripts/ticket/resolve.sh"),
        _ => return None,
    })
}

pub fn run(repo: &Repo, workflow: &str, ticket: &str, isolation: Isolation, json: bool) -> Result<Outcome, String> {
    if started_by_fab() {
        return Err(NOT_FOR_RUNS.into());
    }
    if repo.daemon.agent.as_deref().is_some_and(|agent| agent != "pi") {
        return Err("run knows only pi so far".into());
    }
    // all that can be wrong is, before there is anything to clean up
    let top = Path::new(&repo.path);
    let ticket = backlog::startable(top, ticket)?;
    if let Some(named) = ticket.workflow.as_ref().filter(|named| *named != workflow) {
        note(&format!("Note: The ticket names the workflow {named}; this runs {workflow}"));
    }
    let srt = match isolation {
        Isolation::Local => None,
        Isolation::Srt => Some(Srt::find(top)?),
    };
    let base = current_branch(top)?;
    let graph = graph(workflow, &ticket.path)?;

    let id = format!("{:06x}", std::hash::RandomState::new().build_hasher().finish() & 0xff_ffff);
    let branch = format!("run/{id}");
    let dir = runs()?.join(&id);
    let sessions = dir.join("pi");
    std::fs::create_dir_all(&sessions).map_err(|e| format!("{}: {e}", sessions.display()))?;
    let name = top.file_name().unwrap_or_default().to_string_lossy();
    let path = worktrees(repo)?.join(format!("{name}-run-{id}"));
    let worktree = Worktree::create(top, &path, &branch, &base, isolation != Isolation::Local)?;
    let pi = repo.daemon.pi.clone().or_else(|| fab_env("PI")?.into_string().ok()).unwrap_or("pi".into());
    let fence = srt.map_or(Ok(vec![]), |srt| srt.fence(top, &worktree, &dir, &sessions, &pi)).inspect_err(|_| {
        // nothing ran there yet
        let _ = git(top, &["worktree", "remove", &worktree.path.to_string_lossy()]);
        let _ = git(top, &["branch", "-d", &branch]);
    })?;

    let title = format!("{}: {}", ticket.number, ticket.title);
    note(&format!("Started run {id} for ticket {} ({}); ^C ends it", ticket.id, ticket.title));
    note(&format!("  branch {branch}, worktree {}, {}", worktree.path.display(), described(isolation)));
    let param = |name: &str| graph.params.get(name).and_then(Value::as_str).unwrap_or_default().to_string();
    let about = About {
        id: id.clone(),
        workflow: param("attractor.workflow"),
        goal: param("goal"),
        branch: branch.clone(),
        base: base.clone(),
    };
    let vars = [("RUN_ID", &id), ("TITLE", &title), ("BRANCH", &branch), ("BASE_BRANCH", &base)];
    let both = |(name, value): (&str, &String)| ["AGENT_FAB", "PI_FAB"].map(|p| (format!("{p}_{name}"), value.clone()));
    let place = Place {
        worktree: worktree.path.to_string_lossy().into_owned(),
        env: vars.into_iter().flat_map(both).collect(),
        fence,
    };
    let worktree_path = place.worktree.clone();
    let run = Run {
        about,
        title: title.clone(),
        ticket: ticket.path.clone(),
        worktree,
        pi,
        sessions,
        ways: ways(&graph),
        file,
        state: Default::default(),
        stop: Default::default(),
    };
    let (status, error, journal) = follow(graph, run, place, &dir)?;

    let code = if status == "succeeded" { exit::OK } else { exit::FAILED };
    let result = Finished {
        version: JSON_FORMAT,
        id: &id,
        workflow,
        ticket: &ticket.path,
        title: &title,
        status,
        error: error.as_deref(),
        branch: &branch,
        base: &base,
        worktree: &worktree_path,
        isolation: described(isolation),
        directory: &dir,
        journal: &journal,
    };
    let result = pretty(&serde_json::to_value(result).map_err(|e| e.to_string())?)?;
    let file = dir.join("run.json");
    std::fs::write(&file, format!("{result}\n")).map_err(|e| format!("{}: {e}", file.display()))?;
    if json {
        return Ok(Outcome { code, ..Outcome::found(result) });
    }
    let error = error.map(|e| format!(" ({e})")).unwrap_or_default();
    let out = format!(
        "run {id} {title}: {status}{error}\n  its changes   git diff {base}...{branch}\n  to take them  git merge --no-ff {branch}\n  \
         to clean up   git worktree remove --force {worktree_path} && git branch -D {branch}\n  what was said {}",
        file.display()
    );
    Ok(Outcome { code, ..Outcome::found(out) })
}

#[derive(Serialize)]
struct Finished<'a> {
    version: u32,
    id: &'a str,
    workflow: &'a str,
    ticket: &'a str,
    title: &'a str,
    status: &'a str,
    error: Option<&'a str>,
    branch: &'a str,
    base: &'a str,
    worktree: &'a str,
    isolation: &'a str,
    directory: &'a Path,
    #[serde(flatten)]
    journal: &'a Journal,
}

fn described(isolation: Isolation) -> &'static str {
    match isolation {
        Isolation::Local => "isolation local",
        Isolation::Srt => "isolation srt",
    }
}

/// A directory for each run, with pi's sessions
fn runs() -> Result<PathBuf, String> {
    match fab_env("RUNS_DIR").filter(|dir| !dir.is_empty()) {
        Some(dir) => std::path::absolute(dir).map_err(|e| e.to_string()),
        None => {
            Ok(std::env::home_dir().ok_or("There is no home directory for the runs")?.join(".agent-fab").join("runs"))
        }
    }
}

/// Next to the repo, if not said otherwise
fn worktrees(repo: &Repo) -> Result<PathBuf, String> {
    let top = Path::new(&repo.path);
    let dir = repo.daemon.worktrees.clone().map(PathBuf::from).or_else(|| fab_env("WORKTREES").map(PathBuf::from));
    match dir.filter(|dir| !dir.as_os_str().is_empty()) {
        Some(dir) => Ok(top.join(dir)),
        None => {
            top.parent().map(Path::to_path_buf).ok_or("The repo has no directory around it for the worktree".into())
        }
    }
}

fn engine() -> Runtime {
    Runtime::standard().frontend(frontend_attractor::Attractor::new()).step(StageStep).step(CommandStep).step(AgentStep)
}

/// A workflow as Petri runs it
fn graph(workflow: &str, ticket: &str) -> Result<Graph, String> {
    let name = format!("{workflow}.dot");
    let text = file(&name).ok_or_else(|| format!("There is no workflow {workflow}"))?;
    let prompt = "prompts/ticket/implement.md";
    // Petri drops a line break at the end of a template
    let files: BTreeMap<_, _> = file(prompt).map(|text| (prompt.into(), format!("{text}\n"))).into_iter().collect();
    let inputs = CompileInputs::new().with_input("ticket", ticket);
    let checked = engine().check_source(&name, text, &MapFiles(files), None, &inputs).map_err(|e| e.to_string())?;
    let wrong: Vec<String> = checked.diagnostics.errors().map(ToString::to_string).collect();
    let mut graph = checked.graph.filter(|_| wrong.is_empty()).ok_or_else(|| wrong.join("\n"))?;
    for node in &mut graph.body.nodes {
        // a stage that is out of time still has its commit to make
        node.budget.timeout_policy = TimeoutPolicy::HandlerManaged;
    }
    Ok(graph)
}

/// By node: the labels of the ways on, and the nodes they lead to, as the workflow has them
fn ways(graph: &Graph) -> HashMap<String, (Vec<String>, Vec<String>)> {
    let of = |meta: &Value| {
        let edges = meta["edges"].as_object().into_iter().flatten();
        let mut edges: Vec<(u32, &Value)> = edges.filter_map(|(id, edge)| Some((id.parse().ok()?, edge))).collect();
        edges.sort_by_key(|(id, _)| *id);
        let text = |key: &str| -> Vec<String> {
            edges
                .iter()
                .filter_map(|(_, edge)| edge[key].as_str())
                .filter(|t| !t.is_empty())
                .map(String::from)
                .collect()
        };
        let mut nodes = vec![];
        for node in text("to") {
            if !nodes.contains(&node) {
                nodes.push(node);
            }
        }
        (text("label"), nodes)
    };
    graph.nodes.iter().map(|node| (node.name.to_string(), of(&node.meta))).collect()
}

/// Until its end: how that was, why, and what happened
#[tokio::main]
async fn follow(
    graph: Graph,
    run: Run,
    place: Place,
    dir: &Path,
) -> Result<(&'static str, Option<String>, Journal), String> {
    let run = Arc::new(run);
    let mut options = RunOptions::new(dir.join("petri"));
    options.verify_replay = false;
    let runtime = engine().options(options).executor(place).capability(run.clone());
    let driver = runtime.driver(graph);
    let handle = driver.handle();
    let mut signals = vec![];
    for kind in [SignalKind::interrupt(), SignalKind::terminate(), SignalKind::hangup()] {
        signals.push(signal(kind).map_err(|e| e.to_string())?);
    }
    let [interrupt, terminate, hangup] = &mut signals[..] else { unreachable!() };
    let mut driving = Box::pin(driver.run());
    let report = loop {
        tokio::select! {
            report = &mut driving => break report,
            _ = interrupt.recv() => {}
            _ = terminate.recv() => {}
            _ = hangup.recv() => {}
            () = run.stop.notified() => {}
        }
        handle.cancel(CancelScopeId::ROOT).await;
    };

    let mut state = std::mem::take(&mut *run.state.lock().await);
    state.close().await;
    let State { journal, fatal, .. } = state;
    let (status, error) = match (fatal, report.status) {
        (Some(why), _) => ("failed", Some(why)),
        (None, RunStatus::Success) => ("succeeded", None),
        (None, RunStatus::Cancelled) => ("cancelled", None),
        (None, RunStatus::Failed) => ("failed", Some(why_failed(&report.state, &journal))),
    };
    Ok((status, error, journal))
}

fn why_failed(state: &runtime::engine::EngineState, journal: &Journal) -> String {
    if let Some(RunError::BudgetExceeded { node, max_firings }) = state.errors().first() {
        let name = state.graph().node(*node).map(|n| n.name.to_string()).unwrap_or_default();
        return format!(
            "Node \"{name}\" visited {max_firings}× (graph limit {max_firings}); the run is stuck in a loop"
        );
    }
    if let Some(error) = state.errors().first() {
        return error.to_string();
    }
    match journal.stages.last() {
        Some(stage) if stage.status == "failed" => {
            let reason = stage.reason.as_ref().map(|r| format!(": {r}")).unwrap_or_default();
            format!("\"{}\" failed{reason}", stage.node)
        }
        Some(stage) => format!("No matching edge from \"{}\"", stage.node),
        None => "Petri could not start the run".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn has_every_workflow_with_its_files() {
        for workflow in WORKFLOWS {
            let graph = graph(workflow, "a b.md").unwrap();
            for node in &graph.nodes {
                let script = node.step.config["script"].as_str().map(|s| s.trim_start_matches('@'));
                assert!(script.is_none_or(|name| file(name).is_some()), "{script:?}");
            }
            let (labels, nodes) = &ways(&graph)["review"];
            assert_eq!(*labels, ["Approve", "Changes"]);
            assert_eq!(*nodes, ["checks", "review", "resolve", "implement"]);
        }
    }
}
