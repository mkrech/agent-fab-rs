//! agent-fab tool <name>: one call of a board tool, for the plugins of pi and opencode, as
//! src/control/tool-call.ts and board-tools.ts in agent-fab have it. JSON on stdin, one JSON object on
//! stdout.
//!
//! What changes something takes two calls, because the plugin asks the person: the first gives the
//! question and does nothing, the second brings it back as agreed. Only exactly that is done; if it is
//! another question by then, that one comes back instead.

use std::io::Read;

use serde::Deserialize;
use serde_json::{Number, Value, json};

use crate::act::{Board, Done, NewTicket, PassAction, Question, RunAction, Step, TOOLS};
use crate::act::{find_pass, new_ticket, on_pass, on_run, understood};
use crate::boards::{board_labels, board_query, fab_env, matches_board, socket_dir};
use crate::client::{Client, Error, TIMEOUT, parse};
use crate::passes::{Pass, pass_lines, plan_lines};
use crate::repo::{DaemonOptions, NOT_FOR_RUNS, Repo, start_daemon, started_by_fab, starts_daemons};
use crate::runs::{Run, cut, run_lines};
use crate::start::{START_TIMEOUT, no_autopilot, preview};
use crate::status::{Found, each, find_boards, shown_passes};
use crate::tickets::{self, Ticket};
use crate::{Outcome, choices, column_title, exit, filled, log, repo_root};

/// Counts up when a plugin from before could not read the answer, or its call would mean something else
const TOOL_FORMAT: u32 = 1;

/// The longest diff for a model, in UTF-16 units; the rest is cut with a note
const MAX_DIFF: usize = 20_000;

const NO_BOARD: &str =
    "No agent-fab is running. Start one in another terminal: agent-fab <repo> (or agent-fab --demo).";

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Input {
    params: Value,
    /// Where the agent runs: the daemon of its repo is started when needed
    cwd: Option<String>,
    /// Somebody can be asked; without it, what needs a yes is refused
    can_ask: bool,
    /// The question the person said yes to
    agreed: Option<Agreed>,
}

#[derive(Deserialize)]
struct Agreed {
    title: String,
    message: String,
    about: Option<String>,
}

/// Of all the tools; plugin-shared/board-tools.ts in agent-fab describes them to the model
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Params {
    board: Option<String>,
    run: Option<String>,
    ticket: Option<String>,
    /// For people (/board), not a parameter the model knows
    compact: bool,
    choice: Option<String>,
    text: Option<String>,
    /// From the plugins' own dialogs, which know which one was answered; not one the model knows, either
    question: Option<String>,
    r#as: Option<String>,
    mode: Option<String>,
    stat: bool,
    stages: Option<f64>,
    title: Option<String>,
    what: Option<String>,
    criteria: Option<Vec<String>>,
    blocked_by: Option<Vec<String>>,
    workflow: Option<String>,
    feature: Option<String>,
    max_tickets: Option<Number>,
    hours: Option<Number>,
    tickets: Option<Vec<String>>,
    pass: Option<String>,
}

/// What a call comes to
enum Answer {
    Text(String),
    /// Ask this first
    Ask(Question),
}

pub fn tool(names: &[String], daemon: DaemonOptions) -> Result<Outcome, String> {
    let mut input = Vec::new();
    let read = std::io::stdin().read_to_end(&mut input).map_err(|e| format!("The call cannot be read: {e}"));
    let mut notes = Vec::new();
    let answer = read.and_then(|_| call(names, &input, daemon, &mut notes));
    let code = if answer.is_ok() { exit::OK } else { exit::FAILED };

    let mut output = json!({ "format": TOOL_FORMAT });
    if !notes.is_empty() {
        output["notes"] = notes.into();
    }
    match answer {
        Ok(Answer::Text(text)) => output["result"] = text.into(),
        Ok(Answer::Ask(Question { title, message, about, declined, .. })) => {
            output["question"] = json!({ "title": title, "message": message });
            if let Some(about) = about {
                output["question"]["about"] = about.into();
            }
            output["declined"] = declined.into();
        }
        Err(message) => output["error"] = message.into(),
    }
    Ok(Outcome { code, ..Outcome::found(output.to_string()) })
}

