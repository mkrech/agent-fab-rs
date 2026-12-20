//! What acts on a run, a pass of the autopilot or the backlog: agent-fab merge, discard, answer and the
//! others. Each first works out what it would do and asks the person; nothing happens unless they agree,
//! in the terminal or with --yes.

use std::io::{IsTerminal, Write};
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::client::{Client, Error, TIMEOUT};
use crate::diff::Size;
use crate::passes::Pass;
use crate::repo::connect;
use crate::start::no_autopilot;
use crate::{JSON_FORMAT, Outcome, exit, pretty};

/// A merge can take a while
const ACT_TIMEOUT: Duration = Duration::from_secs(5 * 60);
/// The push and the request may take the 5 minutes that the daemon gives them
const DELIVER_TIMEOUT: Duration = Duration::from_secs(6 * 60);
const CREATE_TIMEOUT: Duration = Duration::from_secs(15);

pub enum Action {
    Merge { run: String },
    Deliver { run: String },
    Discard { run: String, delivered: bool },
    Cancel { run: String },
    Update { run: String },
    Resume { run: String },
    Answer { run: String, option: Option<String>, text: Option<String>, question: Option<String> },
    Steer { run: String, message: String, follow_up: bool },
    New(NewTicket),
    Pass { action: PassAction, pass: Option<String> },
}

pub struct NewTicket {
    pub title: String,
    pub what: Option<String>,
    pub criteria: Vec<String>,
    pub blocked_by: Vec<String>,
    pub workflow: Option<String>,
    pub feature: Option<String>,
}

#[derive(Clone, Copy, PartialEq)]
pub enum PassAction {
    Stop,
    Resume,
    Merge,
    Deliver,
    Discard,
}

pub struct How {
    pub yes: bool,
    pub dry_run: bool,
    pub json: bool,
}

/// What comes of an action before anything happened
enum Step {
    /// There is nothing to ask, and why
    Refused(String),
    Ask(Question),
}

struct Question {
    title: &'static str,
    message: String,
    /// Does it, once the person agreed
    act: Box<dyn FnOnce(&mut Board) -> Result<Done, String>>,
}

/// What was done, in a sentence
struct Done {
    text: String,
    /// The one that was written
    ticket: Option<Value>,
}

/// Ask, then act
pub fn act(repo: &str, action: Action, how: &How) -> Result<Outcome, String> {
    let (client, info) = connect(repo)?;
    let mut board = Board { client, name: info.repo_name };
    let report = |done: bool, rest: Value| {
        let mut report = json!({ "format": JSON_FORMAT, "done": done });
        for (key, value) in rest.as_object().into_iter().flatten() {
            report[key] = value.clone();
        }
        if how.json { pretty(&report) } else { Ok(String::new()) }
    };
    let question = match prepare(&mut board, action).map_err(|e| for_shell(&e))? {
        Step::Ask(question) => question,
        Step::Refused(why) => {
            let why = for_shell(&why);
            let out = report(false, json!({ "result": why }))?;
            return Ok(Outcome { out, notes: vec![why], code: exit::FAILED });
        }
    };
    let title = question.title;
    let message = for_shell(&question.message);
    let terminal = std::io::stdin().is_terminal() && std::io::stderr().is_terminal();
    let asked = json!({ "title": title, "message": message });
    if how.yes || (!how.dry_run && terminal && agrees(&format!("{message}\n{title}"))) {
        let done = (question.act)(&mut board).map_err(|e| for_shell(&e))?;
        let text = for_shell(&done.text);
        let mut rest = json!({ "question": asked, "result": text });
        if let Some(ticket) = done.ticket {
            rest["ticket"] = ticket;
        }
        let out = report(true, rest)?;
        return Ok(Outcome::found(if how.json { out } else { text }));
    }
    let out = report(false, json!({ "question": asked }))?;
    if how.dry_run {
        return Ok(Outcome::found(if how.json { out } else { format!("{title}\n{message}") }));
    }
    let (note, code) = if terminal {
        ("Nothing done.".into(), exit::FAILED)
    } else {
        let why = "there is no terminal to ask in. --yes does it without asking.";
        (format!("{title}\n{message}\nNothing done: {why}"), exit::USAGE)
    };
    Ok(Outcome { out, notes: vec![note], code })
}

