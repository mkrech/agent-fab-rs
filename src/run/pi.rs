//! pi as the agent of a run: one `pi --mode rpc`, JSON by line in both directions.

use std::path::Path;
use std::time::Duration;

use runtime::executor::{
    EnvError, ExecEnv, ExitStatus, LineStream, LogLine, ProcessHandle, ProcessSpec, StdinMode, StdinWriter,
};
use runtime::ir::LogStream;
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use tokio::time::{Instant, timeout_at};

use super::journal::last;
use super::process::end;
use super::steps::Order;
use crate::client::parse;

/// How long pi may take to stop when a stage is out of time
const ABORT_GRACE: Duration = Duration::from_secs(30);
/// For what pi said last, after its end: something that it started may keep its output open
const LAST_WORDS: Duration = Duration::from_secs(1);

pub struct Pi {
    process: Box<dyn ProcessHandle>,
    lines: LineStream,
    stdin: StdinWriter,
    stderr: String,
    /// How pi ended, and until when its last words are waited for
    ended: Option<(Result<ExitStatus, EnvError>, Instant)>,
    requests: u32,
    /// Its session, to go on with it later
    pub file: Option<String>,
    /// What it is told once at this time while it works
    pub steer: Option<(Instant, String)>,
    /// Whether it was
    pub steered: bool,
    /// The tokens and the cost of its session so far, as it said after the last prompt
    pub stats: Option<(f64, f64)>,
    /// Whether its dialogs go to the one who reads them, while it works on a prompt
    asking: bool,
}

/// A dialog of one of pi's extensions, and where its answer goes: pi's id of it, and what pi gets
pub struct Dialog {
    pub request: Value,
    pub reply: UnboundedSender<(Value, Value)>,
}

#[derive(Debug)]
pub enum Failure {
    /// The model could not be asked. The next agent could not ask it either, so this ends the run
    Model(String),
    /// pi stopped it, not this run: an extension can do so. There is no whole answer then
    Stopped,
    Other(String),
}

impl From<String> for Failure {
    fn from(why: String) -> Failure {
        Failure::Other(why)
    }
}

impl Pi {
    /// session: the file of one to go on with
    pub async fn open(
        env: &dyn ExecEnv,
        command: &str,
        dir: &Path,
        name: &str,
        session: Option<&str>,
        more: &[String],
    ) -> Result<Pi, String> {
        let dir = dir.to_string_lossy();
        let mut args = vec!["--mode", "rpc", "--session-dir", &*dir, "--name", name];
        args.extend(session.into_iter().flat_map(|file| ["--session", file]));
        args.extend(more.iter().map(String::as_str));
        let spec = ProcessSpec::new(command, &args).with_stdin(StdinMode::Piped);
        let mut process = env.spawn(spec).await.map_err(|e| format!("pi could not be started: {e}"))?;
        let (Some(lines), Some(stdin)) = (process.lines(), process.stdin()) else {
            return Err("pi was started without its output or input".into());
        };
        let mut pi = Pi {
            process,
            lines,
            stdin,
            stderr: String::new(),
            ended: None,
            requests: 0,
            file: None,
            steer: None,
            steered: false,
            stats: None,
            asking: false,
        };
        match pi.request(json!({ "type": "get_state" })).await {
            Ok(state) => pi.file = state["sessionFile"].as_str().map(String::from),
            Err(why) => {
                pi.close().await;
                return Err(why);
            }
        }
        Ok(pi)
    }

    async fn send(&mut self, command: &Value) -> Result<(), String> {
        let line = format!("{command}\n");
        let sent = async {
            self.stdin.write_all(line.as_bytes()).await?;
            self.stdin.flush().await
        };
        // why it is gone is in its output
        match sent.await {
            Ok(()) => Ok(()),
            Err(_) => loop {
                self.next().await?;
            },
        }
    }

    async fn line(&mut self) -> Option<LogLine> {
        if self.ended.is_none() {
            tokio::select! {
                biased;
                line = self.lines.recv() => return line,
                status = self.process.wait() => self.ended = Some((status, Instant::now() + LAST_WORDS)),
            }
        }
        let (_, until) = self.ended.as_ref()?;
        timeout_at(*until, self.lines.recv()).await.ok().flatten()
    }

