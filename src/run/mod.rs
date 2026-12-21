//! agent-fab-rs run: the run of a ticket without agent-fab's daemon, in this process. Petri goes through the
//! workflow; worktree, commits, pi and isolation are from here.

pub mod backlog;
mod gate;
mod isolation;
pub mod journal;
mod login;
mod pi;
mod process;
mod routing;
mod steps;
pub mod workflow;
pub mod worktree;

use std::collections::{BTreeSet, HashMap};
use std::hash::{BuildHasher, Hasher};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use runtime::engine::RunError;
use runtime::frontend::CompileInputs;
use runtime::ir::{CancelScopeId, Graph, RunStatus, TimeoutPolicy};
use runtime::{RunOptions, Runtime};
use serde::Serialize;
use serde_json::Value;
use tokio::signal::unix::{Signal, SignalKind, signal};

use crate::boards::fab_env;
use crate::repo::{NOT_FOR_RUNS, Repo, started_by_fab};
use crate::{JSON_FORMAT, Outcome, exit, note, pretty};
pub use isolation::Isolation;
use isolation::{Fence, GIT_SETTINGS, Srt, TEMPORARY};
use journal::{About, Journal};
use login::Login;
use process::Place;
use steps::{AgentStep, CommandStep, StageStep, State};
pub use steps::{Run, Watcher};
use workflow::{Extras, Files, Workflow};
use worktree::{Worktree, current_branch, git};

/// How often a login that pi renewed is taken over
const SYNC: Duration = Duration::from_secs(5);

