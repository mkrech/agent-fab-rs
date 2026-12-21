//! The runs on a repo's board, as the daemon keeps them: read from .board/runs when it starts, shown to who
//! asks, written back when it stops. As loadPersisted and shutdown in src/board/manager.ts, columnFor in
//! src/board/columns.ts, and summarizeRun and runDetails in src/control/protocol.ts of agent-fab; a state
//! is kept as the JSON it is, so that it is written back as it was read.

use std::path::Path;

use serde_json::{Map, Value, json};

use crate::node::{self, js_string, number_value, to_number, truthy};
use crate::run::backlog::TicketRun;

/// Longest output of a stage that goes with a question
const MAX_DETAILS: usize = 4000;
/// Longest agent response and command output of a run's details (their ends)
const MAX_LOG_TEXT: usize = 8000;

/// The runs in the order agent-fab's Map has them: as their files were read, each id once
pub struct Runs {
    runs: Vec<(Key, Map<String, Value>)>,
    /// the runs read only in part, too deep for the reader, whose files stay as they are
    cut: Vec<Key>,
}

/// A run's id as a key of a JS Map: texts and numbers by value, anything else by itself
#[derive(Clone, PartialEq)]
enum Key {
    Text(String),
    Number(String),
    Other(Option<Value>, usize),
}

fn key(id: Option<&Value>, n: usize) -> Key {
    match id {
        Some(Value::String(id)) => Key::Text(id.clone()),
        Some(Value::Number(id)) => Key::Number(id.to_string()),
        // undefined, null, true and false are each one key; an object or array is one of its own
        Some(other @ (Value::Null | Value::Bool(_))) => Key::Other(Some(other.clone()), 0),
        None => Key::Other(None, 0),
        Some(_) => Key::Other(None, n + 1),
    }
}

/// A run that was active when its program ended: interrupted, its stage cancelled. Err when agent-fab
/// would fail on it, which skips the file
fn interrupt(state: &mut Map<String, Value>, now: f64) -> Result<(), ()> {
    // history.at(-1): an array or a text has it
    if !matches!(state.get("history"), Some(Value::Array(_) | Value::String(_))) {
        return Err(());
    }
    let set = |value: Option<&Value>| value.filter(|v| !v.is_null()).cloned();
    // the end is the last activity: when it was read, not now, or its time would count on
    let end = set(state.get("finishedAt")).or_else(|| set(state.get("updatedAt"))).unwrap_or(number_value(now));
    if let Some(since) = state.get("activeSince") {
        let before = set(state.get("activeMs")).map_or(Some(0.0), |ms| to_number(Some(&ms)));
        let passed = match (to_number(Some(&end)), to_number(Some(since))) {
            (Some(end), Some(since)) => Some((end - since).max(0.0)),
            _ => None,
        };
        let active = before.zip(passed).map_or(f64::NAN, |(before, passed)| before + passed);
        state.insert("activeMs".into(), number_value(active));
        state.shift_remove("activeSince");
    }
    state.insert("status".into(), json!("interrupted"));
    state.insert("error".into(), json!("agent-fab was quit while the run was active"));
    state.insert("finishedAt".into(), end.clone());
    state.shift_remove("pending");
    if let Some(Value::Array(history)) = state.get_mut("history")
        && let Some(Value::Object(last)) = history.last_mut()
        && matches!(last.get("status").and_then(Value::as_str), Some("running" | "waiting"))
    {
        last.insert("status".into(), json!("cancelled"));
        if last.get("endedAt").is_none_or(Value::is_null) {
            last.insert("endedAt".into(), end);
        }
    }
    Ok(())
}

impl Runs {
    /// The runs of .board/runs that are still on the board; one that was active counts as interrupted. A
    /// file that cannot be read is left out
    pub fn load(board: &Path, now: f64) -> Runs {
        let mut runs = Runs { runs: vec![], cut: vec![] };
        let Ok(files) = std::fs::read_dir(board.join("runs")) else { return runs };
        // agent-fab takes them as the file system gives them, which differs from one to another
        let mut files: Vec<_> = files.flatten().map(|file| (file.file_name(), file.path())).collect();
        files.sort();
        for (name, path) in files {
            if !name.to_str().is_some_and(|name| name.ends_with(".json")) {
                continue;
            }
            let Ok(bytes) = std::fs::read(path) else { continue };
            let Ok((Value::Object(mut state), whole)) = node::json_read(&String::from_utf8_lossy(&bytes)) else {
                continue;
            };
            if truthy(state.get("merged")) {
                continue;
            }
            let status = state.get("status").and_then(Value::as_str);
            if matches!(status, Some("running" | "waiting" | "interrupted")) && interrupt(&mut state, now).is_err() {
                continue;
            }
            let key = key(state.get("id"), runs.runs.len());
            runs.cut.retain(|cut| *cut != key);
            if !whole {
                runs.cut.push(key.clone());
            }
            match runs.runs.iter_mut().find(|(k, _)| *k == key) {
                Some((_, there)) => *there = state,
                None => runs.runs.push((key, state)),
            }
        }
        runs
    }

