//! A trial of agent-fab's command line in Rust. It talks to the daemon of the agent-fab that is
//! installed, over its control socket: the daemon does the work, this asks it, and the person first.
//! Only run does the work itself, without a daemon.

mod act;
mod args;
mod boards;
mod bundled;
mod check;
mod client;
mod diff;
mod init;
mod log;
mod node;
mod passes;
mod repo;
#[cfg(unix)]
mod run;
mod runs;
#[cfg(unix)]
mod serve;
mod start;
mod status;
mod tickets;
mod tool;
mod watch;
mod workflow;

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, ExitCode};

use clap::error::ErrorKind;
use clap::{Args, CommandFactory, Parser, Subcommand};
use serde::Deserialize;
use serde_json::Value;

#[derive(Parser)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
    #[command(flatten)]
    daemon: repo::DaemonOptions,
}

#[derive(Subcommand)]
enum Commands {
    /// What agent-fab says of workflow files: their errors and warnings
    Check {
        /// The .dot files; as for agent-fab, one may begin with - (also --)
        files: Vec<String>,
    },
    /// Set a repo up step by step: make it if needed (git init, first commit), copy the workflows to
    /// .board/workflows/, write .board/check.sh, ask for the agent (.board/config.json), show check.sh
    /// and commit .board/
    Init {
        /// The repo [default: current directory]
        dir: Option<String>,
        /// Take every default without asking
        #[arg(long, short)]
        yes: bool,
        /// A Node project as the skeleton, when it makes a new repo [default: it asks, plain]
        #[arg(long, overrides_with_all = ["python", "plain"])]
        node: bool,
        /// A Python project as the skeleton
        #[arg(long, overrides_with_all = ["node", "plain"])]
        python: bool,
        /// README and .gitignore alone as the skeleton
        #[arg(long, overrides_with_all = ["node", "python"])]
        plain: bool,
    },
    /// The open tickets
    Tickets {
        /// Only those of this feature
        #[arg(value_parser = word)]
        feature: Option<String>,
        #[command(flatten)]
        common: Common,
    },
    /// A run's stages, last agent response and command output
    Log {
        /// Its id, see status
        #[arg(value_parser = run_id)]
        run: String,
        /// Only the last stages (JSON has them all)
        #[arg(long, value_name = "N", default_value = "30", value_parser = clap::value_parser!(u32).range(1..))]
        stages: u32,
        #[command(flatten)]
        common: Common,
    },
    /// A run's changes against its base branch, as a patch
    Diff {
        /// Its id, see status
        #[arg(value_parser = run_id)]
        run: String,
        /// Only their size
        #[arg(long)]
        stat: bool,
        #[command(flatten)]
        common: Common,
    },
    /// Run a ticket here, without the daemon: in a worktree, until it ends
    #[cfg(unix)]
    Run {
        /// Its id, number or path
        #[arg(value_parser = word)]
        ticket: String,
        /// The workflow to run instead of the one the ticket names, e.g. quick-ticket
        #[arg(long, value_parser = word)]
        workflow: Option<String>,
        /// What the run may reach beyond its worktree
        #[arg(long, value_enum, default_value = "local")]
        isolation: run::Isolation,
        #[command(flatten)]
        common: Common,
    },
    /// Start a ticket's run, e.g. calc/03
    Start {
        /// Its id, number or path
        #[arg(value_parser = word)]
        ticket: String,
        /// Until it has ended; exit code 0 succeeded, 1 failed or stopped, 3 it waits for an answer
        #[arg(long)]
        wait: bool,
        #[command(flatten)]
        common: Common,
    },
    /// Start the autopilot over a feature's ready tickets
    Auto {
        /// A folder under .scratch
        #[arg(value_parser = word)]
        feature: String,
        /// Only these tickets, e.g. 03,05
        #[arg(long, value_name = "NUMBERS", value_parser = numbers)]
        only: Option<Numbers>,
        /// End after so many tickets
        #[arg(long, value_name = "N", value_parser = clap::value_parser!(u32).range(1..))]
        max: Option<u32>,
        /// Start none after so many hours
        #[arg(long, value_name = "N", value_parser = hours)]
        hours: Option<f64>,
        /// Show what it would run, start nothing
        #[arg(long)]
        dry_run: bool,
        /// Until it has ended; exit code 0 finished, 1 halted or stopped, 3 a run waits for an answer
        #[arg(long)]
        wait: bool,
        #[command(flatten)]
        common: Common,
    },
    /// Merge a finished run into its base branch
    Merge(OnRun),
    /// Push a finished run and open a pull or merge request
    Deliver(OnRun),
    /// Delete a finished run's worktree and branch
    Discard {
        /// Its request was merged: finish the run
        #[arg(long)]
        delivered: bool,
        #[command(flatten)]
        on: OnRun,
    },
    /// Stop an active run; its worktree stays
    Cancel(OnRun),
    /// Bring a finished run up to date with its base branch
    Update(OnRun),
    /// Continue a run where it stopped
    Resume(OnRun),
    /// Answer a run's question
    Answer {
        #[command(flatten)]
        on: OnRun,
        /// The key or text of an option
        #[arg(value_parser = word)]
        option: Option<String>,
        /// A note, or the answer where free text is asked for
        #[arg(long)]
        text: Option<String>,
        /// Only if this is still the open question
        #[arg(long, value_name = "ID")]
        question: Option<String>,
    },
    /// Tell the agent of a running run something
    Steer {
        #[command(flatten)]
        on: OnRun,
        #[arg(value_parser = word)]
        message: String,
        /// After its current turn
        #[arg(long)]
        follow_up: bool,
    },
    /// Add a ticket
    New {
        #[arg(value_parser = word)]
        title: String,
        /// Folder under .scratch [default: the one that changed last]
        #[arg(long)]
        feature: Option<String>,
        /// What to build
        #[arg(long)]
        what: Option<String>,
        /// An acceptance criterion; once for each
        #[arg(long)]
        criterion: Vec<String>,
        /// Tickets of the same feature, e.g. 02,03
        #[arg(long, value_name = "NUMBERS")]
        blocked_by: Option<String>,
        #[arg(long)]
        workflow: Option<String>,
        #[command(flatten)]
        asking: Asking,
    },
    /// Stop a running pass of the autopilot
    AutoStop(OnPass),
    /// Continue a pass that halted or was stopped
    AutoResume(OnPass),
    /// Merge a pass's branch
    AutoMerge(OnPass),
    /// Push a pass's branch and open a pull or merge request
    AutoDeliver(OnPass),
    /// Delete a pass's branch
    AutoDiscard(OnPass),
    /// One call of a board tool, for the plugins: JSON on stdin and on stdout
    Tool {
        /// E.g. board_status
        name: Vec<String>,
    },
    /// The repo's daemon in the foreground, until stop, SIGTERM, ^C or idle (AGENT_FAB_IDLE_MINUTES, default
    /// 10, 0 never): it serves the runs saved in the repo, and does not run them yet
    #[cfg(unix)]
    Serve {
        /// The git repo [default: current directory]
        repo: Option<String>,
    },
    /// Stop the repo's daemon, agent-fab's or this one's: active runs are saved as interrupted
    #[cfg(unix)]
    Stop {
        /// The git repo [default: current directory]
        repo: Option<String>,
    },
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
struct Common {
    /// The git repo [default: current directory]
    #[arg(long, value_name = "DIR")]
    repo: Option<PathBuf>,
    /// The result as JSON on stdout
    #[arg(long)]
    json: bool,
}

/// What acts on something asks first
#[derive(Args)]
struct Asking {
    /// Do it without asking
    #[arg(long, short, conflicts_with = "dry_run")]
    yes: bool,
    /// Show the question, do nothing
    #[arg(long)]
    dry_run: bool,
    #[command(flatten)]
    common: Common,
}

#[derive(Args)]
struct OnRun {
    /// Its id, see status
    #[arg(value_parser = run_id)]
    run: String,
    #[command(flatten)]
    asking: Asking,
}

#[derive(Args)]
struct OnPass {
    /// Its id, see status [default: the only one it applies to]
    #[arg(value_parser = run_id)]
    pass: Option<String>,
    #[command(flatten)]
    asking: Asking,
}

#[derive(Clone)]
struct Numbers(Vec<String>);

fn word(text: &str) -> Result<String, String> {
    match text.trim() {
        "" => Err("it is empty".into()),
        word => Ok(word.into()),
    }
}

/// As the board writes it, too: #a3d7d8
fn run_id(text: &str) -> Result<String, String> {
    let id = word(text)?;
    Ok(id.strip_prefix('#').map(String::from).unwrap_or(id))
}

fn list(text: &str) -> Vec<String> {
    text.split(',').map(str::trim).filter(|t| !t.is_empty()).map(String::from).collect()
}

fn numbers(text: &str) -> Result<Numbers, String> {
    match list(text) {
        none if none.is_empty() => Err("it needs ticket numbers, e.g. 03,05".into()),
        numbers => Ok(Numbers(numbers)),
    }
}

fn hours(text: &str) -> Result<f64, String> {
    text.parse().ok().filter(|h: &f64| h.is_finite() && *h > 0.0).ok_or("it needs a number above 0".into())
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

/// What a command has to say: the result for stdout, notes for stderr, and the exit code
pub struct Outcome {
    pub out: String,
    pub notes: Vec<String>,
    pub code: u8,
}

impl Outcome {
    pub fn found(out: String) -> Outcome {
        Outcome { out, notes: vec![], code: exit::OK }
    }
}

/// clap ends with 2 for wrong arguments, too
pub mod exit {
    pub const OK: u8 = 0;
    pub const FAILED: u8 = 1;
    pub const USAGE: u8 = 2;
    pub const QUESTION: u8 = 3;
}

/// Says something on stderr at once; nobody there to read it is no failure
pub fn note(text: &str) {
    let _ = writeln!(std::io::stderr(), "{text}");
}

pub fn pretty(value: &Value) -> Result<String, String> {
    serde_json::to_string_pretty(value).map_err(|e| e.to_string())
}

/// An option of a run's question
#[derive(Deserialize)]
pub struct Choice {
    key: Option<String>,
    text: String,
}

/// "[A] Accept, [R] Reject, or free text"
pub fn choices(options: &[Choice], freeform: bool) -> String {
    let mut choices: Vec<String> = options
        .iter()
        .map(|o| match &o.key {
            Some(key) => format!("[{key}] {}", o.text),
            None => o.text.clone(),
        })
        .collect();
    if freeform {
        choices.push(if choices.is_empty() { "free text" } else { "or free text" }.into());
    }
    choices.join(", ")
}

pub fn column_title(column: &str) -> &str {
    match column {
        "working" => "Working",
        "pending" => "Pending",
        "verify" => "Verify",
        "merge" => "Merge",
        other => other,
    }
}

fn main() -> ExitCode {
    // check and init read their arguments as agent-fab does: a file may begin with -
    let args: Option<Vec<String>> = std::env::args_os().skip(1).map(|a| a.into_string().ok()).collect();
    let checked = args.and_then(|args| args::own(&args));
    let outcome = checked.unwrap_or_else(|| {
        run(Cli::parse()).unwrap_or_else(|message| Outcome {
            out: String::new(),
            notes: vec![message],
            code: exit::FAILED,
        })
    });
    if !outcome.out.is_empty() {
        // a reader that is gone (status | head -1) is no failure
        let _ = writeln!(std::io::stdout(), "{}", outcome.out);
    }
    outcome.notes.iter().for_each(|text| note(text));
    outcome.code.into()
}

fn run(Cli { command, daemon }: Cli) -> Result<Outcome, String> {
    use act::{Action, PassAction, RunAction, act};
    let on_run = |on: OnRun, action| (Action::Run { run: on.run, action }, on.asking);
    let on_pass = |on: OnPass, action| (Action::Pass { action, pass: on.pass }, on.asking);
    let (action, asking) = match command {
        // args::own reads them before clap, which only answers --help for them, and takes those that are not
        // UTF-8; of the skeletons, the last one counts, as in agent-fab
        Commands::Check { files } => return check::check(&files),
        Commands::Init { dir, yes, node, python, plain } => {
            let flags = [(yes, "--yes"), (node, "--node"), (python, "--python"), (plain, "--plain")];
            let args = dir.into_iter().chain(flags.into_iter().filter(|(on, _)| *on).map(|(_, flag)| flag.into()));
            return Ok(init::init(&args.collect::<Vec<_>>(), daemon.agent));
        }
        Commands::Tickets { feature, common } => {
            return tickets::tickets(&the_repo(common.repo, daemon)?, feature.as_deref(), common.json);
        }
        Commands::Log { run, stages, common } => {
            return log::log(&the_repo(common.repo, daemon)?, &run, stages as usize, common.json);
        }
        Commands::Diff { run, stat, common } => {
            return diff::diff(&the_repo(common.repo, daemon)?, &run, stat, common.json);
        }
        Commands::Tool { name } => return tool::tool(&name, daemon),
        #[cfg(unix)]
        Commands::Serve { repo } => return Ok(args::daemon_command("serve", repo, daemon)),
        #[cfg(unix)]
        Commands::Stop { repo } => return Ok(args::daemon_command("stop", repo, daemon)),
        Commands::Status { which, json } => return status::status(which.repo()?.as_deref(), json),
        Commands::Watch { which, json, until_eof } => {
            watch::watch(&watch::Options { repo: which.repo()?.as_deref(), json, until_eof })?;
            // it wrote itself what there was
            return Ok(Outcome::found(String::new()));
        }
        #[cfg(unix)]
        Commands::Run { workflow, ticket, isolation, common } => {
            return run::run(&the_repo(common.repo, daemon)?, workflow.as_deref(), &ticket, isolation, common.json);
        }
        Commands::Start { ticket, wait, common } => {
            return start::start(&the_repo(common.repo, daemon)?, &ticket, wait, common.json);
        }
        Commands::Auto { feature, only, max, hours, dry_run, wait, common } => {
            let limits = start::Limits { only: only.map(|o| o.0), max, hours };
            return start::auto(&the_repo(common.repo, daemon)?, &feature, &limits, dry_run, wait, common.json);
        }
        Commands::Merge(on) => on_run(on, RunAction::Merge),
        Commands::Deliver(on) => on_run(on, RunAction::Deliver),
        Commands::Discard { delivered, on } => on_run(on, RunAction::Discard { delivered }),
        Commands::Cancel(on) => on_run(on, RunAction::Cancel),
        Commands::Update(on) => on_run(on, RunAction::Update),
        Commands::Resume(on) => on_run(on, RunAction::Resume),
        Commands::Answer { on, option, text, question } => {
            if option.is_none() && text.as_ref().is_none_or(|t| t.trim().is_empty()) {
                let message = "answer needs an option, or --text for a question that takes free text";
                Cli::command().error(ErrorKind::MissingRequiredArgument, message).exit();
            }
            on_run(on, RunAction::Answer { option, text: filled(text), question: filled(question) })
        }
        Commands::Steer { on, message, follow_up } => on_run(on, RunAction::Steer { message, follow_up }),
        Commands::New { title, feature, what, criterion, blocked_by, workflow, asking } => {
            let ticket = act::NewTicket {
                title,
                what: filled(what),
                criteria: Some(criterion).filter(|c| !c.is_empty()),
                blocked_by: filled(blocked_by).as_deref().map(list),
                workflow: filled(workflow),
                feature: filled(feature),
            };
            (Action::New(ticket), asking)
        }
        Commands::AutoStop(on) => on_pass(on, PassAction::Stop),
        Commands::AutoResume(on) => on_pass(on, PassAction::Resume),
        Commands::AutoMerge(on) => on_pass(on, PassAction::Merge),
        Commands::AutoDeliver(on) => on_pass(on, PassAction::Deliver),
        Commands::AutoDiscard(on) => on_pass(on, PassAction::Discard),
    };
    let how = act::How { yes: asking.yes, dry_run: asking.dry_run, json: asking.common.json };
    act(&the_repo(asking.common.repo, daemon)?, action, &how)
}

/// Empty is the same as missing
pub fn filled(text: Option<String>) -> Option<String> {
    text.filter(|t| !t.is_empty())
}

fn the_repo(dir: Option<PathBuf>, daemon: repo::DaemonOptions) -> Result<repo::Repo, String> {
    Ok(repo::Repo { path: repo_root(dir)?, daemon })
}

/// The top of the git repo that dir is in: boards are known by this path, as git gives it
pub fn repo_root(dir: Option<PathBuf>) -> Result<String, String> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn has_arguments_that_go_together() {
        Cli::command().debug_assert();
    }
}
