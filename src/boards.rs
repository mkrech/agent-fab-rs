//! Where the boards are and what they are called, as src/control/protocol.ts in agent-fab has it.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde::Deserialize;
use sha2::{Digest, Sha256};

/// What a board says about itself ("hello"); only what is read here
#[derive(Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct BoardInfo {
    pub repo: String,
    pub repo_name: String,
    pub pid: u32,
    pub started_at: i64,
    #[serde(default)]
    pub demo: bool,
    pub version: Option<String>,
    #[serde(default)]
    pub daemon: bool,
    pub agent: Option<String>,
}

/// AGENT_FAB_<name>; as PI_FAB_<name> it only counts when the new one is not set at all
pub fn fab_env(name: &str) -> Option<std::ffi::OsString> {
    ["AGENT_FAB", "PI_FAB"].iter().find_map(|prefix| std::env::var_os(format!("{prefix}_{name}")))
}

/// The directory with a socket for every running board
pub fn socket_dir() -> Result<PathBuf, String> {
    match fab_env("SOCKET_DIR") {
        Some(dir) if !dir.is_empty() => Ok(dir.into()),
        _ => Ok(std::env::home_dir()
            .ok_or("There is no home directory to look for boards in")?
            .join(".agent-fab")
            .join("boards")),
    }
}

/// The socket of a repo's board: a readable name and a hash of the full path
pub fn socket_path(repo: &str, dir: &Path) -> PathBuf {
    let base = repo.trim_end_matches('/').rsplit('/').next().unwrap_or_default();
    // one _ per UTF-16 unit, as the regex in agent-fab replaces
    let name: String = base
        .encode_utf16()
        .map(|unit| match u8::try_from(unit).map(char::from) {
            Ok(c) if c.is_ascii_alphanumeric() || "._-".contains(c) => c,
            _ => '_',
        })
        .take(24)
        .collect();
    let name = if name.is_empty() { "repo" } else { &name };
    let hash: String = Sha256::digest(repo).iter().take(5).map(|byte| format!("{byte:02x}")).collect();
    dir.join(format!("{name}-{hash}.sock"))
}

/// The sockets in the directory, also those that nobody listens on any more
pub fn sockets(dir: &Path) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|entries| entries.flatten().map(|e| e.path()).filter(|p| p.to_string_lossy().ends_with(".sock")).collect())
        .unwrap_or_default();
    paths.sort();
    paths
}

/// Names that tell the boards apart, by repo: the repo's name, with as many parent directories as it
/// takes where several have it. Demo boards are "demo", "demo 2", … in the order they started.
pub fn board_labels<'a>(boards: impl IntoIterator<Item = &'a BoardInfo>) -> HashMap<String, String> {
    let (mut demos, real): (Vec<_>, Vec<_>) = boards.into_iter().partition(|b| b.demo);
    demos.sort_by(|a, b| a.started_at.cmp(&b.started_at).then_with(|| a.repo.cmp(&b.repo)));
    let mut labels: HashMap<String, String> = demos
        .iter()
        .enumerate()
        .map(|(i, b)| (b.repo.clone(), if i == 0 { "demo".to_string() } else { format!("demo {}", i + 1) }))
        .collect();
    let taken: HashSet<String> = labels.values().cloned().collect();

    let real: Vec<(&str, Vec<&str>)> =
        real.into_iter().map(|b| (b.repo.as_str(), b.repo.split('/').filter(|s| !s.is_empty()).collect())).collect();
    let mut depth = vec![1; real.len()];
    let label = |i: usize, depth: usize| {
        let (repo, segments) = &real[i];
        let name = segments[segments.len().saturating_sub(depth)..].join("/");
        if name.is_empty() { repo.to_string() } else { name }
    };
    loop {
        let names: Vec<String> = (0..real.len()).map(|i| label(i, depth[i])).collect();
        let mut grew = false;
        for (i, name) in names.iter().enumerate() {
            let clashes = taken.contains(name) || names.iter().filter(|n| *n == name).count() > 1;
            if clashes && depth[i] < real[i].1.len() {
                depth[i] += 1;
                grew = true;
            }
        }
        if !grew {
            labels.extend(names.into_iter().enumerate().map(|(i, name)| (real[i].0.to_string(), name)));
            return labels;
        }
    }
}

/// As a board is asked for: without the case and the slashes at the end
pub fn board_query(text: &str) -> String {
    text.trim().trim_end_matches('/').to_lowercase()
}

/// Whether a query names this board: by its name, the repo's name, its path or the end of that
pub fn matches_board(repo: &str, repo_name: &str, label: &str, query: &str) -> bool {
    let query = board_query(query);
    let repo = repo.to_lowercase();
    !query.is_empty()
        && (label.to_lowercase() == query
            || repo_name.to_lowercase() == query
            || repo == query
            || repo.ends_with(&format!("/{query}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn board(repo: &str, demo: bool, started_at: i64) -> BoardInfo {
        BoardInfo {
            repo: repo.into(),
            repo_name: "x".into(),
            pid: 1,
            started_at,
            demo,
            version: None,
            daemon: true,
            agent: None,
        }
    }

    fn names(boards: &[BoardInfo]) -> Vec<String> {
        let labels = board_labels(boards);
        boards.iter().map(|b| labels[&b.repo].clone()).collect()
    }

    #[test]
    fn names_sockets_as_agent_fab_does() {
        // from socketPath() in agent-fab
        for (repo, socket) in include_str!("../tests/fixtures/sockets.tsv").lines().map(|l| l.split_once('\t').unwrap())
        {
            assert_eq!(socket_path(repo, Path::new("/s")), Path::new("/s").join(socket), "{repo}");
        }
    }

    #[test]
    fn tells_boards_with_the_same_name_apart() {
        assert_eq!(names(&[board("/me/app", false, 0)]), ["app"]);
        assert_eq!(
            names(&[board("/me/work/app", false, 0), board("/me/private/app", false, 0), board("/me/lib", false, 0)]),
            ["work/app", "private/app", "lib"]
        );
        assert_eq!(names(&[board("/app", false, 0), board("/me/app", false, 0)]), ["app", "me/app"]);
        assert_eq!(
            names(&[board("/t/b", true, 2), board("/t/a", true, 1), board("/me/demo", false, 0)]),
            ["demo 2", "demo", "me/demo"]
        );
        assert_eq!(names(&[board("/", false, 0)]), ["/"]);
    }
}
