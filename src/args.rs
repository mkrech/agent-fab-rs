//! The commands that read their arguments as agent-fab does, before clap: check, init, serve and stop.
//! agent-fab takes the daemon's options out anywhere first, and refuses an unknown agent; what is left are
//! check's files, also one beginning with - or --, init's own options, and the repo of serve and stop.

use crate::workflow::validate::AGENTS;
use crate::{Outcome, boards, check, exit, init};

/// The options of the daemon
const DAEMON_OPTIONS: [&str; 3] = ["--pi", "--agent", "--worktrees"];

/// Takes every `--name value` or `--name=value` out of the arguments, as agent-fab does, and gives the
/// last value; a value may not begin with -
fn take_option(args: &mut Vec<String>, name: &str) -> Result<Option<String>, String> {
    let mut last = None;
    let inline = format!("{name}=");
    while let Some(i) = args.iter().position(|a| a == name || a.starts_with(&inline)) {
        let value = args[i].strip_prefix(&inline).map(String::from).or_else(|| args.get(i + 1).cloned());
        let Some(value) = value.filter(|v| !v.is_empty() && !v.starts_with('-')) else {
            return Err(format!("{name} needs a value"));
        };
        args.drain(i..if args[i].starts_with(&inline) { i + 1 } else { i + 2 });
        last = Some(value);
    }
    Ok(last)
}

#[cfg(unix)]
const OWN: [&str; 4] = ["check", "init", "serve", "stop"];
#[cfg(not(unix))]
const OWN: [&str; 2] = ["check", "init"];

/// AGENT_FAB_AGENT, unless it is empty
fn agent_from_env() -> Option<String> {
    boards::fab_env("AGENT").map(|a| a.to_string_lossy().into_owned()).filter(|a| !a.is_empty())
}

/// --worktrees, else AGENT_FAB_WORKTREES, unless it is empty
fn worktrees(option: Option<String>) -> Option<String> {
    option.or_else(|| boards::fab_env("WORKTREES").map(|w| w.to_string_lossy().into_owned())).filter(|w| !w.is_empty())
}

/// serve or stop as clap reads them, for arguments that are not UTF-8
#[cfg(unix)]
pub fn daemon_command(command: &str, repo: Option<String>, daemon: crate::repo::DaemonOptions) -> Outcome {
    let rest: Vec<String> = std::iter::once(command.to_string()).chain(repo).collect();
    crate::serve::command(&rest, daemon.agent, agent_from_env(), worktrees(daemon.worktrees), daemon.pi)
}

/// What check, init, serve or stop gives, when the arguments are one of them. None for another command,
/// and for -h or --help, which clap answers
pub fn own(args: &[String]) -> Option<Outcome> {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        return None;
    }
    let mut rest = args.to_vec();
    let mut agent = None;
    let mut worktree_dir = None;
    let mut pi = None;
    let mut taken = Ok(());
    for name in DAEMON_OPTIONS {
        match take_option(&mut rest, name) {
            Ok(value) if name == "--agent" => agent = value,
            Ok(value) if name == "--worktrees" => worktree_dir = value,
            Ok(value) => pi = value,
            Err(why) => {
                taken = Err(why);
                break;
            }
        }
    }
    let usage = |note: String| Some(Outcome { out: String::new(), notes: vec![note], code: exit::USAGE });
    if let Err(why) = taken {
        // what clap makes of the rest is its business, if this is not one of them
        let command = args.iter().find(|a| !a.starts_with('-'));
        return if command.is_some_and(|c| OWN.contains(&c.as_str())) { usage(why) } else { None };
    }
    // serve and stop come after --no-daemon, too; check and init only first, as agent-fab takes them
    let first = rest.first()?;
    let command = match first.as_str() {
        "check" | "init" => first,
        _ => rest.iter().find(|a| *a != "--no-daemon").filter(|c| matches!(c.as_str(), "serve" | "stop"))?,
    }
    .clone();
    let from_env = agent_from_env();
    let known: Vec<&str> = AGENTS.iter().map(|a| a.id).collect();
    for (agent, from) in [(&agent, "--agent"), (&from_env, "AGENT_FAB_AGENT")] {
        if let Some(agent) = agent.as_ref().filter(|a| !known.contains(&a.as_str())) {
            return usage(format!("Unknown agent \"{agent}\" from {from} (available: {})", known.join(", ")));
        }
    }
    let failed = |why| Outcome { out: String::new(), notes: vec![why], code: exit::FAILED };
    Some(match command.as_str() {
        "check" => check::check(&rest[1..]).unwrap_or_else(failed),
        "init" => init::init(&rest[1..], agent.or(from_env)),
        #[cfg(unix)]
        _ => crate::serve::command(&rest, agent, from_env, worktrees(worktree_dir), pi),
        #[cfg(not(unix))]
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(text: &str) -> Vec<String> {
        text.split(' ').map(String::from).collect()
    }

    #[test]
    fn takes_check_and_init_only_first() {
        // agent-fab takes these for its board with too many arguments, which clap answers here
        for args in ["--no-daemon check x.dot", "--no-daemon init --yes .", "--no-daemon foo check"] {
            assert!(own(&words(args)).is_none(), "{args}");
        }
        let checked = own(&words("check no-such.dot")).unwrap();
        assert!(checked.notes[0].contains("no-such.dot"), "{:?}", checked.notes);
    }

    #[cfg(unix)]
    #[test]
    fn takes_serve_and_stop_after_no_daemon() {
        let served = own(&words("--no-daemon serve a b")).unwrap();
        assert_eq!(served.notes, ["Too many arguments: a b (see agent-fab --help)"]);
        assert_eq!(served.code, exit::USAGE);
    }
}