/// Asks the person in the terminal; only a clear yes is one
fn agrees(question: &str) -> bool {
    let mut stderr = std::io::stderr();
    if write!(stderr, "{question} [y/N] ").and_then(|()| stderr.flush()).is_err() {
        return false;
    }
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer).is_ok() && is_yes(&answer)
}

fn is_yes(answer: &str) -> bool {
    ["y", "yes", "j", "ja"].contains(&answer.trim().to_lowercase().as_str())
}

/// The daemon's texts are written for an agent: name the commands instead of the board tools
fn for_shell(text: &str) -> String {
    const TOOLS: [(&str, &str); 19] = [
        ("board_status", "status"),
        ("board_answer", "answer"),
        ("board_start_ticket", "start"),
        ("board_create_ticket", "new"),
        ("board_merge", "merge"),
        ("board_discard", "discard"),
        ("board_cancel", "cancel"),
        ("board_diff", "diff"),
        ("board_log", "log"),
        ("board_update", "update"),
        ("board_resume", "resume"),
        ("board_steer", "steer"),
        ("board_deliver", "deliver"),
        ("board_auto_start", "auto"),
        ("board_auto_stop", "auto-stop"),
        ("board_auto_resume", "auto-resume"),
        ("board_auto_merge", "auto-merge"),
        ("board_auto_deliver", "auto-deliver"),
        ("board_auto_discard", "auto-discard"),
    ];
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("board_") {
        let (before, tool) = rest.split_at(at);
        let end = tool.find(|c: char| !c.is_ascii_lowercase() && c != '_').unwrap_or(tool.len());
        let starts_a_word = !before.ends_with(|c: char| c.is_ascii_alphanumeric() || c == '_');
        out.push_str(before);
        match TOOLS.iter().find(|(name, _)| starts_a_word && *name == &tool[..end]) {
            Some((_, command)) => out.extend(["agent-fab ", command]),
            None => out.push_str(&tool[..end]),
        }
        rest = &tool[end..];
    }
    out + rest
}

// ---------------------------------------------------------------- The board

struct Board {
    client: Client,
    name: String,
}

#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
struct Run {
    id: String,
    title: String,
    status: String,
    node: Option<String>,
    question: Option<OpenQuestion>,
    diff: Option<Size>,
    pr_url: Option<String>,
    branch: Option<String>,
    base_branch: Option<String>,
    worktree: Option<String>,
    version: Option<String>,
}

#[derive(Deserialize, Clone)]
struct OpenQuestion {
    id: String,
    title: String,
}

/// How a run's base branch moved since it started
#[derive(Deserialize)]
struct Stale {
    behind: u64,
    conflicts: Vec<String>,
}

impl Board {
    fn request(&mut self, method: &str, params: Value, timeout: Duration) -> Result<Value, String> {
        self.client.request_with(method, params, timeout).map_err(|e| e.to_string())
    }

    /// What the board's own keys call; only a daemon serves it
    fn call(&mut self, name: &str, args: Value) -> Result<Value, String> {
        let params = json!({ "name": name, "args": args });
        self.request("call", params, ACT_TIMEOUT).map_err(|e| {
            if e.contains("only served by agent-fab serve") {
                format!(
                    "The board {} runs without a daemon (agent-fab --no-daemon): do this on the board itself",
                    self.name
                )
            } else {
                e
            }
        })
    }

    fn run(&mut self, id: &str) -> Result<Run, String> {
        let runs = self.request("list", Value::Null, TIMEOUT)?;
        let run = runs.as_array().into_iter().flatten().find(|r| r["id"] == id);
        understood(run.ok_or_else(|| format!("No run #{id} on board \"{}\"", self.name))?)
    }

