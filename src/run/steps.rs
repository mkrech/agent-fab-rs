//! What Petri runs at the nodes of a workflow: commands and agents as agent-fab does it, with a commit after
//! each. Where a run goes next Petri decides, from what they give back.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use regex::{Captures, Regex};
use runtime::executor::ProcessSpec;
use runtime::frontend;
use runtime::ir::{self, Control, FailureInfo, Outcome, Status};
use runtime::steps::{Step, StepCtx};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use smol_str::SmolStr;
use tokio::sync::{Mutex, Notify};

use super::journal::{About, Journal, Version, first, last, routing_contract};
use super::pi::{Failure, Pi};
use super::process::end;
use super::quoted;
use super::routing::{Directive, Missing, directive};
use super::workflow::{DEAD_END, Extras, RETRY, Source};
use super::worktree::Worktree;
use crate::note;
use frontend_attractor::{Policy, condition, labels};

/// How often an agent is asked again for a verdict that can be read, unless the node says
const CORRECTIONS: usize = 2;
/// What an agent is told when the time of the run is up, as agent-fab tells it
const TIME_UP: &str =
    "The time budget is used up. Finish the current work cleanly in a runnable state and do not start anything new.";
/// How often agent-fab looks whether the time is up, in ms
const STEER_CHECK: u64 = 5000;
/// How much of a command's output is kept for the stages after it, in characters
const OUTPUT: usize = 20_000;

/// What the steps of one run share
pub struct Run {
    pub about: About,
    pub title: String,
    pub ticket: String,
    pub worktree: Worktree,
    /// The pi command
    pub pi: String,
    pub sessions: PathBuf,
    /// By node: the labels of the ways on, and the nodes they lead to
    pub ways: HashMap<String, (Vec<String>, Vec<String>)>,
    /// Where the workflow and what it names with @ are
    pub source: Source,
    pub extras: Extras,
    pub started: Instant,
    pub state: Mutex<State>,
    /// Called when the run is to end at once
    pub stop: Notify,
}

#[derive(Default)]
pub struct State {
    pub journal: Journal,
    threads: BTreeMap<String, Thread>,
    /// Why no other stage could do better
    pub fatal: Option<String>,
    /// The run ended as no edge led on
    pub dead_end: bool,
    /// The agent was told that the time is up
    steered: bool,
    /// The label that a stage chose, for the stages after it: as in agent-fab, the edges of its own node do not
    /// see it yet
    label: Option<(String, Value)>,
}

/// A session of pi that several nodes share
#[derive(Default)]
struct Thread {
    pi: Option<Pi>,
    file: Option<String>,
    /// Its last stage, by its place in the history
    last: Option<usize>,
}

impl State {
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
struct End {
    verdict: Directive,
    summary: Option<String>,
    context: Map<String, Value>,
}

enum Trouble {
    /// The run was cancelled
    Cancelled,
    /// It could not do its work
    Failed(String),
}

impl End {
    fn failed(reason: impl Into<String>, summary: impl Into<String>) -> End {
        let verdict = Directive { outcome: Some("failed".into()), reason: Some(reason.into()), ..Default::default() };
        End { verdict, summary: Some(summary.into()), ..Default::default() }
    }
}

struct Begun {
    at: usize,
    head: Option<String>,
    time: Instant,
}

async fn cancelled(ctx: &mut StepCtx) {
    while let Some(control) = ctx.control.recv().await {
        if matches!(control, Control::Cancel | Control::Kill) {
            return;
        }
    }
    std::future::pending().await
}

async fn wait(limit: Option<u64>) {
    match limit {
        Some(ms) => tokio::time::sleep(Duration::from_millis(ms)).await,
        None => std::future::pending().await,
    }
}

/// How long an agent may take. A test cannot wait for that of the workflow
fn time_limit(config: &AgentConfig) -> Option<u64> {
    let of_test = || std::env::var("AGENT_FAB_RS_TEST_LIMIT_MS").ok()?.parse().ok();
    if cfg!(debug_assertions) { of_test().or(config.timeout_ms) } else { config.timeout_ms }
}

impl Run {
    fn begin(&self, state: &mut State, node: &str, kind: &'static str) -> Begun {
        note(&format!("  {node}"));
        Begun { at: state.journal.begin(node, kind), head: self.worktree.head(), time: Instant::now() }
    }

