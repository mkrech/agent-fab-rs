//! Boards that answer on a socket, and the program run against them.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::sync::Mutex;
use std::sync::mpsc::{Receiver, channel};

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

/// A board that answers as given; "hangs" never answers. Gives the connections that subscribed
pub fn serve(path: &Path, board: Value) -> Receiver<UnixStream> {
    let listener = UnixListener::bind(path).unwrap();
    let (subscribed, subscribers) = channel();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let (board, subscribed) = (board.clone(), subscribed.clone());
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
                    let answer = match board.get(method) {
                        Some(result) if result == "hangs" => continue,
                        Some(result) => json!({ "id": id, "result": result }),
                        None => json!({ "id": id, "error": { "message": format!("Unknown method: {method}") } }),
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
