//! agent-fab-rs run: the run of a ticket without agent-fab's daemon, in this process. The engine goes through
//! the workflow as agent-fab's runner does; worktree, commits, pi and isolation are from here.

pub mod backlog;
mod engine;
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

use std::hash::{BuildHasher, Hasher};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::Serialize;
use serde_json::{Map, Value};
use tokio::signal::unix::{Signal, SignalKind, signal};

use crate::boards::fab_env;
use crate::repo::{NOT_FOR_RUNS, Repo, started_by_fab};
use crate::{JSON_FORMAT, Outcome, exit, note, pretty};
use engine::Ending;
pub use isolation::Isolation;
use isolation::{Fence, GIT_SETTINGS, Srt, TEMPORARY};
use journal::{About, Journal};
use login::Login;
use process::Place;
use steps::State;
pub use steps::{Run, Watcher};
use workflow::Workflow;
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
    let title = format!("{}: {}", ticket.number, ticket.title);
    let model = workflow::model(&workflow)?;
    let plan = Plan::new(&workflow, model, inputs(&title, &ticket.path), None)?;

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

    note(&format!("Started run {id} for ticket {} ({}); ^C ends it", ticket.id, ticket.title));
    note(&format!("  branch {branch}, worktree {}, {}", worktree.path.display(), described(isolation)));
    let vars = [("RUN_ID", &id), ("TITLE", &title), ("BRANCH", &branch), ("BASE_BRANCH", &base)];
    let both = |(name, value): (&str, &String)| ["AGENT_FAB", "PI_FAB"].map(|p| (format!("{p}_{name}"), value.clone()));
    let place = Place {
        worktree: worktree.path.to_string_lossy().into_owned(),
        env: vars.into_iter().flat_map(both).chain(env).collect(),
        fence: command,
    };
    let worktree_path = place.worktree.clone();
    let parts = Parts {
        id: id.clone(),
        title: title.clone(),
        base: base.clone(),
        worktree,
        sessions,
        pi,
        place,
        earlier: Duration::ZERO,
        state: State::default(),
        watcher: None,
    };
    let (run, at, incoming) = plan.run(parts);
    let ended = follow(run, at, incoming, login);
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