    /// The commit, the history, and what Petri is told
    /// more: what the run's context gets beside what the stage left
    fn finish(
        &self,
        state: &mut State,
        node: &str,
        begun: Begun,
        ended: Result<End, Trouble>,
        more: Map<String, Value>,
    ) -> Outcome {
        let journal = &mut state.journal;
        let stage = &mut journal.stages[begun.at];
        stage.seconds = begun.time.elapsed().as_secs_f64();
        let ended = match ended {
            Ok(end) => {
                let message = format!("agent-fab({}): {node} #{}", self.about.id, stage.visit);
                if let Err(why) = self.worktree.commit(&message) {
                    note(&format!("    no commit: {why}"));
                }
                end
            }
            Err(Trouble::Failed(why)) => End::failed(why, "error"),
            Err(Trouble::Cancelled) => {
                stage.status = if state.fatal.is_some() { "failed" } else { "cancelled" }.into();
                return Outcome::new(Status::Cancelled, json!({}));
            }
        };
        let End { verdict, mut summary, context } = ended;
        let outcome = verdict.outcome.unwrap_or("succeeded".into());
        let visit = stage.visit;
        let mut updates = more;
        updates.extend(context);
        let ok = outcome == "succeeded" || outcome == "partially_succeeded";
        if ok && self.extras.versions.contains(node) {
            let version = self.publish(&journal.versions, node);
            if let Some(Version { n, .. }) = &version {
                updates.insert("version".into(), (*n).into());
                summary = Some(summary.map_or(format!("v{n}"), |s| format!("{s} · v{n}")));
            }
            journal.versions.extend(version);
        }
        let stage = &mut journal.stages[begun.at];
        stage.status = outcome.clone();
        stage.summary = summary;
        stage.reason = verdict.reason.clone();
        let more = match (&stage.reason, &stage.summary) {
            (Some(text), _) | (None, Some(text)) => format!(": {text}"),
            _ => String::new(),
        };
        note(&format!("    {outcome}{more}"));

        // with it the edge of a review sends the run back to the checks when the review changed files
        let changed = begun.head.is_some() && begun.head != self.worktree.head();
        updates.insert("internal.stage_changed".into(), changed.into());
        // for an edge further on that depends on this verdict, e.g. of the first of two reviews
        let label = verdict.label.as_deref().map(|label| self.label(node, label));
        // none, as in agent-fab: for Petri a missing value is null
        let chosen = (format!("internal.label.{node}"), label.map_or(Value::Null, Value::from));
        updates.extend(state.label.replace(chosen));
        updates.extend(self.times(journal.versions.len(), visit));
        updates.insert("current_node".into(), node.into());
        for (key, value) in &updates {
            if value.is_null() {
                journal.context.shift_remove(key);
            } else {
                journal.context.insert(key.clone(), value.clone());
            }
        }
        journal.context.insert("outcome".into(), outcome.as_str().into());
        journal.context.shift_remove("preferred_label");

        let mut output = json!({ "outcome": outcome });
        if let Some(label) = verdict.label {
            journal.context.insert("preferred_label".into(), label.as_str().into());
            output["preferred_label"] = label.into();
        }
        if !verdict.next.is_empty() {
            output["suggested_next_ids"] = verdict.next.into();
        }
        let status = match outcome.as_str() {
            "failed" => Status::Failure(FailureInfo::new(verdict.reason.unwrap_or_else(|| format!("{node} failed")))),
            "partially_succeeded" => Status::partial_clean(),
            "skipped" => Status::Skipped,
            _ => Status::Success,
        };
        let mut told = Outcome::new(status, output);
        told.context_updates = updates.into_iter().map(|(key, value)| (key.into(), value)).collect();
        told
    }