    /// Why the board refuses an action on the run, e.g. mergeBlocker
    fn blocker(&mut self, name: &str, run: &Run) -> Result<Option<String>, String> {
        Ok(understood::<Option<String>>(&self.call(name, json!([run.id]))?)?.filter(|b| !b.is_empty()))
    }

    /// Asked from git now: the list of the runs only has the board's last check
    fn stale(&mut self, run: &Run) -> Result<Option<Stale>, String> {
        understood(&self.call("needsUpdate", json!([run.id]))?)
    }

    fn passes(&mut self) -> Result<Vec<Pass>, String> {
        match self.client.request("auto_list") {
            Ok(passes) => understood(&passes),
            // from before the autopilot
            Err(Error::Other(_)) => Ok(vec![]),
            Err(e) => Err(e.to_string()),
        }
    }
}

fn understood<T: for<'a> Deserialize<'a>>(value: &Value) -> Result<T, String> {
    T::deserialize(value).map_err(|e| format!("agent-fab's answer is not understood: {e}"))
}

impl Run {
    fn is_active(&self) -> bool {
        self.status == "running" || self.status == "waiting"
    }

    fn base(&self) -> String {
        self.base_branch.clone().unwrap_or("its base branch".into())
    }

    /// " (3 file(s), +40 −2)", or "" without a diff
    fn size(&self) -> String {
        self.diff.as_ref().map(|d| format!(" ({d})")).unwrap_or_default()
    }

    fn at_node(&self) -> String {
        with(" at ", &self.node)
    }
}

/// The text after a prefix, or nothing without it
fn with(prefix: &str, text: &Option<String>) -> String {
    text.as_ref().filter(|t| !t.is_empty()).map(|t| format!("{prefix}{t}")).unwrap_or_default()
}

// ---------------------------------------------------------------- The actions

fn prepare(board: &mut Board, action: Action) -> Result<Step, String> {
    match action {
        Action::Merge { run } => merge(board, &run),
        Action::Deliver { run } => deliver(board, &run),
        Action::Discard { run, delivered } => discard(board, &run, delivered),
        Action::Cancel { run } => cancel(board, &run),
        Action::Update { run } => update(board, &run),
        Action::Resume { run } => resume(board, &run),
        Action::Answer { run, option, text, question } => answer(board, &run, option, text, question),
        Action::Steer { run, message, follow_up } => steer(board, &run, message, follow_up),
        Action::New(ticket) => Ok(new_ticket(board, ticket)),
        Action::Pass { action, pass } => act_on_pass(board, action, pass),
    }
}

fn ask(
    title: &'static str,
    message: String,
    act: impl FnOnce(&mut Board) -> Result<String, String> + 'static,
) -> Step {
    Step::Ask(Question { title, message, act: Box::new(|board| Ok(Done { text: act(board)?, ticket: None })) })
}

fn merge(board: &mut Board, id: &str) -> Result<Step, String> {
    let run = board.run(id)?;
    let (title, base) = (run.title.clone(), run.base());
    if let Some(blocker) = board.blocker("mergeBlocker", &run)? {
        return Err(format!("Run #{id} cannot be merged: {blocker}"));
    }
    if let Some(stale) = board.stale(&run)? {
        let conflicts = match stale.conflicts.as_slice() {
            [] => String::new(),
            files => format!(", and they conflict with it in {}", files.join(", ")),
        };
        return Ok(Step::Refused(format!(
            "Run #{id} ({title}) is not merged: {base} has {} new commit(s) since it started{conflicts}. \
             Its checks and review did not see them: update it first (board_update, or u on the board; \
             checks and review run again), then merge.",
            stale.behind
        )));
    }
    let target = run.version.clone().or(run.branch.clone()).unwrap_or("the run's branch".into());
    // the diff is the worktree's against the base, not the version's
    let (size, what) = match run.version {
        Some(_) => (String::new(), "The last published version is merged; later, unpublished changes are not."),
        None => (run.size(), "Uncommitted changes in the worktree are committed first."),
    };
    let message = format!(
        "{}: #{id} {title}\nMerge {target} into {base} with --no-ff{size}.\n{what}\n\
         Then the worktree{} and the branch{} are removed.",
        board.name,
        with(" ", &run.worktree),
        with(" ", &run.branch),
    );
    Ok(ask("Merge run?", message, move |board| {
        let id = &run.id;
        board.call("merge", json!([id]))?;
        Ok(format!(
            "Merged {target} of #{id} ({title}) into {base} on {}; its worktree and branch are removed.",
            board.name
        ))
    }))
}