/// The task and ticket of a run, as agent-fab gives them to its templates
pub fn inputs(title: &str, ticket: &str) -> Map<String, Value> {
    let mut inputs = Map::new();
    inputs.insert("task".into(), title.into());
    inputs.insert("ticket".into(), ticket.into());
    inputs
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
async fn follow(
    run: Run,
    at: Option<String>,
    incoming: Option<crate::workflow::Edge>,
    login: Option<Login>,
) -> Result<Ended, String> {
    drive(Arc::new(run), at, incoming, login, signals()?).await
}

/// Goes through the workflow until the run ends: by itself, by one of these signals, or when it is told to stop.
/// Then what runs is stopped, and the run ends once that has
async fn drive(
    run: Arc<Run>,
    at: Option<String>,
    incoming: Option<crate::workflow::Edge>,
    mut login: Option<Login>,
    mut signals: Vec<Signal>,
) -> Result<Ended, String> {
    let going = run.clone();
    let mut driving = Box::pin(async move {
        let mut state = going.state.lock().await;
        engine::go(&going, &mut state, at, incoming).await
    });
    let mut sync = tokio::time::interval(SYNC);
    let ending = loop {
        tokio::select! {
            ending = &mut driving => break ending,
            () = any(&mut signals) => {}
            () = run.stop.notified() => {}
            _ = sync.tick() => {
                // not now is soon enough
                let _ = login.as_mut().map(Login::sync);
                continue;
            }
        }
        run.cancel.now();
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
    let (status, error) = match ending {
        Ending::Succeeded => ("succeeded", None),
        Ending::Cancelled => ("cancelled", None),
        Ending::Failed(why) => ("failed", Some(why)),
    };
    Ok(Ended { status, error, journal: state.journal, uncommitted })
}

/// A ticket's workflow as the engine runs it
pub struct Plan {
    /// As agent-fab's model has it, with what is hung on
    workflow: crate::workflow::Workflow,
    file: PathBuf,
    /// Of the graph, which the board shows
    pub name: String,
    pub goal: String,
    inputs: Map<String, Value>,
    /// Where a run that stopped goes on, and over which edge
    at: Option<String>,
    incoming: Option<crate::workflow::Edge>,
    budget_ms: Option<u64>,
    budget_steer: bool,
    stylesheet: Result<Vec<crate::workflow::text::StyleRule>, String>,
}

/// What a run needs beside its plan
pub struct Parts {
    pub id: String,
    pub title: String,
    pub base: String,
    pub worktree: Worktree,
    pub sessions: PathBuf,
    pub pi: String,
    pub place: Place,
    pub earlier: Duration,
    pub state: State,
    pub watcher: Option<Arc<dyn Watcher>>,
}

impl Plan {
    /// How long a run of it may take, in ms, if the workflow says
    pub fn budget_ms(&self) -> Option<u64> {
        self.budget_ms
    }

    /// A workflow that workflow::find found, as its model has it, for a run with these inputs; the error says why
    /// it cannot run it
    pub fn new(
        found: &Workflow,
        model: crate::workflow::Workflow,
        inputs: Map<String, Value>,
        resume: Option<&Resume>,
    ) -> Result<Plan, String> {
        Plan::made(found, model, inputs, resume, false)
    }

    /// The same for a run that goes into a workflow hung on, the update: without the run's budget, as
    /// restartAttached in agent-fab's runner.ts has it
    pub fn housing(found: &Workflow, model: crate::workflow::Workflow, resume: &Resume) -> Result<Plan, String> {
        Plan::made(found, model, resume.inputs.clone(), Some(resume), true)
    }

    fn made(
        found: &Workflow,
        model: crate::workflow::Workflow,
        inputs: Map<String, Value>,
        resume: Option<&Resume>,
        housed: bool,
    ) -> Result<Plan, String> {
        let invalid = |why: String| format!("workflow {} is invalid: {why}", found.name);
        // agent-fab asks a prompt node in a session of its own without tools, which pi is not told yet. Only the
        // nodes that the run goes through count: its own, or the update's for a run that goes into it
        let reached = |node: &&crate::workflow::Node| match housed {
            true => node.scope.is_some() && node.scope == model.update,
            false => node.scope.is_none(),
        };
        if let Some(node) = model.nodes.values().filter(reached).find(|node| node.kind == "prompt") {
            return Err(invalid(format!("Node type \"prompt\" ({}) is not supported here", node.id)));
        }
        let inputs = resume.map_or(inputs, |resume| resume.inputs.clone());
        let attr = |key: &str| crate::workflow::text(&model.attrs, key);
        let scope = crate::workflow::template::Scope { inputs: Some(&inputs), ..Default::default() };
        // as resolveGoal in agent-fab's state.ts: without one, the task is the goal; a run that goes on keeps its own
        let goal = match (resume, attr("goal").filter(|goal| !goal.is_empty())) {
            (Some(resume), _) => resume.goal.clone(),
            (None, Some(goal)) => crate::workflow::template::render(&goal, &scope, None)?,
            (None, None) => crate::node::js_string(inputs.get("task")),
        };
        let budget = attr("budget").and_then(|budget| crate::workflow::duration(&budget)).filter(|ms| *ms > 0.0);
        let stylesheet = match attr("model_stylesheet") {
            Some(sheet) => crate::workflow::template::render(&sheet, &scope, None)
                .and_then(|sheet| crate::workflow::text::parse_stylesheet(&sheet)),
            None => Ok(vec![]),
        };
        Ok(Plan {
            name: model.name.clone(),
            goal,
            file: found.path(),
            at: resume.and_then(|resume| resume.at.clone()),
            incoming: resume.and_then(|resume| resume.incoming.clone()),
            budget_ms: budget.filter(|_| !housed).map(|ms| ms as u64),
            budget_steer: crate::workflow::boolean(&model.attrs, "budget_steer") == Some(true),
            stylesheet,
            inputs,
            workflow: model,
        })
    }

    /// The file of the workflow
    pub fn file(&self) -> PathBuf {
        self.file.clone()
    }

    /// The run of it, where it begins, and the edge that led there
    fn run(self, parts: Parts) -> (Run, Option<String>, Option<crate::workflow::Edge>) {
        let Parts { id, title, base, worktree, sessions, pi, place, earlier, state, watcher } = parts;
        let branch = format!("run/{id}");
        let about = About { id, workflow: self.name, goal: self.goal, branch, base };
        let run = Run {
            about,
            title,
            worktree,
            pi,
            sessions,
            workflow: self.workflow,
            inputs: self.inputs,
            stylesheet: self.stylesheet,
            budget_ms: self.budget_ms,
            budget_steer: self.budget_steer,
            place,
            started: std::time::Instant::now(),
            earlier,
            state: tokio::sync::Mutex::new(state),
            stop: Default::default(),
            cancel: Default::default(),
            steering: Default::default(),
            question: Default::default(),
            watcher,
        };
        (run, self.at, self.incoming)
    }
}

/// Where a run that stopped goes on: at that node, over the edge that led there; at the start, without one.
/// With the goal and inputs that the run had
pub struct Resume {
    pub at: Option<String>,
    pub incoming: Option<crate::workflow::Edge>,
    pub goal: String,
    pub inputs: Map<String, Value>,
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
    pub base: String,
    pub worktree: Worktree,
    /// For pi's sessions
    pub sessions: PathBuf,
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
    let Given { id, title, base, worktree, sessions, pi, before } = given;
    // how long the run was active before, for its time
    let earlier = Duration::from_millis(before.as_ref().map_or(0, |before| before.active_ms));
    let state = match before {
        Some(Before { journal, .. }) => State::resumed(journal),
        None => State::default(),
    };
    let branch = format!("run/{id}");
    let vars = [("RUN_ID", &id), ("TITLE", &title), ("BRANCH", &branch), ("BASE_BRANCH", &base)];
    let both = |(name, value): (&str, &String)| ["AGENT_FAB", "PI_FAB"].map(|p| (format!("{p}_{name}"), value.clone()));
    let place = Place {
        worktree: worktree.path.to_string_lossy().into_owned(),
        env: vars.into_iter().flat_map(both).collect(),
        fence: vec![],
    };
    let parts = Parts { id, title, base, worktree, sessions, pi, place, earlier, state, watcher: Some(watcher) };
    let (run, at, incoming) = plan.run(parts);
    let run = Arc::new(run);
    let driving = run.clone();
    (run, async move { drive(driving, at, incoming, None, vec![]).await })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn goes_on_with_the_goal_and_inputs_of_the_run() {
        let text = "digraph W {\n  graph [goal=\"Do {{ inputs.ticket }}\"]\n  start [shape=Mdiamond]\n  exit [shape=Msquare]\n  \
                    a [shape=parallelogram, script=\"true\"]\n  b [shape=parallelogram, script=\"true\"]\n  \
                    start -> a [condition=\"outcome=succeeded\"]\n  start -> b\n  a -> b\n  b -> exit\n}\n";
        let found =
            Workflow { name: "w".into(), file: "w.dot".into(), source: workflow::Source::Bundled, text: text.into() };
        let model = || workflow::model(&found).unwrap();
        let fresh = Plan::new(&found, model(), inputs("01: T", "t.md"), None).unwrap();
        assert_eq!((fresh.goal.as_str(), fresh.at), ("Do t.md", None));
        let mut had = inputs("01: T", "u.md");
        had.insert("more".into(), "x".into());
        let resume = |at: Option<&str>| Resume {
            at: at.map(String::from),
            incoming: None,
            goal: "Fix {{ it }}".into(),
            inputs: had.clone(),
        };
        // the goal as the run had it, not a template again, and its inputs
        let resumed = Plan::new(&found, model(), inputs("", ""), Some(&resume(Some("b")))).unwrap();
        assert_eq!((resumed.goal.as_str(), resumed.at.as_deref()), ("Fix {{ it }}", Some("b")));
        assert_eq!(resumed.inputs["more"], "x");
        // without a goal, the task is the goal
        let text = text.replace("graph [goal=\"Do {{ inputs.ticket }}\"]", "graph [budget=\"5m\"]");
        let found = Workflow { text, ..found };
        let plain = Plan::new(&found, workflow::model(&found).unwrap(), inputs("01: T", "t.md"), None).unwrap();
        assert_eq!((plain.goal.as_str(), plain.budget_ms()), ("01: T", Some(300_000)));
        let update = Resume { at: Some("b".into()), incoming: None, goal: "g".into(), inputs: Map::new() };
        assert_eq!(Plan::housing(&found, workflow::model(&found).unwrap(), &update).unwrap().budget_ms(), None);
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
            let why = workflow::model(&workflow)
                .and_then(|model| Plan::new(&workflow, model, inputs("t", "a.md"), None))
                .map(|_| ())
                .unwrap_err();
            assert!(why.starts_with("workflow w is invalid: "), "{node}: {why}");
        }
    }

    #[test]
    fn refuses_a_prompt_node_only_where_the_run_goes() {
        let text = "digraph W {\n  start [shape=Mdiamond]\n  exit [shape=Msquare]\n  a [shape=parallelogram, \
                    script=\"true\"]\n  start -> a -> exit\n}\n";
        let found =
            Workflow { name: "w".into(), file: "w.dot".into(), source: workflow::Source::Bundled, text: text.into() };
        let mut model = workflow::model(&found).unwrap();
        // an update of the repo's own with a prompt node, hung on
        let mut asked = model.nodes["a"].clone();
        (asked.id, asked.kind, asked.scope) = ("update/ask".into(), "prompt", Some("update".into()));
        model.nodes.insert(asked.id.clone(), asked);
        model.update = Some("update".into());
        assert!(Plan::new(&found, model.clone(), inputs("t", "a.md"), None).is_ok());
        let update = Resume { at: Some("update/ask".into()), incoming: None, goal: "g".into(), inputs: Map::new() };
        let why = Plan::housing(&found, model, &update).map(|_| ()).unwrap_err();
        assert_eq!(why, "workflow w is invalid: Node type \"prompt\" (update/ask) is not supported here");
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
            let model = workflow::model(&workflow::find(none, name).unwrap()).unwrap();
            for node in model.nodes.values() {
                let named = ["prompt", "script"].map(|key| crate::workflow::text(&node.attrs, key));
                assert!(named.iter().flatten().all(|text| !text.starts_with('@')), "{name}: {}", node.id);
            }
        }
        let model = workflow::model(&workflow::find(none, "implement-ticket").unwrap()).unwrap();
        let edges: Vec<_> = model.outgoing("review").collect();
        let labels: Vec<&str> = edges.iter().filter_map(|edge| edge.label.as_deref()).collect();
        assert_eq!(labels, ["Approve", "Changes"]);
        let mut nodes: Vec<&str> = vec![];
        for edge in &edges {
            if !nodes.contains(&edge.to.as_str()) {
                nodes.push(&edge.to);
            }
        }
        assert_eq!(nodes, ["checks", "review", "resolve", "implement"]);
    }
}
