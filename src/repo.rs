//! The board of one repo, for the commands that ask it about its tickets and runs, or act on them.

use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use serde::Deserialize;

use crate::boards::{BoardInfo, fab_env, socket_dir, socket_path};
use crate::client::{Client, Error};
use crate::note;

/// agent-fab itself gives its daemon 15 s, and then says what its log has
const START_TIMEOUT: Duration = Duration::from_secs(30);

pub struct Repo {
    /// As git names it
    pub path: String,
    pub daemon: DaemonOptions,
}

/// With what a daemon is started, and what run goes by; a daemon that runs keeps its own
#[derive(clap::Args, Default)]
#[command(next_help_heading = "For run, and when this starts the daemon")]
pub struct DaemonOptions {
    /// The pi command
    #[arg(long, global = true, value_name = "COMMAND")]
    pub pi: Option<String>,
    /// The agent of nodes without one
    #[arg(long, global = true, value_parser = ["pi", "opencode"])]
    pub agent: Option<String>,
    /// The directory for the worktrees of new runs
    #[arg(long, global = true, value_name = "DIR")]
    pub worktrees: Option<String>,
}

/// Connects to the repo's board; starts its daemon when none runs
pub fn connect(repo: &Repo) -> Result<(Client, BoardInfo), String> {
    if started_by_fab() {
        return Err(NOT_FOR_RUNS.into());
    }
    let Repo { path: name, daemon } = repo;
    let path = socket_path(name, &socket_dir()?);
    let client = match Client::connect(&path) {
        Err(Error::NotListening) if !starts_daemons() => {
            return Err(format!(
                "No agent-fab runs for {name}, and none is started: AGENT_FAB_DAEMON or AGENT_FAB_CONTROL is 0"
            ));
        }
        Err(Error::NotListening) => {
            start_daemon(repo)?;
            Client::connect(&path)
        }
        connected => connected,
    };
    let mut client = client.map_err(|e| format!("{name}: {e}"))?;
    let info = client.request("hello").map_err(|e| e.to_string())?;
    let info = BoardInfo::deserialize(&info).map_err(|e| format!("{name}: {e}"))?;
    if let (Some(wanted), Some(running)) = (&daemon.agent, &info.agent)
        && wanted != running
    {
        note(&format!(
            "Note: The daemon runs with agent {running}, not {wanted} (from --agent): it keeps the agent it \
             started with. agent-fab stop once no run is active, then agent-fab."
        ));
    }
    Ok((client, info))
}

/// Switched off for who wants the runs in the board's own process
pub fn starts_daemons() -> bool {
    !["DAEMON", "CONTROL"].iter().any(|name| fab_env(name).is_some_and(|v| v == "0"))
}

/// The daemon is that of the agent-fab that is installed, and any of its commands that needs one starts
/// it: with the repo's agent, in a session of its own, with its log. tickets changes nothing otherwise
pub fn start_daemon(repo: &Repo) -> Result<(), String> {
    let Repo { path, daemon } = repo;
    let mut command = Command::new("agent-fab");
    command.args(["tickets", "--json", "--repo", path]);
    for (option, value) in [("--pi", &daemon.pi), ("--agent", &daemon.agent), ("--worktrees", &daemon.worktrees)] {
        if let Some(value) = value {
            command.args([option, value]);
        }
    }
    let ended = run(&mut command, START_TIMEOUT).map_err(|e| {
        format!("No agent-fab daemon runs for {path}, and agent-fab, which starts it, does not run: {e}")
    })?;
    match ended {
        Some((true, _)) => Ok(()),
        Some((false, why)) if !why.is_empty() => Err(why),
        Some(_) => Err(format!("agent-fab could not start its daemon for {path}")),
        None => Err(format!(
            "agent-fab did not start its daemon for {path} within {} s; see {path}/.board/daemon.log",
            START_TIMEOUT.as_secs()
        )),
    }
}

/// Whether the command succeeded, and what it said on stderr; none if it took too long and was ended
fn run(command: &mut Command, limit: Duration) -> std::io::Result<Option<(bool, String)>> {
    let mut child = command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn()?;
    let (said, hear) = channel();
    if let Some(mut stderr) = child.stderr.take() {
        std::thread::spawn(move || {
            let mut text = Vec::new();
            let _ = stderr.read_to_end(&mut text);
            let _ = said.send(String::from_utf8_lossy(&text).trim().to_string());
        });
    }
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            // what it started may still hold its stderr
            let text = hear.recv_timeout(Duration::from_secs(1)).unwrap_or_default();
            return Ok(Some((status.success(), text)));
        }
        if start.elapsed() >= limit {
            child.kill()?;
            child.wait()?;
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

pub const NOT_FOR_RUNS: &str = "The agent of a run cannot use the board it runs on";

/// Started by agent-fab, as the agent of a run
pub fn started_by_fab() -> bool {
    ["AGENT_FAB", "PI_FAB"].iter().any(|name| std::env::var_os(name).is_some_and(|v| v == "1"))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn does_not_wait_for_a_command_that_hangs() {
        let sh = |script: &str, ms| run(Command::new("sh").args(["-c", script]), Duration::from_millis(ms)).unwrap();
        let start = Instant::now();
        assert_eq!(sh("exec sleep 60", 50), None);
        assert_eq!(sh("echo why >&2; exit 3", 20_000), Some((false, "why".into())));
        // what it leaves behind has its stderr, too
        assert_eq!(sh("sleep 30 & exit 0", 20_000), Some((true, String::new())));
        assert!(start.elapsed() < Duration::from_secs(20));
    }
}