fn call(names: &[String], input: &[u8], daemon: DaemonOptions, notes: &mut Vec<String>) -> Result<Answer, String> {
    let [name] = names else {
        return Err("tool takes the name of one board tool, and its call as JSON on stdin".into());
    };
    if started_by_fab() {
        return Err(NOT_FOR_RUNS.into());
    }
    let input = match input.trim_ascii() {
        b"" => Input::default(),
        json => {
            let json = parse(json).ok_or("The call is not JSON")?;
            Input::deserialize(json).map_err(|e| format!("The call is not understood: {e}"))?
        }
    };
    let Input { params, cwd, can_ask, agreed } = input;
    let params = match params {
        Value::Null => Params::default(),
        params => {
            Params::deserialize(params).map_err(|e| format!("The parameters of {name} are not understood: {e}"))?
        }
    };
    let boards = Boards { query: filled(params.board.clone()), cwd, can_ask, daemon, notes };
    let (mut board, step) = match run_tool(name, params, boards)? {
        Call::Text(text) => return Ok(Answer::Text(text)),
        Call::Step(board, step) => (board, step),
    };
    match step {
        Step::Refused(why) => Ok(Answer::Text(why)),
        Step::Ask(question) if is_agreed(&question, agreed.as_ref()) => {
            let Done { text, .. } = (question.act)(&mut board)?;
            Ok(Answer::Text(text))
        }
        Step::Ask(question) => Ok(Answer::Ask(question)),
    }
}

/// Whether the person said yes to this question: told by about where it has one, else by its text
fn is_agreed(question: &Question, agreed: Option<&Agreed>) -> bool {
    agreed.is_some_and(|agreed| {
        question.title == agreed.title
            && question.about.as_ref().unwrap_or(&question.message) == agreed.about.as_ref().unwrap_or(&agreed.message)
    })
}

/// The boards that run, or why there is none to use
type Running = Result<Vec<Labelled>, String>;

/// What a tool gives: a text, or what it would do and on which board
#[expect(clippy::large_enum_variant, reason = "there is one for each call of the program")]
enum Call {
    Text(String),
    Step(Board, Step),
}

