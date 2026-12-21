//! The commands that read their arguments as agent-fab does, before clap: check and init. agent-fab
//! takes the daemon's options out anywhere first, and refuses an unknown agent; what is left are
//! check's files, also one beginning with - or --, and init's own options.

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

const OWN: [&str; 2] = ["check", "init"];

/// What check or init gives, when the arguments are one of them. None for another command, and for -h
/// or --help, which clap answers
pub fn own(args: &[String]) -> Option<Outcome> {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        return None;
    }
    let mut rest = args.to_vec();
    let mut agent = None;
    let mut taken = Ok(());
    for name in DAEMON_OPTIONS {
        match take_option(&mut rest, name) {
            Ok(value) if name == "--agent" => agent = value,
            Ok(_) => {}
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
    let command = rest.first().filter(|c| OWN.contains(&c.as_str()))?.clone();
    let from_env = boards::fab_env("AGENT").map(|a| a.to_string_lossy().into_owned()).filter(|a| !a.is_empty());
    let known: Vec<&str> = AGENTS.iter().map(|a| a.id).collect();
    for (agent, from) in [(&agent, "--agent"), (&from_env, "AGENT_FAB_AGENT")] {
        if let Some(agent) = agent.as_ref().filter(|a| !known.contains(&a.as_str())) {
            return usage(format!("Unknown agent \"{agent}\" from {from} (available: {})", known.join(", ")));
        }
    }
    let failed = |why| Outcome { out: String::new(), notes: vec![why], code: exit::FAILED };
    Some(match command.as_str() {
        "check" => check::check(&rest[1..]).unwrap_or_else(failed),
        _ => init::init(&rest[1..], agent.or(from_env)),
    })
}
