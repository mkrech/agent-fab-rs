//! The tickets of a repo, read from its files as agent-fab's daemon does it: for a run without the daemon, and
//! for the daemon's own start.

use std::collections::HashSet;
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Value, json};

use super::worktree::git;
use crate::node::js_string;

const DIR: &str = ".scratch";
const DONE: [&str; 4] = ["resolved", "done", "closed", "wontfix"];
/// Larger files are no tickets
const MAX_BYTES: u64 = 256 * 1024;

#[derive(Debug, Clone)]
pub struct Ticket {
    /// <feature>/<NN>
    pub id: String,
    pub feature: String,
    pub number: String,
    pub title: String,
    /// From the top of the repo
    pub path: String,
    /// The one it names, if any
    pub workflow: Option<String>,
    pub status: String,
    /// The parts of its Blocked by line, as written
    blocked_raw: Vec<String>,
    /// Numbers of the tickets it waits for, or a blocker as written that no ticket is
    pub blocked_by: Vec<String>,
    /// Those of them that are still open
    pub open_blockers: Vec<String>,
    /// ready, blocked or waiting
    pub state: &'static str,
    /// Its criteria that are done, of all
    pub criteria: (usize, usize),
    pub uncommitted: bool,
    pub warnings: Vec<String>,
}

/// The run that a ticket has on the board, as its state has them
pub struct TicketRun {
    pub id: Value,
    pub status: Value,
}

impl Ticket {
    /// As the daemon gives it after a start: summarizeTicket, without the start blocker of a ticket that just
    /// began
    pub fn summary(&self, run: Option<&TicketRun>) -> Value {
        let mut summary = json!({
            "id": self.id,
            "feature": self.feature,
            "number": self.number,
            "title": self.title,
            "status": self.status,
            "state": self.state,
            "blockedBy": self.open_blockers,
            "criteria": { "done": self.criteria.0, "total": self.criteria.1 },
        });
        if let Some(workflow) = &self.workflow {
            summary["workflow"] = workflow.as_str().into();
        }
        summary["path"] = self.path.as_str().into();
        summary["uncommitted"] = self.uncommitted.into();
        summary["warnings"] = self.warnings.clone().into();
        if let Some(run) = run {
            summary["run"] = json!({ "id": run.id, "status": run.status });
        }
        summary
    }

    /// Why no run can start for it, as agent-fab says it. run: the one it has already, with its status
    pub fn start_blocker(&self, run: Option<&TicketRun>) -> Option<String> {
        let number = &self.number;
        if is_done(&self.status) {
            return Some(format!("Ticket {number} is {}: nothing to start", self.status));
        }
        if let Some(run) = run {
            let (id, status) = (js_string(Some(&run.id)), js_string(Some(&run.status)));
            return Some(format!("Ticket {number} already has run {id} ({status}); discard it with d to start again"));
        }
        if self.uncommitted {
            return Some(format!(
                "Ticket {number} is not committed: runs see only committed files. Commit {} first",
                self.path
            ));
        }
        if self.state == "blocked" {
            return Some(format!("Ticket {number} is blocked by {}: merge those first", self.open_blockers.join(", ")));
        }
        if self.state == "waiting" {
            let status = if self.status.is_empty() { "without a Status" } else { &self.status };
            return Some(format!("Ticket {number} is {status}, not ready-for-agent"));
        }
        None
    }
}

/// A ticket by id ("calc/03"), path, or number when only one feature has it, when a run can start for it
pub fn startable(repo: &Path, query: &str) -> Result<Ticket, String> {
    let mut tickets = load(repo, true)?;
    let at = find(&tickets, query)?;
    match tickets[at].start_blocker(None) {
        Some(why) => Err(why),
        None => Ok(tickets.swap_remove(at)),
    }
}

fn is_done(status: &str) -> bool {
    DONE.contains(&status)
}

/// The ticket that a query names, as the daemon finds it
pub fn find(tickets: &[Ticket], query: &str) -> Result<usize, String> {
    let query = query.trim().strip_prefix('#').unwrap_or(query.trim());
    if let Some(at) = tickets.iter().position(|t| t.id == query || t.path == query) {
        return Ok(at);
    }
    let is_number = (1..=4).contains(&query.len()) && query.bytes().all(|b| b.is_ascii_digit());
    let same = |t: &Ticket| is_number && t.number == format!("{query:0>2}");
    let found: Vec<usize> = (0..tickets.len()).filter(|at| same(&tickets[*at])).collect();
    match found[..] {
        [] => Err(format!("No ticket {query} in the backlog")),
        [one] => Ok(one),
        _ => {
            let ids: Vec<&str> = found.iter().map(|at| tickets[*at].id.as_str()).collect();
            Err(format!("Ticket {query} exists in several features: {}; name one", ids.join(", ")))
        }
    }
}