fn run_tool(name: &str, params: Params, mut boards: Boards) -> Result<Call, String> {
    let need = |value: Option<String>, what: &str| filled(value).ok_or_else(|| format!("{name} needs {what}"));
    match name {
        "board_status" => {
            return match filled(params.ticket) {
                Some(ticket) => ticket_text(&mut boards, &ticket),
                None => overview(&mut boards, filled(params.run.as_deref().map(id)).as_deref(), params.compact),
            }
            .map(Call::Text);
        }
        "board_start_ticket" => return start_ticket(&mut boards, &need(params.ticket, "ticket")?),
        "board_create_ticket" => {
            let ticket = NewTicket {
                title: need(params.title, "title")?,
                what: filled(params.what),
                criteria: params.criteria,
                blocked_by: params.blocked_by,
                workflow: filled(params.workflow),
                feature: filled(params.feature),
            };
            let board = boards.for_new_ticket()?;
            let question = new_ticket(&board, ticket)?;
            return Ok(Call::Step(board, Step::Ask(question)));
        }
        "board_auto_start" => {
            let mut call = json!({ "feature": need(params.feature, "feature")? });
            for (key, number) in [("maxTickets", params.max_tickets), ("hours", params.hours)] {
                if let Some(number) = number {
                    call[key] = number.into();
                }
            }
            if let Some(tickets) = params.tickets {
                call["tickets"] = tickets.into();
            }
            return start_pass(&mut boards, call);
        }
        "board_auto_stop" => return act_on_pass(&boards, PassAction::Stop, params.pass),
        "board_auto_resume" => return act_on_pass(&boards, PassAction::Resume, params.pass),
        "board_auto_merge" => return act_on_pass(&boards, PassAction::Merge, params.pass),
        "board_auto_deliver" => return act_on_pass(&boards, PassAction::Deliver, params.pass),
        "board_auto_discard" => return act_on_pass(&boards, PassAction::Discard, params.pass),
        "board_diff" => {
            let (board, run) = boards.find_run(&need(params.run, "run")?)?;
            return diff(board, &run, params.stat).map(Call::Text);
        }
        "board_log" => {
            let (board, run) = boards.find_run(&need(params.run, "run")?)?;
            let stages = params.stages.unwrap_or(30.0).max(1.0) as usize;
            return run_log(board, &run, stages).map(Call::Text);
        }
        _ if TOOLS.iter().any(|(tool, _)| *tool == name) => {}
        _ => return Err(format!("Unknown board tool: {name}")),
    }
    let (mut board, run) = boards.find_run(&need(params.run, "run")?)?;
    let action = match name {
        "board_merge" => RunAction::Merge,
        "board_deliver" => RunAction::Deliver,
        "board_cancel" => RunAction::Cancel,
        "board_update" => RunAction::Update,
        "board_resume" => RunAction::Resume,
        "board_discard" => RunAction::Discard {
            delivered: match params.r#as.as_deref() {
                None | Some("discarded") => false,
                Some("delivered") => true,
                Some(other) => return Err(format!("as is \"discarded\" or \"delivered\", not \"{other}\"")),
            },
        },
        "board_answer" => RunAction::Answer {
            option: filled(params.choice),
            text: filled(params.text),
            question: filled(params.question),
        },
        "board_steer" => {
            let follow_up = match params.mode.as_deref() {
                None | Some("steer") => false,
                Some("followUp") => true,
                Some(other) => return Err(format!("mode is \"steer\" or \"followUp\", not \"{other}\"")),
            };
            let message = params.text.unwrap_or_default().trim().to_string();
            if message.is_empty() {
                return Err("board_steer needs the text to send".into());
            }
            RunAction::Steer { message, follow_up }
        }
        _ => return Err(format!("Unknown board tool: {name}")),
    };
    let step = on_run(&mut board, run, action)?;
    Ok(Call::Step(board, step))
}

/// As the board writes it, too: #a3d7d8
fn id(text: &str) -> String {
    text.strip_prefix('#').unwrap_or(text).into()
}

// ---------------------------------------------------------------- The boards

/// The boards that run, as a call may use them
struct Boards<'a> {
    /// Only the ones it names
    query: Option<String>,
    cwd: Option<String>,
    can_ask: bool,
    daemon: DaemonOptions,
    /// For the person
    notes: &'a mut Vec<String>,
}

/// A running board with the name it is shown by
struct Labelled {
    found: Found,
    label: String,
}

impl Labelled {
    fn connect(&self) -> Result<Client, Error> {
        Client::connect(&self.found.path)
    }
}

