//! start_ticket: the run of a ticket, started as agent-fab's daemon starts it (startTicket in
//! src/control/server.ts, createRun in src/board/manager.ts), and run here with this program's runner. Its
//! state goes on the board as agent-fab's, see live.rs.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};

use serde_json::{Map, Value, json};

use super::live::{self, New, Shape};
use super::{Board, lock::now_ms};
use crate::node;
use crate::run::backlog::{self, Ticket};
use crate::run::journal::Journal;
use crate::run::workflow as run_workflow;
use crate::run::worktree::{Worktree, git};
use crate::run::{Before, Given, Plan, Resume, Watcher, in_daemon};
use crate::workflow::select::select_next;
use tokio::task::block_in_place;

/// The graph that a ticket without a Workflow line runs
const TICKET_WORKFLOW: &str = "ImplementTicket";

/// Starts the run of the ticket that the query names; the answer to start_ticket
pub async fn start(board: Arc<Board>, query: String) -> Result<Value, String> {
    let prepared = {
        let board = board.clone();
        tokio::task::spawn_blocking(move || prepare(&board, &query)).await.map_err(|e| e.to_string())?
    };
    let (ticket, plan, shape) = prepared?;
    // one run per ticket: this catches a second start while the first is still being made
    let path = ticket.path.clone();
    let run = board.runs.lock().unwrap().newest_for_ticket(&path);
    if let Some(run) = run {
        let (id, status) = (node::js_string(Some(&run.id)), node::js_string(Some(&run.status)));
        return Err(format!("Ticket {path} already has run {id} ({status}); discard it with d to start again"));
    }
    if !board.starting.lock().unwrap().insert(path.clone()) {
        return Err(format!("A run for ticket {path} is already being started"));
    }
    // after the line in starting: a stop either sees it there and waits, or this sees the stop
    if board.shutting_down.load(std::sync::atomic::Ordering::SeqCst) {
        board.starting.lock().unwrap().remove(&path);
        return Err("The daemon is stopping".into());
    }
    let made = {
        let board = board.clone();
        let ticket = ticket.clone();
        tokio::task::spawn_blocking(move || make(&board, &ticket, plan, shape)).await.map_err(|e| e.to_string())
    };
    board.starting.lock().unwrap().remove(&path);
    let (id, first) = made??;
    // as agent-fab answers: once the runner has begun its first stage
    let began = tokio::time::timeout(std::time::Duration::from_secs(5), first).await.ok().and_then(Result::ok);
    let runs = board.runs.lock().unwrap();
    let state = runs.get(&id).ok_or_else(|| format!("Run {id} not found"))?;
    let run = runs.summary(began.as_ref().unwrap_or(state));
    let ticket = ticket.summary(runs.newest_for_ticket(&path).as_ref());
    Ok(json!({ "run": run, "ticket": ticket }))
}

/// The ticket and its workflow, when a run can start for it
fn prepare(board: &Board, query: &str) -> Result<(Ticket, Plan, Shape), String> {
    only_pi(board)?;
    let top = Path::new(&board.repo);
    let mut tickets = backlog::load(top, false)?;
    let at = backlog::find(&tickets, query)?;
    let ticket = tickets.swap_remove(at);
    let run = board.runs.lock().unwrap().newest_for_ticket(&ticket.path);
    if let Some(why) = ticket.start_blocker(run.as_ref()) {
        return Err(why);
    }
    let name = ticket.workflow.clone().unwrap_or(TICKET_WORKFLOW.into());
    let about = |why: String| format!("Ticket {}: {why}", ticket.number);
    let found = run_workflow::find(top, &name).map_err(about)?;
    let (workflow, errors, _) = checked(&found, top).map_err(about)?;
    // as agent-fab refuses it: with the first error that check finds
    if let Some(error) = errors.first() {
        return Err(about(format!("workflow {} is invalid: {error}", found.name)));
    }
    let workflow = workflow.ok_or_else(|| about(format!("workflow {name} cannot be read")))?;
    let plan = Plan::new(found, &ticket.path, None).map_err(about)?;
    Ok((ticket, plan, Shape::of(workflow)))
}

