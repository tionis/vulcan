use serde::Deserialize;
use serde_json::json;
use std::path::{Path, PathBuf};
use vulcan_core::Verbosity;
use vulcan_core::{
    auto_commit, git_status, is_git_repo, load_vault_config, vulcan_user_config_dir,
    AutoCommitReport, CommitWriter, GitCommitStrategy, GitConfig, GitTrigger, PluginEvent,
    VaultPaths,
};

/// The device-local daemon registry, named as the daemon names it.
const DAEMON_REGISTRY_FILE: &str = "daemon.toml";

#[derive(Debug, Clone)]
pub enum AutoCommitPolicy {
    Disabled,
    NotGitRepo,
    /// `strategy = "batched"`: the daemon commits accumulated changes, so a
    /// single write does not.
    Batched,
    Enabled(GitConfig),
}

#[derive(Deserialize)]
struct RegistryView {
    #[serde(default, rename = "vault")]
    vaults: Vec<RegisteredVaultView>,
}

#[derive(Deserialize)]
struct RegisteredVaultView {
    path: PathBuf,
    #[serde(default)]
    sync_backend: Option<String>,
}

/// What became of a write's changes, for reports to agents that cannot run
/// Git themselves.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct CommitOutcome {
    pub status: CommitStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sha: Option<String>,
    pub detail: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CommitStatus {
    /// The write was committed (`sha`).
    Committed,
    /// Batched auto-commit commits it after the vault has been quiet.
    Batched,
    /// The change stays uncommitted until someone commits it.
    Uncommitted,
}

/// The checked-out commit, or `None` outside a repository or before the
/// first commit.
#[must_use]
pub fn head_revision(vault_root: &Path) -> Option<String> {
    let output = std::process::Command::new("git")
        .args(["rev-parse", "--verify", "--quiet", "HEAD"])
        .current_dir(vault_root)
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_string())
        .filter(|head| !head.is_empty())
}

/// Explains what happened to a write made while `HEAD` was `before`;
/// `failure` is the commit failure [`record_commit_failure`] kept.
#[must_use]
pub fn commit_outcome(
    paths: &VaultPaths,
    before: Option<&str>,
    no_commit: bool,
    failure: Option<&str>,
) -> CommitOutcome {
    let after = head_revision(paths.vault_root());
    if after.is_some() && after.as_deref() != before {
        return CommitOutcome {
            status: CommitStatus::Committed,
            sha: after,
            detail: "the change was committed".to_string(),
        };
    }
    let uncommitted = |detail: String| CommitOutcome {
        status: CommitStatus::Uncommitted,
        sha: None,
        detail,
    };
    if let Some(failure) = failure {
        return uncommitted(format!(
            "the change was written, but committing it failed: {failure}; it stays uncommitted \
             until the cause is fixed and it is committed"
        ));
    }
    if no_commit {
        return uncommitted("`no_commit` was set; the change is not committed".to_string());
    }
    let policy = AutoCommitPolicy::for_mutation(paths, false);
    if !matches!(policy, AutoCommitPolicy::Enabled(_))
        && crate::changesets::is_changeset_worktree(paths.vault_root())
    {
        // Nothing watches a changeset worktree, so batched auto-commit and
        // sync never take its edits; landing does.
        return uncommitted(
            "this is a changeset; `git_commit` or `changeset_land` with a message commits it"
                .to_string(),
        );
    }
    match policy {
        AutoCommitPolicy::Batched => CommitOutcome {
            status: CommitStatus::Batched,
            sha: None,
            detail: "batched auto-commit commits this once the vault has been quiet".to_string(),
        },
        AutoCommitPolicy::NotGitRepo => {
            uncommitted("the vault is not a Git repository, so nothing is committed".to_string())
        }
        AutoCommitPolicy::Enabled(_) => uncommitted("there was nothing to commit".to_string()),
        AutoCommitPolicy::Disabled if is_git_repo(paths.vault_root()) => {
            uncommitted(if registered_git_sync(paths.vault_root()) {
                "auto-commit is off and this vault syncs only commits, so the change stays on this device until it is committed; enable `[git] auto_commit` with `strategy = \"batched\"`".to_string()
            } else {
                "auto-commit is off, so the change is not committed".to_string()
            })
        }
        AutoCommitPolicy::Disabled => uncommitted("auto-commit is off".to_string()),
    }
}