impl Boards<'_> {
    /// "board "app"", or all of them
    fn named(&self) -> String {
        self.query.as_ref().map_or("the running boards".into(), |query| format!("board \"{query}\""))
    }

    fn open(&self, board: &Labelled, client: Client, started: Option<String>) -> Board {
        Board { client, name: board.label.clone(), started, can_ask: self.can_ask }
    }

    /// Those that run, or why there is none to use
    fn running(&self) -> Running {
        self.label(find_boards(&socket_dir()?))
    }

    /// The same, but starts the daemon of the agent's repo first when none runs there; gives that repo, too
    fn running_here(&mut self) -> Result<(Running, Option<String>), String> {
        let dir = socket_dir()?;
        let mut found = find_boards(&dir);
        let started = self.start_here(&found)?;
        if started.is_some() {
            found = find_boards(&dir);
        }
        Ok((self.label(found), started))
    }

    /// Only for a repo that is set up for agent-fab, and not when another board is asked for
    fn start_here(&mut self, found: &[Found]) -> Result<Option<String>, String> {
        let wanted = starts_daemons() && fab_env("AUTOSTART").is_none_or(|on| on != "0");
        let Some(cwd) = self.cwd.as_ref().filter(|_| wanted) else { return Ok(None) };
        let Ok(repo) = repo_root(Some(cwd.into())) else { return Ok(None) };
        if !std::path::Path::new(&repo).join(".board").exists() || found.iter().any(|b| b.info.repo == repo) {
            return Ok(None);
        }
        let name = repo.rsplit('/').next().unwrap_or_default();
        if self.query.as_ref().is_some_and(|query| !matches_board(&repo, name, name, query)) {
            return Ok(None);
        }
        let repo = Repo { path: repo, daemon: std::mem::take(&mut self.daemon) };
        start_daemon(&repo)?;
        self.notes.push(format!("agent-fab: started the daemon for {}", repo.path));
        Ok(Some(repo.path))
    }

    fn label(&self, found: Vec<Found>) -> Result<Vec<Labelled>, String> {
        if found.is_empty() {
            return Err(NO_BOARD.into());
        }
        let labels = board_labels(found.iter().map(|b| &b.info));
        let mut boards: Vec<Labelled> = found
            .into_iter()
            .map(|found| {
                let label = labels.get(&found.info.repo).unwrap_or(&found.info.repo_name).clone();
                Labelled { found, label }
            })
            .collect();
        let Some(query) = &self.query else { return Ok(boards) };
        let all = boards.iter().map(|b| b.label.as_str()).collect::<Vec<_>>().join(", ");
        let none = format!("No running agent-fab matches \"{query}\". Running: {all}");
        // an exact name wins: "demo" means the board named demo, not also "demo 2"
        let exact = |board: &Labelled| board.label.to_lowercase() == board_query(query);
        if boards.iter().any(exact) {
            boards.retain(exact);
        } else {
            boards.retain(|b| matches_board(&b.found.info.repo, &b.found.info.repo_name, &b.label, query));
        }
        if boards.is_empty() { Err(none) } else { Ok(boards) }
    }

    /// The board that has the run. Ids are random for each board, so two with the same are rare but possible
    fn find_run(&self, run: &str) -> Result<(Board, Run), String> {
        let run = id(run);
        let hits = look(self.running()?, |client| {
            let runs = client.request("list").ok()?;
            runs.as_array()?.iter().find(|r| r["id"] == run).cloned()
        });
        let title = |run: &Value| run["title"].as_str().unwrap_or("?").to_string();
        let (board, client, found) =
            only_one(hits, &format!("Run #{run}"), title, || format!("No run #{run} on {}", self.named()))?;
        Ok((self.open(&board, client, None), understood(&found)?))
    }

    fn find_ticket(&mut self, query: &str) -> Result<(Board, Ticket), String> {
        let (boards, started) = self.running_here()?;
        let hits = look(boards?, |client| {
            let tickets = client.request_with("backlog", json!({ "ticket": query }), TIMEOUT).ok()?;
            tickets.as_array()?.first().cloned()
        });
        let title = |t: &Value| format!("{} {}", t["id"].as_str().unwrap_or("?"), t["title"].as_str().unwrap_or("?"));
        let none = || format!("No ticket {query} on {}", self.named());
        let (board, client, found) = only_one(hits, &format!("Ticket {query}"), title, none)?;
        Ok((self.open(&board, client, started), understood(&found)?))
    }

    /// The board named, the only one that runs, or the one the agent is in
    fn for_new_ticket(&mut self) -> Result<Board, String> {
        let (boards, started) = self.running_here()?;
        let mut boards = boards?;
        if boards.len() > 1 {
            let all = boards.iter().map(|b| b.label.as_str()).collect::<Vec<_>>().join(", ");
            let is_in = |repo: &str| {
                let rest = self.cwd.as_ref().and_then(|cwd| cwd.strip_prefix(repo));
                rest.is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
            };
            boards.retain(|b| is_in(&b.found.info.repo));
            if boards.len() != 1 {
                return Err(format!(
                    "Several agent-fab boards are running: {all}. Ask the user which one and pass it as board."
                ));
            }
        }
        let board = boards.remove(0);
        let client = board.connect().map_err(|e| e.to_string())?;
        Ok(self.open(&board, client, started))
    }
}

