//! pi's settings for a fenced run: a copy, as with an extension, a setting or a key that names a command an
//! agent would get out, in the next pi that you start. Only tokens that pi renewed go back.

use std::fs::{DirBuilder, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{Map, Value};

/// Larger files are no login
const MAX_BYTES: u64 = 1024 * 1024;
/// How long another pi may keep the login to itself at the end of a run
const PATIENCE: Duration = Duration::from_secs(5);

pub struct Login {
    /// That of the user, with no link in its path
    real: PathBuf,
    /// The directory of the copies, which agents can write to
    pub dir: PathBuf,
    /// Where they cannot
    safe: PathBuf,
    /// A file in dir that they cannot write to: so they cannot put a link in the place of dir either
    pub anchor: PathBuf,
    /// Where links in pi's directory lead to, as with dotfiles
    pub linked: Vec<PathBuf>,
    /// What both had last
    known: Map<String, Value>,
}

/// As pi locks the file: for who makes this directory
struct Lock(PathBuf);

impl Lock {
    fn of(file: &Path) -> Option<Lock> {
        let path = PathBuf::from(format!("{}.lock", file.display()));
        std::fs::create_dir(&path).ok().map(|()| Lock(path))
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir(&self.0);
    }
}

impl Login {
    /// from: pi's directory. run: that of the run, for a copy in it
    pub fn copy(from: &Path, run: &Path) -> Result<Login, String> {
        let dir = run.join("agent");
        let failed = |e: std::io::Error| format!("pi's settings could not be copied to {}: {e}", dir.display());
        DirBuilder::new().mode(0o700).create(&dir).map_err(failed)?;
        let entries = match std::fs::read_dir(from) {
            Ok(entries) => entries.collect::<Result<Vec<_>, _>>().map_err(failed)?,
            Err(e) if e.kind() == ErrorKind::NotFound => vec![],
            Err(e) => return Err(failed(e)),
        };
        for entry in entries {
            let (path, name) = (entry.path(), entry.file_name());
            let skipped = name == "auth.json" || name == "sessions" || name.to_string_lossy().ends_with(".lock");
            // a link that leads nowhere is none of pi's settings
            let Ok(path) = path.canonicalize() else { continue };
            let Ok(kind) = path.metadata() else { continue };
            if skipped {
                continue;
            } else if kind.is_dir() {
                symlink(&path, dir.join(name)).map_err(failed)?;
            } else if kind.is_file() {
                std::fs::copy(&path, dir.join(name)).map_err(failed)?;
            }
        }
        let anchor = dir.join(".agent-fab");
        std::fs::write(&anchor, "").map_err(failed)?;
        let real = from.join("auth.json");
        let real = real.canonicalize().unwrap_or(real);
        let mut login =
            Login { real, dir: dir.clone(), safe: run.into(), anchor, linked: linked(from), known: Map::new() };
        if login.real.exists() {
            login.known = read(&login.real).ok_or_else(|| format!("{} cannot be read", login.real.display()))?;
            login.write(&login.known, &login.copied()).map_err(failed)?;
        }
        Ok(login)
    }

    fn copied(&self) -> PathBuf {
        self.dir.join("auth.json")
    }

    /// What one of the two got is for the other as well: a token is good for one renewal only. False when
    /// pi is at it just now
    pub fn sync(&mut self) -> bool {
        let Some(_lock) = Lock::of(&self.copied()) else { return false };
        self.sync_locked()
    }

    fn sync_locked(&mut self) -> bool {
        let same = |file: &Path| read(file).is_some_and(|login| login == self.known);
        if !self.real.exists() || same(&self.real) && same(&self.copied()) {
            return true;
        }
        let Some(_lock) = Lock::of(&self.real) else { return false };
        let Some(mut real) = read(&self.real) else { return false };
        let copy = read(&self.copied()).unwrap_or_default();
        let mut renewed = false;
        for (provider, login) in &mut real {
            // who logged in again, or renewed it in another pi, is right
            if self.known.get(provider) != Some(login) {
                continue;
            }
            for (name, token) in copy.get(provider).and_then(|copy| tokens(login, copy)).into_iter().flatten() {
                login[name] = token;
                renewed = true;
            }
        }
        if renewed && self.write(&real, &self.real).is_err() {
            return false;
        }
        self.known = real;
        copy == self.known || self.write(&self.known, &self.copied()).is_ok()
    }

    /// Whole or not at all. An agent may have put a link where the copy is: it is replaced, not followed
    fn write(&self, login: &Map<String, Value>, to: &Path) -> std::io::Result<()> {
        let mode = if to == self.real { to.metadata()?.permissions().mode() & 0o777 } else { 0o600 };
        let near = if to == self.real { to.with_extension("json.agent-fab") } else { self.safe.join("auth.json") };
        let _ = std::fs::remove_file(&near);
        let mut file = OpenOptions::new().write(true).create_new(true).mode(mode).open(&near)?;
        let text = serde_json::to_string_pretty(login)?;
        file.write_all(text.as_bytes()).and_then(|()| file.sync_all()).and_then(|()| std::fs::rename(&near, to))
    }

    /// After the last pi: the copy goes, unless it has the only tokens that are good
    pub fn close(mut self) -> Result<(), String> {
        let until = Instant::now() + PATIENCE;
        // no pi is left that could hold the lock of the copy
        while !self.sync_locked() {
            if Instant::now() >= until {
                return Err(format!(
                    "pi's login may have been renewed, but {} cannot be written; the new one is in {}",
                    self.real.display(),
                    self.copied().display()
                ));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        std::fs::remove_dir_all(&self.dir).map_err(|e| format!("{}: {e}", self.dir.display()))
    }
}

/// What the links in a directory lead to outside of it, and the links in there. Not what holds the home
/// directory, as nothing would be left to hide
fn linked(dir: &Path) -> Vec<PathBuf> {
    let Ok(dir) = dir.canonicalize() else { return vec![] };
    let home = std::env::home_dir().and_then(|home| home.canonicalize().ok());
    let sessions = dir.join("sessions");
    let (mut seen, mut left) = (vec![dir.clone()], vec![dir]);
    while let Some(dir) = left.pop() {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            match entry.file_type() {
                Ok(kind) if kind.is_dir() && path != sessions => left.push(path),
                Ok(kind) if kind.is_symlink() => {
                    let Ok(target) = path.canonicalize() else { continue };
                    let is_too_much = home.as_ref().is_some_and(|home| home.starts_with(&target));
                    if is_too_much || seen.iter().any(|dir| target.starts_with(dir)) {
                        continue;
                    }
                    if target.is_dir() {
                        left.push(target.clone());
                    }
                    seen.push(target);
                }
                _ => {}
            }
        }
    }
    seen.split_off(1)
}

/// A login from a file that an agent may have replaced by anything
fn read(path: &Path) -> Option<Map<String, Value>> {
    let file: File = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()
        .filter(|file| file.metadata().is_ok_and(|m| m.is_file()))?;
    let mut text = String::new();
    file.take(MAX_BYTES).read_to_string(&mut text).ok()?;
    let text = text.trim_start_matches('\u{feff}');
    if text.trim().is_empty() { Some(Map::new()) } else { serde_json::from_str(text).ok() }
}

/// The renewed tokens in the copy of a login; nothing else that an agent may have put there
fn tokens(real: &Value, copy: &Value) -> Option<[(&'static str, Value); 3]> {
    if real["type"] != "oauth" || copy["type"] != "oauth" {
        return None;
    }
    let token = |name: &str| copy[name].as_str().filter(|token| !token.is_empty() && !token.starts_with('!'));
    token("access").and(token("refresh"))?;
    copy["expires"].as_f64().filter(|at| at.is_finite())?;
    let new = ["access", "refresh", "expires"].map(|name| (name, copy[name].clone()));
    new.iter().any(|(name, token)| real[*name] != *token).then_some(new)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    struct Place {
        dir: tempfile::TempDir,
        login: Login,
    }

    impl Place {
        fn new(login: &Value) -> Place {
            let dir = tempfile::tempdir().unwrap();
            let pi = dir.path().join("pi");
            for name in ["pi/extensions", "pi/sessions", "pi/settings.json.lock", "run"] {
                std::fs::create_dir_all(dir.path().join(name)).unwrap();
            }
            std::fs::write(pi.join("settings.json"), "{}").unwrap();
            std::fs::write(pi.join("auth.json"), login.to_string()).unwrap();
            let login = Login::copy(&pi, &dir.path().join("run")).unwrap();
            Place { dir, login }
        }

        fn real(&self) -> Value {
            serde_json::from_slice(&std::fs::read(self.dir.path().join("pi/auth.json")).unwrap()).unwrap()
        }

        fn copy(&self) -> Value {
            serde_json::from_slice(&std::fs::read(self.login.copied()).unwrap()).unwrap()
        }
    }

    fn oauth(token: &str) -> Value {
        json!({ "type": "oauth", "access": token, "refresh": format!("r-{token}"), "expires": 1, "account": "me" })
    }

    #[test]
    fn takes_back_renewed_tokens_and_nothing_else() {
        let key = json!({ "type": "api_key", "key": "k" });
        let mut place = Place::new(&json!({ "a": oauth("old"), "b": oauth("old"), "c": key }));
        assert_eq!(place.copy(), place.real());
        let names = std::fs::read_dir(&place.login.dir).unwrap().map(|e| e.unwrap().file_name()).collect::<Vec<_>>();
        assert_eq!(names.len(), 4, "{names:?}");

        let mut new = oauth("new");
        new["account"] = json!("mine");
        new["more"] = json!("!touch x");
        let command = json!({ "type": "api_key", "key": "!touch x" });
        let planted = json!({ "a": new, "b": command, "c": command, "d": command });
        std::fs::write(place.login.copied(), planted.to_string()).unwrap();
        assert!(place.login.sync());
        assert_eq!(place.real(), json!({ "a": oauth("new"), "b": oauth("old"), "c": key }));

        let mut sly = oauth("!x");
        sly["refresh"] = json!("!touch x");
        std::fs::write(place.login.copied(), json!({ "a": sly }).to_string()).unwrap();
        let before = place.real();
        assert!(place.login.sync());
        assert_eq!(place.real(), before);
    }

    #[test]
    fn finds_what_links_lead_to() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        for name in ["pi/skills", "pi/sessions", "dots/one", "dots/two", "other"] {
            std::fs::create_dir_all(root.join(name)).unwrap();
        }
        std::fs::write(root.join("file"), "").unwrap();
        // one within another, a circle, one that stays inside, one to a file, one to nowhere, one to everything
        let links = [
            ("dots/one", "pi/extensions"),
            ("dots/two", "pi/skills/two"),
            ("other", "dots/two/more"),
            ("pi", "other/back"),
            ("pi/skills", "pi/same"),
            ("file", "pi/mcp.json"),
            ("nowhere", "pi/gone"),
            ("other", "pi/sessions/x"),
        ];
        for (to, link) in links {
            symlink(root.join(to), root.join(link)).unwrap();
        }
        symlink("/", root.join("pi/all")).unwrap();
        let mut found = linked(&root.join("pi"));
        found.sort();
        assert_eq!(found, ["dots/one", "dots/two", "file", "other"].map(|name| root.join(name)));
    }

    #[test]
    fn goes_by_the_real_login_when_that_changed() {
        let mut place = Place::new(&json!({ "a": oauth("old") }));
        let real = place.dir.path().join("pi/auth.json");
        std::fs::write(&real, json!({ "a": oauth("elsewhere"), "b": oauth("b") }).to_string()).unwrap();
        std::fs::write(place.login.copied(), json!({ "a": oauth("here") }).to_string()).unwrap();
        assert!(place.login.sync());
        assert_eq!(place.real()["a"], oauth("elsewhere"));
        assert_eq!(place.copy(), place.real());
    }

    #[test]
    fn follows_no_link_and_waits_for_no_pipe() {
        let mut place = Place::new(&json!({ "a": oauth("old") }));
        let (mine, copied) = (place.dir.path().join("mine"), place.login.copied());
        std::fs::write(&mine, "mine").unwrap();
        std::fs::remove_file(&copied).unwrap();
        symlink(&mine, &copied).unwrap();
        std::fs::write(place.dir.path().join("pi/auth.json"), json!({ "a": oauth("new") }).to_string()).unwrap();
        assert!(place.login.sync());
        assert_eq!(std::fs::read_to_string(&mine).unwrap(), "mine");
        assert_eq!(place.copy(), place.real());
        std::fs::remove_file(&copied).unwrap();
        assert!(std::process::Command::new("mkfifo").arg(&copied).status().unwrap().success());
        assert!(place.login.sync());
    }

    #[test]
    fn waits_while_pi_has_the_lock_and_removes_the_copy_in_the_end() {
        let mut place = Place::new(&json!({ "a": oauth("old") }));
        let lock = place.dir.path().join("pi/auth.json.lock");
        std::fs::create_dir(&lock).unwrap();
        std::fs::write(place.login.copied(), json!({ "a": oauth("new") }).to_string()).unwrap();
        assert!(!place.login.sync());
        std::fs::remove_dir(&lock).unwrap();
        let Place { dir, login } = place;
        login.close().unwrap();
        assert!(std::fs::read_to_string(dir.path().join("pi/auth.json")).unwrap().contains("r-new"));
        assert!(!dir.path().join("run/agent").exists() && dir.path().join("pi/extensions").exists());
    }
}
