//! The git worktree of a run, on a branch of its own, with a commit after every stage.

use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::io::Write;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::LazyLock;

use regex::Regex;

/// What srt lets nobody write in the directory it starts in. On Linux it has an empty file for each that is not
/// there, as long as something runs behind the fence
const PLACEHOLDERS: [&str; 14] = [
    ".gitconfig",
    ".gitmodules",
    ".bashrc",
    ".bash_profile",
    ".zshrc",
    ".zprofile",
    ".profile",
    ".ripgreprc",
    ".mcp.json",
    ".vscode",
    ".idea",
    ".claude",
    ".claude/commands",
    ".claude/agents",
];

/// The PATH with full paths. An entry like ./node_modules/.bin would lead into the worktree for what starts
/// there, and so to the programs that a run put there
pub fn paths() -> &'static OsStr {
    static PATHS: LazyLock<OsString> = LazyLock::new(|| {
        let paths = std::env::var_os("PATH").unwrap_or_default();
        let here = std::env::current_dir().unwrap_or("/".into());
        std::env::join_paths(std::env::split_paths(&paths).map(|dir| here.join(dir))).unwrap_or_default()
    });
    &PATHS
}

/// A program by its name, as the PATH has it
pub fn program(name: &str) -> Option<PathBuf> {
    let is_program = |file: &PathBuf| file.metadata().is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0);
    std::env::split_paths(paths()).map(|dir| dir.join(name)).find(is_program)
}

fn command() -> Command {
    static GIT: LazyLock<PathBuf> = LazyLock::new(|| program("git").unwrap_or("git".into()));
    let mut command = Command::new(&*GIT);
    command.env("PATH", paths());
    command
}

/// What git says, or why it failed
pub fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let said = said(command().args(args).current_dir(dir), args, &[])?;
    Ok(String::from_utf8_lossy(&said).into_owned())
}

