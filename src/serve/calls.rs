//! The board's calls that the daemon answers (call, as BOARD_CALLS in agent-fab's src/control/protocol.ts
//! lists them): what the board's keys do to a run. Here those for a run that runs or stopped: cancel, steer,
//! resume, and what the board asks before them.

use std::sync::Arc;

use serde_json::Value;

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
        Some("canSteer") => Ok(active.is_some_and(|run| run.can_steer()).into()),
        Some("resumeBlocker") => {
            Ok(start::resume_blocker(board.runs.lock().unwrap().get(&id)).map_or(Value::Null, Value::from))
        }
        Some("resumable") => {
            let runs = board.runs.lock().unwrap();
            let interrupted = runs.states().filter(|s| s.get("status").and_then(Value::as_str) == Some("interrupted"));
            let resumable = interrupted.filter(|s| start::resume_blocker(Some(s)).is_none()).cloned();
            Ok(Value::Array(resumable.map(Value::Object).collect()))
        }
        Some("resume") if !id.is_empty() => start::resume(board, id).await,
        Some("resume") => Err("Run not found".into()),
        Some(name) if BOARD_CALLS.contains(&name) => Err(format!("{name} is not in agent-fab-rs yet")),
        _ => Err(format!("Unknown board call: {}", js_string(name))),
    }
}
