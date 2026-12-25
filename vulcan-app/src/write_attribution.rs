//! Who wrote what, for batched auto-commits.
//!
//! A batched commit lands long after the write, by which time the writer is
//! gone. Writes therefore record, per changed path, who made them: the
//! permission profile and MCP grant (for `{profile}` and `{grant}` in the
//! commit message) and, for MCP sessions, the commit trailers that name them
//! (`Vulcan-MCP-*`). The batch pass commits each set of writers' paths
//! separately, so a commit never credits one writer with another's changes,
//! names them in that commit, and then forgets them. The ledger is device
//! operational state beside the vault's locks, not part of the rebuildable
//! cache, and is bounded and self-pruning: entries for paths that are no
//! longer changed, or that a later commit already took, are dropped.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use fs2::FileExt;
use serde::{Deserialize, Serialize};
use vulcan_core::durable::{self, Durability};
use vulcan_core::{CommitWriter, VaultPaths};

use crate::commit::AutoCommitPolicy;

const LEDGER_FILE: &str = "write-attribution.json";
const LOCK_FILE: &str = "write-attribution.lock";
const MAX_LEDGER_BYTES: u64 = 4 * 1024 * 1024;
const MAX_PATHS: usize = 10_000;
const MAX_WRITERS_PER_PATH: usize = 8;

/// Commit trailers naming one writer, as `(key, value)` pairs.
pub type Trailers = Vec<(String, String)>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Writer {
    trailers: Trailers,
    /// The profile and grant; absent in ledgers written before they were
    /// recorded, which read as a write without either.
    #[serde(default)]
    who: CommitWriter,
    /// Unix seconds of the writer's latest write to the path.
    at: i64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Ledger {
    paths: BTreeMap<String, Vec<Writer>>,
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)
        })
}

fn state_dir(paths: &VaultPaths) -> Option<PathBuf> {
    paths
        .operational_state_dir()
        .ok()
        .filter(|dir| dir.is_dir())
}

/// Run `update` on the ledger under its lock and save the result.
fn with_ledger<T>(dir: &Path, update: impl FnOnce(&mut Ledger) -> T) -> std::io::Result<T> {
    let lock = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(dir.join(LOCK_FILE))?;
    lock.lock_exclusive()?;
    let file = dir.join(LEDGER_FILE);
    let mut ledger: Ledger = durable::read_json(&file, MAX_LEDGER_BYTES)
        .ok()
        .flatten()
        .unwrap_or_default();
    let result = update(&mut ledger);
    if ledger.paths.is_empty() {
        durable::remove(&file, Durability::Full)?;
    } else {
        durable::replace_json(&file, &ledger, Durability::Full)?;
    }
    Ok(result)
}

/// One writer of a path: who, and the trailers naming them (none for writes
/// outside MCP).
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Attribution {
    pub writer: CommitWriter,
    pub trailers: Trailers,
}

/// Record that `writer`, named by `trailers`, changed `written`, when the
/// vault commits by batches. Best effort: attribution never fails a write.
pub fn record_batched_writes(
    paths: &VaultPaths,
    written: &BTreeSet<String>,
    trailers: &Trailers,
    writer: &CommitWriter,
) {
    if written.is_empty() {
        return;
    }
    if !matches!(
        AutoCommitPolicy::for_mutation(paths, false),
        AutoCommitPolicy::Batched
    ) {
        return;
    }
    let Some(dir) = state_dir(paths) else {
        return;
    };
    let at = now();
    let _ = with_ledger(&dir, |ledger| {
        for path in written {
            if !ledger.paths.contains_key(path) && ledger.paths.len() >= MAX_PATHS {
                continue;
            }
            let writers = ledger.paths.entry(path.clone()).or_default();
            if let Some(entry) = writers
                .iter_mut()
                .find(|entry| &entry.trailers == trailers && &entry.who == writer)
            {
                entry.at = at;
            } else if writers.len() < MAX_WRITERS_PER_PATH {
                writers.push(Writer {
                    trailers: trailers.clone(),
                    who: writer.clone(),
                    at,
                });
            }
        }
    });
}