/// A short id, as agent-fab makes it: three random bytes
/// This daemon runs its tickets with pi alone so far
fn only_pi(board: &Board) -> Result<(), String> {
    if board.agent != "pi" {
        let agent = &board.agent;
        return Err(format!("This daemon runs only pi so far, not {agent}; serve --agent pi runs its tickets with pi"));
    }
    Ok(())
}

/// A workflow as the daemon loads it for a run, with the update hung on, and the errors that check finds in it,
/// then the warnings (loadRunWorkflow in agent-fab's src/workflow/load.ts). Those of this program are checked by
/// its tests, and the files they name are in it, where check would look for them beside them
type Checked = (Option<crate::workflow::Workflow>, Vec<String>, Vec<String>);

fn checked(found: &run_workflow::Workflow, repo: &Path) -> Result<Checked, String> {
    let mut loaded = crate::workflow::load(&found.text, &found.path(), &[])?;
    let bundled = found.source == run_workflow::Source::Bundled;
    let errors: Vec<String> =
        loaded.diagnostics.iter().filter(|d| d.error && !bundled).map(|d| d.message.clone()).collect();
    let mut warnings: Vec<String> = loaded.diagnostics.iter().filter(|d| !d.error).map(|d| d.message.clone()).collect();
    if let (Some(workflow), true) = (&mut loaded.workflow, errors.is_empty()) {
        let (file, update) = crate::workflow::update_of(repo);
        warnings.extend(crate::workflow::attach_update(workflow, &file, update).into_iter().map(|d| d.message));
    }
    Ok((loaded.workflow, errors, warnings))
}

/// The board's directories, and git's exclude of them, as ensureBoardDirs in agent-fab's manager.ts
fn board_dirs(board: &Board) -> Result<(), String> {
    for dir in ["runs", "sessions"] {
        let dir = board.board_dir.join(dir);
        std::fs::create_dir_all(&dir).map_err(|why| node::file_error(&why, "mkdir", &dir))?;
    }
    super::exclude(&board.repo, board.worktrees.as_deref());
    Ok(())
}