/// Whether this device registers the vault with the Git sync backend.
fn registered_git_sync(vault_root: &Path) -> bool {
    vulcan_user_config_dir().is_some_and(|directory| {
        registered_git_sync_in(&directory.join(DAEMON_REGISTRY_FILE), vault_root)
    })
}

/// [`registered_git_sync`] against the registry at `registry`. A
/// registration without a backend predates `--no-sync` and syncs with Git,
/// as the daemon treats it.
fn registered_git_sync_in(registry: &Path, vault_root: &Path) -> bool {
    let Ok(source) = std::fs::read_to_string(registry) else {
        return false;
    };
    let Ok(view) = toml::from_str::<RegistryView>(&source) else {
        return false;
    };
    let Ok(root) = std::fs::canonicalize(vault_root) else {
        return false;
    };
    view.vaults.iter().any(|vault| {
        vault
            .sync_backend
            .as_deref()
            .is_none_or(|backend| backend == "git")
            && std::fs::canonicalize(&vault.path).is_ok_and(|path| path == root)
    })
}

impl AutoCommitPolicy {
    #[must_use]
    pub fn for_mutation(paths: &VaultPaths, no_commit: bool) -> Self {
        Self::load(paths, GitTrigger::Mutation, no_commit)
    }

    #[must_use]
    pub fn for_scan(paths: &VaultPaths, no_commit: bool) -> Self {
        Self::load(paths, GitTrigger::Scan, no_commit)
    }

    fn load(paths: &VaultPaths, trigger: GitTrigger, no_commit: bool) -> Self {
        if no_commit {
            return Self::Disabled;
        }
        Self::from_config(paths, &load_vault_config(paths).config.git, trigger)
    }

    /// The policy `config` sets for a write or scan, before `--no-commit`.
    #[must_use]
    pub fn from_config(paths: &VaultPaths, config: &GitConfig, trigger: GitTrigger) -> Self {
        if !config.auto_commit {
            return Self::Disabled;
        }
        if config.strategy == GitCommitStrategy::Batched {
            return Self::Batched;
        }
        if config.trigger != trigger {
            return Self::Disabled;
        }

        if !is_git_repo(paths.vault_root()) {
            return Self::NotGitRepo;
        }
        Self::Enabled(config.clone())
    }

    #[must_use]
    pub fn is_enabled(&self) -> bool {
        matches!(self, Self::Enabled(_))
    }

    #[must_use]
    pub fn warning(&self) -> Option<String> {
        match self {
            Self::NotGitRepo => {
                Some("auto-commit is enabled, but this vault is not a git repository".to_string())
            }
            Self::Disabled | Self::Batched | Self::Enabled(_) => None,
        }
    }

    /// Commits a write's changes as the policy says. The write itself is done
    /// by then, so inside [`record_commit_failure`] a failed commit is kept
    /// for the write's report (`commit.status = uncommitted` with the reason)
    /// instead of failing the call, which would claim the write failed too.
    pub fn commit(
        &self,
        paths: &VaultPaths,
        action: &str,
        changed_files: &[String],
        permission_profile: Option<&str>,
        verbosity: Verbosity,
    ) -> Result<Option<AutoCommitReport>, String> {
        note_written_paths(changed_files);
        if matches!(self, Self::Batched) && !in_writer_scope() {
            // The batch commits this later; record the write so it is not
            // credited to an MCP grant that wrote the same path.
            let written = changed_files.iter().cloned().collect();
            crate::write_attribution::record_batched_writes(
                paths,
                &written,
                &Vec::new(),
                &writer_for(permission_profile),
            );
        }
        match self.commit_written(paths, action, changed_files, permission_profile, verbosity) {
            Err(error) if note_commit_failure(&error) => Ok(None),
            result => result,
        }
    }

