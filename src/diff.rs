//! agent-fab diff: what a run changed against its base branch, as a patch for git apply.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::repo::{Repo, connect};
use crate::{Outcome, pretty};

/// The daemon asks git, which may take a while
const TIMEOUT: Duration = Duration::from_secs(5 * 60);

#[derive(Serialize, Deserialize, Default, Clone, PartialEq, Debug)]
pub struct Size {
    files: u64,
    added: u64,
    removed: u64,
}

impl std::fmt::Display for Size {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self.files {
            0 => write!(f, "no changes"),
            files => write!(f, "{files} file(s), +{} −{}", self.added, self.removed),
        }
    }
}

pub fn diff(repo: &Repo, id: &str, stat: bool, as_json: bool) -> Result<Outcome, String> {
    let (mut client, info) = connect(repo)?;
    let runs = client.request("list").map_err(|e| e.to_string())?;
    let run = runs.as_array().into_iter().flatten().find(|r| r["id"] == id);
    let run = run.ok_or_else(|| format!("Run {id} not found"))?;
    if run["worktreeGone"] == true {
        return Err(format!("The worktree of run {id} is gone, and its changes with it"));
    }
    if !info.daemon {
        return Err(
            "This board runs without a daemon (agent-fab --no-daemon): look at the diff on the board itself".into()
        );
    }
    let params = json!({ "name": "diff", "args": [id, !stat] });
    let text = client.request_with("call", params, TIMEOUT).map_err(|e| e.to_string())?;
    // counted from the diff itself: the run's own size is counted on the side and may be behind
    let (size, patch) = split(text.as_str().ok_or_else(|| format!("{}: the diff is no text", info.repo))?);
    if as_json {
        let mut result = json!({ "run": run, "size": size });
        if !stat {
            result["diff"] = patch.into();
        }
        return Ok(Outcome::found(pretty(&result)?));
    }
    if stat {
        return Ok(Outcome::found(size.to_string()));
    }
    // the patch alone on stdout, for git apply and pagers
    let text = |key: &str| run.get(key).and_then(Value::as_str);
    let base = text("baseBranch").unwrap_or("its base branch");
    let note = format!("{} against {base}: {size}", text("title").unwrap_or(id));
    Ok(Outcome { notes: vec![note], ..Outcome::found(patch.strip_suffix('\n').unwrap_or(patch).into()) })
}

/// Of git diff --stat --patch: the size, and the patch without the --stat before it
fn split(text: &str) -> (Size, &str) {
    const START: &str = "diff --git ";
    let at = if text.starts_with(START) { Some(0) } else { text.find(&format!("\n{START}")).map(|at| at + 1) };
    let (stat, patch) = text.split_at(at.unwrap_or(text.len()));
    let mut size = Size::default();
    for part in stat.trim_end().rsplit('\n').next().unwrap_or_default().split(", ") {
        let Some((count, what)) = part.trim().split_once(' ') else { continue };
        let Ok(count) = count.parse() else { continue };
        match what {
            "file changed" | "files changed" => size.files = count,
            "insertion(+)" | "insertions(+)" => size.added = count,
            "deletion(-)" | "deletions(-)" => size.removed = count,
            _ => {}
        }
    }
    (size, patch)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_the_size_from_the_patch() {
        let size = |files, added, removed| Size { files, added, removed };
        let patch = "diff --git a/x b/x\n+diff --git is no start here\n";
        let stat = " x | 3 ++-\n 1 file changed, 2 insertions(+), 1 deletion(-)\n";
        assert_eq!(split(&format!("{stat}\n{patch}")), (size(1, 2, 1), patch));
        assert_eq!(split(stat), (size(1, 2, 1), ""));
        assert_eq!(split(" 12 files changed, 1 insertion(+)\n"), (size(12, 1, 0), ""));
        assert_eq!(split(patch), (size(0, 0, 0), patch));
        assert_eq!(split(""), (size(0, 0, 0), ""));
    }
}
