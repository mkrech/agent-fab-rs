//! What the processes of a run may reach beyond its worktree. This is a choice, and what was chosen is never
//! replaced by less: when it is not there, no run starts.

use std::fs::OpenOptions;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use clap::ValueEnum;
use serde::Deserialize;
use serde_json::json;

use super::login::Login;
use super::worktree::{Worktree, git, paths, program};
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
/// In the run's directory, until it ends
pub const GIT_SETTINGS: &str = "gitconfig";
pub const TEMPORARY: &str = "tmp";

/// macOS's mktemp makes a file for which it is given no template in the user's temporary directory, whatever
/// TMPDIR says, also with a prefix (-t), and a fenced run cannot write there; agent-fab's resolve.sh calls it so
const MKTEMP: &str = r#"#!/bin/sh
# by agent-fab-rs, for a fenced run: TMPDIR for a file or directory without a template or directory of its own
skip=
for arg; do
  if [ -n "$skip" ]; then skip=; continue; fi
  case $arg in
    -*t) skip=1 ;;
    -*t*) ;;
    -*p*) exec /usr/bin/mktemp "$@" ;;
    -*) ;;
    *) exec /usr/bin/mktemp "$@" ;;
  esac
done
exec /usr/bin/mktemp -p "${TMPDIR:-/tmp}" "$@"
"#;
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

/// Anthropic's Sandbox Runtime, before there is a worktree
pub struct Srt {
    program: PathBuf,
    additions: Additions,
}

/// How to start something that cannot leave the worktree
#[derive(Default)]
pub struct Fence {
    /// Goes before each command
    pub command: Vec<String>,
    pub env: Vec<(String, String)>,
    pub login: Option<Login>,
}

impl Srt {
    pub fn find(repo: &Path) -> Result<Srt, String> {
        let program = program("srt").ok_or(
            "--isolation srt needs srt, which was not found in PATH: npm install -g @anthropic-ai/sandbox-runtime",
        )?;
        Ok(Srt { program, additions: Additions::of(repo)? })
    }

    /// dir is the run's own directory, where it can write only to sessions, to its copy of pi's settings and
    /// to a directory for temporary files.
    /// agent is the command of pi, which has to start there
    pub fn fence(
        &self,
        repo: &Path,
        worktree: &mut Worktree,
        dir: &Path,
        sessions: &Path,
        agent: &str,
    ) -> Result<Fence, String> {
        worktree.guard()?;
        let home = std::env::home_dir().ok_or("There is no home directory")?;
        let common = git(repo, &["rev-parse", "--path-format=absolute", "--git-common-dir"])?;
        // the rules are for where a path leads to
        let real = |path: &Path| path.canonicalize().unwrap_or(path.into()).to_string_lossy().into_owned();
        let pi = std::env::var_os("PI_CODING_AGENT_DIR").map_or_else(|| home.join(".pi/agent"), PathBuf::from);
        let login = Login::copy(&pi, dir)?;
        let settings = dir.join(GIT_SETTINGS);
        write(&settings, &git_settings(worktree))?;

        let temporary = dir.join(TEMPORARY);
        std::fs::create_dir(&temporary).map_err(|e| format!("{}: {e}", temporary.display()))?;

        let Additions { network, read, write: more } = &self.additions;
        let own = [real(&worktree.path), real(sessions), real(&login.dir), real(&temporary)];
        // the copies of pi's settings have links to its extensions
        let shown = [real(Path::new(common.trim())), real(&pi), real(&settings), real(&home.join(".config/git"))];
        let linked: Vec<String> = login.linked.iter().map(|path| real(path)).collect();
        let allow_read = [&own[..], &shown, &linked, &files_named_by_git(worktree), read, more].concat();
        let allow_write = [&own[..], more].concat();
        let rules = json!({
            "network": { "allowedDomains": network, "deniedDomains": [] },
            "filesystem": {
                "denyRead": ["~"],
                "allowRead": allow_read,
                "allowWrite": allow_write,
                // it says where git finds the repo, also when you call git there later
                "denyWrite": [worktree.path.join(".git"), real(&login.anchor)],
            },
        });
        let file = dir.join("srt.json");
        write(&file, &format!("{rules:#}\n"))?;

        let command = [&self.program, Path::new("--settings"), &file, Path::new("--")];
        let mut command: Vec<String> = command.iter().map(|part| part.to_string_lossy().into_owned()).collect();
        let text = |path: &Path| path.to_string_lossy().into_owned();
        let env = vec![
            // srt itself starts outside, in the worktree
            ("PATH".into(), paths().to_string_lossy().into_owned()),
            ("PI_CODING_AGENT_DIR".into(), text(&login.dir)),
            ("GIT_CONFIG_GLOBAL".into(), text(&settings)),
        ];
        // srt names /tmp/claude for temporary files, whether it is there or not
        command.extend(["/usr/bin/env".into(), format!("TMPDIR={}", text(&temporary))]);
        // within the fence, its relative entries are for the worktree, as without one
        let mut path = std::env::var("PATH").unwrap_or_default();
        if cfg!(target_os = "macos") {
            let bin = temporary.join(".bin");
            write_program(&bin.join("mktemp"), MKTEMP)?;
            path = format!("{}:{path}", text(&bin));
        }
        if *path != *paths() {
            command.push(format!("PATH={path}"));
        }
        let tried = |words: &[&str]| {
            let mut fenced = Command::new(&command[0]);
            fenced.args(&command[1..]).args(words).current_dir(&worktree.path).stdin(Stdio::null());
            let out = fenced.envs(env.iter().cloned()).output().map_err(|e| e.to_string())?;
            let said = [out.stderr, out.stdout].concat();
            if out.status.success() { Ok(()) } else { Err(String::from_utf8_lossy(&said).trim().to_string()) }
        };
        tried(&["true"]).map_err(|why| format!("srt does not work: {why}"))?;

        // the repo says so, and you may not have written it
        let also = |what: &str, names: &[String]| {
            if names.is_empty() { String::new() } else { format!("; {what} {}", names.join(", ")) }
        };
        let (reads, writes) = (also("also reads", read), also("also writes", more));
        note(&format!("As {FILE} says, the run reaches {}{reads}{writes}", network.join(", ")));

        let hidden = hidden(&home, &allow_read);
        let hint = format!("{FILE} can name more folders to \"read\"");
        for words in [&["git", "status", "--short"][..], &[agent, "--version"]] {
            let failed = |why| format!("{} does not start with --isolation srt ({hint}): {why}", words[0]);
            tried(words).map_err(failed)?;
        }
        if !hidden.is_empty() {
            note(&format!("Note: The run cannot use the programs in {}; {hint}", hidden.join(", ")));
        }
        Ok(Fence { command, env, login: Some(login) })
    }
}

