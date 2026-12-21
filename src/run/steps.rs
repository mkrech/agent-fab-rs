//! What a run does at the nodes of its workflow: commands and agents as agent-fab does it, with a commit after
//! each. Where it goes next the engine decides, from what they give back.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use regex::Regex;
use serde_json::{Map, Value, json};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::sync::{Mutex, Notify};

use crate::workflow::select::same_label;
use crate::workflow::template::{Scope, python_quote, render, shell_quote};
use crate::workflow::text::{StyleRule, resolve_style};
use crate::workflow::{Edge, Node, Workflow, text};

use super::gate;
use super::journal::{About, Journal, ThreadInfo, Version, first, last, now_ms, routing_contract};
use super::pi::{Dialog, Failure, Pi};
use super::process::{Line, Place, end, end_with};
use super::routing::{Directive, Missing, directive};
use super::worktree::Worktree;
use crate::note;

/// How often an agent is asked again for a verdict that can be read, unless the node says
const CORRECTIONS: usize = 2;
/// What an agent is told when the time of the run is up, as agent-fab tells it
const TIME_UP: &str =
    "The time budget is used up. Finish the current work cleanly in a runnable state and do not start anything new.";
/// How often agent-fab looks whether the time is up, in ms
const STEER_CHECK: u64 = 5000;
/// How much of a command's output is kept for the stages after it, in characters
const OUTPUT: usize = 20_000;

/// What the stages of one run share
pub struct Run {
    pub about: About,
    pub title: String,
    pub worktree: Worktree,
    /// The pi command
    pub pi: String,
    pub sessions: PathBuf,
    /// As agent-fab's model has it, with the workflows hung on
    pub workflow: Workflow,
    /// Its task and ticket, as the templates name them
    pub inputs: Map<String, Value>,
    /// The rules of the run's model_stylesheet, or why there are none
    pub stylesheet: Result<Vec<StyleRule>, String>,
    /// How long the run may take, in ms
    pub budget_ms: Option<u64>,
    /// Whether the agent is told when the budget is used up
    pub budget_steer: bool,
    /// Where its processes start
    pub place: Place,
    pub started: Instant,
    /// How long it was active before, for one that goes on where it stopped
    pub earlier: Duration,
    pub state: Mutex<State>,
    /// Called when the run is to end at once
    pub stop: Notify,
    /// It is ending: what runs stops
    pub(super) cancel: Cancel,
    /// Where the board's texts for the agent go while it works on a prompt
    pub steering: std::sync::Mutex<Option<UnboundedSender<Order>>>,
    /// What the run asks the person now: a gate, or a dialog of pi's
    pub question: std::sync::Mutex<Option<Question>>,
    /// Who follows the run as it goes: the daemon, which shows it on the board. The run says nothing itself then
    pub watcher: Option<Arc<dyn Watcher>>,
}

/// That a run is to end, for all that waits
#[derive(Default)]
pub struct Cancel {
    done: AtomicBool,
    told: Notify,
}

impl Cancel {
    pub fn now(&self) {
        self.done.store(true, Ordering::SeqCst);
        self.told.notify_waiters();
    }

    pub fn is_done(&self) -> bool {
        self.done.load(Ordering::SeqCst)
    }

    /// Once it is
    pub async fn done(&self) {
        loop {
            let told = self.told.notified();
            if self.is_done() {
                return;
            }
            told.await;
        }
    }
}

/// A question to the person, as the board shows it, and where its answer goes
pub struct Question {
    pub id: String,
    /// The stage that asks it, by its place in the history
    pub at: usize,
    /// As agent-fab's PendingQuestion
    pub pending: Value,
    reply: Option<tokio::sync::oneshot::Sender<Value>>,
}

/// The run asks while this lives
struct Asked<'a>(&'a Run);

impl Drop for Asked<'_> {
    fn drop(&mut self) {
        *self.0.question.lock().unwrap() = None;
    }
}

/// A text for the agent while it works, as pi's command takes it: steer reaches it at once, follow_up once it
/// is done. The message goes as the board gave it, none when it gave none. What comes back: whether pi got it,
/// or why pi refused it
pub struct Order {
    pub kind: &'static str,
    pub message: Option<Value>,
    pub reply: tokio::sync::oneshot::Sender<Result<bool, String>>,
}

/// The agent can be steered while this lives
struct Steering<'a>(&'a Run);

impl Drop for Steering<'_> {
    fn drop(&mut self) {
        *self.0.steering.lock().unwrap() = None;
    }
}

/// Follows a run as it goes
pub trait Watcher: Send + Sync {
    /// After each change of its journal, or of what it asks: the question as the board shows it, and the stage
    /// that asks it
    fn changed(&self, journal: &Journal, asking: Option<(&Value, usize)>);
}