fn deliver(board: &mut Board, id: &str) -> Result<Step, String> {
    let run = board.run(id)?;
    if let Some(blocker) = board.blocker("deliverBlocker", &run)? {
        return Err(format!("Run #{id} cannot be delivered: {blocker}"));
    }
    let message = format!(
        "{}: #{id} {}{}\nPush {} to origin and open a pull/merge request against {}. agent-fab then waits for CI; \
         if it is red, an agent fixes it and pushes again. Needs gh or glab, logged in.",
        board.name,
        run.title,
        run.size(),
        run.branch.as_deref().unwrap_or("the run's branch"),
        run.base(),
    );
    Ok(ask("Open pull request?", message, move |board| {
        board.call("deliver", json!([run.id]))?;
        Ok(format!(
            "Delivering #{} ({}) on {}: pushing and opening the request. \
             board_status shows its link once it is open.",
            run.id, run.title, board.name
        ))
    }))
}

fn discard(board: &mut Board, id: &str, delivered: bool) -> Result<Step, String> {
    let run = board.run(id)?;
    if run.is_active() {
        return Err(format!("Run #{id} is still active ({}): cancel it first (board_cancel)", run.status));
    }
    let worktree = with(" ", &run.worktree);
    let branch = with(" ", &run.branch);
    let head = format!("{}: #{id} {} ({})", board.name, run.title, run.status);
    if delivered {
        let Some(url) = &run.pr_url else {
            return Err(format!("Run #{id} was not delivered as a pull/merge request: discard it instead"));
        };
        let message = format!(
            "{head}\nIts pull/merge request {url} was merged. Remove the worktree{worktree} and the local \
             branch{branch}? The request and the pushed branch stay as they are."
        );
        return Ok(ask("Finish delivered run?", message, move |board| {
            board.call("discard", json!([run.id, "delivered"]))?;
            let name = &board.name;
            Ok(format!("Finished #{} ({}) on {name}: its worktree and local branch are removed.", run.id, run.title))
        }));
    }
    // discarding a delivered run is allowed, but if its request was merged, finishing it says so
    let request = run.pr_url.as_ref().map(|url| {
        format!("\nIt was delivered as {url}: if that request was merged, finish the run as delivered instead.")
    });
    let message = format!(
        "{head}\nDelete the worktree{worktree} and the branch{branch} with their changes{}? \
         Nothing is merged. This cannot be undone.{}",
        run.size(),
        request.unwrap_or_default()
    );
    Ok(ask("Discard run?", message, move |board| {
        board.call("discard", json!([run.id, "discarded"]))?;
        let name = &board.name;
        Ok(format!("Discarded #{} ({}) on {name}: its worktree and branch are deleted.", run.id, run.title))
    }))
}

fn cancel(board: &mut Board, id: &str) -> Result<Step, String> {
    let run = board.run(id)?;
    if !run.is_active() {
        let status = &run.status;
        return Err(format!("Run #{id} is not active ({status}): only running or waiting runs can be cancelled"));
    }
    let message = format!(
        "{}: #{id} {} ({}{})\nStop its agent now. The worktree and its changes are kept: \
         resume it later (board_resume, or r on the board), or discard it.",
        board.name,
        run.title,
        run.status,
        run.at_node(),
    );
    Ok(ask("Cancel run?", message, move |board| {
        board.call("cancel", json!([run.id]))?;
        Ok(format!("Cancelled #{} ({}) on {}; its worktree is kept.", run.id, run.title, board.name))
    }))
}