    /// A tag for what the run has now, unless it had that at the last version already
    fn publish(&self, versions: &[Version], node: &str) -> Option<Version> {
        let n = versions.len() + 1;
        let head = self.worktree.head()?;
        if let Some(last) = versions.last().filter(|last| last.commit == head.trim()) {
            note(&format!("    no change since v{}, no new version", last.n));
            return None;
        }
        let tag = format!("run/{}/v{n}", self.about.id);
        let message = format!("{} – v{n} ({}, {node})", self.title, self.about.workflow);
        match self.worktree.tag(&tag, &message) {
            Ok(commit) => {
                let seconds = self.started.elapsed().as_secs_f64();
                Some(Version { n, tag, commit, node: node.into(), seconds })
            }
            Err(why) => {
                note(&format!("    version v{n} could not be tagged: {why}"));
                None
            }
        }
    }

    /// The label of the edge that a verdict chose, as the workflow writes it
    fn label(&self, node: &str, chosen: &str) -> String {
        let labels = self.ways.get(node).map(|(labels, _)| labels.as_slice()).unwrap_or_default();
        let found = labels.iter().find(|label| same_label(label, chosen));
        found.map_or_else(|| chosen.into(), String::clone)
    }

    /// How much of its time the run has used, and the like, for the conditions of the workflow
    fn times(&self, versions: usize, visit: u32) -> Map<String, Value> {
        let minutes = |ms: u128| (ms as f64 / 6000.0).round() / 10.0;
        let elapsed = self.started.elapsed().as_millis();
        let mut times = Map::new();
        times.insert("internal.elapsed_min".into(), json!(minutes(elapsed)));
        let remaining = self.extras.budget_ms.map(|budget| u128::from(budget).saturating_sub(elapsed));
        if let Some(remaining) = remaining {
            times.insert("internal.remaining_min".into(), json!(minutes(remaining)));
        }
        times.insert("internal.budget_exhausted".into(), (remaining == Some(0)).into());
        // nobody can ask for that in a run without a board
        times.insert("internal.stop_requested".into(), false.into());
        times.insert("internal.version_count".into(), versions.into());
        times.insert("internal.node_visit_count".into(), visit.into());
        times
    }