/// Unix seconds of the last commit that touched `path`, if any.
fn last_commit_time(vault_root: &Path, path: &str) -> Option<i64> {
    let output = Command::new("git")
        .arg("-C")
        .arg(vault_root)
        .args(["log", "-1", "--format=%ct", "--", path])
        .output()
        .ok()?;
    String::from_utf8_lossy(&output.stdout).trim().parse().ok()
}

/// The writers of each of `candidates`, after dropping entries for paths that
/// are no longer changed and entries a later commit already took.
#[must_use]
pub fn writers_for(
    paths: &VaultPaths,
    candidates: &[String],
) -> BTreeMap<String, Vec<Attribution>> {
    let Some(dir) = state_dir(paths) else {
        return BTreeMap::new();
    };
    let candidates = candidates.iter().collect::<BTreeSet<_>>();
    with_ledger(&dir, |ledger| {
        ledger.paths.retain(|path, writers| {
            if !candidates.contains(path) {
                return false;
            }
            if let Some(committed) = last_commit_time(paths.vault_root(), path) {
                // A commit at or after the write took it (the same second
                // counts: a later edit by someone else stays unattributed
                // rather than misattributed).
                writers.retain(|writer| writer.at > committed);
            }
            !writers.is_empty()
        });
        ledger
            .paths
            .iter()
            .map(|(path, writers)| {
                (
                    path.clone(),
                    writers
                        .iter()
                        .map(|entry| Attribution {
                            writer: entry.who.clone(),
                            trailers: entry.trailers.clone(),
                        })
                        .collect(),
                )
            })
            .collect()
    })
    .unwrap_or_default()
}

/// Forget the writers of paths a commit has taken.
pub fn forget(paths: &VaultPaths, committed: &[String]) {
    let Some(dir) = state_dir(paths) else {
        return;
    };
    let _ = with_ledger(&dir, |ledger| {
        for path in committed {
            ledger.paths.remove(path);
        }
    });
}

/// The message a commit of `paths` by `writers` gets, when the batch renders
/// the `[git] message` template.
pub type Rerender<'a> = &'a dyn Fn(&[String], &[CommitWriter]) -> String;

/// `groups` split so that each commit takes the paths of one set of writers,
/// with its message naming them: `rerender` renders the template for each
/// part (otherwise every part keeps its group's message), and the writers'
/// trailers follow.
#[must_use]
pub fn attribute_groups(
    paths: &VaultPaths,
    candidates: &[String],
    groups: &[vulcan_core::BatchCommitGroup],
    rerender: Option<Rerender<'_>>,
) -> Vec<vulcan_core::BatchCommitGroup> {
    let writers = writers_for(paths, candidates);
    let mut attributed = Vec::new();
    for group in groups {
        for (attributions, part) in split_by_writers(&writers, &group.paths) {
            let message = rerender.map_or_else(
                || group.message.clone(),
                |rerender| {
                    let names = attributions
                        .iter()
                        .map(|attribution| attribution.writer.clone())
                        .collect::<Vec<_>>();
                    rerender(&part, &names)
                },
            );
            let trailers = attributions
                .iter()
                .flat_map(|attribution| attribution.trailers.iter().cloned())
                .collect::<Vec<_>>();
            attributed.push(vulcan_core::BatchCommitGroup {
                message: vulcan_core::git::message_with_trailers(&message, &trailers),
                paths: part,
            });
        }
    }
    attributed
}