fn update(board: &mut Board, id: &str) -> Result<Step, String> {
    let run = board.run(id)?;
    let base = run.base();
    if let Some(blocker) = board.blocker("updateBlocker", &run)? {
        return Err(format!("Run #{id} cannot be updated: {blocker}"));
    }
    let moved = match board.stale(&run) {
        Err(e) => format!("Whether {base} moved could not be checked ({e})."),
        Ok(None) => format!("{base} has no new commits for this run: the update only runs its checks and review again."),
        Ok(Some(Stale { behind, conflicts })) => {
            let conflicts = match conflicts.as_slice() {
                [] => String::new(),
                files => format!("; they conflict with it in {}, an agent resolves that", files.join(", ")),
            };
            format!("{base} has {behind} new commit(s) since this run started{conflicts}.")
        }
    };
    let message = format!(
        "{}: #{id} {}\n{moved}\nMerge {base} into {}, then run checks and review again. \
         The run goes back to Verify; merge it afterwards.",
        board.name,
        run.title,
        run.branch.as_deref().unwrap_or("the run's branch"),
    );
    Ok(ask("Update run?", message, move |board| {
        board.call("update", json!([run.id]))?;
        Ok(format!(
            "Updating #{} ({}) with {base} on {}: it runs checks and review again. \
             board_status shows where it stands; merge it with board_merge once it is done.",
            run.id, run.title, board.name
        ))
    }))
}

fn resume(board: &mut Board, id: &str) -> Result<Step, String> {
    let run = board.run(id)?;
    if let Some(blocker) = board.blocker("resumeBlocker", &run)? {
        return Err(format!("Run #{id} cannot be resumed: {blocker}"));
    }
    let at = run.at_node();
    let message = format!(
        "{}: #{id} {} ({})\nContinue it{at}, in its worktree{}. Its agent works again (and costs again); \
         the workflow file is read anew, so changes to it apply from here on.",
        board.name,
        run.title,
        run.status,
        with(" ", &run.worktree),
    );
    Ok(ask("Resume run?", message, move |board| {
        board.call("resume", json!([run.id]))?;
        Ok(format!("Resumed #{} ({}){at} on {}.", run.id, run.title, board.name))
    }))
}

fn answer(
    board: &mut Board,
    id: &str,
    option: Option<String>,
    text: Option<String>,
    only: Option<String>,
) -> Result<Step, String> {
    let run = board.run(id)?;
    let Some(question) = run.question else {
        return Err(format!("Run {id} has no open question (status: {})", run.status));
    };
    if only.is_some_and(|only| only != question.id) {
        return Err(format!("Run {id} has a newer question: {}", question.title));
    }
    let answer = [option.as_deref(), text.as_deref()].into_iter().flatten().collect::<Vec<_>>().join(" — ");
    let message = format!("{}: #{id} {}\n{}: {answer}", board.name, run.title, question.title);
    // the question that was shown: the run may have a newer one by the time the person agreed
    let mut params = json!({ "run": run.id, "question": question.id });
    for (key, value) in [("choice", option), ("text", text)] {
        if let Some(value) = value {
            params[key] = value.into();
        }
    }
    Ok(ask("Answer question?", message, move |board| {
        board.request("answer", params, TIMEOUT)?;
        Ok(format!("Answered \"{}\" of #{} ({}) on {}: {answer}", question.title, run.id, run.title, board.name))
    }))
}