/// For you alone, as git's settings can have tokens
fn write(file: &Path, text: &str) -> Result<(), String> {
    let mut options = OpenOptions::new();
    let file_for_you = options.write(true).create_new(true).mode(0o600).open(file);
    file_for_you.and_then(|mut file| file.write_all(text.as_bytes())).map_err(|e| format!("{}: {e}", file.display()))
}

/// A program of the run, for you alone
fn write_program(file: &Path, text: &str) -> Result<(), String> {
    let failed = |e: std::io::Error| format!("{}: {e}", file.display());
    std::fs::create_dir_all(file.parent().unwrap_or(file)).map_err(failed)?;
    let mut options = OpenOptions::new();
    let program = options.write(true).create_new(true).mode(0o700).open(file);
    program.and_then(|mut program| program.write_all(text.as_bytes())).map_err(failed)
}

/// The user's git settings in one file: theirs may be a link or include others, all over the home directory
fn git_settings(worktree: &Worktree) -> String {
    // fails when there are none
    let settings = worktree.git(&["config", "--global", "--includes", "--list", "-z"]).unwrap_or_default();
    let quoted = |text: &str| text.replace('\\', "\\\\").replace('"', "\\\"");
    let mut text = String::new();
    for setting in settings.split('\0').filter(|setting| !setting.is_empty()) {
        // one without a value stands for true
        let (key, value) = setting.split_once('\n').map_or((setting, None), |(key, value)| (key, Some(value)));
        let Some((section, name)) = key.rsplit_once('.') else { continue };
        let (section, of) = section.split_once('.').map_or((section, None), |(section, of)| (section, Some(of)));
        if ["include", "includeif"].contains(&section) {
            continue;
        }
        let of = of.map(|of| format!(" \"{}\"", quoted(of))).unwrap_or_default();
        let value = value.map(|v| format!(" = \"{}\"", quoted(v).replace('\n', "\\n"))).unwrap_or_default();
        text += &format!("[{section}{of}]\n\t{name}{value}\n");
    }
    text
}

/// What the repo's settings include, and the files with what to ignore
fn files_named_by_git(worktree: &Worktree) -> Vec<String> {
    let named = ["core.excludesFile", "core.attributesFile"]
        .map(|name| worktree.git(&["config", "--type=path", "--get", name]).unwrap_or_default().trim().to_string());
    let local = worktree.git(&["config", "--local", "--includes", "--list", "--show-origin", "-z"]).unwrap_or_default();
    let mut files: Vec<String> =
        local.split('\0').filter_map(|text| Some(text.strip_prefix("file:")?.into())).collect();
    files.extend(named);
    files.retain(|file| file.starts_with('/'));
    files.sort();
    files.dedup();
    files
}

/// The folders of PATH that a run cannot read
fn hidden(home: &Path, allowed: &[String]) -> Vec<String> {
    let Ok(home) = home.canonicalize() else { return vec![] };
    let allowed: Vec<PathBuf> = allowed
        .iter()
        .map(|path| path.strip_prefix("~/").map_or_else(|| path.into(), |path| home.join(path)))
        .map(|path| path.canonicalize().unwrap_or(path))
        .collect();
    let mut hidden: Vec<String> = vec![];
    for dir in std::env::split_paths(paths()).filter_map(|dir| dir.canonicalize().ok()) {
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
    fn keeps_every_git_setting() {
        let dir = tempfile::tempdir().unwrap();
        let (repo, other) = (dir.path().join("a"), dir.path().join("b"));
        for dir in [&repo, &other] {
            std::fs::create_dir(dir).unwrap();
            git(dir, &["init", "-q", "-b", "main"]).unwrap();
        }
        let name = ["-c", "user.name=t", "-c", "user.email=t@t.invalid"];
        git(&repo, &[&name[..], &["commit", "-q", "--allow-empty", "-m", "a"]].concat()).unwrap();
        let worktree = Worktree::create(&repo, &dir.path().join("w"), "run/a", "main").unwrap();
        let text = git_settings(&worktree);
        std::fs::write(dir.path().join("config"), &text).unwrap();
        let file = dir.path().join("config");
        let list = |of: &[&str]| {
            let all = git(&other, &[&["config"], of, &["--includes", "--list", "-z"]].concat()).unwrap_or_default();
            all.split('\0').filter(|s| !s.starts_with("include")).map(String::from).collect::<Vec<_>>()
        };
        assert_eq!(list(&["--file", file.to_str().unwrap()]), list(&["--global"]));
    }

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