#[derive(Default)]
pub struct State {
    pub journal: Journal,
    threads: BTreeMap<String, Thread>,
    /// The agent was told that the time is up
    steered: bool,
}

/// A session of pi that several nodes share
#[derive(Default)]
struct Thread {
    pi: Option<Pi>,
    file: Option<String>,
    /// Its last stage, by its place in the history
    last: Option<usize>,
    /// Whether this stage opened its pi, and then whether it went on with the session of an earlier one
    opened: Option<bool>,
}

impl State {
    /// Of a run that goes on where it stopped: its journal, whose threads go on with their sessions after their
    /// last stage
    pub fn resumed(journal: Journal) -> State {
        let threads = journal.threads.iter().map(|(key, info)| {
            let (file, last) = (info.resume.clone(), usize::try_from(info.last_index).ok());
            (key.clone(), Thread { file, last, ..Default::default() })
        });
        let threads = threads.collect();
        State { journal, threads, ..Default::default() }
    }

    pub async fn close(&mut self) {
        for thread in self.threads.values_mut() {
            if let Some(pi) = thread.pi.take() {
                pi.close().await;
            }
        }
    }
}

/// How a stage ended
#[derive(Default)]
pub(super) struct End {
    pub(super) verdict: Directive,
    pub(super) summary: Option<String>,
    pub(super) context: Map<String, Value>,
    /// The model it asked
    pub(super) model: Option<String>,
}

pub(super) enum Trouble {
    /// The run was cancelled
    Cancelled,
    /// pi stopped it, not this run: the run ends as cancelled
    Stopped,
    /// The model could not be asked: the next agent could not ask it either
    Model(String),
    /// It could not do its work: what agent-fab retries
    Failed(String),
}

impl End {
    pub(super) fn failed(reason: impl Into<String>, summary: impl Into<String>) -> End {
        let verdict = Directive { outcome: Some("failed".into()), reason: Some(reason.into()), ..Default::default() };
        End { verdict, summary: Some(summary.into()), ..Default::default() }
    }

    pub(super) fn succeeded(summary: Option<String>) -> End {
        End { summary, ..Default::default() }
    }
}

/// Until a time limit is up; none, or one of 0 as agent-fab takes it, is never up
async fn wait(limit: Option<u64>) {
    match limit.filter(|ms| *ms > 0) {
        Some(ms) => tokio::time::sleep(Duration::from_millis(ms)).await,
        None => std::future::pending().await,
    }
}

/// How long a stage may take, by its node's timeout
pub(super) fn timeout_of(node: &Node) -> Option<u64> {
    text(&node.attrs, "timeout").and_then(|t| crate::workflow::duration(&t)).map(|ms| ms as u64)
}

/// How long an agent may take. A test cannot wait for that of the workflow
fn time_limit(node: &Node) -> Option<u64> {
    let of_test = || std::env::var("AGENT_FAB_RS_TEST_LIMIT_MS").ok()?.parse().ok();
    if cfg!(debug_assertions) { of_test().or(timeout_of(node)) } else { timeout_of(node) }
}

/// A node's label, as agent-fab shows it: its id without one
pub(super) fn label_of(node: &Node) -> String {
    text(&node.attrs, "label").unwrap_or_else(|| node.id.clone())
}

impl Run {
    /// What the run says of itself, when nobody follows it
    pub(super) fn say(&self, text: &str) {
        if self.watcher.is_none() {
            note(text);
        }
    }