type Hit = (Labelled, Client, Value);

/// Asks all boards at once; one that does not answer has nothing
fn look(boards: Vec<Labelled>, find: impl Fn(&mut Client) -> Option<Value> + Sync) -> Vec<Hit> {
    let hits = each(boards, |board| {
        let mut client = board.connect().ok()?;
        find(&mut client).map(|found| (client, found))
    });
    hits.into_iter().filter_map(|(board, hit)| hit.map(|(client, found)| (board, client, found))).collect()
}

fn only_one(
    mut hits: Vec<Hit>,
    what: &str,
    title: impl Fn(&Value) -> String,
    none: impl Fn() -> String,
) -> Result<Hit, String> {
    match hits.len() {
        0 => Err(none()),
        1 => Ok(hits.remove(0)),
        _ => {
            let all: Vec<String> = hits.iter().map(|(b, _, found)| format!("{} ({})", b.label, title(found))).collect();
            let all = all.join(", ");
            Err(format!("{what} exists on several boards: {all}. Ask the user which one and pass it as board."))
        }
    }
}

// ---------------------------------------------------------------- What only reads

fn overview(boards: &mut Boards, run: Option<&str>, compact: bool) -> Result<String, String> {
    let (running, started) = boards.running_here()?;
    let note = started.map(|repo| {
        format!(
            "Started the agent-fab daemon for {repo}; \
             it stops after 10 minutes without a run and without an open board.\n\n"
        )
    });
    let text = match running {
        Err(why) => why,
        Ok(running) => {
            let texts: Vec<String> = each(running, |board| board_text(board, run, compact))
                .into_iter()
                .filter_map(|(board, text)| text.unwrap_or_else(|e| Some(format!("agent-fab {}: {e}", board.label))))
                .collect();
            match (texts.join("\n\n"), run) {
                (text, Some(run)) if text.is_empty() => format!("No run #{run} on the running boards."),
                (text, _) => text,
            }
        }
    };
    Ok(note.unwrap_or_default() + &text)
}

/// A board with its runs, backlog and autopilot, or with one run in full; none if it does not have that
fn board_text(board: &Labelled, only: Option<&str>, compact: bool) -> Result<Option<String>, String> {
    let mut client = board.connect().map_err(|e| e.to_string())?;
    let runs: Vec<Run> = understood(&client.request("list").map_err(|e| e.to_string())?)?;
    // a board from before these does not know the request
    let backlog: Vec<Ticket> = client.request("backlog").ok().map(|t| understood(&t)).transpose()?.unwrap_or_default();
    let passes = client.request("auto_list").unwrap_or_else(|_| json!([]));
    if only.is_some_and(|id| !runs.iter().any(|r| r.id == id)) {
        return Ok(None);
    }
    let passes: Vec<Pass> = if only.is_some() { vec![] } else { understood(&shown_passes(passes))? };

    let info = &board.found.info;
    let count = |status: &str| runs.iter().filter(|r| r.status == status).count();
    let mut lines = vec![format!(
        "agent-fab {} · {} · {} run(s), {} running, {} waiting",
        board.label,
        if info.demo { "simulated runs" } else { &info.repo },
        runs.len(),
        count("running"),
        count("waiting"),
    )];
    if runs.is_empty() {
        lines.push("  (no runs)".into());
    }
    if compact {
        lines.extend(compact_lines(&runs, &backlog, &passes));
        return Ok(Some(lines.join("\n")));
    }
    for run in runs.iter().filter(|r| only.is_none_or(|id| r.id == id)) {
        lines.extend(run_lines(run, only.is_some()));
    }
    if only.is_some() {
        lines.push("     board_log shows its stages and last output, board_diff its changes".into());
        return Ok(Some(lines.join("\n")));
    }
    if !backlog.is_empty() {
        lines.push("  Backlog:".into());
        lines.extend(backlog.iter().map(|t| format!("    {}", tickets::as_text(t))));
    }
    if !passes.is_empty() {
        lines.push("  Autopilot".into());
        lines.extend(passes.iter().flat_map(pass_lines));
    }
    Ok(Some(lines.join("\n")))
}