/// A blocker is a number ("02", "#2", "02: Title") or a title of the same feature; one that is not there blocks,
/// with a warning
fn resolve(tickets: &mut [Ticket]) {
    static NUMBER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(\d{1,4})\b").unwrap());
    static NUMBERED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\d+[ \t]*[:.)–-]?[ \t]*").unwrap());
    /// What another ticket's blockers are matched against
    struct Other {
        feature: String,
        number: String,
        title: String,
        path: String,
    }
    let all: Vec<Other> = tickets
        .iter()
        .map(|t| Other {
            feature: t.feature.clone(),
            number: t.number.clone(),
            title: t.title.to_lowercase(),
            path: t.path.clone(),
        })
        .collect();
    let status: Vec<String> = tickets.iter().map(|t| t.status.clone()).collect();
    for ticket in tickets.iter_mut() {
        let same: Vec<usize> = (0..all.len()).filter(|at| all[*at].feature == ticket.feature).collect();
        let mut blocked_by = vec![];
        let mut warnings = vec![];
        for raw in &ticket.blocked_raw {
            let number = NUMBER.captures(raw).map(|n| two_digits(&n[1]));
            let by_number = same.iter().copied().rfind(|at| Some(&all[*at].number) == number.as_ref());
            let target = by_number.or_else(|| {
                let title = NUMBERED.replace(raw, "").to_lowercase();
                same.iter()
                    .copied()
                    .find(|at| !title.is_empty() && all[*at].path != ticket.path && all[*at].title == title)
            });
            match target {
                Some(at) => blocked_by.push(all[at].number.clone()),
                None => {
                    warnings.push(format!("unknown blocker \"{raw}\""));
                    blocked_by.push(raw.clone());
                }
            }
        }
        let open = |number: &String| {
            let found = same.iter().copied().rfind(|at| &all[*at].number == number);
            !found.is_some_and(|at| is_done(&status[at]))
        };
        ticket.open_blockers = blocked_by.iter().filter(|n| open(n)).cloned().collect();
        ticket.blocked_by = blocked_by;
        ticket.state = if !ticket.open_blockers.is_empty() {
            "blocked"
        } else if ticket.status == "ready-for-agent" {
            "ready"
        } else {
            "waiting"
        };
        if ticket.status.is_empty() {
            warnings.push("no Status line".into());
        }
        ticket.warnings.extend(warnings);
    }
}

/// "3" and "003" are "03"
fn two_digits(number: &str) -> String {
    let digits = number.trim_start_matches('0');
    format!("{digits:0>2}")
}

fn names(dir: &Path) -> Vec<String> {
    let entries = std::fs::read_dir(dir).into_iter().flatten().flatten();
    let mut names: Vec<String> = entries.filter_map(|e| e.file_name().into_string().ok()).collect();
    names.retain(|name| !name.starts_with('.'));
    names.sort();
    names
}

/// Every ticket of the repo. strict: a git that cannot say what is not committed is an error, where the
/// daemon takes all as committed
pub fn load(repo: &Path, strict: bool) -> Result<Vec<Ticket>, String> {
    static FILE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^(\d{1,4})[-_ ]?(.*)\.md$").unwrap());
    let dirty = match uncommitted(repo) {
        Ok(dirty) => dirty,
        Err(why) if strict => return Err(why),
        Err(_) => HashSet::new(),
    };
    let mut tickets = Vec::new();
    for feature in names(&repo.join(DIR)) {
        let issues = format!("{DIR}/{feature}/issues");
        for name in names(&repo.join(&issues)) {
            let Some(parts) = FILE.captures(&name) else { continue };
            let path = format!("{issues}/{name}");
            let file = repo.join(&path);
            let Ok(meta) = file.metadata() else { continue };
            let uncommitted = dirty.contains(&path);
            if meta.len() > MAX_BYTES {
                let mut ticket = parse("", &feature, &parts[1], &parts[2], path, uncommitted);
                ticket.warnings.push("file too large".into());
                tickets.push(ticket);
                continue;
            }
            let Ok(bytes) = std::fs::read(&file) else { continue };
            let text = String::from_utf8_lossy(&bytes);
            tickets.push(parse(&text, &feature, &parts[1], &parts[2].replace(['-', '_'], " "), path, uncommitted));
        }
    }
    resolve(&mut tickets);
    Ok(tickets)
}

