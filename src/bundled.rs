//! agent-fab's example workflows with every file they name, as agent-fab has them in
//! examples/workflows: the ticket workflows that run finds when a repo has none of its own, and
//! what init copies to .board/workflows. They are in the program, so it needs nothing beside it.

macro_rules! bundled {
    ($($name:literal),* $(,)?) => {
        [$(($name, include_str!(concat!("../workflows/", $name)))),*]
    };
}

/// Each file by its path in workflows/, with its text
pub const FILES: [(&str, &str); 29] = bundled![
    "audit-ticket.dot",
    "implement-ticket.dot",
    "lib/deliver-pr.dot",
    "lib/update.dot",
    "prompts/forge/ci-fix.md",
    "prompts/ticket/audit.md",
    "prompts/ticket/feature-audit-review.md",
    "prompts/ticket/feature-audit.md",
    "prompts/ticket/implement.md",
    "prompts/ticket/next-version.md",
    "prompts/ticket/research-review.md",
    "prompts/ticket/research.md",
    "prompts/ticket/review.md",
    "prompts/ticket/second-review.md",
    "prompts/update/resolve.md",
    "quick-ticket.dot",
    "research-ticket.dot",
    "scripts/check.sh",
    "scripts/forge/ci-wait.sh",
    "scripts/forge/pr-create.sh",
    "scripts/ticket/check-audit.sh",
    "scripts/ticket/check-research.sh",
    "scripts/ticket/find-spec.sh",
    "scripts/ticket/next-audit.sh",
    "scripts/ticket/resolve.sh",
    "scripts/update/check-resolved.sh",
    "scripts/update/merge-base.sh",
    "thorough-ticket.dot",
    "versions-ticket.dot",
];

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    fn files(dir: &Path, under: &str, out: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let name = format!("{under}{}", entry.file_name().to_string_lossy());
            if entry.file_type().unwrap().is_dir() {
                files(&entry.path(), &format!("{name}/"), out);
            } else {
                out.push(name);
            }
        }
    }

    #[test]
    fn has_every_file_of_workflows() {
        let mut found = vec![];
        files(&Path::new(env!("CARGO_MANIFEST_DIR")).join("workflows"), "", &mut found);
        found.sort();
        assert_eq!(found, FILES.map(|(name, _)| name.to_string()));
    }
}