    /// The next thing pi says. Its dialogs come too while it works on a prompt that someone can answer; else
    /// they get a no
    async fn next(&mut self) -> Result<Value, String> {
        while let Some(line) = self.line().await {
            if line.stream == LogStream::Stderr {
                self.stderr = format!("{}{}\n", last(&self.stderr, 8000), line.line);
                continue;
            }
            // half a character at the end of a text is no reason to miss an answer
            let Some(said) = parse(line.line.as_bytes()) else { continue };
            let asks = matches!(said["method"].as_str(), Some("select" | "confirm" | "input" | "editor"));
            if said["type"] != "extension_ui_request" || (asks && self.asking) {
                return Ok(said);
            } else if asks {
                let no = json!({ "type": "extension_ui_response", "id": said["id"], "cancelled": true });
                let _ = self.stdin.write_all(format!("{no}\n").as_bytes()).await;
                let _ = self.stdin.flush().await;
            }
        }
        let status = match self.ended.take() {
            Some((status, _)) => status,
            None => self.process.wait().await,
        };
        let why = match status {
            Ok(status) => status.code.map_or("by a signal".into(), |code| format!("with code {code}")),
            Err(e) => e.to_string(),
        };
        let stderr = self.stderr.trim();
        let said = if stderr.is_empty() { String::new() } else { format!(": {}", last(stderr, 500)) };
        Err(format!("pi ended {why}{said}"))
    }

    async fn request(&mut self, mut command: Value) -> Result<Value, String> {
        self.requests += 1;
        let id = format!("b{}", self.requests);
        command["id"] = id.as_str().into();
        self.send(&command).await?;
        loop {
            let mut said = self.next().await?;
            if said["type"] == "response" && said["id"] == id.as_str() {
                if said["success"] == false {
                    let why =
                        said["error"].as_str().map_or_else(|| format!("{} failed", command["type"]), String::from);
                    return Err(why);
                }
                return Ok(said["data"].take());
            }
        }
    }

    /// What pi answers in the end. After one that was dropped, abort comes first
    /// dialogs: where pi's dialogs go meanwhile, if someone can answer them
    pub async fn prompt(
        &mut self,
        text: &str,
        orders: &mut UnboundedReceiver<Order>,
        dialogs: Option<&UnboundedSender<Dialog>>,
    ) -> Result<String, Failure> {
        self.asking = dialogs.is_some();
        let said = self.prompting(text, orders, dialogs).await;
        self.asking = false;
        said
    }