fn steer(board: &mut Board, id: &str, text: String, follow_up: bool) -> Result<Step, String> {
    let run = board.run(id)?;
    if run.status != "running" {
        let waits = if run.status == "waiting" { "; it waits for an answer (board_answer)" } else { "" };
        return Err(format!("Run #{id} is not running ({}): only a running agent can be steered{waits}", run.status));
    }
    let nobody = format!(
        "Run #{id} has no agent working right now (it is between stages, or runs a command): try again in a moment"
    );
    match board.call("canSteer", json!([run.id])) {
        Ok(can) if can != true => return Err(nobody),
        // an older daemon does not know it: then steer itself says so
        Err(e) if !e.contains("Unknown board call") => return Err(e),
        _ => {}
    }
    let (title, how, mode, done) = if follow_up {
        let how = "Send it to the agent once it finished its current turn";
        ("Follow up run?", how, "followUp", "Queued a follow-up for")
    } else {
        ("Steer run?", "Send it to the agent now; it may change what it is doing", "steer", "Steered")
    };
    let message = format!("{}: #{id} {} (running{})\n{how}:\n{text}", board.name, run.title, run.at_node());
    Ok(ask(title, message, move |board| {
        if board.call("steer", json!([run.id, text, mode]))? != true {
            return Err(nobody);
        }
        Ok(format!("{done} #{} ({}) on {}.", run.id, run.title, board.name))
    }))
}

fn new_ticket(board: &Board, ticket: NewTicket) -> Step {
    let NewTicket { title, what, criteria, blocked_by, workflow, feature } = ticket;
    let blockers = if blocked_by.is_empty() { "None".into() } else { blocked_by.join(", ") };
    let mut lines = vec![format!("{}{}", board.name, with(" · feature ", &feature)), format!("Title: {title}")];
    lines.extend(what.as_ref().map(|w| format!("What to build: {w}")));
    lines.push(format!("Blocked by: {blockers}"));
    lines.extend(workflow.as_ref().map(|w| format!("Workflow: {w}")));
    lines.extend(criteria.iter().map(|c| format!("- [ ] {c}")));
    lines.extend([String::new(), "agent-fab writes the ticket and commits only that file.".into()]);

    let mut params = json!({ "title": title });
    for (key, value) in [("what", what), ("workflow", workflow), ("feature", feature)] {
        if let Some(value) = value {
            params[key] = value.into();
        }
    }
    for (key, values) in [("criteria", criteria), ("blockedBy", blocked_by)] {
        if !values.is_empty() {
            params[key] = values.into();
        }
    }
    let act = |board: &mut Board| {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Created {
            ticket: Value,
            committed: bool,
            not_committed_reason: Option<String>,
        }
        let created: Created = understood(&board.request("create_ticket", params, CREATE_TIMEOUT)?)?;
        let ticket = created.ticket;
        let text = |key: &str| ticket[key].as_str().unwrap_or("?");
        let state = match ticket["startBlocker"].as_str() {
            Some(blocker) => format!("cannot start yet: {blocker}"),
            None => "ready to start".into(),
        };
        let commit = match created.not_committed_reason {
            _ if created.committed => "committed".into(),
            why => format!("not committed: {}", why.as_deref().unwrap_or("it does not say why")),
        };
        let text = format!(
            "Created ticket {} ({}) on {}: {}, {commit}; {state}.",
            text("id"),
            text("title"),
            board.name,
            text("path")
        );
        Ok(Done { text, ticket: Some(ticket) })
    };
    Step::Ask(Question { title: "Create ticket?", message: lines.join("\n"), act: Box::new(act) })
}