    /// Sends a text to the agent that works on a prompt now, once pi answers it: false when none works, the error
    /// when pi refuses it, as agent-fab's runner waits for its session
    pub async fn steer(&self, kind: &'static str, message: Option<Value>) -> Result<bool, String> {
        let (reply, answer) = tokio::sync::oneshot::channel();
        let sent = self
            .steering
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|orders| orders.send(Order { kind, message, reply }).is_ok());
        if !sent {
            return Ok(false);
        }
        answer.await.unwrap_or_else(|_| Err("pi ended before it answered".into()))
    }

    /// How long the run has been active, before it went on, too
    pub fn elapsed(&self) -> Duration {
        self.earlier + self.started.elapsed()
    }

    pub fn can_steer(&self) -> bool {
        self.steering.lock().unwrap().is_some()
    }

    pub fn changed(&self, journal: &Journal) {
        if let Some(watcher) = &self.watcher {
            let asking = self.question.lock().unwrap().as_ref().map(|q| (q.pending.clone(), q.at));
            watcher.changed(journal, asking.as_ref().map(|(pending, at)| (pending, *at)));
        }
    }

    /// Asks the person, as the board shows it, until the answer comes; none once this many ms are over
    pub async fn ask_person(&self, journal: &Journal, at: usize, pending: Value, limit: Option<u64>) -> Option<Value> {
        let (reply, answer) = tokio::sync::oneshot::channel();
        let id = pending["id"].as_str().unwrap_or_default().to_string();
        *self.question.lock().unwrap() = Some(Question { id, at, pending, reply: Some(reply) });
        let asked = Asked(self);
        self.changed(journal);
        let answer = tokio::select! {
            answer = answer => Some(answer.unwrap_or_else(|_| json!({ "cancelled": true }))),
            () = wait(limit) => None,
        };
        drop(asked);
        self.changed(journal);
        answer
    }

    /// What pi answers to a prompt; its dialogs meanwhile go to the person, one after the other, when the board
    /// is there to ask
    async fn talk(
        &self,
        pi: &mut Pi,
        text: &str,
        orders: &mut UnboundedReceiver<Order>,
        journal: &Journal,
        at: usize,
        node: &str,
    ) -> Result<String, Failure> {
        if self.watcher.is_none() {
            return pi.prompt(text, orders, None).await;
        }
        let (ask, mut dialogs) = unbounded_channel::<Dialog>();
        let prompting = pi.prompt(text, orders, Some(&ask));
        tokio::pin!(prompting);
        let mut answering: Option<std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + '_>>> = None;
        loop {
            tokio::select! {
                said = &mut prompting => return said,
                Some(dialog) = dialogs.recv(), if answering.is_none() => {
                    answering = Some(Box::pin(async move {
                        let method = dialog.request["method"].as_str().unwrap_or_default().to_string();
                        let question = gate::dialog(&dialog.request, node);
                        let answer = self.ask_person(journal, at, question, None).await;
                        let reply = gate::dialog_reply(&method, answer.as_ref());
                        let _ = dialog.reply.send((dialog.request["id"].clone(), reply));
                    }));
                }
                () = async { answering.as_mut().unwrap().await }, if answering.is_some() => answering = None,
            }
        }
    }

    /// Until the agent has worked this many ms, never without a limit. The time a question waits for the person
    /// does not count, nor does a tick that comes late count as more than a few: limitStage in agent-fab's
    /// runner.ts
    async fn working(&self, limit: Option<u64>) {
        // a limit of 0 is none, as agent-fab has it
        let Some(limit) = limit.filter(|ms| *ms > 0) else { return std::future::pending().await };
        let tick = (limit / 10).clamp(5, 1000);
        let (mut used, mut last) = (0, Instant::now());
        while used < limit {
            tokio::time::sleep(Duration::from_millis(tick.min(limit - used))).await;
            let since = u64::try_from(last.elapsed().as_millis()).unwrap_or(u64::MAX);
            last = Instant::now();
            if self.question.lock().unwrap().is_none() {
                used = used.saturating_add(since.min(tick * 5));
            }
        }
    }

    /// Answers the question that the run asks now, if it is this one: answer in agent-fab's runner.ts
    pub fn answer(&self, id: &str, answer: Value) -> bool {
        let mut question = self.question.lock().unwrap();
        let reply = question.as_mut().filter(|q| q.id == id).and_then(|q| q.reply.take());
        reply.is_some_and(|reply| reply.send(answer).is_ok())
    }

    /// The commit of what a stage changed, as agent-fab's checkpoint makes it
    pub(super) fn checkpoint(&self, node: &str, visit: u32) {
        let message = format!("agent-fab({}): {node} #{visit}", self.about.id);
        if let Err(why) = self.worktree.commit(&message) {
            self.say(&format!("    no commit: {why}"));
        }
    }

    /// The workflow hung on that a node is in: its house node
    pub(super) fn house_of<'a>(&self, node: &'a Node) -> Option<&'a str> {
        node.scope.as_deref()
    }

    /// How the run's error begins when it fails in a workflow hung on: attachedFailure in agent-fab's runner.ts
    pub(super) fn attached_failure(&self, _house: &str) -> String {
        format!("Update with {} failed", self.about.base)
    }

    /// What the templates of a node can name: the inputs that its house node maps for a node of a workflow hung
    /// on, with their goal (templateScope in agent-fab's runner.ts)
    pub(super) fn scope_of(
        &self,
        node: &Node,
        context: &Map<String, Value>,
    ) -> Result<(String, Map<String, Value>), String> {
        let sub = self.house_of(node).and_then(|house| self.workflow.subflows.get(house));
        let Some(sub) = sub else { return Ok((self.about.goal.clone(), self.inputs.clone())) };
        let run = Scope { goal: None, inputs: Some(&self.inputs), context: Some(context) };
        let mut inputs = self.inputs.clone();
        for (key, template) in &sub.inputs {
            inputs.insert(key.clone(), render(template, &run, None)?.into());
        }
        let goal = match &sub.goal {
            Some(goal) => render(goal, &Scope { goal: None, inputs: Some(&inputs), context: None }, None)?,
            None => self.about.goal.clone(),
        };
        Ok((goal, inputs))
    }

    /// A tag for what the run has now, unless it had that at the last version already
    pub(super) fn publish(&self, versions: &[Version], node: &str) -> Option<Version> {
        let n = versions.len() + 1;
        let head = self.worktree.head()?;
        if let Some(last) = versions.last().filter(|last| last.commit == head.trim()) {
            self.say(&format!("    no change since v{}, no new version", last.n));
            return None;
        }
        let tag = format!("run/{}/v{n}", self.about.id);
        let message = format!("{} – v{n} ({}, {node})", self.title, self.about.workflow);
        match self.worktree.tag(&tag, &message) {
            Ok(commit) => {
                let seconds = self.elapsed().as_secs_f64();
                Some(Version { n, tag, commit, node: node.into(), seconds, at: now_ms() })
            }
            Err(why) => {
                self.say(&format!("    version v{n} could not be tagged: {why}"));
                None
            }
        }
    }

    /// How much of its time the run has used, and the like, for the conditions of the workflow:
    /// updateBudgetContext in agent-fab's runner.ts
    pub(super) fn times(&self, context: &mut Map<String, Value>, versions: usize) {
        let minutes = |ms: u128| (ms as f64 / 6000.0).round() / 10.0;
        let elapsed = self.elapsed().as_millis();
        context.insert("internal.elapsed_min".into(), json!(minutes(elapsed)));
        let remaining = self.budget_ms.map(|budget| u128::from(budget).saturating_sub(elapsed));
        match remaining {
            Some(remaining) => drop(context.insert("internal.remaining_min".into(), json!(minutes(remaining)))),
            None => drop(context.shift_remove("internal.remaining_min")),
        }
        context.insert("internal.budget_exhausted".into(), (remaining == Some(0)).into());
        // nobody can ask for that in a run of this program
        context.insert("internal.stop_requested".into(), false.into());
        context.insert("internal.version_count".into(), versions.into());
    }

    /// Whether a node of the workflow publishes versions
    fn uses_versions(&self) -> bool {
        self.workflow.nodes.values().any(|node| crate::workflow::boolean(&node.attrs, "version") == Some(true))
    }

    /// The time and versions of the run, for an agent, where the workflow has a budget or versions
    fn delivery(&self, journal: &Journal) -> Option<String> {
        let uses_versions = self.uses_versions();
        if self.budget_ms.is_none() && !uses_versions {
            return None;
        }
        let minutes = |ms: u128| {
            let m = ms as f64 / 60_000.0;
            if m >= 10.0 { format!("{}", m.round()) } else { format!("{m:.1}").trim_end_matches(".0").to_string() }
        };
        let mut lines = vec!["## Delivery status".to_string()];
        if let Some(budget) = self.budget_ms.map(u128::from) {
            let remaining = budget.saturating_sub(self.elapsed().as_millis());
            lines.push(format!("- Time budget: {} of {} min left", minutes(remaining), minutes(budget)));
            if remaining == 0 {
                lines.push(
                    "- The budget is used up: do not start anything new, only finish the current version cleanly."
                        .into(),
                );
            } else if remaining < 5 * 60_000 {
                lines.push("- Little time left: only take on one small, safe improvement.".into());
            }
        }
        match journal.versions.last() {
            Some(last) => {
                let all: Vec<String> = journal.versions.iter().map(|version| format!("v{}", version.n)).collect();
                let short = last.commit.get(..7).unwrap_or(&last.commit);
                lines.push(format!("- Published versions: {} (latest v{}, {short})", all.join(", "), last.n));
            }
            None if uses_versions => {
                lines.push("- No version published yet: deliver a small, runnable v1 first.".into())
            }
            None => {}
        }
        Some(lines.join("\n"))
    }

    /// When the agent is to be told that the time is up
    /// As agent-fab looks every 5 s from the start of its runner whether the budget is used up while an agent
    /// works: from the start of the run, or from where it went on
    fn time_up(&self) -> Option<tokio::time::Instant> {
        let budget = self.budget_ms.filter(|_| self.budget_steer)?;
        let ms = |d: Duration| u64::try_from(d.as_millis()).unwrap_or(u64::MAX);
        let (since, left) = (ms(self.started.elapsed()), budget.saturating_sub(ms(self.earlier)));
        let tick = left.max(since).div_ceil(STEER_CHECK).max(1) * STEER_CHECK;
        Some(tokio::time::Instant::from_std(self.started + Duration::from_millis(tick)))
    }

    /// executeCommand: the node's script, its templates put in as one word each, run by sh or, with
    /// language="python", by python3
    pub(super) async fn command(&self, node: &Node, context: &Map<String, Value>, visit: u32) -> Result<End, Trouble> {
        let (goal, inputs) = self.scope_of(node, context).map_err(Trouble::Failed)?;
        let scope = Scope { goal: Some(&goal), inputs: Some(&inputs), context: None };
        let script = text(&node.attrs, "script").unwrap_or_default();
        let python = text(&node.attrs, "language").is_some_and(|language| language == "python");
        let quote: fn(&str) -> String = if python { python_quote } else { shell_quote };
        let script = render(&script, &scope, Some(quote)).map_err(Trouble::Failed)?;
        let mut process = match python {
            true => self.place.spawn("python3", &["-c", &script], false),
            // one stream, so that what it prints stays in order
            false => self.place.spawn("/bin/sh", &["-c", &format!("exec 2>&1; {script}")], false),
        }
        .map_err(Trouble::Failed)?;
        let mut lines = process.lines().ok_or_else(|| Trouble::Failed("no output".into()))?;
        let mut output = String::new();
        let ended = async {
            while let Some(line) = lines.recv().await {
                kept(&mut output, &line);
            }
            process.wait().await
        };
        let status = tokio::select! {
            status = ended => Some(status.map_err(Trouble::Failed)?),
            () = wait(timeout_of(node)) => None,
            () = self.cancel.done() => {
                end(&mut process, &mut lines).await;
                return Err(Trouble::Cancelled);
            }
        };
        if status.is_none() {
            // what it prints until it has ended counts, too, as agent-fab reads its output until it closes
            end_with(&mut process, &mut lines, |line| kept(&mut output, &line)).await;
        }
        self.checkpoint(&node.id, visit);
        let mut ended = match status {
            None => End::failed("Timeout", "Timeout"),
            Some(status) if status.is_success() => End::succeeded(Some("exit 0".into())),
            Some(status) => {
                let exit = status.code.map_or("ended by a signal".into(), |code| format!("exit {code}"));
                match fail_line(&output) {
                    Some(line) => End::failed(format!("{exit}: {line}"), line),
                    None => End::failed(&exit, &exit),
                }
            }
        };
        ended.context.insert("command.output".into(), last(&output, OUTPUT).into());
        ended.context.insert("last_stage".into(), node.id.as_str().into());
        // a routing command says where it goes; one that failed may say where its failure goes, but it stays
        // failed, as the exit code decides that (executeCommand in agent-fab's runner.ts)
        let routing = text(&node.attrs, "output_schema").is_some_and(|schema| schema == "routing");
        if routing && status.is_some() {
            let failed = ended.verdict.outcome.is_some();
            match directive(&output) {
                Ok(verdict) if failed => {
                    ended.verdict.label = verdict.label;
                    ended.verdict.next = verdict.next;
                    ended.context.extend(verdict.context);
                }
                Ok(mut verdict) => {
                    ended.context.extend(std::mem::take(&mut verdict.context));
                    ended.verdict = verdict;
                }
                Err(_) if failed => {}
                Err(missing) => {
                    let reason = match missing {
                        Missing::Absent => "no routing directive in the output".into(),
                        Missing::Invalid(why) => format!("routing JSON invalid: {why}"),
                        Missing::Wrong(why) => why,
                    };
                    let context = std::mem::take(&mut ended.context);
                    ended = End { context, ..End::failed(reason, "routing missing") };
                }
            }
        }
        Ok(ended)
    }

    /// The model of a node: its own, else the run's stylesheet's, which the nodes of a workflow hung on do not
    /// take (resolveModel in agent-fab's runner.ts)
    fn model_of(&self, node: &Node) -> Model {
        let style = match (&self.stylesheet, node.scope.is_some()) {
            (Ok(rules), false) => resolve_style(rules, &node.id, &node.shape, &node.classes),
            _ => vec![],
        };
        let of = |key: &str| {
            let styled = || style.iter().find(|(k, _)| k == key).map(|(_, value)| value.clone());
            text(&node.attrs, key).or_else(styled).filter(|value| !value.is_empty())
        };
        Model { model: of("model"), provider: of("provider"), reasoning_effort: of("reasoning_effort") }
    }

    /// The graph's attributes as a node sees them: none for one of a workflow hung on (graphAttrs in agent-fab's
    /// model.ts)
    pub(super) fn graph_text(&self, node: &Node, key: &str) -> Option<String> {
        if node.scope.is_some() { None } else { text(&self.workflow.attrs, key) }
    }

    /// The session a stage goes on with, as the edge that led there or the node says it (executeLlm)
    fn agent_session(&self, node: &Node, incoming: Option<&Edge>) -> (String, Option<String>) {
        let on_edge = |key: &str| incoming.and_then(|edge| text(&edge.attrs, key));
        let fidelity = on_edge("fidelity")
            .or_else(|| text(&node.attrs, "fidelity"))
            .or_else(|| self.graph_text(node, "default_fidelity"))
            .unwrap_or_else(|| "compact".into());
        let thread = incoming
            .and_then(|edge| edge.thread_id.clone())
            .or_else(|| text(&node.attrs, "thread_id"))
            .or_else(|| self.graph_text(node, "default_thread"));
        let run_thread = || node.scope.as_ref().map_or_else(|| "__run__".into(), |house| format!("{house}/__run__"));
        let key = (fidelity == "full").then(|| thread.unwrap_or_else(run_thread));
        (fidelity, key)
    }

    /// executeLlm for an agent node: its session, its prompt with what the run did so far, and its verdict
    pub(super) async fn agent(
        &self,
        node: &Node,
        incoming: Option<&Edge>,
        state: &mut State,
        at: usize,
    ) -> Result<End, Trouble> {
        let (fidelity, key) = self.agent_session(node, incoming);
        let model = self.model_of(node);
        // as agent-fab notes them before it asks the agent
        let context = &mut state.journal.context;
        context.insert("internal.fidelity".into(), fidelity.into());
        if let Some(key) = &key {
            context.insert("internal.thread_id".into(), key.as_str().into());
        }
        if model.model.is_some() {
            state.journal.model = model.model.clone();
        }
        state.journal.asked = true;
        let mut thread = key.as_ref().and_then(|key| state.threads.remove(key)).unwrap_or_default();
        thread.opened = None;
        let steer = self.time_up().filter(|_| !state.steered);
        // the session first, which the board shows before the agent answers, as agent-fab does
        let opened = tokio::select! {
            opened = self.open(node, key.as_deref(), &model, &mut thread) => opened,
            () = self.cancel.done() => Err(Trouble::Cancelled),
        };
        if opened.is_ok() {
            self.noted(state, key.as_deref(), at, &thread);
            self.changed(&state.journal);
        }
        let visit = state.journal.stages[at].visit;
        let answer = match opened {
            Err(trouble) => Some(Err(trouble)),
            Ok(()) => tokio::select! {
                answer = self.ask(node, &state.journal, at, &mut thread, steer) => Some(answer),
                () = self.working(time_limit(node)) => None,
                () = self.cancel.done() => Some(Err(Trouble::Cancelled)),
            },
        };
        let ended = match answer {
            Some(Ok(mut end)) => {
                self.checkpoint(&node.id, visit);
                end.model = model.model.clone();
                Ok(end)
            }
            None => {
                if let Some(mut pi) = thread.pi.take() {
                    let stopped = tokio::select! {
                        stopped = pi.abort() => Some(stopped),
                        () = self.cancel.done() => None,
                    };
                    if stopped == Some(true) {
                        thread.pi = Some(pi);
                    } else {
                        pi.close().await;
                    }
                    if stopped.is_none() {
                        return Err(Trouble::Cancelled);
                    }
                }
                // what it did so far stays, for the checks or the next stage
                self.checkpoint(&node.id, visit);
                let mut end = End::failed("Timeout", "Timeout");
                end.context.insert("last_stage".into(), node.id.as_str().into());
                Ok(end)
            }
            Some(Err(Trouble::Stopped)) => {
                self.say("    pi stopped it, so the run ends");
                Err(Trouble::Stopped)
            }
            // the run ends with it, after what pi used is counted
            Some(Err(trouble @ Trouble::Model(_))) => Err(trouble),
            Some(Err(trouble @ Trouble::Failed(_))) => {
                // the next stage of the thread goes on with its session in a new pi
                if let Some(pi) = thread.pi.take() {
                    pi.close().await;
                }
                Err(trouble)
            }
            Some(Err(Trouble::Cancelled)) => Err(Trouble::Cancelled),
        };
        self.count(state, key.as_deref(), at, &thread);
        if let Some(pi) = thread.pi.as_mut() {
            pi.steer = None;
            if std::mem::take(&mut pi.steered) {
                self.say("    the time is up, and the agent was told");
                state.steered = true;
            }
        }
        match key {
            Some(key) => {
                state.threads.insert(key, thread);
            }
            None => {
                if let Some(pi) = thread.pi {
                    pi.close().await;
                }
            }
        }
        ended
    }

    /// The key of what a stage's session used
    fn stats_key(journal: &Journal, key: Option<&str>, at: usize) -> String {
        match key {
            Some(key) => key.to_string(),
            None => format!("{}#{}", journal.stages[at].node, journal.stages[at].visit),
        }
    }

    /// The thread a stage's session is of, as agent-fab keeps it before it asks the agent
    fn noted(&self, state: &mut State, key: Option<&str>, at: usize, thread: &Thread) {
        let journal = &mut state.journal;
        if thread.opened == Some(false) {
            journal.opened(&Run::stats_key(journal, key, at));
        }
        if let (Some(key), Some(goes_on)) = (key, thread.opened) {
            let earlier = journal.threads.get(key).and_then(|info| info.stats);
            let stats = if goes_on { earlier } else { None };
            let last_index = i64::try_from(at).unwrap_or(-1);
            journal.threads.insert(key.into(), ThreadInfo { resume: thread.file.clone(), last_index, stats });
        } else if let Some(info) = key.and_then(|key| journal.threads.get_mut(key)) {
            info.last_index = i64::try_from(at).unwrap_or(-1);
        }
    }

    /// What the stage's session used, as agent-fab keeps it
    fn count(&self, state: &mut State, key: Option<&str>, at: usize, thread: &Thread) {
        let journal = &mut state.journal;
        if let Some(stats) = thread.pi.as_ref().and_then(|pi| pi.stats) {
            journal.used(&Run::stats_key(journal, key, at), stats);
        }
    }

    /// pi for the stage, unless its thread has one
    async fn open(&self, node: &Node, key: Option<&str>, model: &Model, thread: &mut Thread) -> Result<(), Trouble> {
        if thread.pi.is_some() {
            return Ok(());
        }
        let session = thread.file.as_deref().filter(|file| Path::new(file).exists());
        let name = format!("agent-fab · {} · {}", self.title, key.unwrap_or(&node.id));
        let flags =
            [("--provider", &model.provider), ("--model", &model.model), ("--thinking", &model.reasoning_effort)];
        let more: Vec<String> =
            flags.into_iter().filter_map(|(flag, v)| Some([flag.into(), v.clone()?])).flatten().collect();
        let pi =
            Pi::open(&self.place, &self.pi, &self.sessions, &name, session, &more).await.map_err(Trouble::Failed)?;
        let goes_on = session.is_some() && pi.file.is_some();
        thread.file = pi.file.clone();
        thread.pi = Some(pi);
        thread.opened = Some(goes_on);
        Ok(())
    }

    async fn ask(
        &self,
        node: &Node,
        journal: &Journal,
        at: usize,
        thread: &mut Thread,
        steer: Option<tokio::time::Instant>,
    ) -> Result<End, Trouble> {
        let (goal, inputs) = self.scope_of(node, &journal.context).map_err(Trouble::Failed)?;
        let prompt = text(&node.attrs, "prompt").unwrap_or_default();
        let scope = Scope { goal: Some(&goal), inputs: Some(&inputs), context: None };
        let prompt = render(&prompt, &scope, None).map_err(Trouble::Failed)?;
        // an open pi of the thread goes on with its session
        let goes_on = thread.opened.unwrap_or(true);
        let Some(pi) = &mut thread.pi else { return Err(Trouble::Failed("no pi".into())) };
        pi.steer = steer.map(|at| (at, TIME_UP.into()));
        let unseen = thread.last.map(|last| last + 1);
        // a session that goes on hears what is new since its thread's last stage, or since the start for one
        // without a stage that ended
        let head = match goes_on {
            true => journal.news(unseen.unwrap_or(0)),
            false => {
                let house = self.house_of(node);
                let sub = house.map(|house| self.workflow.subflows.get(house).map_or(house, |sub| sub.name.as_str()));
                Some(journal.preamble(&self.about, sub.map(|name| (name, goal.as_str())), unseen))
            }
        };
        thread.last = Some(at);
        let heads: Vec<String> = head.into_iter().chain(self.delivery(journal)).collect();

        let wants_verdict = text(&node.attrs, "output_schema").is_some_and(|schema| schema == "routing");
        let mut message = if heads.is_empty() { String::new() } else { format!("{}\n\n---\n\n", heads.join("\n\n")) };
        message += &format!("## Task: {}\n{prompt}", label_of(node));
        if wants_verdict {
            let edges: Vec<&Edge> = self.workflow.outgoing(&node.id).collect();
            let labels: Vec<String> = edges.iter().filter_map(|e| e.label.clone()).filter(|l| !l.is_empty()).collect();
            let mut nodes: Vec<String> = vec![];
            for edge in edges {
                if !nodes.contains(&edge.to) {
                    nodes.push(edge.to.clone());
                }
            }
            message += &format!("\n\n{}", routing_contract(&labels, &nodes));
        }
        // as agent-fab's active session: from its prompt to the end of the stage
        let (steering, mut orders) = unbounded_channel();
        *self.steering.lock().unwrap() = Some(steering);
        let _steering = Steering(self);
        let mut text = self.talk(pi, &message, &mut orders, journal, at, &node.id).await?;
        let mut verdict = directive(&text);
        let retries = int(&node.attrs, "output_retries").map_or(CORRECTIONS, |n| usize::try_from(n).unwrap_or(0));
        for _ in 0..retries {
            let Err(missing) = &verdict else { break };
            if !wants_verdict {
                break;
            }
            let why = missing.why().map(|why| format!(" ({why})")).unwrap_or_default();
            let again =
                format!("Your response contains no valid routing JSON{why}. Reply now with only the JSON object.");
            text = self.talk(pi, &again, &mut orders, journal, at, &node.id).await?;
            verdict = directive(&text);
        }
        // what came after the last prompt reached no agent
        drop(_steering);
        while let Ok(order) = orders.try_recv() {
            let _ = order.reply.send(Ok(false));
        }

        let mut end = match verdict {
            Err(missing) if wants_verdict => {
                let reason = match missing {
                    Missing::Absent => "no routing directive".into(),
                    Missing::Invalid(why) => format!("routing JSON invalid: {why}"),
                    Missing::Wrong(why) => why,
                };
                End::failed(reason, "routing missing")
            }
            verdict => {
                let verdict = verdict.unwrap_or_default();
                let outcome = verdict.outcome.as_deref().filter(|outcome| *outcome != "succeeded");
                let summary: Vec<&str> = outcome.into_iter().chain(verdict.label.as_deref()).collect();
                End { summary: (!summary.is_empty()).then(|| summary.join(" · ")), verdict, ..Default::default() }
            }
        };
        end.context.insert("last_stage".into(), node.id.as_str().into());
        end.context.insert("last_response".into(), first(&text, 200).into());
        end.context.insert(format!("response.{}", node.id), text.into());
        end.context.extend(std::mem::take(&mut end.verdict.context));
        Ok(end)
    }

    /// The label of the edge that a verdict chose, as the workflow writes it
    pub(super) fn label(&self, node: &str, chosen: &str) -> String {
        let labels = self.workflow.outgoing(node).filter_map(|edge| edge.label.as_deref());
        labels.into_iter().find(|label| same_label(label, chosen)).map_or_else(|| chosen.into(), String::from)
    }
}