    async fn prompting(
        &mut self,
        text: &str,
        orders: &mut UnboundedReceiver<Order>,
        dialogs: Option<&UnboundedSender<Dialog>>,
    ) -> Result<String, Failure> {
        // pi's dialogs, once they are answered
        let (answered, mut answers) = unbounded_channel::<(Value, Value)>();
        // what came after the last answer does not belong to this one
        while let Ok(line) = self.lines.try_recv() {
            if line.stream == LogStream::Stderr {
                self.stderr.push_str(&line.line);
            }
        }
        // unlike request, as the answer may already come before the response
        self.requests += 1;
        let id = format!("b{}", self.requests);
        self.send(&json!({ "type": "prompt", "message": text, "id": id })).await?;
        let mut failed = None;
        let mut open = true;
        // the board's texts that pi has not answered yet, by their id
        let mut asked = std::collections::HashMap::new();
        loop {
            let at = self.steer.as_ref().map(|(at, _)| *at);
            let said = tokio::select! {
                said = self.next() => said?,
                () = until(at) => {
                    // the time is up, and the agent is told so
                    let text = self.steer.take().map(|(_, text)| text).unwrap_or_default();
                    self.order("steer", Some(text.into())).await?;
                    self.steered = true;
                    continue;
                }
                Some((id, payload)) = answers.recv() => {
                    let mut reply = json!({ "type": "extension_ui_response", "id": id });
                    for (key, value) in payload.as_object().into_iter().flatten() {
                        reply[key] = value.clone();
                    }
                    self.send(&reply).await?;
                    continue;
                }
                order = orders.recv(), if open => {
                    match order {
                        Some(Order { kind, message, reply }) => {
                            let id = self.order(kind, message).await?;
                            asked.insert(id, reply);
                        }
                        None => open = false,
                    }
                    continue;
                }
            };
            if said["type"] == "extension_ui_request" {
                if let Some(dialogs) = dialogs {
                    let _ = dialogs.send(Dialog { request: said, reply: answered.clone() });
                }
                continue;
            }
            let answered = said["type"] == "response";
            if let Some(reply) = said["id"].as_str().filter(|_| answered).and_then(|id| asked.remove(id)) {
                let why = || said["error"].as_str().map_or_else(|| "steer failed".to_string(), String::from);
                let _ = reply.send(if said["success"] == false { Err(why()) } else { Ok(true) });
                continue;
            }
            match said["type"].as_str() {
                Some("response") if said["id"] == id.as_str() => {
                    if said["success"] == false {
                        return Err(said["error"].as_str().unwrap_or("prompt failed").to_string().into());
                    }
                    if said["data"]["disposition"] == "handled" {
                        return Ok(String::new());
                    }
                }
                Some("message_end") if said["message"]["role"] == "assistant" => {
                    let message = &said["message"];
                    let why = || message["errorMessage"].as_str().unwrap_or("unknown error").to_string();
                    failed = (message["stopReason"] == "error").then(why);
                }
                Some("agent_settled") if said["aborted"] == true => return Err(Failure::Stopped),
                Some("agent_settled") => break,
                _ => {}
            }
        }
        // what pi asks from here on gets a no, as nobody waits for it any more
        self.asking = false;
        // pi had them, its answer comes no more
        for (_, reply) in asked {
            let _ = reply.send(Ok(true));
        }
        if let Some(why) = failed {
            self.count().await;
            return Err(Failure::Model(format!("Model call failed: {why}")));
        }
        let last = self.request(json!({ "type": "get_last_assistant_text" })).await?;
        self.count().await;
        Ok(last["text"].as_str().or(last.as_str()).unwrap_or_default().into())
    }

    /// A text for the agent while it works; its id, for pi's response
    async fn order(&mut self, kind: &str, message: Option<Value>) -> Result<String, String> {
        self.requests += 1;
        let id = format!("b{}", self.requests);
        let mut order = json!({ "type": kind });
        if let Some(message) = message {
            order["message"] = message;
        }
        order["id"] = id.as_str().into();
        self.send(&order).await?;
        Ok(id)
    }

    /// What the session used so far, as agent-fab asks for it after each prompt; nothing when pi does not say
    async fn count(&mut self) {
        if let Ok(stats) = self.request(json!({ "type": "get_session_stats" })).await {
            let tokens = stats["tokens"]["total"].as_f64().unwrap_or(0.0);
            self.stats = Some((tokens, stats["cost"].as_f64().unwrap_or(0.0)));
        }
    }

    /// Stops the prompt that runs; false if pi does not react, and then it is of no more use
    pub async fn abort(&mut self) -> bool {
        // a prompt that was dropped left it set
        self.asking = false;
        self.requests += 1;
        let id = format!("b{}", self.requests);
        let stopped = async {
            self.send(&json!({ "type": "abort", "id": id })).await?;
            let (mut heard, mut settled) = (false, false);
            while !(heard && settled) {
                let said = self.next().await?;
                heard |= said["type"] == "response" && said["id"] == id.as_str();
                settled |= said["type"] == "agent_settled";
            }
            Ok::<(), String>(())
        };
        tokio::time::timeout(ABORT_GRACE, stopped).await.is_ok_and(|stopped| stopped.is_ok())
    }

    pub async fn close(mut self) {
        drop(self.stdin);
        end(&mut *self.process, &mut self.lines).await;
    }
}

/// Once it is that time; never without one
async fn until(at: Option<tokio::time::Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}