    fn commit_written(
        &self,
        paths: &VaultPaths,
        action: &str,
        changed_files: &[String],
        permission_profile: Option<&str>,
        verbosity: Verbosity,
    ) -> Result<Option<AutoCommitReport>, String> {
        let Self::Enabled(config) = self else {
            return Ok(None);
        };

        let candidate_files = if changed_files.is_empty() {
            git_status(paths.vault_root())
                .map_err(|error| error.to_string())?
                .changed_paths()
        } else {
            changed_files.to_vec()
        };
        if candidate_files.is_empty() {
            return Ok(None);
        }

        crate::plugins::dispatch_plugin_event(
            paths,
            permission_profile,
            PluginEvent::OnPreCommit,
            &json!({
                "kind": PluginEvent::OnPreCommit,
                "action": action,
                "files": candidate_files,
            }),
            verbosity,
        )
        .map_err(|error| error.to_string())?;

        let report = auto_commit(
            paths.vault_root(),
            config,
            action,
            &candidate_files,
            &writer_for(permission_profile),
        )
        .map_err(|error| error.to_string())?;
        if report.committed {
            let _ = crate::plugins::dispatch_plugin_event(
                paths,
                permission_profile,
                PluginEvent::OnPostCommit,
                &json!({
                    "kind": PluginEvent::OnPostCommit,
                    "action": action,
                    "files": report.files,
                    "sha": report.sha,
                    "message": report.message,
                }),
                verbosity,
            );
            Ok(Some(report))
        } else {
            Ok(None)
        }
    }
}

thread_local! {
    /// `Some` while [`as_writer`] runs: who the writes are made for.
    static COMMIT_WRITER: std::cell::RefCell<Option<CommitWriter>> =
        const { std::cell::RefCell::new(None) };
}

/// Run `operation` with its writes credited to `writer` (an MCP connection's
/// profile and grant), for `{profile}` and `{grant}` in commit messages.
pub fn as_writer<T>(writer: CommitWriter, operation: impl FnOnce() -> T) -> T {
    let outer = COMMIT_WRITER.with(|current| current.replace(Some(writer)));
    let result = operation();
    COMMIT_WRITER.with(|current| current.replace(outer));
    result
}

fn in_writer_scope() -> bool {
    COMMIT_WRITER.with(|current| current.borrow().is_some())
}

/// Who a write made now is credited to: the enclosing [`as_writer`], or a
/// write without a grant under `permission_profile`.
#[must_use]
pub fn writer_for(permission_profile: Option<&str>) -> CommitWriter {
    COMMIT_WRITER
        .with(|current| current.borrow().clone())
        .unwrap_or_else(|| CommitWriter {
            profile: permission_profile.map(str::to_string),
            grant: None,
        })
}

thread_local! {
    static WRITTEN_PATHS: std::cell::RefCell<Option<std::collections::BTreeSet<String>>> =
        const { std::cell::RefCell::new(None) };
}

thread_local! {
    /// `Some` while [`record_commit_failure`] runs; holds the failures.
    static COMMIT_FAILURE: std::cell::RefCell<Option<Vec<String>>> =
        const { std::cell::RefCell::new(None) };
}

/// Keeps `error` for the enclosing [`record_commit_failure`]; false when
/// nothing records, so the caller reports the error itself.
fn note_commit_failure(error: &str) -> bool {
    COMMIT_FAILURE.with(|recorder| match recorder.borrow_mut().as_mut() {
        Some(failures) => {
            failures.push(error.to_string());
            true
        }
        None => false,
    })
}

/// Run `operation`, whose writes then succeed even when their commit fails,
/// and return the first commit failure. Pass it to [`commit_outcome`].
pub fn record_commit_failure<T>(operation: impl FnOnce() -> T) -> (T, Option<String>) {
    let outer = COMMIT_FAILURE.with(|recorder| recorder.replace(Some(Vec::new())));
    let result = operation();
    let failure = COMMIT_FAILURE
        .with(|recorder| recorder.replace(outer))
        .and_then(|failures| failures.into_iter().next());
    (result, failure)
}

/// Every mutation hands its changed files to [`AutoCommitPolicy::commit`],
/// whatever the policy, so that is where a caller learns what it wrote.
fn note_written_paths(changed_files: &[String]) {
    WRITTEN_PATHS.with(|recorder| {
        if let Some(paths) = recorder.borrow_mut().as_mut() {
            paths.extend(changed_files.iter().cloned());
        }
    });
}