/// For people: a line for each run, those with a question first
fn compact_lines(runs: &[Run], backlog: &[Ticket], passes: &[Pass]) -> Vec<String> {
    let mut lines = Vec::new();
    for run in runs {
        if let Some(q) = &run.question {
            let options = choices(&q.options, q.freeform);
            lines.push(format!("  ? #{} {}: {}  {options}", run.id, run.title, q.title));
        }
    }
    for run in runs.iter().filter(|r| r.question.is_none()) {
        let state = match &run.node {
            Some(node) if run.status == "running" && !node.is_empty() => format!("running: {node}"),
            _ => run.status.clone(),
        };
        lines.push(format!("    #{} {}  ({}, {state})", run.id, run.title, column_title(&run.column)));
    }
    for ticket in backlog {
        let startable = if ticket.start_blocker.is_none() { "●" } else { " " };
        lines.push(format!("  {startable} {} {}  ({})", ticket.id, ticket.title, tickets::state(ticket)));
    }
    for pass in passes {
        let merged = pass.tickets.iter().filter(|t| t.result == "merged").count();
        let state = pass.closed.as_ref().unwrap_or(&pass.status);
        lines.push(format!("  autopilot {}: {state}, {merged} merged on {}", pass.feature, pass.branch));
    }
    lines
}

fn ticket_text(boards: &mut Boards, query: &str) -> Result<String, String> {
    let (board, ticket) = boards.find_ticket(query)?;
    let mut head = format!("agent-fab {} · {}\n  file: {}", board.name, tickets::as_text(&ticket), ticket.path);
    if let Some(blocker) = &ticket.start_blocker {
        head.push_str(&format!("\n  cannot start: {blocker}"));
    }
    Ok(format!("{head}\n\n{}", ticket.text.unwrap_or_default()))
}

fn diff(mut board: Board, run: &Run, stat: bool) -> Result<String, String> {
    let head = format!("agent-fab {} · #{} {} against {}", board.name, run.id, run.title, run.base_name());
    if stat {
        let size = run.diff.as_ref().map_or("no diff counted yet".into(), |size| size.to_string());
        return Ok(format!("{head}: {size}"));
    }
    let text: String = understood(&board.call("diff", json!([run.id]))?)?;
    if text.trim().is_empty() {
        return Ok(format!("{head}: no changes"));
    }
    let size = run.size();
    let Some(start) = cut(&text, MAX_DIFF) else { return Ok(format!("{head}{size}\n\n{text}")) };
    let worktree = run.worktree.as_ref().map(|w| format!(", or look at the worktree {w}")).unwrap_or_default();
    let all = text.encode_utf16().count();
    Ok(format!(
        "{head}{size}\n(cut: the first {MAX_DIFF} of {all} characters; stat=true gives the size only{worktree})\n\n{start}"
    ))
}

fn run_log(mut board: Board, run: &Run, stages: usize) -> Result<String, String> {
    let details = board.request("run", json!({ "run": run.id }), TIMEOUT).map_err(|e| {
        if !e.to_lowercase().contains("unknown method") {
            return e;
        }
        format!(
            "The board {} runs an older agent-fab that cannot show a run's log: once no run is active, \
             agent-fab stop ends its daemon and the next agent-fab starts the new one",
            board.name
        )
    })?;
    Ok(log::as_text(&board.name, &understood(&details)?, stages))
}