/// What pi is started with for a stage, where it says it
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Model {
    pub model: Option<String>,
    pub provider: Option<String>,
    pub reasoning_effort: Option<String>,
}

impl From<Failure> for Trouble {
    fn from(failure: Failure) -> Trouble {
        match failure {
            Failure::Model(why) => Trouble::Model(why),
            Failure::Stopped => Trouble::Stopped,
            Failure::Other(why) => Trouble::Failed(why),
        }
    }
}

/// A whole number, as agent-fab's int reads one
pub(super) fn int(attrs: &crate::workflow::Attrs, key: &str) -> Option<i64> {
    let value = text(attrs, key)?;
    let value = crate::workflow::trim(&value);
    let digits = value.strip_prefix(['+', '-']).unwrap_or(value);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    // a number too big for one is as big as one gets
    Some(value.parse().unwrap_or(if value.starts_with('-') { i64::MIN } else { i64::MAX }))
}

/// A line of a command's output, to what is kept of it
fn kept(output: &mut String, line: &Line) {
    output.push_str(&line.line);
    if line.terminated {
        output.push('\n');
    }
    if output.len() > 50 * OUTPUT {
        *output = last(output, 10 * OUTPUT);
    }
}

/// A line "FAIL: …" in the output says more than the exit code
fn fail_line(output: &str) -> Option<String> {
    static FAIL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\s*(?:FAIL|ERROR|Fehler):\s*(\S.*)$").unwrap());
    let line = output.lines().find_map(|line| FAIL.captures(line))?.get(1)?;
    Some(first(line.as_str().trim(), 200))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_failure() {
        assert_eq!(fail_line("ok\n  FAIL: 2 tests \r\nERROR: more").as_deref(), Some("2 tests"));
        assert_eq!(fail_line("FAILED: no\nFAIL:"), None);
        let attrs: crate::workflow::Attrs = [("a", " +3 "), ("b", "3.5"), ("c", "-0")]
            .map(|(k, v)| (k.into(), crate::workflow::Value { text: v.into(), quoted: true }))
            .into_iter()
            .collect();
        assert_eq!(
            (int(&attrs, "a"), int(&attrs, "b"), int(&attrs, "c"), int(&attrs, "d")),
            (Some(3), None, Some(0), None)
        );
    }
}