/// The number of the file name wins over the heading's
fn parse(text: &str, feature: &str, number: &str, slug: &str, path: String, uncommitted: bool) -> Ticket {
    static HEADING: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^#[ \t]+(.+)$").unwrap());
    static NUMBERED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^#?\d+[ \t]*[:.)–-][ \t]*").unwrap());
    static NONE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^(none|nothing|-|–|n/a)\b").unwrap());
    static NOTE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\(.*?\)").unwrap());
    static BETWEEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\s*(?:,|;|\band\b|&|\+)\s*").unwrap());
    static DONE_ITEM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^[ \t]*[-*+][ \t]+\[[xX]\]").unwrap());
    static OPEN_ITEM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^[ \t]*[-*+][ \t]+\[ \]").unwrap());

    let heading = HEADING.captures(text).map(|h| h[1].trim().to_string()).unwrap_or_default();
    let title = NUMBERED.replace(&heading, "").trim().to_string();
    let number = two_digits(number);
    let status = field(text, "Status").unwrap_or_default();
    let status = status.split([' ', '\t', ',', ';']).next().unwrap_or_default().to_lowercase().replace(['`', '*'], "");
    let blocked = field(text, "Blocked by").unwrap_or_default();
    let blocked = if NONE.is_match(&blocked) { String::new() } else { NOTE.replace_all(&blocked, "").into_owned() };
    let blocked_raw = BETWEEN.split(&blocked).map(|b| b.trim().trim_start_matches('#').to_string());
    let workflow = field(text, "Workflow").unwrap_or_default().replace('`', "");
    let workflow = workflow.trim_end_matches(".dot").trim_end_matches(".fabro").trim().to_string();
    let done = DONE_ITEM.find_iter(text).count();
    let open = OPEN_ITEM.find_iter(text).count();
    Ticket {
        id: format!("{feature}/{number}"),
        feature: feature.into(),
        number,
        title: if title.is_empty() { slug.into() } else { title },
        path,
        workflow: Some(workflow).filter(|w| !w.is_empty()),
        status,
        blocked_raw: blocked_raw.filter(|b| !b.is_empty()).collect(),
        blocked_by: vec![],
        open_blockers: vec![],
        state: "waiting",
        criteria: (done, done + open),
        uncommitted,
        warnings: vec![],
    }
}

/// The value of a "Key: value" line, also written **Key:** value or **Key**: value
fn field(text: &str, key: &str) -> Option<String> {
    let line = Regex::new(&format!(r"(?im)^[ \t>*_-]*\**{key}\**[ \t]*:\**[ \t]*(.*)$")).unwrap();
    line.captures(text).map(|found| found[1].replace("**", "").replace("__", "").trim().to_string())
}

/// New or changed in the checkout, from the top of the repo
fn uncommitted(repo: &Path) -> Result<HashSet<String>, String> {
    let status = git(repo, &["status", "--porcelain=v1", "-z", "--untracked-files=all", "--", DIR])?;
    let mut entries = status.split('\0');
    let mut paths = HashSet::new();
    while let Some(entry) = entries.next() {
        let Some(path) = entry.get(3..).filter(|p| !p.is_empty()) else { continue };
        paths.insert(path.to_string());
        // a renamed one has its old path as the next entry
        if entry.starts_with(['R', 'C']) {
            entries.next();
        }
    }
    Ok(paths)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ticket(number: &str, text: &str) -> Ticket {
        parse(text, "calc", number, "some slug", format!("{number}.md"), false)
    }

    #[test]
    fn reads_a_ticket_as_agent_fab_does() {
        let one = ticket(
            "3",
            "# 03: Add: two\r\n\r\n**Status:** `Ready-for-agent`, now\r\n**Blocked by**: 1, #02 and Setup (the CLI)\n> Workflow: quick-ticket.dot\n",
        );
        assert_eq!(
            (one.id.as_str(), one.title.as_str(), one.status.as_str()),
            ("calc/03", "Add: two", "ready-for-agent")
        );
        assert_eq!(one.blocked_raw, ["1", "02", "Setup"]);
        assert_eq!(one.workflow.as_deref(), Some("quick-ticket"));
        let bare = ticket("12", "Blocked by: None (first)\n");
        assert_eq!((bare.title.as_str(), bare.status.as_str(), bare.blocked_raw.len()), ("some slug", "", 0));
    }

    #[test]
    fn finds_open_blockers_by_number_and_title() {
        let mut all = [
            ticket("1", "# 01: Setup\nStatus: done"),
            ticket("02", "# 02: Core\nStatus: claimed"),
            ticket("03", "# 03: Top\nBlocked by: 01, 2: Core, setup, nowhere"),
        ];
        resolve(&mut all);
        assert_eq!(all[2].open_blockers, ["02", "nowhere"]);
        assert_eq!(all[2].blocked_by, ["01", "02", "01", "nowhere"]);
        assert_eq!(all[2].warnings, ["unknown blocker \"nowhere\"", "no Status line"]);
        assert_eq!((all[0].state, all[1].state, all[2].state), ("waiting", "waiting", "blocked"));
        assert_eq!(find(&all, "#3"), Ok(2));
        assert_eq!(find(&all, "calc/02"), Ok(1));
        assert!(find(&all, "04").is_err());
    }
}