    /// Writes each run to .board/runs again, as agent-fab does when it stops; as far as it can
    pub fn save(&self, board: &Path) {
        let dir = board.join("runs");
        if self.runs.is_empty() || std::fs::create_dir_all(&dir).is_err() {
            return;
        }
        for (_, state) in self.runs.iter().filter(|(key, _)| !self.cut.contains(key)) {
            let file = dir.join(format!("{}.json", js_string(state.get("id"))));
            let _ = std::fs::write(file, format!("{}\n", node::stringify_pretty(&Value::Object(state.clone()))));
        }
    }

    /// The state of a run, by its id
    pub fn get(&self, id: &str) -> Option<&Map<String, Value>> {
        self.runs.iter().find(|(key, _)| *key == Key::Text(id.into())).map(|(_, state)| state)
    }

    pub fn get_mut(&mut self, id: &str) -> Option<&mut Map<String, Value>> {
        self.runs.iter_mut().find(|(key, _)| *key == Key::Text(id.into())).map(|(_, state)| state)
    }

    /// A run of this daemon, new or changed, by its id
    pub fn put(&mut self, state: Map<String, Value>) {
        let key = key(state.get("id"), self.runs.len());
        match self.runs.iter_mut().find(|(k, _)| *k == key) {
            Some((_, there)) => *there = state,
            None => self.runs.push((key, state)),
        }
    }

    /// All of them, in their order
    pub fn states(&self) -> impl Iterator<Item = &Map<String, Value>> {
        self.runs.iter().map(|(_, state)| state)
    }

    /// The newest run of a ticket that is not merged, as agent-fab finds it
    pub fn newest_for_ticket(&self, path: &str) -> Option<TicketRun> {
        let mut found: Vec<&Map<String, Value>> = self
            .runs
            .iter()
            .map(|(_, state)| state)
            .filter(|s| !truthy(s.get("merged")))
            .filter(|s| s.get("inputs").and_then(|i| i.get("ticket")).and_then(Value::as_str) == Some(path))
            .collect();
        let created = |s: &&Map<String, Value>| to_number(s.get("createdAt")).unwrap_or(f64::NAN);
        // sorted by createdAt, newest first, as agent-fab's sort leaves them
        found.sort_by(|a, b| created(b).partial_cmp(&created(a)).unwrap_or(std::cmp::Ordering::Equal));
        let field = |s: &Map<String, Value>, key| s.get(key).cloned().unwrap_or(Value::Null);
        found.first().map(|s| TicketRun { id: field(s, "id"), status: field(s, "status") })
    }

    /// What the board shows of a run
    pub fn summary(&self, state: &Map<String, Value>) -> Value {
        summary(state)
    }

    /// Writes one run to .board/runs, as persistNow does
    pub fn save_one(&self, board: &Path, id: &str) {
        let Some(state) = self.get(id) else { return };
        let dir = board.join("runs");
        if std::fs::create_dir_all(&dir).is_err() {
            return;
        }
        let file = dir.join(format!("{id}.json"));
        let _ = std::fs::write(file, format!("{}\n", node::stringify_pretty(&Value::Object(state.clone()))));
    }

    /// The runs that were active when the daemon stopped, as agent-fab marks them: interrupted
    pub fn interrupt(&mut self, ids: &[String], now: f64) {
        for (_, state) in self.runs.iter_mut() {
            if ids.iter().any(|id| state.get("id").and_then(Value::as_str) == Some(id)) {
                let _ = interrupt(state, now);
            }
        }
    }

    /// What the board shows of each run
    pub fn list(&self) -> Value {
        Value::Array(self.runs.iter().map(|(_, state)| summary(state)).collect())
    }

    /// The details of one, for the request run
    pub fn details(&self, id: &str, now: f64) -> Option<Value> {
        let (_, state) = self.runs.iter().find(|(key, _)| *key == Key::Text(id.into()))?;
        Some(details(state, now))
    }
}

fn text<'a>(state: &'a Map<String, Value>, name: &str) -> Option<&'a str> {
    state.get(name).and_then(Value::as_str)
}

