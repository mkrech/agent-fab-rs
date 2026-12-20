//! The runs of a board, as it lists them, and their text.

use serde::Deserialize;

use crate::diff::Size;
use crate::{Choice, choices, column_title};

/// Of a question's context, in the text of several runs
const DETAILS_PREVIEW: usize = 600;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Run {
    pub id: String,
    pub title: String,
    pub workflow: String,
    pub status: String,
    pub column: String,
    pub node: Option<String>,
    pub question: Option<Question>,
    pub error: Option<String>,
    pub cost: f64,
    pub tokens: f64,
    pub diff: Option<Size>,
    pub pr_url: Option<String>,
    pub base: Option<Base>,
    pub merge_blocker: Option<String>,
    #[serde(default)]
    pub worktree_gone: bool,
    pub branch: Option<String>,
    pub base_branch: Option<String>,
    pub worktree: Option<String>,
    pub version: Option<String>,
}

#[derive(Deserialize)]
pub struct Question {
    pub id: String,
    pub title: String,
    pub message: Option<String>,
    pub details: Option<String>,
    pub options: Vec<Choice>,
    pub freeform: bool,
}

/// How the run's branch stands against its base
#[derive(Deserialize)]
pub struct Base {
    pub branch: String,
    pub behind: u64,
    pub conflicts: Vec<String>,
}

impl Run {
    pub fn is_active(&self) -> bool {
        self.status == "running" || self.status == "waiting"
    }

    pub fn base_name(&self) -> String {
        self.base_branch.clone().unwrap_or("its base branch".into())
    }

    /// " (3 file(s), +40 −2)", or "" without a diff
    pub fn size(&self) -> String {
        self.diff.as_ref().map(|d| format!(" ({d})")).unwrap_or_default()
    }

    pub fn at_node(&self) -> String {
        with(" at ", &self.node)
    }
}

/// The text after a prefix, or nothing without it
pub fn with(prefix: &str, text: &Option<String>) -> String {
    filled(text).map(|t| format!("{prefix}{t}")).unwrap_or_default()
}

/// A line for the run, and more for what is to say about it; full also has the branch and all of the
/// question's context
pub fn run_lines(run: &Run, full: bool) -> Vec<String> {
    let node = filled(&run.node).map(|n| format!(" › {n}")).unwrap_or_default();
    let column = column_title(&run.column);
    let mut lines = vec![format!("  #{} [{column}] {} — {}{node} ({})", run.id, run.title, run.workflow, run.status)];
    let mut line = |text: String| lines.push(format!("     {text}"));
    if let Some(error) = filled(&run.error)
        && run.status == "failed"
    {
        line(format!("error: {error}"));
    }
    let worktree = filled(&run.worktree);
    if let Some(branch) = filled(&run.branch)
        && full
    {
        let from = filled(&run.base_branch).map(|b| format!(" (from {b})")).unwrap_or_default();
        line(format!("branch: {branch}{from}{}", worktree.map(|w| format!(" in {w}")).unwrap_or_default()));
    }
    if let Some(url) = filled(&run.pr_url) {
        line(format!("PR: {url}"));
    }
    if let Some(version) = filled(&run.version) {
        line(format!("published: {version}"));
    }
    if let Some(size) = &run.diff {
        line(format!("diff: {size}"));
    }
    if run.worktree_gone {
        let worktree = worktree.map(|w| format!(" {w}")).unwrap_or_default();
        line(format!("⚠ the worktree{worktree} is gone: discard the run (board_discard)"));
    }
    // the last check counts for a finished run that would be merged locally; a run being delivered or
    // updated, or delivered as a request, keeps an older result
    let checked = filled(&run.pr_url).is_none() && !["running", "waiting"].contains(&run.status.as_str());
    if let Some(base) = run.base.as_ref().filter(|_| checked) {
        let conflicts = match base.conflicts.as_slice() {
            [] => String::new(),
            files => format!(", conflicts in {}", files.join(", ")),
        };
        line(match base.behind {
            0 => format!("up to date with {}", base.branch),
            behind => format!(
                "⚠ {} moved (+{behind}){conflicts}: update it (board_update, u on the board) before merging",
                base.branch
            ),
        });
    }
    if let Some(blocker) = filled(&run.merge_blocker) {
        line(format!("cannot merge: {blocker}"));
    }
    if let Some(question) = &run.question {
        let message = filled(&question.message).map(|m| format!(" — {m}")).unwrap_or_default();
        line(format!("? {}{message}", question.title));
        line(format!("  answer with: {}", choices(&question.options, question.freeform)));
        if let Some(details) = filled(&question.details) {
            let preview = cut(details, DETAILS_PREVIEW).filter(|_| !full);
            let preview = preview.map(|start| format!("{start} … (board_status with run={} shows all)", run.id));
            line(format!("  context:\n{}", indent(preview.as_deref().unwrap_or(details), "         ")));
        }
    }
    lines
}

/// Empty is the same as missing
pub fn filled(text: &Option<String>) -> Option<&str> {
    text.as_deref().filter(|t| !t.is_empty())
}

fn indent(text: &str, by: &str) -> String {
    let mut out = String::from(by);
    for c in text.chars() {
        out.push(c);
        if matches!(c, '\n' | '\r' | '\u{2028}' | '\u{2029}') {
            out.push_str(by);
        }
    }
    out
}

/// The start of a text that is longer than this, counted in UTF-16 units as agent-fab does
pub fn cut(text: &str, most: usize) -> Option<String> {
    let mut units = 0;
    for (at, c) in text.char_indices() {
        if units + c.len_utf16() > most {
            // half a character there is the replacement character here, see client.rs
            return Some(text[..at].to_string() + if units < most { "\u{fffd}" } else { "" });
        }
        units += c.len_utf16();
    }
    None
}

/// The same with the end of a text
pub fn cut_start(text: &str, most: usize) -> Option<String> {
    let mut units = 0;
    for (at, c) in text.char_indices().rev() {
        if units + c.len_utf16() > most {
            let half = if units < most { "\u{fffd}" } else { "" };
            return Some(half.to_string() + &text[at + c.len_utf8()..]);
        }
        units += c.len_utf16();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{cut, cut_start};

    #[test]
    fn cuts_the_start_as_agent_fab_counts() {
        let cases = [
            ("abc", 3, None),
            ("abcd", 3, Some("bcd")),
            ("😀ü", 3, None),
            ("x😀ü", 3, Some("😀ü")),
            ("😀ü", 2, Some("\u{fffd}ü")),
        ];
        for (text, most, end) in cases {
            assert_eq!(cut_start(text, most).as_deref(), end, "{text}");
        }
    }

    #[test]
    fn cuts_as_agent_fab_counts() {
        let cases = [
            ("abc", 3, None),
            ("abcd", 3, Some("abc")),
            ("ü😀", 3, None),
            ("ü😀x", 3, Some("ü😀")),
            ("ü😀", 2, Some("ü\u{fffd}")),
        ];
        for (text, most, start) in cases {
            assert_eq!(cut(text, most).as_deref(), start, "{text}");
        }
    }
}