/// Run `operation` and return the vault-relative paths its mutations wrote,
/// as they reported them for committing. Nested calls each see their own
/// writes and pass them on to the enclosing recorder.
pub fn record_written_paths<T>(
    operation: impl FnOnce() -> T,
) -> (T, std::collections::BTreeSet<String>) {
    let outer =
        WRITTEN_PATHS.with(|recorder| recorder.replace(Some(std::collections::BTreeSet::new())));
    let result = operation();
    let written = WRITTEN_PATHS
        .with(|recorder| recorder.replace(outer))
        .unwrap_or_default();
    note_written_paths(&written.iter().cloned().collect::<Vec<_>>());
    (result, written)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::tempdir;

    #[test]
    fn policy_is_disabled_by_default_and_no_commit_overrides_configuration() {
        let temporary = tempdir().expect("temporary vault");
        let paths = VaultPaths::new(temporary.path());
        assert!(matches!(
            AutoCommitPolicy::for_mutation(&paths, false),
            AutoCommitPolicy::Disabled
        ));

        fs::create_dir_all(paths.vulcan_dir()).expect("configuration directory");
        fs::write(paths.config_file(), "[git]\nauto_commit = true\n").expect("git configuration");
        assert!(matches!(
            AutoCommitPolicy::for_mutation(&paths, true),
            AutoCommitPolicy::Disabled
        ));
        assert!(matches!(
            AutoCommitPolicy::for_mutation(&paths, false),
            AutoCommitPolicy::NotGitRepo
        ));
    }

    #[test]
    fn git_sync_registrations_are_recognized_and_no_sync_registrations_are_not() {
        let temporary = tempdir().expect("temporary directory");
        let synced = temporary.path().join("synced");
        let legacy = temporary.path().join("legacy");
        let plain = temporary.path().join("plain");
        let unregistered = temporary.path().join("unregistered");
        for vault in [&synced, &legacy, &plain, &unregistered] {
            fs::create_dir_all(vault).expect("vault directory");
        }
        let registry = temporary.path().join("daemon.toml");
        fs::write(
            &registry,
            format!(
                "bind = \"127.0.0.1:0\"\n\n[[vault]]\nid = \"synced\"\npath = {synced:?}\nsync_backend = \"git\"\nfuture_field = 1\n\n[[vault]]\nid = \"legacy\"\npath = {legacy:?}\n\n[[vault]]\nid = \"plain\"\npath = {plain:?}\nsync_backend = \"none\"\n",
            ),
        )
        .expect("registry");

        assert!(registered_git_sync_in(&registry, &synced.join(".")));
        assert!(registered_git_sync_in(&registry, &legacy));
        assert!(!registered_git_sync_in(&registry, &plain));
        assert!(!registered_git_sync_in(&registry, &unregistered));
        fs::write(&registry, "not = [valid").expect("broken registry");
        assert!(!registered_git_sync_in(&registry, &synced));
    }

    #[test]
    fn batched_strategy_defers_per_write_commits_to_the_daemon() {
        let temporary = tempdir().expect("temporary vault");
        let paths = VaultPaths::new(temporary.path());
        fs::create_dir_all(paths.vulcan_dir()).expect("configuration directory");
        fs::write(
            paths.config_file(),
            "[git]\nauto_commit = true\nstrategy = \"batched\"\n",
        )
        .expect("git configuration");
        let policy = AutoCommitPolicy::for_mutation(&paths, false);
        assert!(matches!(policy, AutoCommitPolicy::Batched));
        assert!(policy.warning().is_none());
        assert!(!policy.is_enabled());
        assert!(matches!(
            AutoCommitPolicy::for_scan(&paths, false),
            AutoCommitPolicy::Batched
        ));
    }

    #[test]
    fn scan_trigger_does_not_enable_mutation_commits() {
        let temporary = tempdir().expect("temporary vault");
        let paths = VaultPaths::new(temporary.path());
        fs::create_dir_all(paths.vulcan_dir()).expect("configuration directory");
        fs::write(
            paths.config_file(),
            "[git]\nauto_commit = true\ntrigger = \"scan\"\n",
        )
        .expect("git configuration");
        assert!(matches!(
            AutoCommitPolicy::for_mutation(&paths, false),
            AutoCommitPolicy::Disabled
        ));
        assert!(matches!(
            AutoCommitPolicy::for_scan(&paths, false),
            AutoCommitPolicy::NotGitRepo
        ));
    }
}
