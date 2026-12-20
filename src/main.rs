//! A trial of agent-fab's command line in Rust. It talks to the daemon of the agent-fab that is
//! installed, over its control socket, and only reads: nothing here starts, stops or changes anything.

mod boards;
mod client;
mod status;
mod watch;

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, ExitCode};

use clap::{Args, Parser, Subcommand};

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// The repo's daemon, its runs and the autopilot (starts no daemon)
    Status {
        #[command(flatten)]
        which: Which,
        /// The result as JSON on stdout
        #[arg(long)]
        json: bool,
    },
    /// The runs now and after every change, until ^C (starts no daemon)
    Watch {
        #[command(flatten)]
        which: Which,
        /// JSON on stdout, one line per change with all of it
        #[arg(long)]
        json: bool,
        /// End with stdin, too (for a program that starts it)
        #[arg(long)]
        until_eof: bool,
    },
}

#[derive(Args)]
struct Which {
    /// The git repo [default: current directory]
    #[arg(conflicts_with_all = ["repo_option", "all"])]
    repo: Option<PathBuf>,
    /// The git repo, as an option
    #[arg(long = "repo", value_name = "DIR", conflicts_with = "all")]
    repo_option: Option<PathBuf>,
    /// Every board on this machine
    #[arg(long)]
    all: bool,
}

impl Which {
    /// The repo, or none for every board
    fn repo(self) -> Result<Option<String>, String> {
        if self.all { Ok(None) } else { repo_root(self.repo.or(self.repo_option)).map(Some) }
    }
}

/// Of the JSON, as in agent-fab: counts up when a field goes or changes its meaning
pub const JSON_FORMAT: u32 = 1;

/// What status has to say: the result for stdout, notes for stderr, and whether it found something
pub struct Outcome {
    pub out: String,
    pub notes: Vec<String>,
    pub ok: bool,
}

fn main() -> ExitCode {
    let outcome = match Cli::parse().command {
        Commands::Status { which, json } => which.repo().and_then(|repo| status::status(repo.as_deref(), json)),
        Commands::Watch { which, json, until_eof } => which
            .repo()
            .and_then(|repo| watch::watch(&watch::Options { repo: repo.as_deref(), json, until_eof }))
            // it wrote itself what there was
            .map(|()| Outcome { out: String::new(), notes: vec![], ok: true }),
    };
    match outcome {
        Ok(outcome) => {
            if !outcome.out.is_empty() {
                // a reader that is gone (status | head -1) is no failure
                let _ = writeln!(std::io::stdout(), "{}", outcome.out);
            }
            for note in &outcome.notes {
                eprintln!("{note}");
            }
            if outcome.ok { ExitCode::SUCCESS } else { ExitCode::FAILURE }
        }
        Err(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}

/// The top of the git repo that dir is in: boards are known by this path, as git gives it
fn repo_root(dir: Option<PathBuf>) -> Result<String, String> {
    let dir = std::path::absolute(dir.unwrap_or_else(|| PathBuf::from("."))).map_err(|e| e.to_string())?;
    let not_a_repo = || format!("Not a git repo: {}", dir.display());
    if !dir.is_dir() {
        return Err(not_a_repo());
    }
    let git = Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .current_dir(&dir)
        .output()
        .map_err(|_| "git was not found in PATH".to_string())?;
    if !git.status.success() {
        return Err(not_a_repo());
    }
    Ok(String::from_utf8_lossy(&git.stdout).trim().to_string())
}