/// Where a run stands: working, pending, verify or merge
fn column(state: &Map<String, Value>) -> &'static str {
    let verify_started = truthy(state.get("verifyStarted"));
    match text(state, "status") {
        Some("waiting") => "pending",
        Some("running") => match text(state, "currentPhase") {
            Some("plan") => "working",
            Some("verify") => "verify",
            Some("work") if verify_started => "verify",
            Some("work") => "working",
            _ if matches!(text(state, "currentType"), Some("command" | "conditional")) => "verify",
            _ if verify_started => "verify",
            _ => "working",
        },
        _ => "merge",
    }
}

fn context<'a>(state: &'a Map<String, Value>, name: &str) -> Option<&'a Value> {
    state.get("context").and_then(|c| c.get(name))
}

fn pr_url(state: &Map<String, Value>) -> Option<String> {
    let url = crate::workflow::trim(context(state, "pr_url")?.as_str()?);
    (!url.is_empty()).then(|| url.to_string())
}

/// Is the run's node the house node of the context's key, or inside it?
fn inside(state: &Map<String, Value>, house: &str) -> bool {
    match (context(state, house).and_then(Value::as_str), text(state, "currentNode")) {
        (Some(house), Some(node)) => node == house || node.starts_with(&format!("{house}/")),
        _ => false,
    }
}

fn length(value: Option<&Value>) -> usize {
    match value {
        Some(Value::Array(items)) => items.len(),
        Some(Value::String(text)) => node::units(text).len(),
        _ => 0,
    }
}

/// Why m cannot merge the run, as agent-fab judges it from the state alone
fn merge_blocker(state: &Map<String, Value>) -> Option<String> {
    if let Some(pr) = pr_url(state) {
        return Some(format!(
            "This run was delivered as a pull/merge request ({pr}); merge it there, then finish the run with d"
        ));
    }
    let status = text(state, "status");
    if status == Some("succeeded") {
        return None;
    }
    if status == Some("failed") && inside(state, "internal.update_node") {
        return None;
    }
    if matches!(status, Some("running" | "waiting")) {
        return Some("The run is still active".into());
    }
    if status == Some("failed") && inside(state, "internal.delivery_node") {
        return None;
    }
    if length(state.get("versions")) > 0 {
        return None;
    }
    Some("Only successfully finished runs or runs with a published version can be merged".into())
}

/// The end of a long text, as runDetails gives it: cut by UTF-16 units, maybe in the middle of a character
fn tail(text: &str) -> String {
    let units = node::units(text);
    if units.len() <= MAX_LOG_TEXT {
        return text.into();
    }
    let end = node::from_units(&units[units.len() - MAX_LOG_TEXT..]);
    format!("… (cut, {} characters in all)\n{end}", units.len())
}

/// {...value}: the fields of an object, the items of an array by their index
fn spread(value: &Value) -> Value {
    match value {
        Value::Object(fields) => Value::Object(fields.clone()),
        Value::Array(items) => {
            Value::Object(items.iter().enumerate().map(|(i, v)| (i.to_string(), v.clone())).collect())
        }
        _ => json!({}),
    }
}

/// Puts the field in, unless it is undefined, as JSON.stringify leaves it out
fn put(to: &mut Map<String, Value>, name: &str, value: Option<&Value>) {
    if let Some(value) = value {
        to.insert(name.into(), value.clone());
    }
}

fn question(pending: &Value) -> Value {
    let mut q = Map::new();
    put(&mut q, "id", pending.get("id"));
    put(&mut q, "kind", pending.get("kind"));
    put(&mut q, "title", pending.get("title"));
    let options = pending.get("options").and_then(Value::as_array).map(|options| {
        options
            .iter()
            .map(|o| {
                let mut option = Map::new();
                if truthy(o.get("key")) {
                    put(&mut option, "key", o.get("key"));
                }
                put(&mut option, "text", o.get("text"));
                Value::Object(option)
            })
            .collect::<Vec<_>>()
    });
    q.insert("options".into(), options.map_or(json!([]), Value::Array));
    put(&mut q, "freeform", pending.get("freeform"));
    put(&mut q, "createdAt", pending.get("createdAt"));
    for name in ["method", "message"] {
        if truthy(pending.get(name)) {
            put(&mut q, name, pending.get(name));
        }
    }
    if truthy(pending.get("details")) {
        let details = js_string(pending.get("details"));
        let units = node::units(&details);
        let details = if units.len() > MAX_DETAILS {
            format!("{}\n… (cut)", node::from_units(&units[..MAX_DETAILS]))
        } else {
            details
        };
        q.insert("details".into(), json!(details));
    }
    Value::Object(q)
}

