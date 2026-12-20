//! The tickets of a repo, read from its files as agent-fab's daemon does it, for a run without the daemon.

use std::collections::HashSet;
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;

use super::worktree::git;

const DIR: &str = ".scratch";
const DONE: [&str; 4] = ["resolved", "done", "closed", "wontfix"];
/// Larger files are no tickets
const MAX_BYTES: u64 = 256 * 1024;

#[derive(Debug)]
pub struct Ticket {
    /// <feature>/<NN>
    pub id: String,
    pub number: String,
    pub title: String,
    /// From the top of the repo
    pub path: String,
    /// The one it names, if any
    pub workflow: Option<String>,
    status: String,
    blocked_by: Vec<String>,
}

/// A ticket by id ("calc/03"), path, or number when only one feature has it, when a run can start for it
pub fn startable(repo: &Path, query: &str) -> Result<Ticket, String> {
    let mut tickets = tickets(repo);
    let at = find(&tickets, query)?;
    let ticket = &tickets[at];
    let number = &ticket.number;
    if is_done(&ticket.status) {
        return Err(format!("Ticket {number} is {}: nothing to start", ticket.status));
    }
    if uncommitted(repo)?.contains(&ticket.path) {
        return Err(format!(
            "Ticket {number} is not committed: runs see only committed files. Commit {} first",
            ticket.path
        ));
    }
    let open = open_blockers(ticket, &tickets);
    if !open.is_empty() {
        return Err(format!("Ticket {number} is blocked by {}: merge those first", open.join(", ")));
    }
    if ticket.status != "ready-for-agent" {
        let status = if ticket.status.is_empty() { "without a Status" } else { &ticket.status };
        return Err(format!("Ticket {number} is {status}, not ready-for-agent"));
    }
    Ok(tickets.swap_remove(at))
}

fn is_done(status: &str) -> bool {
    DONE.contains(&status)
}

fn find(tickets: &[Ticket], query: &str) -> Result<usize, String> {
    let query = query.trim().trim_start_matches('#');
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

/// A blocker is a number ("02", "#2", "02: Title") or a title of the same feature; one that is not there blocks
fn open_blockers(ticket: &Ticket, tickets: &[Ticket]) -> Vec<String> {
    static NUMBER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(\d{1,4})\b").unwrap());
    static NUMBERED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\d+[ \t]*[:.)–-]?[ \t]*").unwrap());
    let feature = |t: &Ticket| t.id.rsplit_once('/').map(|(feature, _)| feature.to_string());
    let same: Vec<&Ticket> = tickets.iter().filter(|t| feature(t) == feature(ticket)).collect();
    let blocker = |raw: &str| {
        let number = NUMBER.captures(raw).map(|n| two_digits(&n[1]));
        let by_number = same.iter().rfind(|t| Some(&t.number) == number.as_ref());
        by_number.copied().or_else(|| {
            let title = NUMBERED.replace(raw, "").to_lowercase();
            same.iter().copied().find(|t| !title.is_empty() && t.path != ticket.path && t.title.to_lowercase() == title)
        })
    };
    let open = ticket.blocked_by.iter().filter_map(|raw| match blocker(raw) {
        Some(found) if is_done(&found.status) => None,
        Some(found) => Some(found.number.clone()),
        None => Some(raw.clone()),
    });
    open.collect()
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

fn tickets(repo: &Path) -> Vec<Ticket> {
    static FILE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^(\d{1,4})[-_ ]?(.*)\.md$").unwrap());
    let mut tickets = Vec::new();
    for feature in names(&repo.join(DIR)) {
        let issues = format!("{DIR}/{feature}/issues");
        for name in names(&repo.join(&issues)) {
            let Some(parts) = FILE.captures(&name) else { continue };
            let path = format!("{issues}/{name}");
            let file = repo.join(&path);
            let is_small = file.metadata().is_ok_and(|m| m.len() <= MAX_BYTES);
            let Ok(bytes) = (if is_small { std::fs::read(&file) } else { Ok(vec![]) }) else { continue };
            let text = String::from_utf8_lossy(&bytes);
            tickets.push(parse(&text, &feature, &parts[1], &parts[2].replace(['-', '_'], " "), path));
        }
    }
    tickets
}

/// The number of the file name wins over the heading's
fn parse(text: &str, feature: &str, number: &str, slug: &str, path: String) -> Ticket {
    static HEADING: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^#[ \t]+(.+)$").unwrap());
    static NUMBERED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^#?\d+[ \t]*[:.)–-][ \t]*").unwrap());
    static NONE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^(none|nothing|-|–|n/a)\b").unwrap());
    static NOTE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\(.*?\)").unwrap());
    static BETWEEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\s*(?:,|;|\band\b|&|\+)\s*").unwrap());

    let heading = HEADING.captures(text).map(|h| h[1].trim().to_string()).unwrap_or_default();
    let title = NUMBERED.replace(&heading, "").trim().to_string();
    let number = two_digits(number);
    let status = field(text, "Status").unwrap_or_default();
    let status = status.split([' ', '\t', ',', ';']).next().unwrap_or_default().to_lowercase().replace(['`', '*'], "");
    let blocked = field(text, "Blocked by").unwrap_or_default();
    let blocked = if NONE.is_match(&blocked) { String::new() } else { NOTE.replace_all(&blocked, "").into_owned() };
    let blocked_by = BETWEEN.split(&blocked).map(|b| b.trim().trim_start_matches('#').to_string());
    let workflow = field(text, "Workflow").unwrap_or_default().replace('`', "");
    let workflow = workflow.trim_end_matches(".dot").trim_end_matches(".fabro").trim().to_string();
    Ticket {
        id: format!("{feature}/{number}"),
        number,
        title: if title.is_empty() { slug.into() } else { title },
        path,
        workflow: Some(workflow).filter(|w| !w.is_empty()),
        status,
        blocked_by: blocked_by.filter(|b| !b.is_empty()).collect(),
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
        parse(text, "calc", number, "some slug", format!("{number}.md"))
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
        assert_eq!(one.blocked_by, ["1", "02", "Setup"]);
        assert_eq!(one.workflow.as_deref(), Some("quick-ticket"));
        let bare = ticket("12", "Blocked by: None (first)\n");
        assert_eq!((bare.title.as_str(), bare.status.as_str(), bare.blocked_by.len()), ("some slug", "", 0));
    }

    #[test]
    fn finds_open_blockers_by_number_and_title() {
        let all = [
            ticket("1", "# 01: Setup\nStatus: done"),
            ticket("02", "# 02: Core\nStatus: claimed"),
            ticket("03", "# 03: Top\nBlocked by: 01, 2: Core, setup, nowhere"),
        ];
        assert_eq!(open_blockers(&all[2], &all), ["02", "nowhere"]);
        assert_eq!(find(&all, "#3"), Ok(2));
        assert_eq!(find(&all, "calc/02"), Ok(1));
        assert!(find(&all, "04").is_err());
    }
}
