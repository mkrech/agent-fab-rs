//! What acts on a run, a pass of the autopilot or the backlog: agent-fab merge, discard, answer and the
//! others. Each first works out what it would do and asks the person; nothing happens unless they agree,
//! in the terminal or with --yes.

use std::io::{IsTerminal, Write};
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::client::{Client, Error, TIMEOUT};
use crate::passes::Pass;
use crate::repo::{Repo, connect};
use crate::runs::{Run, with};
use crate::start::no_autopilot;
use crate::{JSON_FORMAT, Outcome, exit, pretty};

/// A merge can take a while
const ACT_TIMEOUT: Duration = Duration::from_secs(5 * 60);
/// The push and the request may take the 5 minutes that the daemon gives them
const DELIVER_TIMEOUT: Duration = Duration::from_secs(6 * 60);
const CREATE_TIMEOUT: Duration = Duration::from_secs(15);

pub enum Action {
    Run { run: String, action: RunAction },
    New(NewTicket),
    Pass { action: PassAction, pass: Option<String> },
}

pub enum RunAction {
    Merge,
    Deliver,
    Discard { delivered: bool },
    Cancel,
    Update,
    Resume,
    Answer { option: Option<String>, text: Option<String>, question: Option<String> },
    Steer { message: String, follow_up: bool },
}

