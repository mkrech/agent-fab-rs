//! Boards that answer on a socket, and the program run against them.
// each test file uses its part
#![allow(dead_code)]

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tempfile::TempDir;

/// A directory of sockets; short, because a socket's path may have about 100 characters
pub fn sockets() -> TempDir {
    tempfile::Builder::new().prefix("fab-rs-").tempdir_in("/tmp").unwrap()
}

/// What the boards in boards.json answer, by request
pub fn boards() -> Vec<Value> {
    serde_json::from_str(include_str!("../fixtures/boards.json")).unwrap()
}

/// Requests and board calls that change nothing
const READS: [&str; 14] = [
    "hello",
    "list",
    "run",
    "backlog",
    "auto_list",
    "auto_preview",
    "subscribe",
    "diff",
    "mergeBlocker",
    "needsUpdate",
    "updateBlocker",
    "deliverBlocker",
    "resumeBlocker",
    "canSteer",
];

/// As scripts/record.mjs answers: some answers are there by the run, pass, ticket … that is asked for
fn answer(board: &Value, method: &str, params: &Value) -> Option<Value> {
    let by = |key: &str| board[method].get(params[key].as_str().unwrap()).cloned();
    match method {
        "call" => {
            let results = &board["call"][params["name"].as_str().unwrap()];
            Some(results.get(params["args"][0].as_str().unwrap()).cloned().unwrap_or(Value::Null))
        }
        "backlog" if params["ticket"].is_string() => {
            let is_it = |t: &&Value| t["id"] == params["ticket"] || t["number"] == params["ticket"];
            let mut ticket = board["backlog"].as_array().unwrap().iter().find(is_it)?.clone();
            ticket["text"] = format!("# {}\n\nText", ticket["title"].as_str().unwrap()).into();
            Some(json!([ticket]))
        }
        "run" | "answer" => by("run"),
        "start_ticket" => by("ticket"),
        "create_ticket" => by("title"),
        "auto_preview" | "auto_start" => by("feature"),
        "auto_stop" | "auto_resume" | "auto_merge" | "auto_deliver" | "auto_discard" => by("pass"),
        _ => board.get(method).cloned(),
    }
}

/// A board that answers as given; "hangs" never answers, "closes" ends the connection. Gives the connections that subscribed
pub fn serve(path: &Path, board: Value) -> Receiver<UnixStream> {
    serve_and_note(path, board, Default::default())
}

/// The same; told gets what changes something
pub fn serve_and_note(path: &Path, board: Value, told: Arc<Mutex<Vec<Value>>>) -> Receiver<UnixStream> {
    let listener = UnixListener::bind(path).unwrap();
    let (subscribed, subscribers) = channel();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let (board, subscribed, told) = (board.clone(), subscribed.clone(), told.clone());
            std::thread::spawn(move || {
                let lines = BufReader::new(stream.try_clone().unwrap()).lines();
                for request in lines.map_while(Result::ok) {
                    let request: Value = serde_json::from_str(&request).unwrap();
                    let (id, method) = (&request["id"], request["method"].as_str().unwrap());
                    if method == "subscribe" && board["list"] != "hangs" {
                        let _ = write!(stream, "{}\n{}\n", json!({ "id": id, "result": true }), runs(&board["list"]));
                        let _ = subscribed.send(stream.try_clone().unwrap());
                        continue;
                    }
                    let params = &request["params"];
                    if !READS.contains(&method) && !READS.contains(&params["name"].as_str().unwrap_or_default()) {
                        told.lock().unwrap().push(json!({ "method": method, "params": params }));
                    }
                    let error = |message: String| json!({ "id": id, "error": { "message": message } });
                    let answer = match answer(&board, method, params) {
                        Some(result) if result == "hangs" => continue,
                        Some(result) if result == "closes" => return,
                        Some(Value::Object(result)) if result.contains_key("$error") => {
                            error(result["$error"].as_str().unwrap().into())
                        }
                        Some(result) => json!({ "id": id, "result": result }),
                        None if method == "run" => error(format!("Run {} not found", params["run"].as_str().unwrap())),
                        None => error(format!("{method}: not known here")),
                    };
                    // an event in between is not the answer
                    let _ = write!(stream, "{}\n{answer}\n", json!({ "event": "other" }));
                }
            });
        }
    });
    subscribers
}

pub fn runs(runs: &Value) -> Value {
    json!({ "event": "runs", "runs": runs })
}

pub fn program(dir: &TempDir, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_agent-fab-rs"));
    command.args(args).env("AGENT_FAB_SOCKET_DIR", dir.path()).env("TZ", "UTC");
    command.env_remove("AGENT_FAB").env_remove("PI_FAB");
    command
}

/// One at a time: on macOS a program that starts meanwhile can inherit the pipes of this one, and then
/// they stay open when the test closes its end
pub fn spawn(command: &mut Command) -> Child {
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    command.spawn().unwrap()
}

pub fn output(command: &mut Command) -> Output {
    spawn(command.stdout(Stdio::piped()).stderr(Stdio::piped())).wait_with_output().unwrap()
}

pub fn text(bytes: &[u8]) -> &str {
    std::str::from_utf8(bytes).unwrap()
}
