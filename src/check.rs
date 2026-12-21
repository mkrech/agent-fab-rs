//! agent-fab check: what agent-fab says of workflow files, before a board runs them

use std::path::Path;

use crate::workflow::{self, validate};
use crate::{Outcome, exit};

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
