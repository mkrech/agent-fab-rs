//! What Petri runs at the nodes of a workflow: commands and agents as agent-fab does it, with a commit after
//! each. Where a run goes next Petri decides, from what they give back.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use regex::{Captures, Regex};
use runtime::executor::ProcessSpec;
use runtime::ir::{Control, FailureInfo, Outcome, Status};
use runtime::steps::{Step, StepCtx};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio::sync::{Mutex, Notify};

use super::journal::{About, Journal, first, last, routing_contract};
use super::pi::{Failure, Pi};
use super::process::end;
use super::quoted;
use super::routing::{Directive, Missing, directive};
use super::worktree::Worktree;
use crate::note;

/// How often an agent is asked again for a verdict that can be read
const CORRECTIONS: usize = 2;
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
    /// What a workflow names with @
    pub file: fn(&str) -> Option<&'static str>,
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
    fn finish(&self, state: &mut State, node: &str, begun: Begun, ended: Result<End, Trouble>) -> Outcome {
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
        let End { verdict, summary, context } = ended;
        let outcome = verdict.outcome.unwrap_or("succeeded".into());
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
        let mut updates = context;
        updates.insert("internal.stage_changed".into(), changed.into());
        journal.context.extend(updates.clone());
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

    async fn command(&self, config: &CommandConfig, ctx: &mut StepCtx) -> Result<End, Trouble> {
        let script = config.script.strip_prefix('@').and_then(self.file);
        let script = script.ok_or_else(|| Trouble::Failed(format!("No script {}", config.script)))?;
        // one stream, so that what it prints stays in order
        let script = format!("exec 2>&1; {}", with_inputs(script, &self.ticket));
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
        let key = config.thread_id.clone().filter(|_| config.fidelity.as_deref() == Some("full"));
        let mut thread = key.as_ref().and_then(|key| state.threads.remove(key)).unwrap_or_default();
        let env = ctx.env.clone();
        let answer = tokio::select! {
            answer = self.ask(config, &*env, &state.journal, at, &mut thread) => Some(answer),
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
    ) -> Result<End, Asking> {
        let mut goes_on = thread.pi.is_some();
        if thread.pi.is_none() {
            let session = thread.file.as_deref().filter(|file| Path::new(file).exists());
            let of = config.thread_id.as_ref().filter(|_| config.fidelity.as_deref() == Some("full"));
            let name = format!("agent-fab · {} · {}", self.title, of.unwrap_or(&config.node));
            let pi = Pi::open(env, &self.pi, &self.sessions, &name, session).await.map_err(Trouble::Failed)?;
            goes_on = session.is_some() && pi.file.is_some();
            thread.file = pi.file.clone();
            thread.pi = Some(pi);
        }
        let Some(pi) = &mut thread.pi else { return Err(Trouble::Failed("no pi".into()).into()) };
        let unseen = thread.last.map(|last| last + 1);
        let head = match unseen {
            Some(since) if goes_on => journal.news(since),
            _ => Some(journal.preamble(&self.about, unseen)),
        };
        thread.last = Some(at);

        let wants_verdict = config.output_schema.as_ref().is_some_and(|schema| schema == "routing");
        let mut message = head.map(|head| format!("{head}\n\n---\n\n")).unwrap_or_default();
        message += &format!("## Task: {}\n{}", config.label, config.prompt);
        if wants_verdict {
            let (labels, nodes) = self.ways.get(&config.node).cloned().unwrap_or_default();
            message += &format!("\n\n{}", routing_contract(&labels, &nodes));
        }
        let mut text = pi.prompt(&message).await?;
        let mut verdict = directive(&text);
        for _ in 0..CORRECTIONS {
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
                journal.context.insert("outcome".into(), "succeeded".into());
                Outcome::new(Status::Success, json!({ "outcome": "succeeded" }))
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
}

#[async_trait::async_trait]
impl Step for CommandStep {
    const NAME: &'static str = "attractor/command";
    type Config = CommandConfig;

    async fn run(&self, config: CommandConfig, mut ctx: StepCtx) -> Outcome {
        let Some(run) = run_of(&ctx) else { return no_run() };
        let mut state = run.state.lock().await;
        let begun = run.begin(&mut state, &config.node, "command");
        let ended = run.command(&config, &mut ctx).await;
        run.finish(&mut state, &config.node, begun, ended)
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
    timeout_ms: Option<u64>,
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
        run.finish(&mut state, &config.node, begun, ended)
    }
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