fn short_id() -> String {
    let mut bytes = [0u8; 3];
    if std::fs::File::open("/dev/urandom").and_then(|mut f| std::io::Read::read_exact(&mut f, &mut bytes)).is_err() {
        let seed = std::hash::BuildHasher::hash_one(&std::hash::RandomState::new(), now_ms().to_bits());
        bytes.copy_from_slice(&seed.to_le_bytes()[..3]);
    }
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The run, made and started: its worktree, its state on the board and its runner. Gives its id, and what
/// tells when its first stage began
fn make(
    board: &Arc<Board>,
    ticket: &Ticket,
    plan: Plan,
    shape: Shape,
) -> Result<(String, tokio::sync::oneshot::Receiver<Map<String, Value>>), String> {
    let top = Path::new(&board.repo);
    let board_dir = top.join(".board");
    board_dirs(board)?;
    let id = short_id();
    let branch = format!("run/{id}");
    if git(top, &["rev-parse", "--verify", "HEAD"]).is_err() {
        return Err("The repo has no commit yet; please create an initial commit first".into());
    }
    let base = git(top, &["rev-parse", "--abbrev-ref", "HEAD"])?.trim().to_string();
    if base == "HEAD" {
        return Err("The repo is in detached HEAD state; please check out a branch".into());
    }
    let parent = match board.worktrees.as_deref().filter(|dir| !dir.is_empty()) {
        Some(dir) => {
            let dir = node::resolve(top, dir);
            if dir.exists() && !dir.is_dir() {
                return Err(format!("The worktree directory is a file, not a directory: {}", dir.display()));
            }
            std::fs::create_dir_all(&dir).map_err(|why| node::file_error(&why, "mkdir", &dir))?;
            dir
        }
        None => top.parent().map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from("/")),
    };
    // before the run is there, so that nothing is left of it when this fails
    let sessions = board_dir.join("sessions").join(&id);
    std::fs::create_dir_all(&sessions).map_err(|why| node::file_error(&why, "mkdir", &sessions))?;
    let name = top.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let worktree =
        Worktree::create(top, &parent.join(format!("{name}-run-{id}")), &branch, &base).inspect_err(|_| {
            let _ = std::fs::remove_dir(&sessions);
        })?;
    let worktree_path = worktree.path.to_string_lossy().into_owned();
    let title = format!("{}: {}", ticket.number, ticket.title);
    // a file of the repo, or bundled: for one of the program
    let workflow_path = plan.file().to_string_lossy().into_owned();
    let new = New {
        id: &id,
        title: &title,
        workflow_path: &workflow_path,
        workflow_name: &plan.name,
        repo: &board.repo,
        repo_name: &name,
        worktree: &worktree_path,
        branch: &branch,
        base: &base,
        ticket: &ticket.path,
        goal: &plan.goal,
        now: now_ms(),
    };
    let mut state = live::created(&new);
    board.runs.lock().unwrap().put(state.clone());
    board.save(&id);
    live::prepared(&mut state, plan.budget_ms(), now_ms());
    board.runs.lock().unwrap().put(state);
    board.touched(&id);

    let given = Given {
        id: id.clone(),
        title,
        ticket: ticket.path.clone(),
        base,
        worktree,
        sessions: sessions.clone(),
        dir: sessions,
        pi: board.pi.clone(),
        before: None,
    };
    let began = launch(board, &id, plan, shape, given);
    Ok((id, began))
}
/// Starts a run in the daemon and follows it to its end; what comes is the run as its first stage began
fn launch(
    board: &Arc<Board>,
    id: &str,
    plan: Plan,
    shape: Shape,
    given: Given,
) -> tokio::sync::oneshot::Receiver<Map<String, Value>> {
    // a run that goes on has its stages already
    let stages = given.before.as_ref().map_or(0, |before| before.journal.stages.len());
    let (first, began) = tokio::sync::oneshot::channel();
    let follower = Arc::new(Follower {
        board: Arc::downgrade(board),
        id: id.to_string(),
        shape,
        first: Mutex::new(Some(first)),
        worktree: given.worktree.path.clone(),
        base: given.base.clone(),
        stages: Mutex::new(stages),
        kept: stages,
    });
    let following = follower.clone();
    let (run, driving) = in_daemon(plan, given, follower);
    board.active.lock().unwrap().insert(id.to_string(), run);
    let ending = board.clone();
    let ended_id = id.to_string();
    let task = tokio::runtime::Handle::current().spawn(async move {
        let ended = driving.await;
        ending.active.lock().unwrap().remove(&ended_id);
        if ending.shutting_down.load(std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        let (status, error) = match &ended {
            Ok(ended) => (ended.status, ended.error.clone()),
            Err(why) => ("failed", Some(why.clone())),
        };
        // what the board notes of an ended run, its diff and where a merge would stand, is there as soon as
        // its end: agent-fab notes it a moment later
        let (worktree, base, branch) = (following.worktree.clone(), following.base.clone(), format!("run/{ended_id}"));
        let repo = PathBuf::from(&ending.repo);
        let looked = tokio::task::spawn_blocking(move || {
            let base_status = (status == "succeeded").then(|| base_status(&repo, &base, &branch)).flatten();
            (diff_stat(&worktree, &base), base_status)
        });
        let (diff, base_status) = looked.await.unwrap_or_default();
        // checked as it ended, as agent-fab checks it right after
        let now = now_ms();
        if let Some(state) = ending.runs.lock().unwrap().get_mut(&ended_id) {
            if let Ok(ended) = &ended {
                live::follow(state, &ended.journal, &following.shape, following.kept, None, now);
            }
            live::ended(state, status, error.as_deref(), now);
            if let Some(diff) = diff {
                state.insert("diff".into(), diff);
            }
            if let Some((behind, conflicts)) = base_status {
                let checked = node::number_value(now);
                state.insert(
                    "baseStatus".into(),
                    json!({ "behind": behind, "conflicts": conflicts, "checkedAt": checked }),
                );
            }
        }
        ending.save(&ended_id);
        ending.touched(&ended_id);
    });
    let mut tasks = board.tasks.lock().unwrap();
    tasks.retain(|task| !task.is_finished());
    tasks.push(task);
    began
}

/// Follows a run of this daemon: its state on the board, as it goes
struct Follower {
    board: Weak<Board>,
    id: String,
    shape: Shape,
    /// For the answer to the start: the run as its first stage began
    first: Mutex<Option<tokio::sync::oneshot::Sender<Map<String, Value>>>>,
    worktree: PathBuf,
    base: String,
    /// The stages it has seen; agent-fab looks at the diff when there is a new one
    stages: Mutex<usize>,
    /// Those it had before it went on where it stopped
    kept: usize,
}

/// What the worktree changed against its base, committed or not, as git diff --shortstat counts it
fn diff_stat(worktree: &Path, base: &str) -> Option<Value> {
    let merge_base = git(worktree, &["merge-base", base, "HEAD"]).ok()?;
    let said = git(worktree, &["diff", "--shortstat", merge_base.trim()]).ok()?;
    let count = |what: &str| {
        let at = said.find(what)?;
        said[..at].trim_end().rsplit(' ').next()?.parse::<u64>().ok()
    };
    let files = count(" file").unwrap_or(0);
    Some(
        json!({ "files": files, "added": count(" insertion").unwrap_or(0), "removed": count(" deletion").unwrap_or(0) }),
    )
}

/// Whether a run lacks commits of its base, asked from git now: needsUpdate in agent-fab's manager.ts. The board
/// has the answer as the run's baseStatus, too; null when it lacks none, or has versions or no worktree
pub fn needs_update(board: &Board, id: &str) -> Result<Value, String> {
    let (base, branch) = {
        let runs = board.runs.lock().unwrap();
        let Some(state) = runs.get(id) else { return Ok(Value::Null) };
        let versions = state.get("versions").and_then(Value::as_array).is_some_and(|v| !v.is_empty());
        let worktree = node::js_string(state.get("worktree"));
        if versions || worktree.is_empty() || !Path::new(&worktree).exists() {
            return Ok(Value::Null);
        }
        (node::js_string(state.get("baseBranch")), node::js_string(state.get("branch")))
    };
    let started = now_ms();
    let (behind, conflicts) = base_status(Path::new(&board.repo), &base, &branch)
        .ok_or_else(|| format!("Whether {base} moved could not be checked"))?;
    if let Some(state) = board.runs.lock().unwrap().get_mut(id) {
        let checked = node::number_value(started);
        state.insert("baseStatus".into(), json!({ "behind": behind, "conflicts": conflicts, "checkedAt": checked }));
    }
    board.touched(id);
    Ok(if behind > 0 { json!({ "behind": behind, "conflicts": conflicts }) } else { Value::Null })
}

/// How many commits of its base a branch lacks, and the files that would conflict in a merge now
fn base_status(repo: &Path, base: &str, branch: &str) -> Option<(u64, Vec<String>)> {
    let behind = git(repo, &["rev-list", "--count", &format!("{branch}..{base}")]).ok()?.trim().parse().unwrap_or(0);
    if behind == 0 {
        return Some((0, vec![]));
    }
    let args = ["merge-tree", "--write-tree", "--name-only", "--no-messages", base, branch];
    let out = std::process::Command::new("git").args(args).current_dir(repo).output().ok()?;
    match out.status.code() {
        Some(0) => Some((behind, vec![])),
        Some(1) => {
            let said = String::from_utf8_lossy(&out.stdout);
            Some((behind, said.trim().lines().skip(1).filter(|l| !l.is_empty()).map(String::from).collect()))
        }
        _ => None,
    }
}

impl Watcher for Follower {
    fn changed(&self, journal: &Journal, asking: Option<(&Value, usize)>) {
        let Some(board) = self.board.upgrade() else { return };
        if board.shutting_down.load(std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        let new_stage = {
            let mut seen = self.stages.lock().unwrap();
            std::mem::replace(&mut *seen, journal.stages.len()) != journal.stages.len()
        };
        // git, while the run waits for it: the other tasks of the daemon go to other threads meanwhile
        let diff = new_stage.then(|| block_in_place(|| diff_stat(&self.worktree, &self.base))).flatten();
        if let Some(state) = board.runs.lock().unwrap().get_mut(&self.id) {
            live::follow(state, journal, &self.shape, self.kept, asking, now_ms());
            // agent-fab looks at the diff while it goes on, so that its answer has none
            if let Some(first) = self.first.lock().unwrap().take() {
                let _ = first.send(state.clone());
            }
            if let Some(diff) = diff {
                state.insert("diff".into(), diff);
            }
        }
        board.touched(&self.id);
    }

    fn route(
        &self,
        node: &str,
        status: &str,
        label: Option<&str>,
        next: &[String],
        context: &Map<String, Value>,
    ) -> Option<(String, Option<String>)> {
        let selection = select_next(&self.shape.workflow, node, status, label, next, context);
        Some((selection.reason, selection.next))
    }
}

/// Why a run cannot go on where it stopped, as resumeBlocker in agent-fab's manager.ts says it
pub fn resume_blocker(repo: &Path, state: Option<&Map<String, Value>>) -> Option<String> {
    let Some(state) = state else { return Some("Run not found".into()) };
    let text = |key: &str| node::js_string(state.get(key));
    if !matches!(state.get("status").and_then(Value::as_str), Some("interrupted" | "cancelled")) {
        return Some("Only interrupted or cancelled runs can be resumed".into());
    }
    if !node::truthy(state.get("currentNode")) {
        return Some("The run has not reached a node yet".into());
    }
    if !Path::new(&text("worktree")).exists() {
        return Some(format!("The worktree {} no longer exists", text("worktree")));
    }
    // one of this program is in it
    if run_workflow::at(&text("workflowPath")).is_none() {
        return Some(format!("The workflow file {} no longer exists", text("workflowPath")));
    }
    // stopped in a delivery or an update of agent-fab's, which this program does not run yet
    if within(state, "internal.delivery_node") {
        let why = "the delivery is not in agent-fab-rs yet";
        return Some(format!("The run stopped in its delivery as PR/MR, which cannot continue: {why}"));
    }
    // in the update, it needs the update's file to go on
    if within(state, "internal.update_node") {
        let house = state.get("context").and_then(|c| c.get("internal.update_node")).and_then(Value::as_str);
        let loaded = run_workflow::at(&text("workflowPath")).and_then(|found| checked(&found, repo).ok());
        let now = loaded.and_then(|(workflow, _, _)| workflow?.update);
        if now.as_deref() != house {
            return Some(format!(
                "The run stopped in its update with {}, which cannot continue: lib/update.dot is missing or changed; \
                 use u to start the update again",
                text("baseBranch")
            ));
        }
    }
    None
}

/// Whether the run stands in the part of the workflow that the node in this context key houses: inDelivery and
/// inUpdate in agent-fab's state.ts
fn within(state: &Map<String, Value>, key: &str) -> bool {
    let house = state.get("context").and_then(|c| c.get(key)).and_then(Value::as_str);
    let node = state.get("currentNode").and_then(Value::as_str);
    match (house, node) {
        (Some(house), Some(node)) => node == house || node.strip_prefix(house).is_some_and(|r| r.starts_with('/')),
        _ => false,
    }
}

/// What a run that goes on needs, once it is known that it can
struct Resuming {
    plan: Plan,
    shape: Shape,
    before: Before,
    worktree: Worktree,
    ticket: String,
}

/// Goes on with a run that stopped, at the node it stopped in, with the workflow as it is now: resume in
/// agent-fab's manager.ts. The answer is null, as the run goes on in the daemon
pub async fn resume(board: Arc<Board>, id: String) -> Result<Value, String> {
    let resuming = {
        let (board, id) = (board.clone(), id.clone());
        tokio::task::spawn_blocking(move || prepare_resume(&board, &id)).await.map_err(|e| e.to_string())?
    }?;
    // as a start does: one at a time for a ticket, and none once the daemon stops
    let ticket = resuming.ticket.clone();
    if !board.starting.lock().unwrap().insert(ticket.clone()) {
        return Err(format!("A run for ticket {ticket} is already being started"));
    }
    let resumed = go_on(&board, &id, resuming);
    board.starting.lock().unwrap().remove(&ticket);
    resumed.map(|()| Value::Null)
}

fn go_on(board: &Arc<Board>, id: &str, resuming: Resuming) -> Result<(), String> {
    if board.shutting_down.load(std::sync::atomic::Ordering::SeqCst) {
        return Err("The daemon is stopping".into());
    }
    let Resuming { plan, shape, before, worktree, ticket } = resuming;
    let (title, base, resumes) = {
        let mut runs = board.runs.lock().unwrap();
        // it may have changed meanwhile
        if let Some(why) = resume_blocker(Path::new(&board.repo), runs.get(id)) {
            return Err(why);
        }
        let state = runs.get_mut(id).ok_or("Run not found")?;
        live::resumed(state, plan.budget_ms(), now_ms());
        let text = |key: &str| node::js_string(state.get(key));
        (text("title"), text("baseBranch"), text("resumes"))
    };
    board.save(id);
    board.touched(id);
    let sessions = board.board_dir.join("sessions").join(id);
    let given = Given {
        id: id.to_string(),
        title,
        ticket,
        base,
        worktree,
        // Petri's history of the run as it goes on: one of its own, as the one before ended
        dir: sessions.join(format!("resume-{resumes}")),
        sessions,
        pi: board.pi.clone(),
        before: Some(before),
    };
    drop(launch(board, id, plan, shape, given));
    Ok(())
}

fn prepare_resume(board: &Board, id: &str) -> Result<Resuming, String> {
    let state = board.runs.lock().unwrap().get(id).cloned();
    let repo = Path::new(&board.repo);
    if let Some(why) = resume_blocker(repo, state.as_ref()) {
        return Err(why);
    }
    let state = state.unwrap_or_default();
    let text = |key: &str| node::js_string(state.get(key));
    only_pi(board)?;
    let found = run_workflow::at(&text("workflowPath")).ok_or("The workflow file no longer exists")?;
    // as agent-fab loads it again: the run goes on with the workflow as it is now
    let (workflow, errors, _) = checked(&found, repo)?;
    let workflow = workflow.filter(|_| errors.is_empty());
    let workflow = workflow.ok_or_else(|| format!("Invalid workflow: {}", errors.join("; ")))?;
    let shape = Shape::of(workflow);
    let before = live::before(&state, &shape);
    if !shape.workflow.nodes.contains_key(&before.at) {
        return Err(format!("Cannot resume: node \"{}\" no longer exists in the workflow", before.at));
    }
    let start = shape.workflow.nodes.values().find(|n| n.kind == "start").ok_or("Workflow has no start node")?;
    // the session the node goes on with, as the edge that led there says it
    let history = state.get("history").and_then(Value::as_array).cloned().unwrap_or_default();
    let came = history.iter().rev().find(|s| s.get("next").and_then(Value::as_str) == Some(&before.at));
    let from = came.and_then(|s| s.get("nodeId")).and_then(Value::as_str);
    let edge = shape.workflow.edges.iter().find(|e| Some(e.from.as_str()) == from && e.to == before.at);
    let attrs = ["fidelity", "thread_id"]
        .into_iter()
        .filter_map(|key| Some((key.to_string(), crate::workflow::text(&edge?.attrs, key)?)))
        .collect();
    // at the start, the start runs again
    let at = (before.at != start.id).then(|| before.at.clone());
    let inputs = state.get("inputs").and_then(Value::as_object).cloned().unwrap_or_default();
    let ticket = inputs.get("ticket").and_then(Value::as_str).unwrap_or_default();
    let resume = Resume {
        start: start.id.clone(),
        at,
        attrs,
        goal: text("goal"),
        inputs: inputs.iter().map(|(key, value)| (key.clone(), value.clone())).collect(),
    };
    // in the update: with it hung on, as the run had it
    let plan = match shape.workflow.update.clone().filter(|_| within(&state, "internal.update_node")) {
        Some(house) => {
            let context = state.get("context").and_then(Value::as_object).cloned().unwrap_or_default();
            let attach =
                run_workflow::Attach { workflow: &shape.workflow, house: &house, inputs: &inputs, context: &context };
            Plan::housing(found, ticket, &resume, &attach)?
        }
        None => Plan::new(found, ticket, Some(&resume))?,
    };
    let worktree = Worktree::open(Path::new(&text("worktree")))?;
    board_dirs(board)?;
    Ok(Resuming { plan, shape, before, worktree, ticket: ticket.to_string() })
}

/// The run's workflow with the update hung on, when it can be brought up to date with its base; else why not, as
/// checkUpdate in agent-fab's manager.ts says it
fn check_update(board: &Board, id: &str) -> Result<(Map<String, Value>, run_workflow::Workflow, Shape), String> {
    let state = board.runs.lock().unwrap().get(id).cloned().ok_or("Run not found")?;
    let text = |key: &str| node::js_string(state.get(key));
    let status = text("status");
    if status == "running" || status == "waiting" {
        return Err("The run is still active".into());
    }
    let pr = state.get("context").and_then(|c| c.get("pr_url")).and_then(Value::as_str);
    if pr.is_some_and(|url| !crate::workflow::trim(url).is_empty()) {
        return Err("The run was delivered as a pull/merge request; update it there".into());
    }
    if state.get("versions").and_then(Value::as_array).is_some_and(|versions| !versions.is_empty()) {
        return Err("Runs with versions merge their last version; updating would mix later work into it".into());
    }
    let retry =
        status == "failed" && (within(&state, "internal.update_node") || within(&state, "internal.delivery_node"));
    if status != "succeeded" && !retry {
        return Err("Only successfully finished runs can be updated (or a failed update tried again)".into());
    }
    if !Path::new(&text("worktree")).exists() {
        return Err(format!("The worktree {} no longer exists", text("worktree")));
    }
    let found = run_workflow::at(&text("workflowPath"))
        .ok_or_else(|| format!("The workflow file {} no longer exists", text("workflowPath")))?;
    let (workflow, errors, warnings) = checked(&found, Path::new(&board.repo))?;
    let workflow =
        workflow.filter(|_| errors.is_empty()).ok_or_else(|| format!("Invalid workflow: {}", errors.join("; ")))?;
    if workflow.update.is_none() {
        let unavailable = crate::workflow::UPDATE_UNAVAILABLE;
        let note = warnings.into_iter().find(|w| w.starts_with(unavailable));
        return Err(note.unwrap_or_else(|| format!("{unavailable}: lib/update.dot not found")));
    }
    Ok((state, found, Shape::of(workflow)))
}

/// Why a run cannot be brought up to date with its base: updateBlocker in agent-fab's manager.ts
pub fn update_blocker(board: &Board, id: &str) -> Option<String> {
    check_update(board, id).err()
}

/// Brings a finished run up to date with its base: the update that is hung on its workflow runs in its worktree,
/// as update in agent-fab's manager.ts. The answer is null, as the run goes on in the daemon
pub async fn update(board: Arc<Board>, id: String) -> Result<Value, String> {
    // one update of a run at a time, from its check on: a second must not abort the merge of the first, as
    // agent-fab, which does it all at once, answers it. Its ticket, too, so that no start or resume of it goes
    // meanwhile
    let ticket = {
        let runs = board.runs.lock().unwrap();
        let inputs = runs.get(&id).and_then(|state| state.get("inputs"));
        inputs.and_then(|inputs| inputs.get("ticket")).and_then(Value::as_str).map(String::from)
    };
    let keys: Vec<String> = [Some(format!("update:{id}")), ticket].into_iter().flatten().collect();
    {
        let mut starting = board.starting.lock().unwrap();
        if keys.iter().any(|key| starting.contains(key)) {
            return Err("The run is still active".into());
        }
        starting.extend(keys.iter().cloned());
    }
    let prepared = {
        let (board, id) = (board.clone(), id.clone());
        tokio::task::spawn_blocking(move || prepare_update(&board, &id)).await.map_err(|e| e.to_string())
    };
    let updated = prepared.and_then(|prepared| prepared.and_then(|prepared| go_into(&board, &id, prepared)));
    let mut starting = board.starting.lock().unwrap();
    for key in &keys {
        starting.remove(key);
    }
    updated.map(|()| Value::Null)
}

/// The update as the run goes into it, once it is known that it can
struct Updating {
    plan: Plan,
    shape: Shape,
    before: Before,
    worktree: Worktree,
    ticket: String,
    state: Map<String, Value>,
}

fn prepare_update(board: &Board, id: &str) -> Result<Updating, String> {
    let (mut state, found, shape) = check_update(board, id)?;
    only_pi(board)?;
    let text = |state: &Map<String, Value>, key: &str| node::js_string(state.get(key));
    let worktree = Worktree::open(Path::new(&text(&state, "worktree")))?;
    // a failed update left its merge going: the next one starts from the run's last commit
    if worktree.is_merging() {
        git(&worktree.path, &["merge", "--abort"])?;
    }
    let house = shape.workflow.update.clone().unwrap_or_default();
    let sub = shape.workflow.subflows.get(&house).cloned().ok_or("The update is not hung on")?;
    let start = shape.workflow.nodes.values().find(|n| n.kind == "start" && n.scope.is_none());
    let start = start.ok_or("Workflow has no start node")?.id.clone();
    let exit = shape.workflow.nodes.values().find(|n| n.kind == "exit" && n.scope.is_none());
    let exit = exit.map(|n| n.id.clone()).unwrap_or_default();
    live::housed(&mut state, &house, &exit, now_ms());
    let mut before = live::before(&state, &shape);
    before.at = sub.entry.clone();
    let inputs = state.get("inputs").and_then(Value::as_object).cloned().unwrap_or_default();
    let context = state.get("context").and_then(Value::as_object).cloned().unwrap_or_default();
    let ticket = inputs.get("ticket").and_then(Value::as_str).unwrap_or_default().to_string();
    let resume = Resume {
        start,
        at: Some(sub.entry.clone()),
        attrs: vec![],
        goal: text(&state, "goal"),
        inputs: inputs.iter().map(|(key, value)| (key.clone(), value.clone())).collect(),
    };
    let attach = run_workflow::Attach { workflow: &shape.workflow, house: &house, inputs: &inputs, context: &context };
    let plan = Plan::housing(found, &ticket, &resume, &attach)?;
    board_dirs(board)?;
    Ok(Updating { plan, shape, before, worktree, ticket, state })
}

fn go_into(board: &Arc<Board>, id: &str, updating: Updating) -> Result<(), String> {
    if board.shutting_down.load(std::sync::atomic::Ordering::SeqCst) {
        return Err("The daemon is stopping".into());
    }
    let Updating { plan, shape, before, worktree, ticket, state } = updating;
    let (title, base) = (node::js_string(state.get("title")), node::js_string(state.get("baseBranch")));
    {
        let mut runs = board.runs.lock().unwrap();
        // it may have changed meanwhile
        let now = runs.get(id).map(|s| node::js_string(s.get("status")));
        if matches!(now.as_deref(), Some("running" | "waiting")) {
            return Err("The run is still active".into());
        }
        runs.put(state);
    }
    board.save(id);
    board.touched(id);
    let sessions = board.board_dir.join("sessions").join(id);
    // the first number that no update had
    let n = (0..).find(|n| !sessions.join(format!("update-{n}")).exists()).unwrap_or_default();
    let given = Given {
        id: id.to_string(),
        title,
        ticket,
        base,
        worktree,
        // Petri's history of the update: one of its own
        dir: sessions.join(format!("update-{n}")),
        sessions,
        pi: board.pi.clone(),
        before: Some(before),
    };
    drop(launch(board, id, plan, shape, given));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn does_not_go_on_in_a_delivery_or_a_changed_update() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("w.dot");
        std::fs::write(&file, "digraph W {}").unwrap();
        let state = |node: &str, key: &str| {
            let state = json!({
                "status": "interrupted",
                "currentNode": node,
                "worktree": dir.path(),
                "workflowPath": file,
                "baseBranch": "main",
                "context": { key: "deliver" },
            });
            state.as_object().unwrap().clone()
        };
        let why = |node: &str, key: &str| resume_blocker(dir.path(), Some(&state(node, key)));
        assert_eq!(why("implement", "internal.delivery_node"), None);
        assert_eq!(why("deliverer", "internal.delivery_node"), None);
        assert!(why("deliver/push", "internal.delivery_node").unwrap().starts_with("The run stopped in its delivery"));
        // the workflow cannot be read: no update is hung on, not the one the run went into
        assert!(why("deliver", "internal.update_node").unwrap().starts_with("The run stopped in its update with main"));
    }
}
