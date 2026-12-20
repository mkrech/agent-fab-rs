//! The board of one repo, for the commands that ask it about its tickets and runs, or act on them.

use std::process::{Command, Stdio};

use serde::Deserialize;

use crate::boards::{BoardInfo, socket_dir, socket_path};
use crate::client::{Client, Error};

/// Connects to the repo's board; starts its daemon when none runs
pub fn connect(repo: &str) -> Result<(Client, BoardInfo), String> {
    if started_by_fab() {
        return Err(NOT_FOR_RUNS.into());
    }
    let path = socket_path(repo, &socket_dir()?);
    let client = match Client::connect(&path) {
        Err(Error::NotListening) => {
            start_daemon(repo)?;
            Client::connect(&path)
        }
        connected => connected,
    };
    let mut client = client.map_err(|e| format!("{repo}: {e}"))?;
    let info = client.request("hello").map_err(|e| e.to_string())?;
    let info = BoardInfo::deserialize(&info).map_err(|e| format!("{repo}: {e}"))?;
    Ok((client, info))
}

/// The daemon is that of the agent-fab that is installed, and any of its commands that needs one starts
/// it: with the repo's agent, in a session of its own, with its log. tickets changes nothing otherwise
pub fn start_daemon(repo: &str) -> Result<(), String> {
    let started = Command::new("agent-fab")
        .args(["tickets", "--json", "--repo", repo])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .map_err(|e| format!("No agent-fab daemon runs for {repo}, and agent-fab, which starts it, does not run: {e}"))?;
    if started.status.success() {
        return Ok(());
    }
    let why = String::from_utf8_lossy(&started.stderr).trim().to_string();
    Err(if why.is_empty() { format!("agent-fab could not start its daemon for {repo}") } else { why })
}

pub const NOT_FOR_RUNS: &str = "The agent of a run cannot use the board it runs on";

/// Started by agent-fab, as the agent of a run
pub fn started_by_fab() -> bool {
    ["AGENT_FAB", "PI_FAB"].iter().any(|name| std::env::var_os(name).is_some_and(|v| v == "1"))
}