/// workflow: the one to run instead of the ticket's
pub fn run(
    repo: &Repo,
    workflow: Option<&str>,
    ticket: &str,
    isolation: Isolation,
    json: bool,
) -> Result<Outcome, String> {
    if started_by_fab() {
        return Err(NOT_FOR_RUNS.into());
    }
    // all that can be wrong is, before there is anything to clean up
    let top = Path::new(&repo.path);
    if let Some((agent, from)) = agent(repo)?.filter(|(agent, _)| agent != "pi") {
        return Err(format!("run knows only pi so far, not {agent} (from {from}); --agent pi runs it with pi"));
    }
    let ticket = backlog::startable(top, ticket)?;
    let workflow = workflow::find(top, workflow.or(ticket.workflow.as_deref()).unwrap_or(workflow::DEFAULT))?;
    if let Some(named) =
        ticket.workflow.as_ref().filter(|named| workflow::find(top, named).ok() != Some(workflow.clone()))
    {
        note(&format!("Note: The ticket names the workflow {named}; this runs {}", workflow.name));
    }
    let srt = match isolation {
        Isolation::Local => None,
        Isolation::Srt => Some(Srt::find(top)?),
    };
    let base = current_branch(top)?;
    let (graph, extras) = graph(&workflow, &ticket.path, None, &BTreeSet::new())?;

    let name = top.file_name().unwrap_or_default().to_string_lossy();
    let parent = worktrees(repo)?;
    if let Err(why) = exclude(top, &parent) {
        note(&format!("Note: The worktree may show up in git status: {why}"));
    }
    let path = |id: &str| parent.join(format!("{name}-run-{id}"));
    let ids = || format!("{:06x}", std::hash::RandomState::new().build_hasher().finish() & 0xff_ffff);
    let (id, dir) = new_run(top, &runs()?, path, std::iter::repeat_with(ids).take(1000))?;
    let branch = format!("run/{id}");
    let sessions = dir.join("pi");
    let pi = repo.daemon.pi.clone().or_else(|| fab_env("PI")?.into_string().ok()).unwrap_or("pi".into());
    // nothing ran there when this fails
    let started = std::fs::create_dir(&sessions)
        .map_err(|e| format!("{}: {e}", sessions.display()))
        .and_then(|()| Worktree::create(top, &path(&id), &branch, &base))
        .and_then(|mut worktree| {
            let fence = srt.map_or(Ok(Fence::default()), |srt| srt.fence(top, &mut worktree, &dir, &sessions, &pi));
            let fence = fence.inspect_err(|_| {
                let path = worktree.path.to_string_lossy();
                for args in [&["worktree", "remove", "--force", &*path][..], &["branch", "-D", &branch]] {
                    if let Err(why) = git(top, args) {
                        note(&format!("Note: {why}"));
                    }
                }
            })?;
            Ok((worktree, fence))
        });
    let (worktree, Fence { command, env, login }) = started.inspect_err(|_| {
        if let Err(why) = std::fs::remove_dir_all(&dir) {
            note(&format!("Note: {}: {why}", dir.display()));
        }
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
        env: vars.into_iter().flat_map(both).chain(env).collect(),
        fence: command,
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
        edges: edges(&graph),
        source: workflow.source.clone(),
        extras,
        started: std::time::Instant::now(),
        earlier: Duration::ZERO,
        state: Default::default(),
        stop: Default::default(),
        resumed_at: None,
        steering: Default::default(),
        question: Default::default(),
        watcher: None,
        houses: HashMap::new(),
    };
    let ended = follow(graph, run, place, login, &dir);
    let _ = std::fs::remove_file(dir.join(GIT_SETTINGS));
    let _ = std::fs::remove_dir_all(dir.join(TEMPORARY));
    let Ended { status, error, journal, uncommitted } = ended?;
    // what to merge: the last version, where the run has them
    let target = journal.versions.last().map_or(&branch, |version| &version.tag).clone();

    let code = if status == "succeeded" { exit::OK } else { exit::FAILED };
    let result = Finished {
        version: JSON_FORMAT,
        id: &id,
        workflow: &workflow.name,
        ticket: &ticket.path,
        title: &title,
        status,
        error: error.as_deref(),
        branch: &branch,
        base: &base,
        worktree: &worktree_path,
        uncommitted: uncommitted.as_deref(),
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
    let uncommitted = uncommitted
        .map(|why| format!("\n  NOT all of it is committed ({why}): see {worktree_path}"))
        .unwrap_or_default();
    let tags: Vec<&str> = journal.versions.iter().map(|version| version.tag.as_str()).collect();
    let out = format!(
        "run {id} {title}: {status}{error}{uncommitted}\n  its changes   git diff {}\n  to take them  git merge --no-ff {target}\n  \
         to clean up   {}\n  what was said {}",
        word(&format!("{base}...{target}")),
        clean_up(&worktree_path, &branch, &tags),
        file.display()
    );
    Ok(Outcome { code, ..Outcome::found(out) })
}

/// What takes the run away: its worktree, its branch and the tags of its versions, as agent-fab does
fn clean_up(worktree: &str, branch: &str, tags: &[&str]) -> String {
    let tags = if tags.is_empty() { String::new() } else { format!(" && git tag -d {}", tags.join(" ")) };
    format!("git worktree remove --force {} && git branch -D {branch}{tags}", word(worktree))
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
    /// Why there is more in the worktree than on the branch
    #[serde(skip_serializing_if = "Option::is_none")]
    uncommitted: Option<&'a str>,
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

/// As one word for a shell, whatever is in it
fn quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// The same for a person to read, so with quotes only where it needs them
fn word(text: &str) -> String {
    let is_plain = |c: char| c.is_alphanumeric() || "_@%+=:,./-".contains(c);
    if !text.is_empty() && text.chars().all(is_plain) { text.into() } else { quoted(text) }
}

/// A directory for worktrees in the repo is not to show up as new files there, as agent-fab has it
fn exclude(top: &Path, worktrees: &Path) -> Result<(), String> {
    let mut dir = PathBuf::new();
    for part in worktrees.components() {
        match part {
            Component::ParentDir => drop(dir.pop()),
            Component::CurDir => {}
            part => dir.push(part),
        }
    }
    let Ok(inside) = dir.strip_prefix(top) else { return Ok(()) };
    let literal = |name: &str| {
        name.chars().flat_map(|c| "\\*?[]!#".contains(c).then_some('\\').into_iter().chain([c])).collect::<String>()
    };
    let line = if inside.as_os_str().is_empty() {
        format!("/{}-run-*/", literal(&top.file_name().unwrap_or_default().to_string_lossy()))
    } else {
        format!("/{}/", literal(&inside.to_string_lossy()))
    };
    let file = top.join(git(top, &["rev-parse", "--git-path", "info/exclude"])?.trim());
    let failed = |e: std::io::Error| format!("{}: {e}", file.display());
    let mut text = match std::fs::read_to_string(&file) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(failed(e)),
    };
    if text.lines().any(|there| there == line) {
        return Ok(());
    }
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    std::fs::create_dir_all(file.parent().unwrap_or(top)).map_err(failed)?;
    std::fs::write(&file, format!("{text}{line}\n")).map_err(failed)
}

/// The agent of this repo's runs and what names it, in the order that agent-fab has
fn agent(repo: &Repo) -> Result<Option<(String, &'static str)>, String> {
    const CONFIG: &str = ".board/config.json";
    let named = |agent: Option<String>| agent.filter(|agent| !agent.is_empty());
    if let Some(agent) = named(repo.daemon.agent.clone()) {
        return Ok(Some((agent, "--agent")));
    }
    if let Some(agent) = named(fab_env("AGENT").map(|agent| agent.to_string_lossy().into_owned())) {
        return Ok(Some((agent, "AGENT_FAB_AGENT")));
    }
    let text = match std::fs::read_to_string(Path::new(&repo.path).join(CONFIG)) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{CONFIG}: {e}")),
    };
    let config: Value = serde_json::from_str(&text).map_err(|e| format!("{CONFIG} is not valid JSON: {e}"))?;
    let config = config.as_object().ok_or_else(|| format!("{CONFIG} must hold a JSON object"))?;
    match config.get("agent") {
        None => Ok(None),
        Some(Value::String(agent)) if !agent.trim().is_empty() => Ok(Some((agent.trim().into(), CONFIG))),
        Some(_) => Err(format!("{CONFIG}: agent must be the name of an agent, e.g. \"pi\"")),
    }
}

/// The first of these ids that nothing has yet, and its directory: the history of another run stays
fn new_run(
    top: &Path,
    runs: &Path,
    worktree: impl Fn(&str) -> PathBuf,
    ids: impl Iterator<Item = String>,
) -> Result<(String, PathBuf), String> {
    std::fs::create_dir_all(runs).map_err(|e| format!("{}: {e}", runs.display()))?;
    for id in ids {
        let branch = format!("refs/heads/run/{id}");
        if worktree(&id).exists() || git(top, &["rev-parse", "-q", "--verify", &branch]).is_ok() {
            continue;
        }
        let dir = runs.join(&id);
        match std::fs::create_dir(&dir) {
            Ok(()) => return Ok((id, dir)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(format!("{}: {e}", dir.display())),
        }
    }
    Err(format!("No name is left for a run in {}", runs.display()))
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
    let runtime = Runtime::standard().frontend(frontend_attractor::Attractor::new());
    runtime.step(StageStep).step(CommandStep).step(AgentStep).step(gate::HumanStep)
}

/// A workflow as Petri runs it, and what this program does beyond that
/// housed: the nodes of a workflow hung on, which take nothing from the run's graph
fn graph(
    workflow: &Workflow,
    ticket: &str,
    resume: Option<&Resume>,
    housed: &BTreeSet<String>,
) -> Result<(Graph, Extras), String> {
    let invalid = |why: String| format!("workflow {} is invalid: {why}", workflow.name);
    let (mut text, extras) = workflow::adapted_housed(workflow, housed).map_err(invalid)?;
    let mut inputs = CompileInputs::new().with_input("ticket", ticket);
    if let Some(resume) = resume {
        text = workflow::resumed(&text, resume).map_err(invalid)?;
        // the inputs that the run had
        inputs = resume
            .inputs
            .iter()
            .fold(CompileInputs::new(), |inputs, (key, value)| inputs.with_input(key, value.clone()));
    }
    let files = Files(&workflow.source);
    let checked =
        engine().check_source(&workflow.file, &text, &files, None, &inputs).map_err(|e| invalid(e.to_string()))?;
    let wrong: Vec<String> = checked.diagnostics.errors().map(ToString::to_string).collect();
    let mut graph = checked.graph.filter(|_| wrong.is_empty()).ok_or_else(|| invalid(wrong.join("\n")))?;
    for node in &mut graph.body.nodes {
        // a stage that is out of time still has its commit to make
        node.budget.timeout_policy = TimeoutPolicy::HandlerManaged;
    }
    Ok((graph, extras))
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
        // not the one that this program adds where no edge leads on
        for node in text("to").into_iter().filter(|node| !node.starts_with(workflow::DEAD_END_PREFIX)) {
            if !nodes.contains(&node) {
                nodes.push(node);
            }
        }
        (text("label"), nodes)
    };
    graph.nodes.iter().map(|node| (node.name.to_string(), of(&node.meta))).collect()
}

/// By node: its edges, in the workflow's order, with the weight that Petri gave each: in the order of the
/// workflow's
fn edges(graph: &Graph) -> HashMap<String, Vec<steps::Way>> {
    let of = |node: &runtime::ir::Node| {
        let edges = node.meta["edges"].as_object().into_iter().flatten();
        let mut edges: Vec<(u32, &Value)> = edges.filter_map(|(id, edge)| Some((id.parse().ok()?, edge))).collect();
        edges.sort_by_key(|(id, _)| *id);
        let arms = node.routing.groups.iter().flat_map(|group| &group.arms);
        let weights: HashMap<u64, u32> = arms.map(|arm| (u64::from(arm.id.raw()), arm.weight)).collect();
        let text = |edge: &Value, key: &str| edge[key].as_str().unwrap_or_default().to_string();
        let way = |(id, edge): (u32, &Value)| steps::Way {
            to: text(edge, "to"),
            label: text(edge, "label"),
            conditioned: edge.get("condition").is_some_and(|c| !c.is_null()),
            weight: weights.get(&u64::from(id)).copied().unwrap_or_default(),
        };
        edges.into_iter().map(way).collect()
    };
    graph.nodes.iter().map(|node| (node.name.to_string(), of(node))).collect()
}

pub struct Ended {
    pub status: &'static str,
    pub error: Option<String>,
    pub journal: Journal,
    /// Why there is more in the worktree than on the branch
    pub uncommitted: Option<String>,
}

/// Those that are to end a run. One that is ignored stays so: nohup has the hangup ignored, and a shell the
/// interrupt for what it starts in the background
fn signals() -> Result<Vec<Signal>, String> {
    let is_ignored = |number: libc::c_int| {
        let mut now = std::mem::MaybeUninit::<libc::sigaction>::uninit();
        // SAFETY: asks only, and what it fills in is read only when it did
        unsafe {
            libc::sigaction(number, std::ptr::null(), now.as_mut_ptr()) == 0
                && now.assume_init().sa_sigaction == libc::SIG_IGN
        }
    };
    let kinds = [SignalKind::interrupt(), SignalKind::terminate(), SignalKind::hangup()];
    let heard = kinds.into_iter().filter(|kind| !is_ignored(kind.as_raw_value()));
    heard.map(|kind| signal(kind).map_err(|e| e.to_string())).collect()
}

/// The next of these signals, however long it takes
async fn any(signals: &mut [Signal]) {
    std::future::poll_fn(|context| {
        let came = signals.iter_mut().any(|signal| signal.poll_recv(context).is_ready());
        if came { std::task::Poll::Ready(()) } else { std::task::Poll::Pending }
    })
    .await
}

#[tokio::main]
async fn follow(graph: Graph, run: Run, place: Place, login: Option<Login>, dir: &Path) -> Result<Ended, String> {
    drive(graph, Arc::new(run), place, login, dir, signals()?).await
}

/// Goes through the workflow until the run ends: by itself, by one of these signals, or when it is told to stop
async fn drive(
    graph: Graph,
    run: Arc<Run>,
    place: Place,
    mut login: Option<Login>,
    dir: &Path,
    mut signals: Vec<Signal>,
) -> Result<Ended, String> {
    let mut options = RunOptions::new(dir.join("petri"));
    options.verify_replay = false;
    let runtime = engine().options(options).executor(place).capability(run.clone());
    let driver = runtime.driver(graph);
    let handle = driver.handle();
    let mut sync = tokio::time::interval(SYNC);
    let mut driving = Box::pin(driver.run());
    let report = loop {
        tokio::select! {
            report = &mut driving => break report,
            () = any(&mut signals) => {}
            () = run.stop.notified() => {}
            _ = sync.tick() => {
                // not now is soon enough
                let _ = login.as_mut().map(Login::sync);
                continue;
            }
        }
        handle.cancel(CancelScopeId::ROOT).await;
    };

    let mut state = std::mem::take(&mut *run.state.lock().await);
    state.close().await;
    if let Some(Err(why)) = login.map(Login::close) {
        note(&format!("Note: {why}"));
    }
    // what a stage did that did not come to its end
    let uncommitted = match run.worktree.commit(&format!("agent-fab({}): final changes", run.about.id)) {
        Err(why) => Some(why),
        Ok(_) => run.worktree.is_merging().then(|| "a merge is not finished".into()),
    };
    let State { journal, fatal, dead_end, .. } = state;
    let (status, error) = match (fatal, report.status) {
        (Some(why), _) => ("failed", Some(why)),
        (None, RunStatus::Success) => ("succeeded", None),
        (None, RunStatus::Cancelled) => ("cancelled", None),
        (None, RunStatus::Failed) => {
            let why = why_failed(&report.state, &journal, &run.extras, dead_end);
            // in the update, as agent-fab says which one failed
            let at = journal.stages.last().map(|stage| stage.node.as_str());
            let at = match report.state.errors().first() {
                Some(RunError::BudgetExceeded { node, .. }) => {
                    report.state.graph().node(*node).map(|n| n.name.as_str())
                }
                _ => at,
            };
            match at.and_then(|at| run.house_of(at)) {
                Some((_, house)) => ("failed", Some(format!("{}: {why}", house.failed))),
                None => ("failed", Some(why)),
            }
        }
    };
    Ok(Ended { status, error, journal, uncommitted })
}

/// A ticket's workflow as Petri runs it, for the daemon
pub struct Plan {
    graph: Graph,
    extras: Extras,
    workflow: Workflow,
    /// Of the graph, which the board shows
    pub name: String,
    pub goal: String,
    /// Where a run that stopped goes on, past its start
    resumed_at: Option<String>,
    /// The workflows hung on that it can go into, by their house nodes
    houses: HashMap<String, workflow::House>,
}

impl Plan {
    /// How long a run of it may take, in ms, if the workflow says
    pub fn budget_ms(&self) -> Option<u64> {
        self.extras.budget_ms
    }
}

impl Plan {
    /// A workflow that workflow::find found, for this ticket; the error says why it cannot run it
    pub fn new(workflow: Workflow, ticket: &str, resume: Option<&Resume>) -> Result<Plan, String> {
        Plan::made(workflow, ticket, resume, None)
    }

    /// The same with a workflow hung on that the run goes into, the update: without the run's budget, as
    /// restartAttached in agent-fab's runner.ts has it
    pub fn housing(
        workflow: Workflow,
        ticket: &str,
        resume: &Resume,
        attach: &workflow::Attach,
    ) -> Result<Plan, String> {
        Plan::made(workflow, ticket, Some(resume), Some(attach))
    }

    fn made(
        mut workflow: Workflow,
        ticket: &str,
        resume: Option<&Resume>,
        attach: Option<&workflow::Attach>,
    ) -> Result<Plan, String> {
        let mut houses = HashMap::new();
        let mut housed = BTreeSet::new();
        if let Some(attach) = attach {
            let inside = attach.workflow.nodes.values().filter(|node| node.scope.as_deref() == Some(attach.house));
            housed.extend(inside.map(|node| node.id.clone()));
            let invalid = |why: String| format!("workflow {} is invalid: {why}", workflow.name);
            let at = resume.and_then(|resume| resume.at.as_deref());
            let (text, house) = workflow::with_house(&workflow.text, attach, at).map_err(invalid)?;
            workflow.text = text;
            houses.insert(attach.house.to_string(), house);
        }
        let (graph, mut extras) = graph(&workflow, ticket, resume, &housed)?;
        if attach.is_some() {
            extras.budget_ms = None;
        }
        let param = |name: &str| graph.params.get(name).and_then(Value::as_str).unwrap_or_default().to_string();
        let (name, goal) = (param("attractor.workflow"), param("goal"));
        let resumed_at = resume.and_then(|resume| resume.at.clone());
        Ok(Plan { graph, extras, workflow, name, goal, resumed_at, houses })
    }

    /// The file of the workflow
    pub fn file(&self) -> PathBuf {
        self.workflow.path()
    }
}

/// Where a run that stopped goes on: from the start to that node, over an edge with these attributes of the one
/// that led there; at the start itself, without one. With the goal and inputs that the run had
pub struct Resume {
    pub start: String,
    pub at: Option<String>,
    pub attrs: Vec<(String, String)>,
    pub goal: String,
    pub inputs: Vec<(String, Value)>,
}

/// What a run that goes on has from before: where it stopped, its journal, with the session and last stage of
/// each thread, and how long it was active
pub struct Before {
    pub at: String,
    pub journal: Journal,
    pub active_ms: u64,
}

/// What the daemon gives a run: it is in its worktree already, with its branch
pub struct Given {
    pub id: String,
    pub title: String,
    pub ticket: String,
    pub base: String,
    pub worktree: Worktree,
    /// For pi's sessions
    pub sessions: PathBuf,
    /// For Petri's history of the run
    pub dir: PathBuf,
    pub pi: String,
    /// What a run that goes on had
    pub before: Option<Before>,
}

/// The run of a ticket in the daemon, which it follows as it goes and can stop; the future goes through it
pub fn in_daemon(
    plan: Plan,
    given: Given,
    watcher: Arc<dyn Watcher>,
) -> (Arc<Run>, impl std::future::Future<Output = Result<Ended, String>>) {
    let Given { id, title, ticket, base, worktree, sessions, dir, pi, before } = given;
    // how long the run was active before, for its time
    let earlier = Duration::from_millis(before.as_ref().map_or(0, |before| before.active_ms));
    let state = match before {
        Some(Before { journal, .. }) => State::resumed(journal),
        None => State::default(),
    };
    let resumed_at = plan.resumed_at.clone();
    let branch = format!("run/{id}");
    let about = About {
        id: id.clone(),
        workflow: plan.name.clone(),
        goal: plan.goal.clone(),
        branch: branch.clone(),
        base: base.clone(),
    };
    let vars = [("RUN_ID", &id), ("TITLE", &title), ("BRANCH", &branch), ("BASE_BRANCH", &base)];
    let both = |(name, value): (&str, &String)| ["AGENT_FAB", "PI_FAB"].map(|p| (format!("{p}_{name}"), value.clone()));
    let place = Place {
        worktree: worktree.path.to_string_lossy().into_owned(),
        env: vars.into_iter().flat_map(both).collect(),
        fence: vec![],
    };
    let run = Arc::new(Run {
        about,
        title,
        ticket,
        worktree,
        pi,
        sessions,
        ways: ways(&plan.graph),
        edges: edges(&plan.graph),
        source: plan.workflow.source.clone(),
        extras: plan.extras,
        started: std::time::Instant::now(),
        earlier,
        state: tokio::sync::Mutex::new(state),
        stop: Default::default(),
        resumed_at,
        steering: Default::default(),
        question: Default::default(),
        watcher: Some(watcher),
        houses: plan.houses,
    });
    let driving = run.clone();
    let graph = plan.graph;
    (run, async move { drive(graph, driving, place, None, &dir, vec![]).await })
}

/// As agent-fab says it. dead_end: no edge led on
fn why_failed(state: &runtime::engine::EngineState, journal: &Journal, extras: &Extras, dead_end: bool) -> String {
    if let Some(RunError::BudgetExceeded { node, max_firings }) = state.errors().first() {
        let name = state.graph().node(*node).map(|n| n.name.to_string()).unwrap_or_default();
        let of = if extras.limits.contains(&name) { "node" } else { "graph" };
        return format!(
            "Node \"{name}\" visited {max_firings}× ({of} limit {max_firings}); the run is stuck in a loop"
        );
    }
    if let Some(error) = state.errors().first() {
        return error.to_string();
    }
    match journal.stages.last() {
        Some(stage) if stage.status == "failed" => {
            let reason = stage.reason.as_ref().map(|r| format!(": {r}")).unwrap_or_default();
            let why = if dead_end { " (no edge for failed)" } else { " (on_failure=exit)" };
            format!("\"{}\" failed{reason}{why}", stage.node)
        }
        Some(stage) => format!("No matching edge from \"{}\" (no matching edge)", stage.node),
        None => "Petri could not start the run".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn goes_on_with_the_goal_and_inputs_of_the_run() {
        let text = "digraph W {\n  graph [goal=\"Do {{ inputs.ticket }}\"]\n  start [shape=Mdiamond]\n  exit [shape=Msquare]\n  \
                    a [shape=parallelogram, script=\"true\"]\n  b [shape=parallelogram, script=\"true\"]\n  \
                    start -> a [condition=\"outcome=succeeded\"]\n  start -> b\n  a -> b\n  b -> exit\n}\n";
        let workflow = || Workflow {
            name: "w".into(),
            file: "w.dot".into(),
            source: workflow::Source::Bundled,
            text: text.into(),
        };
        let fresh = Plan::new(workflow(), "t.md", None).unwrap();
        assert_eq!((fresh.goal.as_str(), fresh.resumed_at), ("Do t.md", None));
        let resume = |at: Option<&str>| Resume {
            start: "start".into(),
            at: at.map(String::from),
            attrs: vec![],
            goal: "Fix {{ it }}".into(),
            inputs: vec![("ticket".into(), "u.md".into())],
        };
        let resumed = Plan::new(workflow(), "", Some(&resume(Some("b")))).unwrap();
        assert_eq!((resumed.goal.as_str(), resumed.resumed_at.as_deref()), ("Fix {{ it }}", Some("b")));
        // at the start, it runs again: no edge to it
        assert_eq!(Plan::new(workflow(), "", Some(&resume(None))).unwrap().resumed_at, None);
        // and to a node whose id has what a condition does not take as it is
        let text =
            text.replace("b [", "\"b c=d\" [").replace("-> b", "-> \"b c=d\"").replace("  b ->", "  \"b c=d\" ->");
        let odd = Workflow { name: "w".into(), file: "w.dot".into(), source: workflow::Source::Bundled, text };
        let plan = Plan::new(odd, "", Some(&resume(Some("b c=d")))).unwrap();
        assert_eq!(plan.resumed_at.as_deref(), Some("b c=d"));
    }

    #[test]
    fn names_a_shell_word_as_it_is_when_it_can() {
        assert_eq!(word("/a/größe-1...run/x"), "/a/größe-1...run/x");
        assert_eq!(
            (word("/a b"), word("it's $(x)"), word("")),
            ("'/a b'".into(), r"'it'\''s $(x)'".into(), "''".into())
        );
    }

    #[test]
    fn takes_no_id_that_something_has() {
        let dir = tempfile::tempdir().unwrap();
        let top = dir.path().join("app");
        for name in ["app", "runs/old", "app-run-tree"] {
            std::fs::create_dir_all(dir.path().join(name)).unwrap();
        }
        git(&top, &["init", "-q", "-b", "main"]).unwrap();
        let name = ["-c", "user.name=t", "-c", "user.email=t@t.invalid"];
        git(&top, &[&name[..], &["commit", "-q", "--allow-empty", "-m", "a"]].concat()).unwrap();
        git(&top, &["branch", "run/branch"]).unwrap();
        let next = |ids: &[&str]| {
            let path = |id: &str| dir.path().join(format!("app-run-{id}"));
            new_run(&top, &dir.path().join("runs"), path, ids.iter().map(|id| id.to_string()))
        };
        let (id, made) = next(&["old", "tree", "branch", "new", "newer"]).unwrap();
        assert!(id == "new" && made.is_dir());
        assert!(next(&["old", "new"]).unwrap_err().starts_with("No name is left"));
    }

    #[test]
    fn excludes_worktrees_in_the_repo_once() {
        let dir = tempfile::tempdir().unwrap();
        let top = dir.path().canonicalize().unwrap().join("a#b");
        std::fs::create_dir(&top).unwrap();
        git(&top, &["init", "-q"]).unwrap();
        let file = top.join(".git/info/exclude");
        std::fs::write(&file, "x").unwrap();
        for worktrees in ["..", "../a#bc", "./w/../runs[1]/in", "runs[1]/in", "."] {
            exclude(&top, &top.join(worktrees)).unwrap();
        }
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "x\n/runs\\[1\\]/in/\n/a\\#b-run-*/\n");
    }

    #[test]
    fn cleans_up_the_versions_too() {
        assert_eq!(clean_up("/a b", "run/x", &[]), "git worktree remove --force '/a b' && git branch -D run/x");
        assert_eq!(
            clean_up("/a", "run/x", &["run/x/v1", "run/x/v2"]),
            "git worktree remove --force /a && git branch -D run/x && git tag -d run/x/v1 run/x/v2"
        );
    }

    #[test]
    fn refuses_nodes_it_cannot_run() {
        for node in ["shape=tab, prompt=\"Just say it\"", "shape=insulator, duration=\"1s\""] {
            let text = format!(
                "digraph W {{\n  graph [goal=\"{{{{ inputs.ticket }}}}\"]\n  exit [shape=Msquare]\n  a [{node}]\n  \
                 start -> a -> exit\n}}\n"
            );
            let workflow = Workflow { name: "w".into(), file: "w.dot".into(), source: workflow::Source::Bundled, text };
            let why = graph(&workflow, "a.md", None, &BTreeSet::new()).map(|_| ()).unwrap_err();
            assert!(why.starts_with("workflow w is invalid: "), "{node}: {why}");
        }
    }

    #[test]
    fn has_every_workflow_with_its_files() {
        let none = Path::new("/nowhere");
        for name in [
            "implement-ticket",
            "quick-ticket",
            "thorough-ticket",
            "research-ticket",
            "audit-ticket",
            "versions-ticket",
        ] {
            let workflow = workflow::find(none, name).unwrap();
            let (graph, _) = graph(&workflow, "a b.md", None, &BTreeSet::new()).unwrap();
            for node in &graph.nodes {
                let script = node.step.config["script"].as_str().and_then(|s| s.strip_prefix('@'));
                let found = |name: &str| name == workflow::DEAD_END || workflow.source.read(name).is_some();
                assert!(script.is_none_or(found), "{name}: {script:?}");
            }
        }
        let (graph, _) =
            graph(&workflow::find(none, "implement-ticket").unwrap(), "a.md", None, &BTreeSet::new()).unwrap();
        let (labels, nodes) = &ways(&graph)["review"];
        assert_eq!(*labels, ["Approve", "Changes"]);
        assert_eq!(*nodes, ["checks", "review", "resolve", "implement"]);
    }
}