/// What the board shows of a run (summarizeRun)
fn summary(state: &Map<String, Value>) -> Value {
    let mut s = Map::new();
    let stats = state.get("stats");
    put(&mut s, "id", state.get("id"));
    put(&mut s, "title", state.get("title"));
    put(&mut s, "repoName", state.get("repoName"));
    put(&mut s, "workflow", state.get("workflowName"));
    put(&mut s, "status", state.get("status"));
    let column = column(state);
    s.insert("column".into(), json!(column));
    put(&mut s, "cost", stats.and_then(|s| s.get("cost")));
    put(&mut s, "tokens", stats.and_then(|s| s.get("tokens")));
    for name in ["branch", "baseBranch", "worktree", "createdAt", "updatedAt"] {
        put(&mut s, name, state.get(name));
    }
    let last = match state.get("versions") {
        Some(Value::Array(versions)) => versions.last(),
        _ => None,
    };
    if truthy(last) {
        let version =
            format!("v{} ({})", js_string(last.and_then(|v| v.get("n"))), js_string(last.and_then(|v| v.get("tag"))));
        s.insert("version".into(), json!(version));
    }
    for (name, from) in [("node", "currentNode"), ("error", "error")] {
        if truthy(state.get(from)) {
            put(&mut s, name, state.get(from));
        }
    }
    if let Some(diff) = state.get("diff").filter(|d| truthy(Some(d))) {
        s.insert("diff".into(), spread(diff));
    }
    if let Some(pr) = pr_url(state) {
        s.insert("prUrl".into(), json!(pr));
    }
    if let Some(base) = state.get("baseStatus").filter(|b| truthy(Some(b))) {
        let mut b = Map::new();
        put(&mut b, "branch", state.get("baseBranch"));
        put(&mut b, "behind", base.get("behind"));
        b.insert("conflicts".into(), base.get("conflicts").filter(|c| c.is_array()).cloned().unwrap_or(json!([])));
        s.insert("base".into(), Value::Object(b));
    }
    if column == "merge"
        && let Some(blocker) = merge_blocker(state)
    {
        s.insert("mergeBlocker".into(), json!(blocker));
    }
    // a worktree that is not where the run has it: removed by hand, or by git worktree prune
    if !text(state, "worktree").is_some_and(|w| !w.is_empty() && Path::new(w).exists()) {
        s.insert("worktreeGone".into(), json!(true));
    }
    if let Some(pending) = state.get("pending").filter(|p| truthy(Some(p))) {
        s.insert("question".into(), question(pending));
    }
    Value::Object(s)
}

/// A run in full: its stages, its last agent response and command output (runDetails)
fn details(state: &Map<String, Value>, now: f64) -> Value {
    let mut d = Map::new();
    d.insert("run".into(), summary(state));
    put(&mut d, "goal", state.get("goal"));
    put(&mut d, "workflowPath", state.get("workflowPath"));
    put(&mut d, "history", state.get("history"));
    let active = state.get("activeMs").filter(|v| !v.is_null()).map_or(Some(0.0), |v| to_number(Some(v)));
    let running = match state.get("activeSince") {
        Some(since) if state.get("finishedAt").is_none() => to_number(Some(since)).map(|since| (now - since).max(0.0)),
        _ => Some(0.0),
    };
    d.insert("activeMs".into(), number_value(active.zip(running).map_or(f64::NAN, |(a, r)| a + r)));
    let history = state.get("history").and_then(Value::as_array).map_or(&[][..], Vec::as_slice);
    let response = history.iter().rev().find_map(|stage| {
        let kind = stage.get("type").and_then(Value::as_str);
        let key = format!("response.{}", js_string(stage.get("nodeId")));
        let text = context(state, &key).and_then(Value::as_str);
        text.filter(|_| matches!(kind, Some("agent" | "prompt"))).map(|text| (stage.get("nodeId"), text))
    });
    if let Some((node, text)) = response {
        let mut last = Map::new();
        put(&mut last, "nodeId", node);
        last.insert("text".into(), json!(tail(text)));
        d.insert("lastResponse".into(), Value::Object(last));
    }
    if let Some(out) = context(state, "command.output").and_then(Value::as_str).filter(|o| !o.is_empty()) {
        d.insert("commandOutput".into(), json!(tail(out)));
    }
    put(&mut d, "budgetMs", state.get("budgetMs"));
    if truthy(state.get("resumes")) {
        put(&mut d, "resumes", state.get("resumes"));
    }
    if let Some(Value::Array(versions)) = state.get("versions").filter(|v| length(Some(v)) > 0) {
        let versions = versions.iter().map(|v| {
            let mut version = Map::new();
            put(&mut version, "n", v.get("n"));
            put(&mut version, "tag", v.get("tag"));
            Value::Object(version)
        });
        d.insert("versions".into(), Value::Array(versions.collect()));
    }
    put(&mut d, "finishedAt", state.get("finishedAt"));
    Value::Object(d)
}