pub struct NewTicket {
    pub title: String,
    pub what: Option<String>,
    pub criteria: Option<Vec<String>>,
    pub blocked_by: Option<Vec<String>>,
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
pub enum Step {
    /// There is nothing to ask, and why
    Refused(String),
    Ask(Question),
}

pub struct Question {
    pub title: &'static str,
    pub message: String,
    /// Tells which question it is where the text does not: a gate with the same words may come round
    /// again, and the stage of a run moves on while the person reads. For the plugins
    pub about: Option<String>,
    /// What to tell an agent after a no
    pub declined: String,
    /// Does it, once the person agreed
    pub act: Act,
}

type Act = Box<dyn FnOnce(&mut Board) -> Result<Done, String>>;

/// What was done, in a sentence
pub struct Done {
    pub text: String,
    /// The one that was written
    pub ticket: Option<Value>,
}

impl Question {
    pub fn new(
        title: &'static str,
        message: String,
        declined: String,
        act: impl FnOnce(&mut Board) -> Result<String, String> + 'static,
    ) -> Question {
        let act = Box::new(|board: &mut Board| Ok(Done { text: act(board)?, ticket: None }));
        Question { title, message, about: None, declined, act }
    }
}

/// Ask, then act
pub fn act(repo: &Repo, action: Action, how: &How) -> Result<Outcome, String> {
    let (client, info) = connect(repo)?;
    let board = Board { client, name: info.repo_name, started: None, can_ask: true };
    let report = |done: bool, rest: Value| {
        let mut report = json!({ "format": JSON_FORMAT, "done": done });
        for (key, value) in rest.as_object().into_iter().flatten() {
            report[key] = value.clone();
        }
        if how.json { pretty(&report) } else { Ok(String::new()) }
    };
    let (mut board, step) = prepare(board, action).map_err(|e| for_shell(&e))?;
    let question = match step {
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

/// The board tools, and the commands that do the same
pub const TOOLS: [(&str, &str); 19] = [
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

/// The daemon's texts are written for an agent: name the commands instead of the board tools
fn for_shell(text: &str) -> String {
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
    (out + rest).replace(" Ask the user which one and pass it as pass.", " Name one.")
}

// ---------------------------------------------------------------- The board

pub struct Board {
    pub client: Client,
    pub name: String,
    /// The repo whose daemon was started for this
    pub started: Option<String>,
    /// Somebody can be asked
    pub can_ask: bool,
}

/// How a run's base branch moved since it started
#[derive(Deserialize)]
struct Stale {
    behind: u64,
    conflicts: Vec<String>,
}

impl Board {
    pub fn request(&mut self, method: &str, params: Value, timeout: Duration) -> Result<Value, String> {
        self.client.request_with(method, params, timeout).map_err(|e| e.to_string())
    }

    /// What the board's own keys call; only a daemon serves it
    pub fn call(&mut self, name: &str, args: Value) -> Result<Value, String> {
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

    pub fn may_ask(&self, what: &str) -> Result<(), String> {
        if self.can_ask {
            return Ok(());
        }
        Err(format!("{what} needs the user's confirmation, and this session cannot ask"))
    }

    pub fn started_note(&self) -> String {
        let note = |repo| format!(" (started the agent-fab daemon for {repo} first)");
        self.started.as_ref().map(note).unwrap_or_default()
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

    /// Fails when the board does not answer; agent-fab would say that there is no such pass
    pub fn passes(&mut self) -> Result<Vec<Pass>, String> {
        match self.client.request("auto_list") {
            Ok(passes) => understood(&passes),
            // from before the autopilot
            Err(Error::Other(_)) => Ok(vec![]),
            Err(e) => Err(e.to_string()),
        }
    }
}

pub fn understood<T: for<'a> Deserialize<'a>>(value: &Value) -> Result<T, String> {
    T::deserialize(value).map_err(|e| format!("agent-fab's answer is not understood: {e}"))
}

// ---------------------------------------------------------------- The actions

fn prepare(mut board: Board, action: Action) -> Result<(Board, Step), String> {
    let step = match action {
        Action::Run { run, action } => {
            let run = board.run(&run)?;
            on_run(&mut board, run, action)?
        }
        Action::New(ticket) => Step::Ask(new_ticket(&board, ticket)?),
        Action::Pass { action, pass } => {
            let passes = board.passes()?;
            let on = format!("board \"{}\"", board.name);
            let (board, pass) = find_pass(vec![(board, passes)], action, pass.as_deref(), &on)?;
            let question = on_pass(&board, action, pass)?;
            return Ok((board, Step::Ask(question)));
        }
    };
    Ok((board, step))
}

pub fn on_run(board: &mut Board, run: Run, action: RunAction) -> Result<Step, String> {
    let question = match action {
        RunAction::Merge => return merge(board, run),
        RunAction::Deliver => deliver(board, run),
        RunAction::Discard { delivered } => discard(board, run, delivered),
        RunAction::Cancel => cancel(board, run),
        RunAction::Update => update(board, run),
        RunAction::Resume => resume(board, run),
        RunAction::Answer { option, text, question } => answer(board, run, option, text, question),
        RunAction::Steer { message, follow_up } => steer(board, run, message, follow_up),
    };
    question.map(Step::Ask)
}

fn merge(board: &mut Board, run: Run) -> Result<Step, String> {
    let id = &run.id;
    let (title, base) = (run.title.clone(), run.base_name());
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
    board.may_ask("Merging a run")?;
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
    let declined = format!("The user declined to merge #{id}.");
    Ok(Step::Ask(Question::new("Merge run?", message, declined, move |board| {
        let id = &run.id;
        board.call("merge", json!([id]))?;
        Ok(format!(
            "Merged {target} of #{id} ({title}) into {base} on {}; its worktree and branch are removed.",
            board.name
        ))
    })))
}

fn deliver(board: &mut Board, run: Run) -> Result<Question, String> {
    let id = &run.id;
    if let Some(blocker) = board.blocker("deliverBlocker", &run)? {
        return Err(format!("Run #{id} cannot be delivered: {blocker}"));
    }
    board.may_ask("Delivering a run")?;
    let message = format!(
        "{}: #{id} {}{}\nPush {} to origin and open a pull/merge request against {}. agent-fab then waits for CI; \
         if it is red, an agent fixes it and pushes again. Needs gh or glab, logged in.",
        board.name,
        run.title,
        run.size(),
        run.branch.as_deref().unwrap_or("the run's branch"),
        run.base_name(),
    );
    let declined = format!("The user declined to deliver #{id}.");
    Ok(Question::new("Open pull request?", message, declined, move |board| {
        board.call("deliver", json!([run.id]))?;
        Ok(format!(
            "Delivering #{} ({}) on {}: pushing and opening the request. \
             board_status shows its link once it is open.",
            run.id, run.title, board.name
        ))
    }))
}

fn discard(board: &mut Board, run: Run, delivered: bool) -> Result<Question, String> {
    let id = &run.id;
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
        board.may_ask("Discarding a run")?;
        let message = format!(
            "{head}\nIts pull/merge request {url} was merged. Remove the worktree{worktree} and the local \
             branch{branch}? The request and the pushed branch stay as they are."
        );
        let declined = format!("The user declined to finish #{id}.");
        return Ok(Question::new("Finish delivered run?", message, declined, move |board| {
            board.call("discard", json!([run.id, "delivered"]))?;
            let name = &board.name;
            Ok(format!("Finished #{} ({}) on {name}: its worktree and local branch are removed.", run.id, run.title))
        }));
    }
    board.may_ask("Discarding a run")?;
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
    let declined = format!("The user declined to discard #{id}.");
    Ok(Question::new("Discard run?", message, declined, move |board| {
        board.call("discard", json!([run.id, "discarded"]))?;
        let name = &board.name;
        Ok(format!("Discarded #{} ({}) on {name}: its worktree and branch are deleted.", run.id, run.title))
    }))
}

fn cancel(board: &mut Board, run: Run) -> Result<Question, String> {
    let id = &run.id;
    if !run.is_active() {
        let status = &run.status;
        return Err(format!("Run #{id} is not active ({status}): only running or waiting runs can be cancelled"));
    }
    board.may_ask("Cancelling a run")?;
    let message = format!(
        "{}: #{id} {} ({}{})\nStop its agent now. The worktree and its changes are kept: \
         resume it later (board_resume, or r on the board), or discard it.",
        board.name,
        run.title,
        run.status,
        run.at_node(),
    );
    let (about, declined) = (Some(id.clone()), format!("The user declined to cancel #{id}."));
    let question = Question::new("Cancel run?", message, declined, move |board| {
        board.call("cancel", json!([run.id]))?;
        Ok(format!("Cancelled #{} ({}) on {}; its worktree is kept.", run.id, run.title, board.name))
    });
    Ok(Question { about, ..question })
}

fn update(board: &mut Board, run: Run) -> Result<Question, String> {
    let id = &run.id;
    let base = run.base_name();
    if let Some(blocker) = board.blocker("updateBlocker", &run)? {
        return Err(format!("Run #{id} cannot be updated: {blocker}"));
    }
    board.may_ask("Updating a run")?;
    let moved = match board.stale(&run) {
        Err(e) => format!("Whether {base} moved could not be checked ({e})."),
        Ok(None) => {
            format!("{base} has no new commits for this run: the update only runs its checks and review again.")
        }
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
    let declined = format!("The user declined to update #{id}.");
    Ok(Question::new("Update run?", message, declined, move |board| {
        board.call("update", json!([run.id]))?;
        Ok(format!(
            "Updating #{} ({}) with {base} on {}: it runs checks and review again. \
             board_status shows where it stands; merge it with board_merge once it is done.",
            run.id, run.title, board.name
        ))
    }))
}

fn resume(board: &mut Board, run: Run) -> Result<Question, String> {
    let id = &run.id;
    if let Some(blocker) = board.blocker("resumeBlocker", &run)? {
        return Err(format!("Run #{id} cannot be resumed: {blocker}"));
    }
    board.may_ask("Resuming a run")?;
    let at = run.at_node();
    let message = format!(
        "{}: #{id} {} ({})\nContinue it{at}, in its worktree{}. Its agent works again (and costs again); \
         the workflow file is read anew, so changes to it apply from here on.",
        board.name,
        run.title,
        run.status,
        with(" ", &run.worktree),
    );
    let declined = format!("The user declined to resume #{id}.");
    Ok(Question::new("Resume run?", message, declined, move |board| {
        board.call("resume", json!([run.id]))?;
        Ok(format!("Resumed #{} ({}){at} on {}.", run.id, run.title, board.name))
    }))
}

fn answer(
    board: &mut Board,
    run: Run,
    option: Option<String>,
    text: Option<String>,
    only: Option<String>,
) -> Result<Question, String> {
    let id = &run.id;
    let Some(question) = run.question else {
        return Err(format!("Run {id} has no open question (status: {})", run.status));
    };
    if only.is_some_and(|only| only != question.id) {
        return Err(format!("Run {id} has a newer question: {}", question.title));
    }
    board.may_ask("Answering a question")?;
    let answer = [option.as_deref(), text.as_deref()].into_iter().flatten().collect::<Vec<_>>().join(" — ");
    let message = format!("{}: #{id} {}\n{}: {answer}", board.name, run.title, question.title);
    // the question that was shown: the run may have a newer one by the time the person agreed
    let mut params = json!({ "run": run.id, "question": question.id });
    for (key, value) in [("choice", option), ("text", text)] {
        if let Some(value) = value {
            params[key] = value.into();
        }
    }
    let declined = format!("The user declined to answer \"{}\" of #{id}.", question.title);
    let about = Some(question.id);
    let question = Question::new("Answer question?", message, declined, move |board| {
        board.request("answer", params, TIMEOUT)?;
        Ok(format!("Answered \"{}\" of #{} ({}) on {}: {answer}", question.title, run.id, run.title, board.name))
    });
    Ok(Question { about, ..question })
}

fn steer(board: &mut Board, run: Run, text: String, follow_up: bool) -> Result<Question, String> {
    let id = &run.id;
    if run.status != "running" {
        let waits = if run.status == "waiting" { "; it waits for an answer (board_answer)" } else { "" };
        return Err(format!("Run #{id} is not running ({}): only a running agent can be steered{waits}", run.status));
    }
    board.may_ask("Steering a run")?;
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
    let (about, declined) = (format!("{id} {text}"), format!("The user declined to send the message to #{id}."));
    let question = Question::new(title, message, declined, move |board| {
        if board.call("steer", json!([run.id, text, mode]))? != true {
            return Err(nobody);
        }
        Ok(format!("{done} #{} ({}) on {}.", run.id, run.title, board.name))
    });
    Ok(Question { about: Some(about), ..question })
}

pub fn new_ticket(board: &Board, ticket: NewTicket) -> Result<Question, String> {
    board.may_ask("Creating a ticket")?;
    let NewTicket { title, what, criteria, blocked_by, workflow, feature } = ticket;
    let blockers = blocked_by.as_ref().filter(|b| !b.is_empty()).map_or("None".into(), |b| b.join(", "));
    let mut lines = vec![format!("{}{}", board.name, with(" · feature ", &feature)), format!("Title: {title}")];
    lines.extend(what.as_ref().map(|w| format!("What to build: {w}")));
    lines.push(format!("Blocked by: {blockers}"));
    lines.extend(workflow.as_ref().map(|w| format!("Workflow: {w}")));
    lines.extend(criteria.iter().flatten().map(|c| format!("- [ ] {c}")));
    lines.extend([String::new(), "agent-fab writes the ticket and commits only that file.".into()]);

    let declined = format!("The user declined to create the ticket \"{title}\".");
    let mut params = json!({ "title": title });
    for (key, value) in [("what", what), ("workflow", workflow), ("feature", feature)] {
        if let Some(value) = value {
            params[key] = value.into();
        }
    }
    for (key, values) in [("criteria", criteria), ("blockedBy", blocked_by)] {
        if let Some(values) = values {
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
            "Created ticket {} ({}) on {}{}: {}, {commit}; {state}.",
            text("id"),
            text("title"),
            board.name,
            board.started_note(),
            text("path")
        );
        Ok(Done { text, ticket: Some(ticket) })
    };
    let message = lines.join("\n");
    Ok(Question { title: "Create ticket?", message, about: None, declined, act: Box::new(act) })
}

pub fn on_pass(board: &Board, action: PassAction, pass: Pass) -> Result<Question, String> {
    board.may_ask("Acting on an autopilot pass")?;
    let Pass { id, feature, branch, from, .. } = &pass;
    let merged: Vec<String> =
        pass.tickets.iter().filter(|t| t.result == "merged").map(|t| format!("\n  {} {}", t.number, t.title)).collect();
    let (count, tickets) = (merged.len(), merged.concat());
    let (method, title, text) = match action {
        PassAction::Stop => (
            "auto_stop",
            "Stop autopilot?",
            format!(
                "Stop pass {id} ({feature}); its active run is cancelled and stays on the board. It can be resumed."
            ),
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
    let declined = format!("The user declined: pass {id} is unchanged.");
    Ok(Question::new(title, format!("{}: {text}", board.name), declined, move |board| {
        let after = board.client.request_with(method, json!({ "pass": pass.id }), timeout).map_err(no_autopilot)?;
        let (name, Pass { branch, from, .. }) = (&board.name, &pass);
        Ok(match action {
            PassAction::Merge => {
                format!("Merged {branch} ({count} ticket(s)) into {from} on {name} and deleted the branch.")
            }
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

/// The pass that is named, or the only open one that the action applies to; on says which boards these are
pub fn find_pass(
    passes: Vec<(Board, Vec<Pass>)>,
    action: PassAction,
    id: Option<&str>,
    on: &str,
) -> Result<(Board, Pass), String> {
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
    let is_it = |pass: &Pass| match id {
        Some(id) => pass.id == id,
        None => pass.closed.is_none() && applies(pass),
    };
    let mut boards = Vec::new();
    let mut hits = Vec::new();
    for (at, (board, passes)) in passes.into_iter().enumerate() {
        boards.push(board);
        hits.extend(passes.into_iter().filter(is_it).map(|pass| (at, pass)));
    }
    if hits.len() == 1 {
        let (at, pass) = hits.remove(0);
        return Ok((boards.swap_remove(at), pass));
    }
    Err(match id {
        Some(id) if hits.is_empty() => format!("No autopilot pass {id} on {on}"),
        Some(id) => format!("Pass {id} exists on several boards; pass board"),
        None if hits.is_empty() => format!("No {what} autopilot pass on {on}"),
        None => {
            let name = |(at, p): &(usize, Pass)| format!("{} ({}, {})", p.id, p.feature, boards[*at].name);
            let passes = hits.iter().map(name).collect::<Vec<_>>().join(", ");
            format!("Several {what} passes: {passes}. Ask the user which one and pass it as pass.")
        }
    })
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
    fn knows_every_tool_there_is() {
        // from agent-fab itself
        let recorded = include_str!("../tests/fixtures/tools.tsv").lines().map(|l| l.split_once('\t').unwrap());
        assert_eq!(recorded.collect::<Vec<_>>(), TOOLS);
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