// ---------------------------------------------------------------- What starts something

fn start_ticket(boards: &mut Boards, query: &str) -> Result<Call, String> {
    let (board, ticket) = boards.find_ticket(query)?;
    if let Some(blocker) = ticket.start_blocker {
        return Err(blocker);
    }
    board.may_ask("Starting a ticket")?;
    let Ticket { id, title, workflow, .. } = ticket;
    let message = format!(
        "{}: {id} {title}\nWorkflow {} in a new worktree. You merge the result on the board.",
        board.name,
        workflow.as_deref().unwrap_or("implement-ticket"),
    );
    let declined = format!("The user declined to start {id}.");
    let question = Question::new("Start ticket?", message, declined, move |board| {
        let started = board.request("start_ticket", json!({ "ticket": id }), START_TIMEOUT)?;
        let run = started["run"]["id"].as_str().unwrap_or("?");
        Ok(format!("Started run #{run} for ticket {id} ({title}) on {}{}.", board.name, board.started_note()))
    });
    Ok(Call::Step(board, Step::Ask(question)))
}

/// The autopilot over a feature; the person sees its plan first
fn start_pass(boards: &mut Boards, mut call: Value) -> Result<Call, String> {
    let mut board = boards.for_new_ticket()?;
    let (_, plan) = preview(&mut board.client, &call)?;
    if plan.order.is_empty() {
        let skipped: String =
            plan.skipped.iter().map(|s| format!("\n  {} {}: {}", s.number, s.title, s.reason)).collect();
        let nothing =
            format!("Nothing for the autopilot in {} on {}: no ready ticket.{skipped}", plan.feature, board.name);
        return Ok(Call::Text(nothing));
    }
    board.may_ask("Starting the autopilot")?;
    let lines = plan_lines(&plan).join("\n");
    // it goes on after the board's name
    let message = format!("{}: {}{}", board.name, lines[..1].to_lowercase(), &lines[1..]);
    let declined = format!("The user declined to start the autopilot over {}.", plan.feature);
    call["feature"] = plan.feature.into();
    let question = Question::new("Start autopilot?", message, declined, move |board| {
        let started = board.client.request_with("auto_start", call, START_TIMEOUT).map_err(no_autopilot)?;
        let pass: Pass = understood(&started)?;
        let first = match (&pass.current, pass.tickets.last()) {
            (Some(run), Some(ticket)) => format!("; ticket {} runs as #{run}", ticket.number),
            _ => String::new(),
        };
        let ended = match pass.reason.as_deref() {
            _ if pass.status == "running" => String::new(),
            why => format!(". It ended right away: {}", why.unwrap_or(&pass.status)),
        };
        let (name, started) = (&board.name, board.started_note());
        Ok(format!(
            "Started autopilot pass {} over {} on {name}{started}: branch {}{first}{ended}.",
            pass.id, pass.feature, pass.branch
        ))
    });
    Ok(Call::Step(board, Step::Ask(question)))
}

fn act_on_pass(boards: &Boards, action: PassAction, pass: Option<String>) -> Result<Call, String> {
    let passes = each(boards.running()?, |board| {
        let mut client = board.connect().ok()?;
        let passes = client.request("auto_list").ok()?;
        Some((client, understood::<Vec<Pass>>(&passes).ok()?))
    });
    let passes = passes.into_iter().filter_map(|(board, hit)| {
        let (client, passes) = hit?;
        Some((boards.open(&board, client, None), passes))
    });
    let pass = filled(pass.as_deref().map(id));
    let (board, pass) = find_pass(passes.collect(), action, pass.as_deref(), &boards.named())?;
    let question = on_pass(&board, action, pass)?;
    Ok(Call::Step(board, Step::Ask(question)))
}
