//! The workflows that a ticket can run: the repo's own in .board/workflows, then agent-fab's, found by name as
//! agent-fab finds them, and their model as agent-fab reads it.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;

use crate::workflow::{BUNDLED_ROOT, Files, Loaded, load_from};

/// The workflow of a ticket that names none
pub const DEFAULT: &str = "implement-ticket";

/// Where a workflow and the files it names with @ are
#[derive(Clone, Debug, PartialEq)]
pub enum Source {
    /// The repo's .board/workflows
    Repo(PathBuf),
    Bundled,
}

impl Source {
    /// A file beside the workflow, or in the home directory for ~/, as agent-fab reads them
    pub fn read(&self, path: &str) -> Option<String> {
        if let Some(path) = path.strip_prefix("~/") {
            return std::fs::read_to_string(std::env::home_dir()?.join(path)).ok();
        }
        match self {
            Source::Repo(dir) => std::fs::read_to_string(dir.join(path)).ok(),
            Source::Bundled => {
                crate::bundled::FILES.iter().find(|(name, _)| *name == path).map(|(_, text)| (*text).into())
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Workflow {
    /// Its file's name without .dot
    pub name: String,
    /// Its file's name
    pub file: String,
    pub source: Source,
    pub text: String,
}

impl Workflow {
    /// Its file: in the repo, or bundled: for one of this program, which agent-fab has where it is installed
    pub fn path(&self) -> PathBuf {
        match &self.source {
            Source::Repo(dir) => dir.join(&self.file),
            Source::Bundled => PathBuf::from(format!("bundled:{}", self.file)),
        }
    }

    /// Its model, with the files it names with @ read in, beside it or in this program
    pub fn loaded(&self) -> Result<Loaded, String> {
        match &self.source {
            Source::Repo(dir) => load_from(&self.text, &dir.join(&self.file), &[], Files::Disk),
            Source::Bundled => load_from(&self.text, &Path::new(BUNDLED_ROOT).join(&self.file), &[], Files::Bundled),
        }
    }
}

/// Its model for a run, unless check finds an error in it: the first, as agent-fab refuses it
pub fn model(found: &Workflow) -> Result<crate::workflow::Workflow, String> {
    let loaded = found.loaded()?;
    let invalid = |why: &str| format!("workflow {} is invalid: {why}", found.name);
    if let Some(error) = loaded.diagnostics.iter().find(|d| d.error) {
        return Err(invalid(&error.message));
    }
    loaded.workflow.ok_or_else(|| invalid("it cannot be read"))
}

/// The workflow of a run, by the path that the board has of it: a file, or bundled: one of this program.
/// None when it is not there
pub fn at(path: &str) -> Option<Workflow> {
    if let Some(file) = path.strip_prefix("bundled:") {
        let (file, text) = crate::bundled::FILES.iter().find(|(name, _)| *name == file)?;
        let name = file.strip_suffix(".dot").unwrap_or(file).to_string();
        return Some(Workflow { name, file: (*file).into(), source: Source::Bundled, text: (*text).into() });
    }
    let path = Path::new(path);
    let text = std::fs::read_to_string(path).ok()?;
    let file = path.file_name()?.to_string_lossy().into_owned();
    let name = file.strip_suffix(".dot").or_else(|| file.strip_suffix(".fabro")).unwrap_or(&file).to_string();
    let dir = path.parent().map(Path::to_path_buf).unwrap_or_default();
    Some(Workflow { name, file, source: Source::Repo(dir), text })
}

struct Found {
    workflow: Workflow,
    graph: Option<String>,
    parsed: Result<bool, String>,
}

/// "quick-ticket", "QuickTicket" and "quick ticket" are the same name
fn key(name: &str) -> String {
    name.to_lowercase().chars().filter(char::is_ascii_alphanumeric).collect()
}

/// The repo's workflows, then those of agent-fab whose names it does not have
fn all(repo: &Path) -> Vec<Found> {
    let mut found = vec![];
    let dir = repo.join(".board").join("workflows");
    let entries = std::fs::read_dir(&dir).into_iter().flatten().flatten();
    let mut files: Vec<String> = entries.filter_map(|entry| entry.file_name().into_string().ok()).collect();
    files.sort();
    let stem = |file: &str| file.strip_suffix(".dot").or_else(|| file.strip_suffix(".fabro")).map(String::from);
    for file in files {
        let (Some(name), Ok(text)) = (stem(&file), std::fs::read_to_string(dir.join(&file))) else { continue };
        found.push(Workflow { name, file, source: Source::Repo(dir.clone()), text });
    }
    let own: BTreeSet<String> = found.iter().map(|workflow| workflow.name.clone()).collect();
    let mut bundled = crate::bundled::FILES;
    // as agent-fab lists a directory
    bundled.sort_by_key(|(file, _)| *file);
    for (file, text) in bundled {
        let Some(name) = file.strip_suffix(".dot").filter(|name| !name.contains('/') && !own.contains(*name)) else {
            continue;
        };
        found.push(Workflow { name: name.into(), file: file.into(), source: Source::Bundled, text: text.into() });
    }
    found.into_iter().map(read).collect()
}

fn read(workflow: Workflow) -> Found {
    match crate::workflow::dot::parse(&workflow.text) {
        Ok(dot) => {
            let takes = takes_ticket(&dot, &workflow.source);
            Found { graph: Some(dot.name.clone()), parsed: Ok(takes), workflow }
        }
        Err(why) => Found { graph: None, parsed: Err(why.message), workflow },
    }
}

/// Whether it asks for {{ inputs.ticket }}, in its goal or stylesheet or in a node's prompt or script, also in
/// the file that one names with @
fn takes_ticket(dot: &crate::workflow::dot::Graph, source: &Source) -> bool {
    static TICKET: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\{\{\s*inputs\.ticket\s*\}\}").unwrap());
    let text = |attrs: &crate::workflow::Attrs, key: &str| {
        let text = attrs.get(key)?.text.clone();
        let file = matches!(key, "prompt" | "script").then(|| text.strip_prefix('@')).flatten();
        file.map_or(Some(text.clone()), |path| source.read(path))
    };
    let graph = ["goal", "model_stylesheet"].into_iter().filter_map(|key| text(&dot.attrs, key));
    let nodes = dot.nodes.values().flat_map(|node| ["prompt", "script"].map(|key| text(&node.attrs, key))).flatten();
    graph.chain(nodes).any(|text| TICKET.is_match(&text))
}

/// The ticket workflow of this name, as agent-fab finds it
pub fn find(repo: &Path, name: &str) -> Result<Workflow, String> {
    let mut all = all(repo);
    let by_file: Vec<usize> = (0..all.len()).filter(|at| key(&all[*at].workflow.name) == key(name)).collect();
    // a copy under another file name may still have the graph name of its original: the file name wins
    let named = if by_file.is_empty() {
        let graph = |at: &usize| all[*at].graph.as_deref().is_some_and(|graph| key(graph) == key(name));
        (0..all.len()).filter(graph).collect()
    } else {
        by_file
    };
    let takes = named.iter().find(|at| all[**at].parsed == Ok(true));
    let Some(&at) = takes.or_else(|| named.iter().find(|at| all[**at].parsed.is_err())) else {
        let mut tickets: Vec<&str> =
            all.iter().filter(|found| found.parsed == Ok(true)).map(|found| &*found.workflow.name).collect();
        tickets.dedup();
        let what = if named.is_empty() { "no workflow" } else { "workflow" };
        let takes = if named.is_empty() { "" } else { " takes no ticket" };
        return Err(format!("{what} {name}{takes}; there are {}", tickets.join(", ")));
    };
    let found = all.swap_remove(at);
    match found.parsed {
        Err(why) => Err(format!("workflow {} is invalid: {why}", found.workflow.name)),
        Ok(_) => Ok(found.workflow),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn own(text: &str) -> Workflow {
        Workflow { name: "w".into(), file: "w.dot".into(), source: Source::Bundled, text: text.into() }
    }

    #[test]
    fn finds_the_repo_s_own_first_and_then_by_graph_name() {
        let dir = tempfile::tempdir().unwrap();
        let workflows = dir.path().join(".board/workflows");
        std::fs::create_dir_all(&workflows).unwrap();
        let ticket = "goal=\"{{ inputs.ticket }}\"";
        std::fs::write(workflows.join("quick-ticket.dot"), format!("digraph Mine {{ graph [{ticket}] }}")).unwrap();
        std::fs::write(workflows.join("copy.dot"), format!("digraph Special {{ graph [{ticket}] }}")).unwrap();
        std::fs::write(workflows.join("plain.dot"), "digraph Plain { a -> b }").unwrap();
        std::fs::write(workflows.join("broken.dot"), "digraph {").unwrap();
        std::fs::create_dir_all(workflows.join("prompts")).unwrap();
        std::fs::write(workflows.join("prompts/mine.md"), "Build {{ inputs.ticket }}").unwrap();
        std::fs::write(workflows.join("by-file.dot"), "digraph F { a [prompt=\"@prompts/mine.md\"] }").unwrap();

        let quick = find(dir.path(), "Quick Ticket").unwrap();
        assert_eq!((quick.source, quick.text.contains("Mine")), (Source::Repo(workflows), true));
        assert_eq!(find(dir.path(), "special").unwrap().name, "copy");
        assert_eq!(find(dir.path(), "by-file").unwrap().name, "by-file");
        assert_eq!(find(dir.path(), "thorough-ticket").unwrap().source, Source::Bundled);
        let refused = |name: &str| find(dir.path(), name).unwrap_err();
        assert!(
            refused("plain").starts_with("workflow plain takes no ticket; there are by-file, copy, quick-ticket, ")
        );
        assert!(refused("nothing").starts_with("no workflow nothing; there are "));
        assert!(refused("broken").starts_with("workflow broken is invalid: "));
    }

    #[test]
    fn refuses_what_agent_fab_refuses() {
        let with = |graph: &str, node: &str| {
            let text = format!(
                "digraph W {{\n  graph [{graph}]\n  start [shape=Mdiamond]\n  exit [shape=Msquare]\n  a [{node}]\n  start -> a -> exit\n}}\n"
            );
            model(&own(&text)).map(|_| ())
        };
        let invalid = |why: &str| Err(format!("workflow w is invalid: {why}"));
        assert_eq!(with("budget=\"1h30m\"", "prompt=p"), invalid("budget \"1h30m\" is not a duration (e.g. 20m, 1h)"));
        assert_eq!(with("goal=x", "prompt=p, version=\"yes\""), invalid("\"a\": version must be true or false"));
        assert_eq!(with("budget=\"5m\", budget_steer=\" TRUE \"", "prompt=p, version=False"), Ok(()));
        let lost = own(
            "digraph L {\n  start [shape=Mdiamond]\n  exit [shape=Msquare]\n  a [prompt=p]\n  start -> a\n  start -> exit\n}\n",
        );
        assert!(model(&lost).err().unwrap().contains("Node \"a\" has no outgoing edge"));
    }

    #[test]
    fn reads_the_files_of_its_own_workflows() {
        let found = find(Path::new("/nowhere"), "implement-ticket").unwrap();
        let loaded = found.loaded().unwrap();
        assert!(loaded.diagnostics.iter().all(|d| !d.error), "{:?}", loaded.diagnostics.first().map(|d| &d.message));
        let model = loaded.workflow.unwrap();
        let prompt = crate::workflow::text(&model.nodes["implement"].attrs, "prompt").unwrap();
        assert!(!prompt.starts_with('@') && prompt.contains("{{"), "{prompt}");
    }
}