/// `group`'s paths by their set of writers, in first-seen order. A path
/// nobody recorded counts as written without a profile, grant, or trailers.
#[must_use]
pub fn split_by_writers(
    writers: &BTreeMap<String, Vec<Attribution>>,
    group: &[String],
) -> Vec<(Vec<Attribution>, Vec<String>)> {
    let mut parts: Vec<(Vec<Attribution>, Vec<String>)> = Vec::new();
    for path in group {
        let mut key = writers
            .get(path)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .collect::<BTreeSet<_>>();
        if key.is_empty() {
            key.insert(Attribution::default());
        }
        let key = key.into_iter().collect::<Vec<_>>();
        match parts.iter_mut().find(|(existing, _)| existing == &key) {
            Some((_, paths)) => paths.push(path.clone()),
            None => parts.push((key, vec![path.clone()])),
        }
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn git(root: &Path, args: &[&str]) {
        let status = Command::new("git")
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
            .args(args)
            .current_dir(root)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }

    fn trailers(client: &str) -> Trailers {
        vec![
            ("Vulcan-MCP-Client".to_string(), client.to_string()),
            ("Vulcan-MCP-Profile".to_string(), "agent".to_string()),
        ]
    }

    fn writer(grant: &str) -> CommitWriter {
        CommitWriter {
            profile: Some("agent".to_string()),
            grant: Some(grant.to_string()),
        }
    }

    fn record(paths: &VaultPaths, written: &[&str], client: &str) {
        let written = written.iter().map(|path| (*path).to_string()).collect();
        record_batched_writes(paths, &written, &trailers(client), &writer(client));
    }

    fn attribution(client: &str) -> Attribution {
        Attribution {
            writer: writer(client),
            trailers: trailers(client),
        }
    }

    #[test]
    fn the_ledger_attributes_batched_paths_and_prunes_itself() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path();
        git(root, &["init", "--quiet"]);
        let paths = VaultPaths::new(root);
        vulcan_core::paths::initialize_vulcan_dir(&paths).unwrap();

        // Without batched commits nothing is recorded.
        record(&paths, &["A.md", "B.md"], "one");
        assert!(!paths.vulcan_dir().join(LEDGER_FILE).exists());

        fs::write(
            paths.config_file(),
            "[git]\nauto_commit = true\nstrategy = \"batched\"\n",
        )
        .unwrap();
        record(&paths, &["A.md", "B.md"], "one");
        record(&paths, &["A.md", "B.md"], "one");
        record(&paths, &["B.md"], "two");

        let candidates = vec!["A.md".to_string(), "B.md".to_string()];
        let writers = writers_for(&paths, &candidates);
        assert_eq!(writers["A.md"], vec![attribution("one")]);
        assert_eq!(
            writers["B.md"],
            vec![attribution("one"), attribution("two")]
        );

        // A path no longer changed is dropped; forgetting clears the rest.
        let writers = writers_for(&paths, &["B.md".to_string()]);
        assert!(!writers.contains_key("A.md"));
        forget(&paths, &["B.md".to_string()]);
        assert!(writers_for(&paths, &["B.md".to_string()]).is_empty());
        assert!(!paths.vulcan_dir().join(LEDGER_FILE).exists());

        // A commit made after the write already took it.
        record(&paths, &["C.md"], "one");
        fs::write(root.join("C.md"), "c\n").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(1100));
        git(root, &["add", "C.md"]);
        git(root, &["commit", "--quiet", "-m", "by hand"]);
        assert!(writers_for(&paths, &["C.md".to_string()]).is_empty());
    }

    #[test]
    fn groups_split_by_their_writers_and_name_them() {
        let path = |name: &str| name.to_string();
        let writers = BTreeMap::from([
            (path("A.md"), vec![attribution("one")]),
            (path("B.md"), vec![attribution("two"), attribution("one")]),
            (path("C.md"), vec![attribution("one")]),
            (path("E.md"), vec![attribution("one"), attribution("two")]),
        ]);
        let group = ["A.md", "B.md", "C.md", "D.md", "E.md"].map(path);
        let parts = split_by_writers(&writers, &group);
        assert_eq!(
            parts,
            vec![
                (vec![attribution("one")], vec![path("A.md"), path("C.md")]),
                (
                    vec![attribution("one"), attribution("two")],
                    vec![path("B.md"), path("E.md")]
                ),
                // Nobody recorded D.md: a write without a profile or grant.
                (vec![Attribution::default()], vec![path("D.md")]),
            ]
        );
    }
}
