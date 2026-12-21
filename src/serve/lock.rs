//! The lock of a repo, as src/board/lock.ts in agent-fab has it: only one program at a time keeps a repo's
//! runs. The file .board/lock says who, with its PID, host and start; agent-fab and this read each other's.
//! A lock whose process has ended on this host is taken over, under a guard, so that of several that find
//! it, one takes it.

use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use crate::node;

/// A lock that cannot be read and is younger may still be being written
const UNREADABLE_GRACE: Duration = Duration::from_secs(2);
/// A guard older than this was left by a crash during a takeover
const GUARD_STALE: Duration = Duration::from_secs(10);

/// Who holds a lock; the numbers as JS has them
#[derive(Clone, PartialEq)]
pub struct Holder {
    pub pid: f64,
    pub host: String,
    pub started_at: f64,
}

pub struct Lock {
    path: PathBuf,
    me: Holder,
    /// The lock of a process that ended, which this took over
    pub took_over: Option<Holder>,
}

pub fn now_ms() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_millis() as f64)
}

pub fn hostname() -> String {
    let mut name = [0u8; 256];
    // SAFETY: the buffer is as long as said, and gethostname ends the name with a 0 where it fits
    let done = unsafe { libc::gethostname(name.as_mut_ptr().cast(), name.len()) } == 0;
    let end = name.iter().position(|b| *b == 0).unwrap_or(name.len());
    if done { String::from_utf8_lossy(&name[..end]).into_owned() } else { String::new() }
}

fn text(holder: &Holder) -> String {
    let lock = json!({
        "pid": node::number_value(holder.pid),
        "host": holder.host,
        "startedAt": node::number_value(holder.started_at),
    });
    format!("{lock}\n")
}

/// The holder a lock file names; none when it cannot be read or does not name one
pub fn read(path: &Path) -> Option<Holder> {
    let bytes = std::fs::read(path).ok()?;
    let Ok(Value::Object(data)) = node::json_parse(&String::from_utf8_lossy(&bytes)) else { return None };
    let pid = data.get("pid").and_then(Value::as_f64)?;
    let host = data.get("host").and_then(Value::as_str)?.to_string();
    // Number(startedAt) || 0
    let started_at = node::to_number(data.get("startedAt")).filter(|n| *n != 0.0).unwrap_or(0.0);
    Some(Holder { pid, host, started_at })
}

/// As process.kill(pid, 0): a process of another user is alive, too
fn alive(pid: f64) -> bool {
    if pid.fract() != 0.0 || pid < f64::from(i32::MIN) || pid > f64::from(i32::MAX) {
        return false;
    }
    // SAFETY: signal 0 only asks whether the process is there
    if unsafe { libc::kill(pid as libc::pid_t, 0) } == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

fn younger_than(path: &Path, age: Duration) -> bool {
    let changed = std::fs::metadata(path).and_then(|m| m.modified());
    changed.is_ok_and(|at| SystemTime::now().duration_since(at).map_or(true, |passed| passed < age))
}

/// Writes the file unless there is one (wx); false if there is
fn create(path: &Path, holder: &Holder) -> Result<bool, String> {
    let file = std::fs::OpenOptions::new().write(true).create_new(true).open(path);
    match file {
        Ok(mut file) => {
            file.write_all(text(holder).as_bytes()).map_err(|why| node::file_error(&why, "write", path))?;
            Ok(true)
        }
        Err(why) if why.kind() == ErrorKind::AlreadyExists => Ok(false),
        Err(why) => Err(node::file_error(&why, "open", path)),
    }
}

/// The time as agent-fab's Node shows it without a locale: 12/21/2025, 7:53:20 PM
fn local_time(ms: f64) -> String {
    use chrono::{Datelike, TimeZone, Timelike};
    let at = (ms.abs() <= 8.64e15).then(|| chrono::Local.timestamp_millis_opt(ms.trunc() as i64).single()).flatten();
    let Some(at) = at else { return "Invalid Date".into() };
    let (pm, hour) = at.hour12();
    format!(
        "{}/{}/{}, {hour}:{:02}:{:02} {}",
        at.month(),
        at.day(),
        at.year(),
        at.minute(),
        at.second(),
        if pm { "PM" } else { "AM" }
    )
}

fn held(holder: &Holder, path: &Path) -> String {
    format!(
        "agent-fab is already running for this repo (PID {} on {}, since {}).\nUse that instance or quit it. If it \
         crashed, delete {}.",
        node::number_text(holder.pid),
        holder.host,
        local_time(holder.started_at),
        path.display()
    )
}

fn starting(path: &Path) -> String {
    format!(
        "Another agent-fab instance is just starting for this repo ({} is being written or taken over). Try again \
         in a moment.",
        path.display()
    )
}

/// The guard that a takeover holds; false when another takes over right now
fn guard(path: &Path) -> Result<bool, String> {
    let me = Holder { pid: f64::from(std::process::id()), host: hostname(), started_at: now_ms() };
    for _ in 0..2 {
        if create(path, &me)? {
            return Ok(true);
        }
        // a takeover takes milliseconds: an old guard is left from a crash
        if younger_than(path, GUARD_STALE) {
            return Ok(false);
        }
        let _ = std::fs::remove_file(path);
    }
    Ok(false)
}

/// Removes the lock if it still is the stale one seen before (none: unreadable)
fn remove_stale(path: &Path, stale: Option<&Holder>) -> bool {
    let current = read(path);
    let still = match stale {
        Some(stale) => current.as_ref() == Some(stale),
        None => current.is_none() && path.exists() && !younger_than(path, UNREADABLE_GRACE),
    };
    still && std::fs::remove_file(path).is_ok()
}

/// Takes the repo's lock in its .board; the error says who holds it
pub fn acquire(board: &Path) -> Result<Lock, String> {
    let path = board.join("lock");
    std::fs::create_dir_all(board).map_err(|why| node::file_error(&why, "mkdir", board))?;
    let me = Holder { pid: f64::from(std::process::id()), host: hostname(), started_at: now_ms() };
    let mut took_over = None;
    for _ in 0..2 {
        if create(&path, &me)? {
            return Ok(Lock { path, me, took_over });
        }
        let holder = read(&path);
        if holder.is_none() && younger_than(&path, UNREADABLE_GRACE) {
            return Err(starting(&path));
        }
        let stale = holder.as_ref().is_none_or(|h| h.host == me.host && !alive(h.pid));
        match &holder {
            Some(holder) if !stale => return Err(held(holder, &path)),
            _ => {}
        }
        let guard_path = PathBuf::from(format!("{}.takeover", path.display()));
        if !guard(&guard_path)? {
            return Err(starting(&path));
        }
        if remove_stale(&path, holder.as_ref()) && holder.is_some() {
            took_over = holder;
        }
        let _ = std::fs::remove_file(&guard_path);
    }
    match read(&path) {
        Some(holder) => Err(held(&holder, &path)),
        None => Err(format!("Could not acquire lock {}", path.display())),
    }
}

impl Lock {
    /// Gives the lock up, if it is still this one's
    pub fn release(&self) {
        if read(&self.path).is_some_and(|now| now.pid == self.me.pid && now.host == self.me.host) {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}
