//! agent-fab check: what agent-fab says of workflow files, before a board runs them

use std::path::Path;

use crate::workflow::{self, validate};
use crate::{Outcome, boards, exit};

/// The options of the daemon, which agent-fab takes out anywhere before it looks at the command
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

/// agent-fab check, when the arguments are that, read as agent-fab reads them: the daemon's options
/// taken out anywhere, every other argument after check a file, also one beginning with - or --.
/// None for another command, and for -h or --help, which clap answers
pub fn from_args(args: &[String]) -> Option<Outcome> {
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
        // what clap would make of the rest is its business, if this is not check
        let command = args.iter().find(|a| !a.starts_with('-'));
        return if command.is_some_and(|c| c == "check") { usage(why) } else { None };
    }
    if rest.first().is_none_or(|c| c != "check") {
        return None;
    }
    let from_env = boards::fab_env("AGENT").map(|a| a.to_string_lossy().into_owned()).filter(|a| !a.is_empty());
    let known: Vec<&str> = validate::AGENTS.iter().map(|a| a.id).collect();
    for (agent, from) in [(agent, "--agent"), (from_env, "AGENT_FAB_AGENT")] {
        if let Some(agent) = agent.filter(|a| !known.contains(&a.as_str())) {
            return usage(format!("Unknown agent \"{agent}\" from {from} (available: {})", known.join(", ")));
        }
    }
    Some(check(&rest[1..]).unwrap_or_else(|why| Outcome { out: String::new(), notes: vec![why], code: exit::FAILED }))
}

pub fn check(files: &[String]) -> Result<Outcome, String> {
    if files.is_empty() {
        return Ok(Outcome {
            out: String::new(),
            notes: vec!["Please specify at least one workflow file.".into()],
            code: exit::USAGE,
        });
    }
    let mut lines = vec![];
    let mut failed = false;
    for file in files {
        let loaded = workflow::load_file(Path::new(file), &[]);
        let mut loaded = match loaded {
            Ok(loaded) => loaded,
            // agent-fab ends at a file it cannot read, with what it said of those before
            Err(why) => return Ok(Outcome { out: lines.join("\n"), notes: vec![why], code: exit::FAILED }),
        };
        // against the agents agent-fab brings; a board checks against its own again
        if let Some(workflow) = &loaded.workflow {
            loaded.diagnostics.extend(validate::agents(workflow, &validate::AGENTS));
        }
        let errors = loaded.diagnostics.iter().any(|d| d.error);
        let summary = match &loaded.workflow {
            Some(w) => format!("{}, {} nodes, {} edges", w.name, w.nodes.len(), w.edges.len()),
            None => "unreadable".into(),
        };
        lines.push(format!("{} {file} ({summary})", if errors { "✗" } else { "✓" }));
        for d in &loaded.diagnostics {
            let at = if d.line > 0 { format!(" line {}", d.line) } else { String::new() };
            lines.push(format!("  {}{at}: {}", if d.error { "error" } else { "warning" }, d.message));
        }
        failed |= errors;
    }
    Ok(Outcome { out: lines.join("\n"), notes: vec![], code: if failed { exit::FAILED } else { exit::OK } })
}
