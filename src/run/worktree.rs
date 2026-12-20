//! The git worktree of a run, on a branch of its own, with a commit after every stage.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// What git says, or why it failed
pub fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    said(Command::new("git").args(args).current_dir(dir), args)
}

fn said(command: &mut Command, args: &[&str]) -> Result<String, String> {
    let out = command.stdin(Stdio::null()).output().map_err(|e| format!("git: {e}"))?;
    if !out.status.success() {
        return Err(format!("git {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The branch the run starts from and goes back to
pub fn current_branch(repo: &Path) -> Result<String, String> {
    if git(repo, &["rev-parse", "--verify", "HEAD"]).is_err() {
        return Err("The repo has no commit yet; please create an initial commit first".into());
    }
    match git(repo, &["rev-parse", "--abbrev-ref", "HEAD"])?.trim() {
        "HEAD" => Err("The repo is in detached HEAD state; please check out a branch".into()),
        branch => Ok(branch.into()),
    }
}

pub struct Worktree {
    pub path: PathBuf,
    /// Its part of the repo's .git
    git_dir: PathBuf,
    /// Its agents cannot leave it, and must not get out through the calls of git here either: these run
    /// outside, in a directory that agents wrote to
    pub is_fenced: bool,
}

impl Worktree {
    pub fn create(repo: &Path, path: &Path, branch: &str, base: &str, is_fenced: bool) -> Result<Worktree, String> {
        if path.exists() {
            return Err(format!("Path already exists: {}", path.display()));
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
        }
        git(repo, &["worktree", "add", "-b", branch, &path.to_string_lossy(), base])?;
        let path = path.canonicalize().map_err(|e| format!("{}: {e}", path.display()))?;
        let git_dir = git(&path, &["rev-parse", "--absolute-git-dir"])?.trim().into();
        Ok(Worktree { path, git_dir, is_fenced })
    }

    fn git(&self, args: &[&str]) -> Result<String, String> {
        let mut command = Command::new("git");
        // not looked for in the worktree, where it could be another one by now
        command.arg("--git-dir").arg(&self.git_dir).arg("--work-tree").arg(&self.path);
        if self.is_fenced {
            // these could lie in the worktree
            command.args(["-c", "core.hooksPath=/dev/null", "-c", "core.fsmonitor=false"]);
        }
        said(command.args(args).current_dir(&self.path), args)
    }

    pub fn head(&self) -> Option<String> {
        self.git(&["rev-parse", "--verify", "HEAD"]).ok()
    }

    /// Everything that changed; false if nothing did. A merge that is not finished is left alone, as this
    /// would commit its conflict markers
    pub fn commit(&self, message: &str) -> Result<bool, String> {
        if self.git(&["rev-parse", "-q", "--verify", "MERGE_HEAD"]).is_ok() {
            return Ok(false);
        }
        let others = if self.is_fenced { self.other_repos()? } else { vec![] };
        let mut add = vec!["add", "-A", "--", "."];
        add.extend(others.iter().map(String::as_str));
        self.git(&add)?;
        if self.git(&["diff", "--cached", "--name-only"])?.trim().is_empty() {
            return Ok(false);
        }
        let name = ["-c", "user.name=agent-fab", "-c", "user.email=agent-fab@localhost"];
        self.git(&[&name[..], &["commit", "-q", "--no-verify", "-m", message]].concat())?;
        Ok(true)
    }

    /// The repos within this one, to leave them out: to see whether they changed, git goes by their own
    /// settings, and these can name any command
    fn other_repos(&self) -> Result<Vec<String>, String> {
        let files = self.git(&["ls-files", "-s", "-z"])?;
        let repos = files.split('\0').filter(|file| file.starts_with("160000 "));
        Ok(repos.filter_map(|file| Some(format!(":(exclude,top,literal){}", file.split_once('\t')?.1))).collect())
    }
}
