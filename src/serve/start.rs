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
use crate::run::{Given, Plan, Watcher, in_daemon};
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
    if board.agent != "pi" {
        let agent = &board.agent;
        return Err(format!("This daemon runs only pi so far, not {agent}; serve --agent pi runs its tickets with pi"));
    }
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
    let loaded = crate::workflow::load(&found.text, &found.path(), &[]).map_err(about)?;
    // as agent-fab refuses it: with the first error that check finds. Those of this program are checked by its
    // tests, and the files they name are in it, where check would look for them beside them
    let bundled = found.source == run_workflow::Source::Bundled;
    if let Some(error) = loaded.diagnostics.iter().find(|d| d.error && !bundled) {
        return Err(about(format!("workflow {} is invalid: {}", found.name, error.message)));
    }
    let workflow = loaded.workflow.ok_or_else(|| about(format!("workflow {name} cannot be read")))?;
    let plan = Plan::new(found, &ticket.path).map_err(about)?;
    Ok((ticket, plan, Shape::of(workflow)))
}

/// A short id, as agent-fab makes it: three random bytes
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
    for dir in ["runs", "sessions"] {
        let dir = board_dir.join(dir);
        std::fs::create_dir_all(&dir).map_err(|why| node::file_error(&why, "mkdir", &dir))?;
    }
    super::exclude(&board.repo, board.worktrees.as_deref());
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

    let (first, began) = tokio::sync::oneshot::channel();
    let follower = Arc::new(Follower {
        board: Arc::downgrade(board),
        id: id.clone(),
        shape,
        first: Mutex::new(Some(first)),
        worktree: PathBuf::from(&worktree_path),
        base: base.clone(),
        stages: Mutex::new(0),
    });
    let following = follower.clone();
    let given = Given {
        id: id.clone(),
        title,
        ticket: ticket.path.clone(),
        base,
        worktree,
        sessions: sessions.clone(),
        dir: sessions,
        pi: board.pi.clone(),
    };
    let (run, driving) = in_daemon(plan, given, follower);
    board.active.lock().unwrap().insert(id.clone(), run);
    let ending = board.clone();
    let ended_id = id.clone();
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
                live::follow(state, &ended.journal, &following.shape, now);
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
    Ok((id, began))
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
    fn changed(&self, journal: &Journal) {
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
            live::follow(state, journal, &self.shape, now_ms());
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