    /// The time and versions of the run, for an agent, where the workflow has a budget or versions
    fn delivery(&self, journal: &Journal) -> Option<String> {
        let uses_versions = !self.extras.versions.is_empty();
        if self.extras.budget_ms.is_none() && !uses_versions {
            return None;
        }
        let minutes = |ms: u128| {
            let m = ms as f64 / 60_000.0;
            if m >= 10.0 { format!("{}", m.round()) } else { format!("{m:.1}").trim_end_matches(".0").to_string() }
        };
        let mut lines = vec!["## Delivery status".to_string()];
        if let Some(budget) = self.extras.budget_ms.map(u128::from) {
            let remaining = budget.saturating_sub(self.started.elapsed().as_millis());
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
    /// As agent-fab looks every 5 s from the start of the run whether the budget is used up while an agent works
    fn time_up(&self) -> Option<tokio::time::Instant> {
        let budget = self.extras.budget_ms.filter(|_| self.extras.budget_steer)?;
        let now = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let tick = budget.max(now).div_ceil(STEER_CHECK).max(1) * STEER_CHECK;
        Some(tokio::time::Instant::from_std(self.started + Duration::from_millis(tick)))
    }

    async fn command(&self, config: &CommandConfig, ctx: &mut StepCtx) -> Result<End, Trouble> {
        let script = config.script.strip_prefix('@').and_then(|name| self.source.read(name));
        let script = script.ok_or_else(|| Trouble::Failed(format!("No script {}", config.script)))?;
        // one stream, so that what it prints stays in order
        let script = format!("exec 2>&1; {}", with_inputs(&script, &self.ticket));
        let broken = |e: runtime::executor::EnvError| Trouble::Failed(e.to_string());
        let mut process = ctx.env.spawn(ProcessSpec::new("/bin/sh", &["-c", &script])).await.map_err(broken)?;
        let mut lines = process.lines().ok_or_else(|| Trouble::Failed("no output".into()))?;
        let mut output = String::new();
        let ended = async {
            while let Some(line) = lines.recv().await {
                output.push_str(&line.line);
                if line.terminated {
                    output.push('\n');
                }
                if output.len() > 50 * OUTPUT {
                    output = last(&output, 10 * OUTPUT);
                }
            }
            process.wait().await
        };
        let status = tokio::select! {
            status = ended => Some(status.map_err(broken)?),
            () = wait(config.timeout_ms) => None,
            () = cancelled(ctx) => {
                end(&mut *process, &mut lines).await;
                return Err(Trouble::Cancelled);
            }
        };
        let mut ended = match status {
            None => {
                end(&mut *process, &mut lines).await;
                End::failed("Timeout", "Timeout")
            }
            Some(status) if status.is_success() => End { summary: Some("exit 0".into()), ..Default::default() },
            Some(status) => {
                let exit = status.code.map_or("ended by a signal".into(), |code| format!("exit {code}"));
                match fail_line(&output) {
                    Some(line) => End::failed(format!("{exit}: {line}"), line),
                    None => End::failed(&exit, &exit),
                }
            }
        };
        ended.context.insert("command.output".into(), last(&output, OUTPUT).into());
        ended.context.insert("last_stage".into(), config.node.as_str().into());
        Ok(ended)
    }

    async fn agent(
        &self,
        config: &AgentConfig,
        ctx: &mut StepCtx,
        state: &mut State,
        at: usize,
    ) -> Result<End, Trouble> {
        let key = thread_of(config);
        let mut thread = key.as_ref().and_then(|key| state.threads.remove(key)).unwrap_or_default();
        let env = ctx.env.clone();
        let steer = self.time_up().filter(|_| !state.steered);
        let answer = tokio::select! {
            answer = self.ask(config, &*env, &state.journal, at, &mut thread, steer) => Some(answer),
            () = wait(time_limit(config)) => None,
            () = cancelled(ctx) => Some(Err(Trouble::Cancelled.into())),
        };
        let ended = match answer {
            Some(Ok(end)) => Ok(end),
            None => {
                if let Some(mut pi) = thread.pi.take() {
                    let stopped = tokio::select! {
                        stopped = pi.abort() => Some(stopped),
                        () = cancelled(ctx) => None,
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
                let mut end = End::failed("Timeout", "Timeout");
                end.context.insert("last_stage".into(), config.node.as_str().into());
                Ok(end)
            }
            Some(Err(Asking::Model(why))) => {
                state.fatal = Some(why);
                self.stop.notify_one();
                cancelled(ctx).await;
                Err(Trouble::Cancelled)
            }
            Some(Err(Asking::Stopped)) => {
                note("    pi stopped it, so the run ends");
                self.stop.notify_one();
                cancelled(ctx).await;
                Err(Trouble::Cancelled)
            }
            Some(Err(Asking::Trouble(trouble))) => {
                // the next stage of the thread goes on with its session in a new pi
                if let Some(pi) = thread.pi.take() {
                    pi.close().await;
                }
                Err(trouble)
            }
        };
        if let Some(pi) = thread.pi.as_mut() {
            pi.steer = None;
            if std::mem::take(&mut pi.steered) {
                note("    the time is up, and the agent was told");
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

    async fn ask(
        &self,
        config: &AgentConfig,
        env: &dyn runtime::executor::ExecEnv,
        journal: &Journal,
        at: usize,
        thread: &mut Thread,
        steer: Option<tokio::time::Instant>,
    ) -> Result<End, Asking> {
        let mut goes_on = thread.pi.is_some();
        if thread.pi.is_none() {
            let session = thread.file.as_deref().filter(|file| Path::new(file).exists());
            let of = thread_of(config);
            let name = format!("agent-fab · {} · {}", self.title, of.as_deref().unwrap_or(&config.node));
            let model = [
                ("--provider", &config.provider),
                ("--model", &config.model),
                ("--thinking", &config.reasoning_effort),
            ];
            let more: Vec<String> =
                model.into_iter().filter_map(|(flag, v)| Some([flag.into(), v.clone()?])).flatten().collect();
            let pi = Pi::open(env, &self.pi, &self.sessions, &name, session, &more).await.map_err(Trouble::Failed)?;
            goes_on = session.is_some() && pi.file.is_some();
            thread.file = pi.file.clone();
            thread.pi = Some(pi);
        }
        let Some(pi) = &mut thread.pi else { return Err(Trouble::Failed("no pi".into()).into()) };
        pi.steer = steer.map(|at| (at, TIME_UP.into()));
        let unseen = thread.last.map(|last| last + 1);
        let head = match unseen {
            Some(since) if goes_on => journal.news(since),
            _ => Some(journal.preamble(&self.about, unseen)),
        };
        thread.last = Some(at);
        let heads: Vec<String> = head.into_iter().chain(self.delivery(journal)).collect();

        let wants_verdict = config.output_schema.as_ref().is_some_and(|schema| schema == "routing");
        let mut message = if heads.is_empty() { String::new() } else { format!("{}\n\n---\n\n", heads.join("\n\n")) };
        message += &format!("## Task: {}\n{}", config.label, config.prompt);
        if wants_verdict {
            let (labels, nodes) = self.ways.get(&config.node).cloned().unwrap_or_default();
            message += &format!("\n\n{}", routing_contract(&labels, &nodes));
        }
        let mut text = pi.prompt(&message).await?;
        let mut verdict = directive(&text);
        for _ in 0..config.output_retries.unwrap_or(CORRECTIONS) {
            let Err(missing) = &verdict else { break };
            if !wants_verdict {
                break;
            }
            let why = missing.why().map(|why| format!(" ({why})")).unwrap_or_default();
            let again =
                format!("Your response contains no valid routing JSON{why}. Reply now with only the JSON object.");
            text = pi.prompt(&again).await?;
            verdict = directive(&text);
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
        end.context.insert("last_stage".into(), config.node.as_str().into());
        end.context.insert("last_response".into(), first(&text, 200).into());
        end.context.insert(format!("response.{}", config.node), text.into());
        end.context.extend(std::mem::take(&mut end.verdict.context));
        Ok(end)
    }
}

enum Asking {
    Model(String),
    Stopped,
    Trouble(Trouble),
}

impl From<Failure> for Asking {
    fn from(failure: Failure) -> Asking {
        match failure {
            Failure::Model(why) => Asking::Model(why),
            Failure::Stopped => Asking::Stopped,
            Failure::Other(why) => Asking::Trouble(Trouble::Failed(why)),
        }
    }
}

impl From<Trouble> for Asking {
    fn from(trouble: Trouble) -> Asking {
        Asking::Trouble(trouble)
    }
}

/// The inputs of a run in a script, each as one word whatever is in it
fn with_inputs(script: &str, ticket: &str) -> String {
    static INPUT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\{\{\s*inputs\.ticket\s*\}\}").unwrap());
    let quoted = quoted(ticket);
    INPUT.replace_all(script, |_: &Captures| quoted.clone()).into_owned()
}

/// As agent-fab compares labels: without a shortcut such as "[A] ", and whatever the case
fn same_label(a: &str, b: &str) -> bool {
    static SHORTCUT: LazyLock<[Regex; 3]> = LazyLock::new(|| {
        [r"^\[(\w)\]\s*(.*)$", r"^(\w)\)\s*(.*)$", r"^(\w)\s+-\s+(.*)$"].map(|re| Regex::new(re).unwrap())
    });
    let plain = |label: &str| {
        let label = label.trim();
        let text = SHORTCUT.iter().find_map(|re| Some(re.captures(label)?.get(2)?.as_str().trim().to_string()));
        text.unwrap_or_else(|| label.into()).to_lowercase()
    };
    plain(a) == plain(b)
}

/// A line "FAIL: …" in the output says more than the exit code
fn fail_line(output: &str) -> Option<String> {
    static FAIL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\s*(?:FAIL|ERROR|Fehler):\s*(\S.*)$").unwrap());
    let line = output.lines().find_map(|line| FAIL.captures(line))?.get(1)?;
    Some(first(line.as_str().trim(), 200))
}

fn run_of(ctx: &StepCtx) -> Option<Arc<Run>> {
    ctx.capability::<Arc<Run>>().map(|run| (*run).clone())
}

fn no_run() -> Outcome {
    Outcome::failure("this step needs a run")
}

/// Where a run starts and where it ends
pub struct StageStep;

#[derive(Deserialize)]
pub struct StageConfig {
    node: String,
    kind: String,
}

#[async_trait::async_trait]
impl Step for StageStep {
    const NAME: &'static str = "attractor/stage";
    type Config = StageConfig;

    async fn run(&self, config: StageConfig, ctx: StepCtx) -> Outcome {
        let kind = match config.kind.as_str() {
            "start" => "start",
            "exit" => "exit",
            other => return Outcome::failure(format!("A {other} node is not built")),
        };
        match run_of(&ctx) {
            Some(run) => {
                let journal = &mut run.state.lock().await.journal;
                let at = journal.begin(&config.node, kind);
                journal.stages[at].status = "succeeded".into();
                // as agent-fab has them from the start of the run
                let mut updates = Map::new();
                if kind == "start" {
                    updates.insert("internal.run_id".into(), run.about.id.as_str().into());
                    updates.insert("internal.work_dir".into(), run.worktree.path.to_string_lossy().into());
                    updates.extend(run.times(journal.versions.len(), journal.stages[at].visit));
                }
                updates.insert("current_node".into(), config.node.as_str().into());
                journal.context.extend(updates.clone());
                journal.context.insert("outcome".into(), "succeeded".into());
                let mut told = Outcome::new(Status::Success, json!({ "outcome": "succeeded" }));
                told.context_updates = updates.into_iter().map(|(key, value)| (key.into(), value)).collect();
                told
            }
            None => no_run(),
        }
    }
}

pub struct CommandStep;

#[derive(Deserialize)]
pub struct CommandConfig {
    node: String,
    script: String,
    timeout_ms: Option<u64>,
    #[serde(flatten)]
    failure: OnFailure,
}

/// What Petri gives a step for a failure that its node's on_failure may promote
#[derive(Deserialize)]
pub struct OnFailure {
    #[serde(default)]
    on_failure: Option<Policy>,
    /// The node's edges that a failure may take as it is
    #[serde(default)]
    routes: Option<ExplicitRoutes>,
    /// The run's context when the step began
    #[serde(default)]
    kv: Value,
}

/// A node's edges that Petri tries before its failure policy, as it gives them to a step
#[derive(Deserialize)]
struct ExplicitRoutes {
    /// Of the edges with a condition
    #[serde(default)]
    conditions: Vec<String>,
    /// Of the edges without a condition, as Petri compares them
    #[serde(default)]
    labels: Vec<String>,
    /// Where the edges without a condition lead
    #[serde(default)]
    targets: Vec<String>,
}

impl ExplicitRoutes {
    /// Whether one takes the failure as it is, as Petri's own steps decide it: its label or target, or a
    /// condition that holds for the failure
    fn take(&self, output: &Value, kv: &Value, updates: &BTreeMap<SmolStr, Value>) -> bool {
        let label = output["preferred_label"].as_str().map(labels::routing_key);
        if label.is_some_and(|label| self.labels.contains(&label)) {
            return true;
        }
        let suggested = output["suggested_next_ids"].as_array().into_iter().flatten().filter_map(Value::as_str);
        if suggested.into_iter().any(|id| self.targets.iter().any(|target| target == id)) {
            return true;
        }
        let mut run = ir::RunContext::new();
        if let Value::Object(map) = kv {
            run.merge(&map.iter().map(|(key, value)| (SmolStr::new(key), value.clone())).collect());
        }
        run.merge(updates);
        let statics = ir::StaticCtx::new().bind("status", json!("failure")).bind("output", output.clone());
        let env = ir::EvalEnv::new(&Value::Null, &run, &statics);
        self.conditions.iter().any(|text| {
            let mut table = ir::ExprTable::new();
            let mut wrong = frontend::Diagnostics::new();
            let at = frontend::Span::file("condition");
            let expr = condition::lower(text, &mut table, &at, &mut wrong, false);
            expr.is_some_and(|expr| ir::eval_bool(&table, expr, &env).unwrap_or(false))
        })
    }
}

impl OnFailure {
    /// As Petri's own steps do it, and agent-fab in its routing: a failure that no edge of its own takes goes on
    /// as a success under on_failure=succeed, and the stage is a success then
    fn applied(self, mut told: Outcome, journal: &mut Journal) -> Outcome {
        let Status::Failure(info) = &told.status else { return told };
        let outcome = match self.on_failure {
            Some(Policy::Succeed) => "succeeded",
            Some(Policy::PartiallySucceed) => "partially_succeeded",
            _ => return told,
        };
        if self.routes.is_some_and(|routes| routes.take(&told.output, &self.kv, &told.context_updates)) {
            return told;
        }
        told.status = Status::partial(info.clone());
        told.output["outcome"] = outcome.into();
        told.output["promoted"] = "on_failure=succeed promoted a failed outcome to succeeded".into();
        if let Some(stage) = journal.stages.last_mut() {
            stage.status = outcome.into();
        }
        journal.context.insert("outcome".into(), outcome.into());
        told
    }
}

#[async_trait::async_trait]
impl Step for CommandStep {
    const NAME: &'static str = "attractor/command";
    type Config = CommandConfig;

    async fn run(&self, config: CommandConfig, mut ctx: StepCtx) -> Outcome {
        let Some(run) = run_of(&ctx) else { return no_run() };
        let mut state = run.state.lock().await;
        // not a stage: no edge leads on, so a failed stage goes to its retry target, as in agent-fab, else the run ends
        if config.script.strip_prefix('@') == Some(DEAD_END) {
            let failed = state.journal.stages.last().is_some_and(|stage| stage.status == "failed");
            let retries =
                run.ways.get(&config.node).is_some_and(|(labels, _)| labels.iter().any(|label| label == RETRY));
            if failed && retries {
                return Outcome::new(Status::Success, json!({ "outcome": "succeeded", "preferred_label": RETRY }));
            }
            state.dead_end = true;
            return Outcome::new(Status::Failure(FailureInfo::new("no edge leads on")), json!({ "outcome": "failed" }));
        }
        let begun = run.begin(&mut state, &config.node, "command");
        let ended = run.command(&config, &mut ctx).await;
        let told = run.finish(&mut state, &config.node, begun, ended, Map::new());
        config.failure.applied(told, &mut state.journal)
    }
}

pub struct AgentStep;

#[derive(Deserialize)]
pub struct AgentConfig {
    node: String,
    label: String,
    prompt: String,
    fidelity: Option<String>,
    thread_id: Option<String>,
    output_schema: Option<Value>,
    output_retries: Option<usize>,
    timeout_ms: Option<u64>,
    #[serde(flatten)]
    failure: OnFailure,
    model: Option<String>,
    provider: Option<String>,
    reasoning_effort: Option<String>,
}

#[async_trait::async_trait]
impl Step for AgentStep {
    const NAME: &'static str = "attractor/agent";
    type Config = AgentConfig;

    async fn run(&self, config: AgentConfig, mut ctx: StepCtx) -> Outcome {
        let Some(run) = run_of(&ctx) else { return no_run() };
        let mut state = run.state.lock().await;
        let begun = run.begin(&mut state, &config.node, "agent");
        let ended = run.agent(&config, &mut ctx, &mut state, begun.at).await;
        let fidelity = config.fidelity.clone().unwrap_or_else(|| "compact".into());
        let mut more = Map::new();
        more.insert("internal.fidelity".into(), fidelity.into());
        more.extend(thread_of(&config).map(|key| ("internal.thread_id".into(), key.into())));
        let told = run.finish(&mut state, &config.node, begun, ended, more);
        config.failure.applied(told, &mut state.journal)
    }
}

/// The thread whose session a stage goes on with, as agent-fab names it: one of the run without a name
fn thread_of(config: &AgentConfig) -> Option<String> {
    let full = config.fidelity.as_deref() == Some("full");
    full.then(|| config.thread_id.clone().unwrap_or_else(|| "__run__".into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_inputs_and_finds_the_failure() {
        assert_eq!(with_inputs("f={{ inputs.ticket }}", "a'$(x)"), r"f='a'\''$(x)'");
        assert_eq!(fail_line("ok\n  FAIL: 2 tests \r\nERROR: more").as_deref(), Some("2 tests"));
        assert_eq!(fail_line("FAILED: no\nFAIL:"), None);
    }
}
