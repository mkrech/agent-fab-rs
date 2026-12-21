//! The board's calls that the daemon answers (call, as BOARD_CALLS in agent-fab's src/control/protocol.ts
//! lists them): what the board's keys do to a run. Here those for a run that runs or stopped: cancel, steer,
//! resume, answer to its question, and what the board asks before them.

use std::path::Path;
use std::sync::Arc;

use serde_json::{Value, json};

use super::{Board, start};
use crate::node::js_string;

/// The calls of agent-fab's board, of which this program has those above so far
const BOARD_CALLS: [&str; 20] = [
    "checkAllModels",
    "createRun",
    "answer",
    "steer",
    "canSteer",
    "cancel",
    "requestStop",
    "setBudget",
    "resumable",
    "resumeBlocker",
    "resume",
    "updateBlocker",
    "update",
    "deliverBlocker",
    "deliver",
    "mergeBlocker",
    "needsUpdate",
    "merge",
    "discard",
    "diff",
];

/// Answers the question that the run asks now: answer in agent-fab's manager.ts. false when it asks none
pub fn answered(board: &Board, id: &str, answer: Value) -> bool {
    let pending =
        board.runs.lock().unwrap().get(id).and_then(|s| s.get("pending")?.get("id")?.as_str().map(String::from));
    let active = board.active.lock().unwrap().get(id).cloned();
    match (active, pending) {
        (Some(run), Some(question)) => run.answer(&question, answer),
        _ => false,
    }
}

/// The request answer, as a client of the board answers a run's question with a choice, a text or both:
/// resolveAnswer and answer in agent-fab's src/control/server.ts
pub fn answer(board: &Board, params: Option<&serde_json::Map<String, Value>>) -> Result<Value, String> {
    let given = |key: &str| params.and_then(|p| p.get(key));
    let run = given("run").and_then(Value::as_str).ok_or("answer needs params.run")?;
    let answer = {
        let runs = board.runs.lock().unwrap();
        let state = runs.get(run).ok_or_else(|| format!("No run {run} on this board"))?;
        let status = js_string(state.get("status"));
        let q = state.get("pending").filter(|q| crate::node::truthy(Some(q)));
        let q = q.ok_or_else(|| format!("Run {run} has no open question (status: {status})"))?;
        let title = js_string(q.get("title"));
        // whatever it is, unless it is empty: a number is no id either
        let asked = given("question").filter(|asked| crate::node::truthy(Some(asked)));
        if asked.is_some_and(|asked| Some(asked) != q.get("id")) {
            return Err(format!("Run {run} has a newer question: {title}"));
        }
        let text = given("text").and_then(Value::as_str).map(str::trim).filter(|t| !t.is_empty());
        let choice = given("choice").and_then(Value::as_str).map(str::trim).filter(|c| !c.is_empty());
        let options = q.get("options").and_then(Value::as_array).cloned().unwrap_or_default();
        let field = |o: &Value, key: &str| o.get(key).and_then(Value::as_str).map(String::from);
        let list: Vec<String> = options
            .iter()
            .map(|o| match field(o, "key") {
                Some(key) => format!("[{key}] {}", js_string(o.get("text"))),
                None => js_string(o.get("text")),
            })
            .collect();
        let list = list.join(", ");
        let freeform = q.get("freeform") == Some(&Value::Bool(true));
        if let Some(choice) = choice {
            let lower = choice.to_lowercase();
            let found = options
                .iter()
                .find(|o| field(o, "key").is_some_and(|key| key == choice.to_uppercase()))
                .or_else(|| options.iter().find(|o| field(o, "text").is_some_and(|t| t.to_lowercase() == lower)))
                .or_else(|| options.iter().find(|o| field(o, "value").is_some_and(|v| v.to_lowercase() == lower)));
            let Some(option) = found else {
                let list = if list.is_empty() { "none (free text)".into() } else { list };
                return Err(format!("\"{choice}\" is not an option of \"{title}\". Options: {list}"));
            };
            let mut answer = json!({ "value": option.get("value").cloned().unwrap_or(Value::Null) });
            if let Some(text) = text {
                answer["text"] = text.into();
            }
            answer
        } else {
            let Some(text) = text else {
                let or = if freeform { " or a text" } else { "" };
                let list = if list.is_empty() { String::new() } else { format!(". Options: {list}") };
                return Err(format!("Give a choice{or} for \"{title}\"{list}"));
            };
            if !freeform && !options.is_empty() {
                return Err(format!("\"{title}\" needs a choice: {list}"));
            }
            json!({ "text": text })
        }
    };
    if !answered(board, run, answer) {
        return Err(format!("Run {run} no longer waits for an answer"));
    }
    Ok(json!({ "ok": true }))
}

/// The answer to call with this name and these arguments, as agent-fab's manager gives it
pub async fn call(board: Arc<Board>, name: Option<&Value>, args: &[Value]) -> Result<Value, String> {
    let id = args.first().and_then(Value::as_str).unwrap_or_default().to_string();
    let active = board.active.lock().unwrap().get(&id).cloned();
    match name.and_then(Value::as_str) {
        Some("cancel") => {
            // the run ends as cancelled, in a moment
            if let Some(run) = active {
                run.stop.notify_one();
            }
            Ok(Value::Null)
        }
        Some("steer") => {
            // as manager.steer takes it: steer when the board says so or gives no mode, else follow-up
            let kind = match args.get(2) {
                None => "steer",
                Some(mode) if mode == "steer" => "steer",
                Some(_) => "follow_up",
            };
            match active {
                Some(run) => run.steer(kind, args.get(1).cloned()).await.map(Value::from),
                None => Ok(false.into()),
            }
        }
        Some("answer") => Ok(answered(&board, &id, args.get(1).cloned().unwrap_or(Value::Null)).into()),
        Some("canSteer") => Ok(active.is_some_and(|run| run.can_steer()).into()),
        Some("resumeBlocker") => {
            let state = board.runs.lock().unwrap().get(&id).cloned();
            Ok(start::resume_blocker(Path::new(&board.repo), state.as_ref()).map_or(Value::Null, Value::from))
        }
        Some("resumable") => {
            let runs: Vec<_> = board.runs.lock().unwrap().states().cloned().collect();
            let interrupted =
                runs.into_iter().filter(|s| s.get("status").and_then(Value::as_str) == Some("interrupted"));
            let resumable = interrupted.filter(|s| start::resume_blocker(Path::new(&board.repo), Some(s)).is_none());
            Ok(Value::Array(resumable.map(Value::Object).collect()))
        }
        Some("resume") if !id.is_empty() => start::resume(board, id).await,
        Some("resume") => Err("Run not found".into()),
        Some("updateBlocker") => {
            let board = board.clone();
            let why = tokio::task::spawn_blocking(move || start::update_blocker(&board, &id)).await;
            Ok(why.map_err(|e| e.to_string())?.map_or(Value::Null, Value::from))
        }
        Some("update") => start::update(board, id).await,
        Some("needsUpdate") => {
            let board = board.clone();
            tokio::task::spawn_blocking(move || start::needs_update(&board, &id)).await.map_err(|e| e.to_string())?
        }
        Some(name) if BOARD_CALLS.contains(&name) => Err(format!("{name} is not in agent-fab-rs yet")),
        _ => Err(format!("Unknown board call: {}", js_string(name))),
    }
}