fn act_on_pass(board: &mut Board, action: PassAction, id: Option<String>) -> Result<Step, String> {
    let pass = find_pass(board, action, id)?;
    let Pass { id, feature, branch, from, .. } = &pass;
    let merged: Vec<String> =
        pass.tickets.iter().filter(|t| t.result == "merged").map(|t| format!("\n  {} {}", t.number, t.title)).collect();
    let (count, tickets) = (merged.len(), merged.concat());
    let (method, title, text) = match action {
        PassAction::Stop => (
            "auto_stop",
            "Stop autopilot?",
            format!("Stop pass {id} ({feature}); its active run is cancelled and stays on the board. It can be resumed."),
        ),
        PassAction::Resume => {
            let after = with(" after run #", &pass.current);
            let text =
                format!("Resume pass {id} ({feature}) on {branch}: it continues with the next ready ticket{after}.");
            ("auto_resume", "Resume autopilot?", text)
        }
        PassAction::Merge => (
            "auto_merge",
            "Merge autopilot branch?",
            format!("Merge {branch} into {from} with --no-ff, then delete {branch}. Its tickets:{tickets}"),
        ),
        PassAction::Deliver => (
            "auto_deliver",
            "Deliver autopilot branch as PR?",
            format!(
                "Push {branch} to origin and open a pull/merge request into {from}, then delete the local branch. \
                 Its tickets:{tickets}"
            ),
        ),
        PassAction::Discard => {
            let tickets = if count > 0 { tickets } else { "\n  (none merged)".into() };
            let text = format!("Delete {branch}; nothing is merged, and these tickets stay open:{tickets}");
            ("auto_discard", "Discard autopilot branch?", text)
        }
    };
    let timeout = if action == PassAction::Deliver { DELIVER_TIMEOUT } else { ACT_TIMEOUT };
    Ok(ask(title, format!("{}: {text}", board.name), move |board| {
        let after = board.client.request_with(method, json!({ "pass": pass.id }), timeout).map_err(no_autopilot)?;
        let (name, Pass { branch, from, .. }) = (&board.name, &pass);
        Ok(match action {
            PassAction::Merge => format!("Merged {branch} ({count} ticket(s)) into {from} on {name} and deleted the branch."),
            PassAction::Discard => format!("Deleted {branch} on {name}; nothing was merged."),
            PassAction::Deliver => {
                let url = after["prUrl"].as_str().unwrap_or("a pull/merge request");
                format!("Delivered {branch} ({count} ticket(s)) on {name} as {url}; merge it there.")
            }
            PassAction::Stop | PassAction::Resume => {
                let after: Pass = understood(&after)?;
                format!("Pass {} ({}) is {}{}.", after.id, after.feature, after.status, with(": ", &after.reason))
            }
        })
    }))
}

/// The pass that is named, or the only open one that the action applies to
fn find_pass(board: &mut Board, action: PassAction, id: Option<String>) -> Result<Pass, String> {
    let what = match action {
        PassAction::Stop => "running",
        PassAction::Resume => "halted, stopped or interrupted",
        _ => "finished or halted",
    };
    let applies = |pass: &Pass| match action {
        PassAction::Stop => pass.status == "running",
        PassAction::Resume => ["halted", "stopped", "interrupted"].contains(&pass.status.as_str()),
        _ => pass.status != "running",
    };
    let mut passes = board.passes()?;
    let name = &board.name;
    if let Some(id) = id {
        let pass = passes.into_iter().find(|p| p.id == id);
        return pass.ok_or_else(|| format!("No autopilot pass {id} on board \"{name}\""));
    }
    passes.retain(|p| p.closed.is_none() && applies(p));
    match passes.len() {
        0 => Err(format!("No {what} autopilot pass on board \"{name}\"")),
        1 => Ok(passes.remove(0)),
        _ => {
            let passes: Vec<String> = passes.iter().map(|p| format!("{} ({}, {name})", p.id, p.feature)).collect();
            Err(format!("Several {what} passes: {}. Name one.", passes.join(", ")))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_the_commands_instead_of_the_tools() {
        let cases = [
            ("update it (board_update, or u)", "update it (agent-fab update, or u)"),
            ("board_auto_stop board_start_ticket.", "agent-fab auto-stop agent-fab start."),
            ("board_create_ticket", "agent-fab new"),
            ("my_board_merge board_merge_x board_ Board_merge ü", "my_board_merge board_merge_x board_ Board_merge ü"),
            ("", ""),
        ];
        for (text, expected) in cases {
            assert_eq!(for_shell(text), expected);
        }
    }

    #[test]
    fn takes_only_a_clear_yes() {
        for yes in ["y\n", " YES \n", "j", "Ja\r\n"] {
            assert!(is_yes(yes), "{yes:?}");
        }
        for no in ["", "\n", "n\n", "yy\n", "no\n", "yes please\n"] {
            assert!(!is_yes(no), "{no:?}");
        }
    }
}
