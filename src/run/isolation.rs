//! What the processes of a run may reach beyond its worktree. This is a choice, and what was chosen is never
//! replaced by less: when it is not there, no run starts.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use clap::ValueEnum;
use serde::Deserialize;
use serde_json::json;

use super::worktree::{Worktree, git};
use crate::note;

#[derive(Clone, Copy, Debug, PartialEq, ValueEnum)]
pub enum Isolation {
    /// None: a run may do all that you may
    Local,
    /// Anthropic's Sandbox Runtime: no writing beyond the worktree, no reading in your home directory, and
    /// only the hosts that .board/isolation.json names
    Srt,
}

/// What a repo's runs may reach in addition, in its main checkout
const FILE: &str = ".board/isolation.json";
const EXAMPLE: &str = r#"e.g. { "network": ["api.anthropic.com"], "read": [], "write": [] }"#;

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Additions {
    network: Vec<String>,
    read: Vec<String>,
    write: Vec<String>,
}

impl Additions {
    fn of(repo: &Path) -> Result<Additions, String> {
        let text = match std::fs::read_to_string(repo.join(FILE)) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => "{}".into(),
            Err(e) => return Err(format!("{FILE}: {e}")),
        };
        let additions: Additions = serde_json::from_str(&text).map_err(|e| format!("{FILE}: {e}; {EXAMPLE}"))?;
        if additions.network.is_empty() {
            return Err(format!(
                "With --isolation srt a run reaches no host, and so no model: name its host in {FILE}, {EXAMPLE}"
            ));
        }
        let wrong = |path: &&String| !path.starts_with("~/") && !path.starts_with('/');
        match additions.read.iter().chain(&additions.write).find(wrong) {
            Some(path) => Err(format!("{FILE}: {path:?} has to start with / or ~/")),
            None => Ok(additions),
        }
    }
}

/// What pi itself writes among its settings. Not the rest: with an extension or a setting of its own an agent
/// would get out, in the next pi that you start
const PI_WRITES: [&str; 4] = ["auth.json", "auth.json.lock", "settings.json.lock", "trust.json.lock"];

/// Anthropic's Sandbox Runtime, before there is a worktree
pub struct Srt {
    program: PathBuf,
    additions: Additions,
}

impl Srt {
    pub fn find(repo: &Path) -> Result<Srt, String> {
        let paths = std::env::var_os("PATH").unwrap_or_default();
        let program = std::env::split_paths(&paths).map(|dir| dir.join("srt")).find(|file| file.is_file());
        let program = program.ok_or(
            "--isolation srt needs srt, which was not found in PATH: npm install -g @anthropic-ai/sandbox-runtime",
        )?;
        Ok(Srt { program, additions: Additions::of(repo)? })
    }

    /// What goes before each command. dir is the run's own directory, where it can write only to sessions.
    /// agent is the command of pi, which has to start there
    pub fn fence(
        &self,
        repo: &Path,
        worktree: &Worktree,
        dir: &Path,
        sessions: &Path,
        agent: &str,
    ) -> Result<Vec<String>, String> {
        let home = std::env::home_dir().ok_or("There is no home directory")?;
        let common = git(repo, &["rev-parse", "--path-format=absolute", "--git-common-dir"])?;
        // the rules are for where a path leads to
        let real = |path: &Path| path.canonicalize().unwrap_or(path.into()).to_string_lossy().into_owned();
        let pi = std::env::var_os("PI_CODING_AGENT_DIR").map_or_else(|| home.join(".pi/agent"), PathBuf::from);
        let pi = real(&pi);

        let Additions { network, read, write } = &self.additions;
        let own = [real(&worktree.path), real(sessions)];
        let settings = [".gitconfig", ".config/git"].map(|name| real(&home.join(name)));
        let common = real(Path::new(common.trim()));
        let allow_read = [&own[..], &settings, &[common, pi.clone()], read, write].concat();
        let allow_write = [&own[..], &PI_WRITES.map(|name| format!("{pi}/{name}")), write].concat();
        let rules = json!({
            "network": { "allowedDomains": network, "deniedDomains": [] },
            "filesystem": {
                "denyRead": ["~"],
                "allowRead": allow_read,
                "allowWrite": allow_write,
                // it says where git finds the repo, also when you call git there later
                "denyWrite": [worktree.path.join(".git")],
            },
        });
        let file = dir.join("srt.json");
        std::fs::write(&file, format!("{rules:#}\n")).map_err(|e| format!("{}: {e}", file.display()))?;

        let fence = [&self.program, Path::new("--settings"), &file, Path::new("--")];
        let fence: Vec<String> = fence.iter().map(|part| part.to_string_lossy().into_owned()).collect();
        let tried = |command: &[&str]| {
            let mut fenced = Command::new(&fence[0]);
            fenced.args(&fence[1..]).args(command).current_dir(&worktree.path).stdin(Stdio::null());
            let out = fenced.output().map_err(|e| e.to_string())?;
            let said = [out.stderr, out.stdout].concat();
            if out.status.success() { Ok(()) } else { Err(String::from_utf8_lossy(&said).trim().to_string()) }
        };
        tried(&["true"]).map_err(|why| format!("srt does not work: {why}"))?;

        let hidden = hidden(&home, &allow_read);
        let hint = format!("{FILE} can name more folders to \"read\"");
        tried(&[agent, "--version"])
            .map_err(|why| format!("{agent} does not start with --isolation srt ({hint}): {why}"))?;
        if !hidden.is_empty() {
            note(&format!("Note: The run cannot use the programs in {}; {hint}", hidden.join(", ")));
        }
        Ok(fence)
    }
}

/// The folders of PATH that a run cannot read
fn hidden(home: &Path, allowed: &[String]) -> Vec<String> {
    let Ok(home) = home.canonicalize() else { return vec![] };
    let allowed: Vec<PathBuf> = allowed
        .iter()
        .map(|path| path.strip_prefix("~/").map_or_else(|| path.into(), |path| home.join(path)))
        .map(|path| path.canonicalize().unwrap_or(path))
        .collect();
    let paths = std::env::var_os("PATH").unwrap_or_default();
    let mut hidden: Vec<String> = vec![];
    for dir in std::env::split_paths(&paths).filter_map(|dir| dir.canonicalize().ok()) {
        let name = dir.to_string_lossy().into_owned();
        if dir.starts_with(&home) && !allowed.iter().any(|path| dir.starts_with(path)) && !hidden.contains(&name) {
            hidden.push(name);
        }
    }
    hidden
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn needs_a_host_and_full_paths() {
        let dir = tempfile::tempdir().unwrap();
        let of = |text: &str| {
            std::fs::create_dir_all(dir.path().join(".board")).unwrap();
            std::fs::write(dir.path().join(FILE), text).unwrap();
            Additions::of(dir.path()).map(|a| (a.network, a.read))
        };
        assert!(Additions::of(dir.path()).unwrap_err().contains("reaches no host"));
        let both = (vec!["a.test".into()], vec!["~/.nvm".into()]);
        assert_eq!(of(r#"{"network": ["a.test"], "read": ["~/.nvm"]}"#), Ok(both));
        assert!(
            of(r#"{"network": ["a.test"], "write": ["../b"]}"#).unwrap_err().contains("\"../b\" has to start with")
        );
        assert!(of(r#"{"networks": ["a.test"]}"#).unwrap_err().contains("unknown field"));
    }
}