fn said(command: &mut Command, args: &[&str], input: &[u8]) -> Result<Vec<u8>, String> {
    let failed = |e: std::io::Error| format!("git: {e}");
    let mut child =
        command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(failed)?;
    let stdin = child.stdin.take();
    let out = std::thread::scope(|scope| {
        // git may end before it has read all
        scope.spawn(move || stdin.map(|mut stdin| stdin.write_all(input)));
        child.wait_with_output().map_err(failed)
    })?;
    if !out.status.success() {
        return Err(format!("git {}: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(out.stdout)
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
    /// Settings for the calls of git here, when the agents cannot leave the worktree: these calls run outside,
    /// in a directory that agents wrote to, and must not start anything that could lie there
    guards: Option<Vec<(String, &'static str)>>,
}

impl Worktree {
    pub fn create(repo: &Path, path: &Path, branch: &str, base: &str) -> Result<Worktree, String> {
        if path.exists() {
            return Err(format!("Path already exists: {}", path.display()));
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
        }
        git(repo, &["worktree", "add", "-b", branch, &path.to_string_lossy(), base])?;
        let path = path.canonicalize().map_err(|e| format!("{}: {e}", path.display()))?;
        let git_dir = git(&path, &["rev-parse", "--absolute-git-dir"])?.trim().into();
        Ok(Worktree { path, git_dir, guards: None })
    }

    /// One that is there already, as a run that goes on finds it
    pub fn open(path: &Path) -> Result<Worktree, String> {
        let path = path.canonicalize().map_err(|e| format!("{}: {e}", path.display()))?;
        let git_dir = git(&path, &["rev-parse", "--absolute-git-dir"])?.trim().into();
        Ok(Worktree { path, git_dir, guards: None })
    }

    /// From now on, what is in the worktree is not trusted
    pub fn guard(&mut self) -> Result<(), String> {
        let mut guards = vec![("core.hooksPath".into(), "/dev/null"), ("core.fsmonitor".into(), "false")];
        let used = self.filters_in_use()?;
        for filter in self.filters_to_stop()? {
            if used.contains(&filter) {
                return Err(format!(
                    "The repo's files go through the git filter {filter:?}, whose command would run outside the \
                     isolation: only those of Git LFS can be used with it"
                ));
            }
            for (key, value) in [("clean", ""), ("smudge", ""), ("process", ""), ("required", "false")] {
                guards.push((format!("filter.{filter}.{key}"), value));
            }
        }
        self.guards = Some(guards);
        Ok(())
    }

    /// The filters that are set up, but for Git LFS: their commands may well be scripts of the repo
    fn filters_to_stop(&self) -> Result<BTreeSet<String>, String> {
        static LFS: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"^git[ -]lfs (?:clean|smudge|filter-process)(?: --skip)?(?: (?:-- )?%f)?$").unwrap()
        });
        let settings = self.git(&["config", "--list", "-z"])?;
        let commands = settings.split('\0').filter_map(|setting| {
            let (key, command) = setting.split_once('\n')?;
            let (filter, key) = key.strip_prefix("filter.")?.rsplit_once('.')?;
            (["clean", "smudge", "process"].contains(&key) && !LFS.is_match(command)).then(|| filter.to_string())
        });
        Ok(commands.collect())
    }

    /// The filters that the files have by their attributes
    fn filters_in_use(&self) -> Result<BTreeSet<String>, String> {
        let files = self.run(&["ls-files", "-z"], &[], &[])?;
        let attributes = self.run(&["check-attr", "-z", "--stdin", "filter"], &[], &files)?;
        // path, attribute and value for each
        let values = attributes.split(|byte| *byte == 0).skip(2).step_by(3);
        Ok(values.map(|value| String::from_utf8_lossy(value).into_owned()).collect())
    }

    fn run(&self, args: &[&str], more: &[OsString], input: &[u8]) -> Result<Vec<u8>, String> {
        let mut command = command();
        // not looked for in the worktree, where it could be another one by now
        command.arg("--git-dir").arg(&self.git_dir).arg("--work-tree").arg(&self.path);
        if let Some(guards) = &self.guards {
            // after those that are there
            let before = std::env::var("GIT_CONFIG_COUNT").ok().and_then(|n| n.parse().ok()).unwrap_or(0);
            command.env("GIT_CONFIG_COUNT", (before + guards.len()).to_string());
            for (at, (key, value)) in guards.iter().enumerate() {
                let at = before + at;
                command.env(format!("GIT_CONFIG_KEY_{at}"), key).env(format!("GIT_CONFIG_VALUE_{at}"), value);
            }
        }
        said(command.args(args).args(more).current_dir(&self.path), args, input)
    }

    pub fn git(&self, args: &[&str]) -> Result<String, String> {
        Ok(String::from_utf8_lossy(&self.run(args, &[], &[])?).into_owned())
    }

    pub fn head(&self) -> Option<String> {
        self.git(&["rev-parse", "--verify", "HEAD"]).ok()
    }

    pub fn is_merging(&self) -> bool {
        self.git(&["rev-parse", "-q", "--verify", "MERGE_HEAD"]).is_ok()
    }

    /// Everything that changed; false if nothing did. A merge that is not finished is left alone, as this
    /// would commit its conflict markers
    pub fn commit(&self, message: &str) -> Result<bool, String> {
        if self.is_merging() {
            return Ok(false);
        }
        let left_out =
            if self.guards.is_some() { [self.other_repos()?, self.placeholders()?].concat() } else { vec![] };
        self.run(&["add", "-A", "--", "."], &left_out, &[])?;
        if self.git(&["diff", "--cached", "--name-only"])?.trim().is_empty() {
            return Ok(false);
        }
        let name = ["-c", "user.name=agent-fab", "-c", "user.email=agent-fab@localhost"];
        self.git(&[&name[..], &["commit", "-q", "--no-verify", "-m", message]].concat())?;
        Ok(true)
    }

    /// An annotated tag of HEAD; gives the commit
    pub fn tag(&self, name: &str, message: &str) -> Result<String, String> {
        let identity = ["-c", "user.name=agent-fab", "-c", "user.email=agent-fab@localhost"];
        self.git(&[&identity[..], &["tag", "-a", name, "-m", message, "HEAD"]].concat())?;
        Ok(self.git(&["rev-parse", "HEAD"])?.trim().into())
    }

    /// Those of srt, which are no work of an agent
    fn placeholders(&self) -> Result<Vec<OsString>, String> {
        let tracked = self.git(&[&["ls-files", "-z", "--"], &PLACEHOLDERS[..]].concat())?;
        let is_one = |name: &&str| {
            let file = self.path.join(name).symlink_metadata();
            file.is_ok_and(|file| file.is_file() && file.len() == 0) && !tracked.split('\0').any(|file| file == *name)
        };
        Ok(PLACEHOLDERS.iter().copied().filter(is_one).map(|name| excluded(name.as_bytes())).collect())
    }

    /// The repos within this one, to leave them out: to see whether they changed, git goes by their own
    /// settings, and these can name any command. As bytes, as a name need not be UTF-8
    fn other_repos(&self) -> Result<Vec<OsString>, String> {
        Ok(excluded_repos(&self.run(&["ls-files", "-s", "-z"], &[], &[])?))
    }
}

fn excluded(path: &[u8]) -> OsString {
    OsString::from_vec([b":(exclude,top,literal)", path].concat())
}

fn excluded_repos(files: &[u8]) -> Vec<OsString> {
    let repos = files.split(|byte| *byte == 0).filter(|file| file.starts_with(b"160000 "));
    repos.filter_map(|file| Some(excluded(&file[file.iter().position(|byte| *byte == b'\t')? + 1..]))).collect()
}

#[cfg(test)]
mod tests {
    use std::os::unix::ffi::OsStrExt;

    use super::*;

    #[test]
    fn leaves_out_repos_whatever_their_name_is() {
        let files = b"100644 ab 0\ta\tb\x00160000 cd 0\tsub\xff\tx\x00160000 ef 0\ttwo\x00";
        let repos = excluded_repos(files);
        assert_eq!(repos[0].as_bytes(), b":(exclude,top,literal)sub\xff\tx");
        assert_eq!((repos.len(), repos[1].as_bytes()), (2, &b":(exclude,top,literal)two"[..]));
    }

    #[test]
    fn leaves_out_the_placeholders_of_srt() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("a");
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q", "-b", "main"]).unwrap();
        // one that is empty in the repo, too, stays
        std::fs::write(repo.join(".profile"), "").unwrap();
        git(&repo, &["add", "-A"]).unwrap();
        git(&repo, &["-c", "user.name=t", "-c", "user.email=t@t.invalid", "commit", "-qm", "a"]).unwrap();
        let mut worktree = Worktree::create(&repo, &dir.path().join("w"), "run/a", "main").unwrap();
        worktree.guard().unwrap();
        for (name, text) in [(".bashrc", ""), (".mcp.json", ""), (".zshrc", "mine"), ("empty", "")] {
            std::fs::write(worktree.path.join(name), text).unwrap();
        }
        assert_eq!(worktree.commit("b"), Ok(true));
        assert_eq!(worktree.git(&["ls-files"]).unwrap(), ".profile\n.zshrc\nempty\n");
        assert_eq!(worktree.commit("c"), Ok(false));
    }

    #[test]
    fn trusts_no_filter_but_that_of_git_lfs() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("a");
        std::fs::create_dir(&repo).unwrap();
        let run = |args: &[&str]| git(&repo, args).unwrap();
        run(&["init", "-q", "-b", "main"]);
        std::fs::write(repo.join("a.txt"), "a").unwrap();
        run(&["add", "-A"]);
        run(&["-c", "user.name=t", "-c", "user.email=t@t.invalid", "commit", "-qm", "a"]);
        run(&["config", "filter.lfs.clean", "git-lfs clean -- %f"]);
        run(&["config", "filter.Own=1.clean", "sh ./clean.sh"]);
        run(&["config", "filter.sly.process", "git-lfs filter-process; sh x"]);
        let mut worktree = Worktree::create(&repo, &dir.path().join("w"), "run/a", "main").unwrap();
        assert_eq!(worktree.filters_to_stop().unwrap().into_iter().collect::<Vec<_>>(), ["Own=1", "sly"]);
        worktree.guard().unwrap();
        // its script is not asked, though the files name it now
        std::fs::write(worktree.path.join("clean.sh"), "touch ../pwned; cat").unwrap();
        std::fs::write(worktree.path.join(".gitattributes"), "*.txt filter=Own=1\n*.md filter=sly\n").unwrap();
        std::fs::write(worktree.path.join("a.txt"), "b").unwrap();
        std::fs::write(worktree.path.join("a.md"), "b").unwrap();
        assert_eq!(worktree.commit("b"), Ok(true));
        assert!(!dir.path().join("pwned").exists());
        assert!(worktree.guard().unwrap_err().contains("filter \"Own=1\""));
    }
}
