//! Git-backed wikis as an integration connector (roadmap 15.8): a Forgejo,
//! Gitea, GitLab, or GitHub wiki, or any repository of Markdown pages.
//!
//! A route works in a private clone kept in the vault's operational state
//! (`integrations/gitwiki/<route>.clone`), which [`GitWikiClone`] exposes
//! to the SilverBullet folder engines through [`SpaceApi`]: pull, push, and
//! mirror runs plan and apply against the clone's files exactly as they do
//! against a SilverBullet space, with the same route state, diff3 merges,
//! and conflicts. Around a run, [`GitWikiClone::prepare`] fetches the branch
//! and rebases any commit not yet pushed onto it, and
//! [`GitWikiClone::finish`] commits what the run wrote and pushes it.
//!
//! This is distinct from Phase 12 Git sync: a wiki route maps one selected
//! folder of another repository, while sync replicates the vault itself.
//! Vulcan never stores credentials for it: the clone uses Git's own SSH keys
//! and credential helpers, and URLs carrying a password are refused.

use crate::silverbullet::{
    content_revision, is_safe_space_path, SpaceApi, SpaceError, SpaceFile, SpaceFileMeta,
    SpaceKind, WriteCondition,
};
use crate::AppError;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::UNIX_EPOCH;
use vulcan_core::config::GitWikiPageNamesConfig;
use vulcan_core::VaultPaths;

/// The branch a profile uses when it names none.
pub const DEFAULT_BRANCH: &str = "main";

/// Environment variables that would point Git at another repository.
const REPOSITORY_ENVIRONMENT: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_COMMON_DIR",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_NAMESPACE",
    "GIT_PREFIX",
];

/// Checks a profile's `repository`: an `https`, `ssh`, scp-style
/// (`git@host:path`), or `file` URL, or an absolute local path. Remote
/// helper transports (`ext::`) and URLs carrying a password are refused.
///
/// # Errors
///
/// A sentence saying what is wrong.
pub fn validate_repository(repository: &str) -> Result<(), String> {
    if repository.starts_with('-')
        || repository
            .chars()
            .any(|c| c.is_control() || c.is_whitespace())
    {
        return Err("`repository` must be a plain URL or absolute path".to_string());
    }
    if repository.contains("::") {
        return Err("remote helper transports such as `ext::` are not allowed".to_string());
    }
    if let Some((scheme, rest)) = repository.split_once("://") {
        let authority = rest.split('/').next().unwrap_or("");
        return match scheme {
            "https" | "http" | "ssh" | "git" => {
                if authority.split('@').count() > 1
                    && authority
                        .rsplit_once('@')
                        .is_some_and(|(userinfo, _)| userinfo.contains(':'))
                {
                    Err("`repository` must not contain a password; use a Git credential helper or an SSH key".to_string())
                } else if authority.is_empty() {
                    Err("`repository` has no host".to_string())
                } else {
                    Ok(())
                }
            }
            "file" => Ok(()),
            other => Err(format!("unsupported repository scheme `{other}`")),
        };
    }
    if Path::new(repository).is_absolute() {
        return Ok(());
    }
    // scp-style `user@host:path`.
    match repository.split_once(':') {
        Some((host, path)) if !host.is_empty() && !path.is_empty() && !host.contains('/') => Ok(()),
        _ => Err("`repository` must be a URL, `user@host:path`, or an absolute path".to_string()),
    }
}

/// Whether `branch` is a branch name Vulcan will pass to Git.
// Git refuses refs ending in `.lock` exactly, case-sensitively.
#[allow(clippy::case_sensitive_file_extension_comparisons)]
#[must_use]
pub fn valid_branch(branch: &str) -> bool {
    !branch.is_empty()
        && branch.len() <= 200
        && !branch.starts_with(['-', '/', '.'])
        && !branch.ends_with(['/', '.'])
        && !branch.ends_with(".lock")
        && !branch.contains("..")
        && !branch.contains("//")
        && !branch.contains("@{")
        && branch
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._/-".contains(&byte))
}

/// What [`GitWikiClone::finish`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct GitWikiFinish {
    /// The commit the run's writes were recorded in, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// Commits pushed to the branch.
    pub pushed: usize,
    /// Commits left in the clone because the profile does not push.
    pub unpushed: usize,
}

/// A route's private clone of a Git-backed wiki.
#[derive(Debug, Clone)]
pub struct GitWikiClone {
    root: PathBuf,
    repository: String,
    branch: String,
    binding: String,
    page_names: GitWikiPageNamesConfig,
    /// The names that `page_names` cannot derive: wiki file name to vault
    /// name, kept beside the clone so it outlives a fresh clone.
    names_path: PathBuf,
    lock_path: PathBuf,
}

impl GitWikiClone {
    /// The clone for route `route` in the vault's operational state; it is
    /// created by [`Self::prepare`].
    ///
    /// # Errors
    ///
    /// When the operational state directory cannot be resolved, or the
    /// repository or branch is invalid.
    pub fn for_route(
        paths: &VaultPaths,
        route: &str,
        repository: &str,
        branch: Option<&str>,
    ) -> Result<Self, AppError> {
        validate_repository(repository).map_err(AppError::operation)?;
        let branch = branch.unwrap_or(DEFAULT_BRANCH);
        if !valid_branch(branch) {
            return Err(AppError::operation(format!(
                "`{branch}` is not a branch name Vulcan will use"
            )));
        }
        let folder = Path::new("integrations").join("gitwiki");
        let root = crate::device_state::path(paths, &folder.join(format!("{route}.clone")))?;
        let names_path =
            crate::device_state::path(paths, &folder.join(format!("{route}.names.json")))?;
        let lock_path =
            crate::device_state::path(paths, &folder.join(format!("{route}.clone.lock")))?;
        Ok(Self {
            root,
            repository: repository.to_string(),
            branch: branch.to_string(),
            binding: format!("{repository}#{branch}"),
            page_names: GitWikiPageNamesConfig::Verbatim,
            names_path,
            lock_path,
        })
    }

    /// The clone with `page_names` deciding how file names map to note
    /// names.
    #[must_use]
    pub fn with_page_names(mut self, page_names: GitWikiPageNamesConfig) -> Self {
        self.page_names = page_names;
        self
    }

    fn hyphenated(&self) -> bool {
        self.page_names == GitWikiPageNamesConfig::Hyphenated
    }

    /// The vault name `page_names` derives for wiki file `file`.
    fn derived_vault_name(&self, file: &str) -> String {
        if self.hyphenated() {
            map_page_stem(file, '-', ' ')
        } else {
            file.to_string()
        }
    }

    /// The wiki file name `page_names` derives for vault name `name`.
    fn derived_file_name(&self, name: &str) -> String {
        if self.hyphenated() {
            map_page_stem(name, ' ', '-')
        } else {
            name.to_string()
        }
    }

    fn load_names(&self) -> Result<BTreeMap<String, String>, SpaceError> {
        match std::fs::read(&self.names_path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|error| {
                SpaceError::Protocol(format!("the route's page-name map is damaged: {error}"))
            }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
            Err(error) => Err(SpaceError::Transport(error.to_string())),
        }
    }

    fn save_names(&self, names: &BTreeMap<String, String>) -> Result<(), SpaceError> {
        if names.is_empty() {
            return match std::fs::remove_file(&self.names_path) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                    Err(SpaceError::Transport(error.to_string()))
                }
                _ => Ok(()),
            };
        }
        let bytes = serde_json::to_vec_pretty(names).unwrap_or_default();
        crate::durable_file::replace(&self.names_path, &bytes)
            .map_err(|error| SpaceError::Transport(error.to_string()))
    }

    /// The wiki file holding vault name `name`: a recorded exception, the
    /// file of that very name when `page_names` leaves it as is, or the
    /// derived file name. This mirrors the order [`SpaceApi::list`] gives
    /// names out in.
    fn file_for(&self, name: &str, names: &BTreeMap<String, String>) -> String {
        if let Some((file, _)) = names.iter().find(|(_, vault)| vault.as_str() == name) {
            return file.clone();
        }
        if self.derived_vault_name(name) == name && self.root.join(name).is_file() {
            return name.to_string();
        }
        self.derived_file_name(name)
    }

    /// Records that wiki file `file` now holds vault name `name`.
    fn remember(&self, file: &str, name: Option<&str>) -> Result<(), SpaceError> {
        if !self.hyphenated() {
            return Ok(());
        }
        let mut names = self.load_names()?;
        let before = names.clone();
        match name {
            Some(name) if self.derived_vault_name(file) != name => {
                names.insert(file.to_string(), name.to_string());
            }
            _ => {
                names.remove(file);
            }
        }
        names.retain(|file, _| self.root.join(file).is_file());
        if names == before {
            return Ok(());
        }
        self.save_names(&names)
    }

    /// The identity route state is bound to: `<repository>#<branch>`.
    #[must_use]
    pub fn binding(&self) -> &str {
        &self.binding
    }

    /// The clone's working tree.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    fn git(&self) -> Command {
        git_command(&self.root)
    }

    fn run(&self, what: &str, args: &[&str]) -> Result<String, AppError> {
        run_git(self.git(), what, args)
    }

    fn succeeds(&self, args: &[&str]) -> bool {
        self.git()
            .args(args)
            .output()
            .is_ok_and(|output| output.status.success())
    }

    /// Locks the clone for one run. Hold the lock across [`Self::prepare`],
    /// the run, and [`Self::finish`]; dry runs fetch and rebase too, so they
    /// take it as well.
    ///
    /// # Errors
    ///
    /// `state_locked` when another run holds it.
    pub fn lock(&self) -> Result<crate::state_lock::StateLock, AppError> {
        crate::state_lock::StateLock::acquire(&self.lock_path, || {
            format!(
                "the Git wiki clone at {} is in use by another run",
                self.root.display()
            )
        })
    }

    /// Clones the repository on first use, records any writes an interrupted
    /// run left, fetches the branch, and rebases commits not yet pushed onto
    /// it, so the clone holds the branch as the wiki has it plus Vulcan's
    /// unpushed work.
    ///
    /// # Errors
    ///
    /// When Git fails, or the clone's unpushed commits conflict with the
    /// branch (`gitwiki_diverged`; the clone is left as it was).
    pub fn prepare(&self) -> Result<(), AppError> {
        if !self.root.join(".git").is_dir() {
            self.clone_repository()?;
        } else if self.run("read the remote", &["config", "--get", "remote.origin.url"])?
            != self.repository
        {
            self.run(
                "point the clone at the repository",
                &["remote", "set-url", "origin", &self.repository],
            )?;
        }
        if !self
            .run("read the clone's status", &["status", "--porcelain"])?
            .is_empty()
        {
            self.commit("Record an interrupted Vulcan route run")?;
        }
        let remote_ref = format!("refs/remotes/origin/{}", self.branch);
        let remote_exists = !self
            .run(
                "list the remote branch",
                &[
                    "ls-remote",
                    "--heads",
                    "origin",
                    &format!("refs/heads/{}", self.branch),
                ],
            )?
            .is_empty();
        if remote_exists {
            self.run(
                "fetch the branch",
                &[
                    "fetch",
                    "--no-tags",
                    "origin",
                    &format!("+refs/heads/{}:{remote_ref}", self.branch),
                ],
            )?;
        }
        let local_ref = format!("refs/heads/{}", self.branch);
        let local_exists = self.succeeds(&["rev-parse", "--verify", "--quiet", &local_ref]);
        let current = self
            .run(
                "read the current branch",
                &["symbolic-ref", "--quiet", "HEAD"],
            )
            .unwrap_or_default();
        match (local_exists, remote_exists) {
            (false, true) => {
                self.run(
                    "check out the branch",
                    &["checkout", "--quiet", "-B", &self.branch, &remote_ref],
                )?;
            }
            (false, false) => {
                // A new wiki, or a branch the wiki does not have yet: start
                // it from nothing.
                if current != local_ref {
                    self.run(
                        "start the branch",
                        &["checkout", "--quiet", "--orphan", &self.branch],
                    )?;
                    let _ = self.run("clear the index", &["rm", "-r", "-q", "--cached", "."]);
                    self.clear_worktree()?;
                }
            }
            (true, _) => {
                if current != local_ref {
                    self.run(
                        "check out the branch",
                        &["checkout", "--quiet", &self.branch],
                    )?;
                }
                if remote_exists {
                    self.rebase_onto_remote()?;
                }
            }
        }
        Ok(())
    }

    fn clone_repository(&self) -> Result<(), AppError> {
        let parent = self
            .root
            .parent()
            .ok_or_else(|| AppError::operation("the clone has no parent directory"))?;
        std::fs::create_dir_all(parent).map_err(AppError::operation)?;
        if self.root.exists() {
            // A clone interrupted before Git finished it.
            std::fs::remove_dir_all(&self.root).map_err(AppError::operation)?;
        }
        let mut command = git_command(parent);
        // Set before the checkout, not only afterwards: a machine-wide
        // `core.autocrlf=true` (Git for Windows' default) would otherwise
        // write the first checkout with CRLF line endings, and pulled notes
        // would differ from the wiki's bytes.
        command.args([
            "-c",
            "core.symlinks=false",
            "-c",
            "core.autocrlf=false",
            "clone",
            "--quiet",
            "--no-tags",
            "--origin",
            "origin",
            "--",
            &self.repository,
        ]);
        command.arg(&self.root);
        run_git(command, "clone the repository", &[])?;
        // Links in the wiki become plain files holding their target, so
        // nothing a route reads or writes resolves outside the clone, and
        // commits are never signed through an interactive agent.
        for (key, value) in [
            ("core.symlinks", "false"),
            ("core.autocrlf", "false"),
            ("commit.gpgsign", "false"),
        ] {
            self.run("configure the clone", &["config", key, value])?;
        }
        Ok(())
    }

    fn clear_worktree(&self) -> Result<(), AppError> {
        for entry in std::fs::read_dir(&self.root).map_err(AppError::operation)? {
            let entry = entry.map_err(AppError::operation)?;
            if entry.file_name() == ".git" {
                continue;
            }
            let path = entry.path();
            if entry.file_type().map_err(AppError::operation)?.is_dir() {
                std::fs::remove_dir_all(path).map_err(AppError::operation)?;
            } else {
                std::fs::remove_file(path).map_err(AppError::operation)?;
            }
        }
        Ok(())
    }

    fn rebase_onto_remote(&self) -> Result<(), AppError> {
        let remote_ref = format!("refs/remotes/origin/{}", self.branch);
        if self
            .run_with_identity(
                "rebase onto the branch",
                &["rebase", "--quiet", &remote_ref],
            )
            .is_err()
        {
            let _ = self.run("abandon the rebase", &["rebase", "--abort"]);
            return Err(AppError::operation_with_code(
                "gitwiki_diverged",
                format!(
                    "the wiki's `{}` branch changed in a way that conflicts with commits Vulcan has not pushed yet; resolve it in {} (rebase onto origin/{} and push), then run the route again",
                    self.branch,
                    self.root.display(),
                    self.branch
                ),
            ));
        }
        Ok(())
    }

    /// Commits whatever the run wrote and, when `push` is set, pushes the
    /// branch; a push refused because the wiki moved is retried once after
    /// rebasing onto it.
    ///
    /// # Errors
    ///
    /// When Git fails or the wiki diverged (`gitwiki_diverged`).
    pub fn finish(&self, message: &str, push: bool) -> Result<GitWikiFinish, AppError> {
        let mut finish = GitWikiFinish::default();
        if !self
            .run("read the clone's status", &["status", "--porcelain"])?
            .is_empty()
        {
            finish.commit = Some(self.commit(message)?);
        }
        let local_ref = format!("refs/heads/{}", self.branch);
        if !self.succeeds(&["rev-parse", "--verify", "--quiet", &local_ref]) {
            return Ok(finish);
        }
        let ahead = self.ahead()?;
        if !push {
            finish.unpushed = ahead;
            return Ok(finish);
        }
        if ahead == 0 {
            return Ok(finish);
        }
        let refspec = format!("{local_ref}:{local_ref}");
        if self
            .run("push the branch", &["push", "--quiet", "origin", &refspec])
            .is_err()
        {
            let remote_ref = format!("refs/remotes/origin/{}", self.branch);
            self.run(
                "fetch the branch",
                &[
                    "fetch",
                    "--no-tags",
                    "origin",
                    &format!("+{local_ref}:{remote_ref}"),
                ],
            )?;
            self.rebase_onto_remote()?;
            self.run("push the branch", &["push", "--quiet", "origin", &refspec])?;
        }
        finish.pushed = ahead;
        Ok(finish)
    }

    /// Commits on the branch that the wiki does not have.
    fn ahead(&self) -> Result<usize, AppError> {
        let remote_ref = format!("refs/remotes/origin/{}", self.branch);
        let range = if self.succeeds(&["rev-parse", "--verify", "--quiet", &remote_ref]) {
            format!("{remote_ref}..refs/heads/{}", self.branch)
        } else {
            format!("refs/heads/{}", self.branch)
        };
        self.run("count unpushed commits", &["rev-list", "--count", &range])?
            .parse()
            .map_err(AppError::operation)
    }

    fn commit(&self, message: &str) -> Result<String, AppError> {
        self.run("stage the run's writes", &["add", "--all", "--", "."])?;
        self.run_with_identity(
            "commit the run's writes",
            &["commit", "--quiet", "--no-verify", "-m", message],
        )?;
        self.run("read the commit", &["rev-parse", "HEAD"])
    }

    /// Runs Git, supplying a neutral committer when the user's configuration
    /// names none.
    fn run_with_identity(&self, what: &str, args: &[&str]) -> Result<String, AppError> {
        let configured = self.succeeds(&["config", "--get", "user.email"])
            || std::env::var_os("GIT_COMMITTER_EMAIL").is_some();
        let mut command = self.git();
        if !configured {
            command.args([
                "-c",
                "user.name=Vulcan",
                "-c",
                "user.email=vulcan@localhost",
            ]);
        }
        run_git(command, what, args)
    }

    /// The path of `relative` in the clone, refusing anything that is not a
    /// plain relative path or that passes through a link.
    fn resolve(&self, relative: &str) -> Result<PathBuf, SpaceError> {
        if !is_safe_space_path(relative) || SpaceKind::GitWiki.is_control_path(relative) {
            return Err(SpaceError::Protocol(format!(
                "`{relative}` is not a wiki path a route may use"
            )));
        }
        let mut path = self.root.clone();
        for segment in relative.split('/') {
            path.push(segment);
            if std::fs::symlink_metadata(&path).is_ok_and(|meta| meta.file_type().is_symlink()) {
                return Err(SpaceError::Protocol(format!(
                    "`{relative}` passes through a link"
                )));
            }
        }
        Ok(path)
    }

    fn current(path: &Path) -> Result<Option<Vec<u8>>, SpaceError> {
        match std::fs::read(path) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(SpaceError::Transport(error.to_string())),
        }
    }

    fn walk(folder: &Path, prefix: &str, files: &mut Vec<SpaceFileMeta>) -> Result<(), SpaceError> {
        let entries =
            std::fs::read_dir(folder).map_err(|error| SpaceError::Transport(error.to_string()))?;
        for entry in entries {
            let entry = entry.map_err(|error| SpaceError::Transport(error.to_string()))?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            let relative = if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            };
            let meta = entry
                .metadata()
                .map_err(|error| SpaceError::Transport(error.to_string()))?;
            let file_type = entry
                .file_type()
                .map_err(|error| SpaceError::Transport(error.to_string()))?;
            if file_type.is_dir() {
                Self::walk(&entry.path(), &relative, files)?;
            } else if file_type.is_file() {
                files.push(SpaceFileMeta {
                    name: relative,
                    created: 0,
                    last_modified: modified_millis(&meta),
                    content_type: String::new(),
                    size: meta.len(),
                    perm: "rw".to_string(),
                });
            }
        }
        Ok(())
    }
}

fn modified_millis(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .and_then(|duration| i64::try_from(duration.as_millis()).ok())
        .unwrap_or(0)
}

impl SpaceApi for GitWikiClone {
    fn kind(&self) -> SpaceKind {
        SpaceKind::GitWiki
    }

    fn server_version(&self) -> Result<String, SpaceError> {
        Ok(format!("branch {}", self.branch))
    }

    fn list(&self) -> Result<Vec<SpaceFileMeta>, SpaceError> {
        let mut files = Vec::new();
        Self::walk(&self.root, "", &mut files)?;
        if self.hyphenated() {
            let names = self.load_names()?;
            // Names that need no derivation are given out first, so a page
            // named `A B.md` keeps its name when `A-B.md` sits beside it;
            // `A-B.md` then keeps its own file name.
            let wanted = |file: &str| {
                names
                    .get(file)
                    .cloned()
                    .unwrap_or_else(|| self.derived_vault_name(file))
            };
            let mut taken = BTreeSet::new();
            for file in &files {
                if names.contains_key(&file.name) || wanted(&file.name) == file.name {
                    taken.insert(wanted(&file.name));
                }
            }
            for file in &mut files {
                let name = wanted(&file.name);
                let claimed = names.contains_key(&file.name) || name == file.name;
                if claimed || taken.insert(name.clone()) {
                    file.name = name;
                }
            }
        }
        files.sort_by(|left, right| left.name.cmp(&right.name));
        files.dedup_by(|right, left| right.name == left.name);
        Ok(files)
    }

    fn read(&self, path: &str) -> Result<SpaceFile, SpaceError> {
        let file = self.file_for(path, &self.load_names()?);
        let full = self.resolve(&file)?;
        let bytes = Self::current(&full)?.ok_or(SpaceError::NotFound)?;
        let last_modified = std::fs::metadata(&full).map_or(0, |meta| modified_millis(&meta));
        Ok(SpaceFile {
            revision: content_revision(&bytes),
            bytes,
            content_type: String::new(),
            last_modified,
        })
    }

    fn write(
        &self,
        path: &str,
        bytes: &[u8],
        condition: &WriteCondition,
    ) -> Result<String, SpaceError> {
        let file = self.file_for(path, &self.load_names()?);
        let full = self.resolve(&file)?;
        let current = Self::current(&full)?.map(|bytes| content_revision(&bytes));
        let holds = match (condition, &current) {
            (WriteCondition::Create, current) => current.is_none(),
            (WriteCondition::Matches(expected), Some(current)) => expected == current,
            (WriteCondition::Matches(_), None) => false,
        };
        if !holds {
            return Err(SpaceError::PreconditionFailed { current });
        }
        crate::durable_file::replace(&full, bytes)
            .map_err(|error| SpaceError::Transport(error.to_string()))?;
        self.remember(&file, Some(path))?;
        Ok(content_revision(bytes))
    }

    fn delete(&self, path: &str, revision: &str) -> Result<(), SpaceError> {
        let file = self.file_for(path, &self.load_names()?);
        let full = self.resolve(&file)?;
        let current = Self::current(&full)?.map(|bytes| content_revision(&bytes));
        if current.as_deref() != Some(revision) {
            return Err(SpaceError::PreconditionFailed { current });
        }
        std::fs::remove_file(&full).map_err(|error| SpaceError::Transport(error.to_string()))?;
        // Git does not keep empty folders; neither does the clone.
        let mut folder = full.parent().map(Path::to_path_buf);
        while let Some(current) = folder {
            if current == self.root || std::fs::remove_dir(&current).is_err() {
                break;
            }
            folder = current.parent().map(Path::to_path_buf);
        }
        self.remember(&file, None)?;
        Ok(())
    }
}

/// `path` with `from` replaced by `to` in its last segment's stem, for
/// Markdown pages only; folders and attachments keep their names.
fn map_page_stem(path: &str, from: char, to: char) -> String {
    let (folder, name) = match path.rsplit_once('/') {
        Some((folder, name)) => (Some(folder), name),
        None => (None, path),
    };
    let Some(stem) = name.strip_suffix(".md") else {
        return path.to_string();
    };
    let name = format!("{}.md", stem.replace(from, &to.to_string()));
    match folder {
        Some(folder) => format!("{folder}/{name}"),
        None => name,
    }
}

/// `git -C <directory>` with the repository-location environment cleared,
/// terminal prompts off, and SSH in batch mode, so a run never waits for
/// input or acts on another repository.
fn git_command(directory: &Path) -> Command {
    let mut command = Command::new("git");
    for variable in REPOSITORY_ENVIRONMENT {
        command.env_remove(variable);
    }
    command
        .env("LC_ALL", "C")
        .env("GIT_TERMINAL_PROMPT", "0")
        .args(["-c", "http.lowSpeedLimit=1", "-c", "http.lowSpeedTime=120"]);
    if std::env::var_os("GIT_SSH_COMMAND").is_none() && std::env::var_os("GIT_SSH").is_none() {
        command.env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes");
    }
    command.arg("-C").arg(directory);
    command
}

fn run_git(mut command: Command, what: &str, args: &[&str]) -> Result<String, AppError> {
    let output = command
        .args(args)
        .output()
        .map_err(|error| AppError::operation(format!("could not run git to {what}: {error}")))?;
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).trim().to_string());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let detail = stderr
        .lines()
        .rfind(|line| !line.trim().is_empty())
        .unwrap_or("no message")
        .chars()
        .take(300)
        .collect::<String>();
    Err(AppError::operation_with_code(
        "gitwiki_git_failed",
        format!("git failed to {what}: {detail}"),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repositories_and_branches_are_checked() {
        for good in [
            "https://forge.example/team/wiki.git",
            "ssh://git@forge.example/team/wiki.git",
            "git@forge.example:team/wiki.git",
            "file:///srv/wiki.git",
            // An absolute path on this platform: `/srv/wiki.git` is relative
            // to the current drive on Windows.
            if cfg!(windows) {
                r"C:\srv\wiki.git"
            } else {
                "/srv/wiki.git"
            },
            "https://user@forge.example/wiki.git",
        ] {
            assert_eq!(validate_repository(good), Ok(()), "{good}");
        }
        for bad in [
            "",
            "-uhack",
            "ext::sh -c touch% /tmp/x",
            "https://user:secret@forge.example/wiki.git",
            "ftp://forge.example/wiki.git",
            "relative/path",
            "https:///wiki.git",
        ] {
            assert!(validate_repository(bad).is_err(), "{bad}");
        }
        for good in ["main", "wiki/pages", "release-1.2"] {
            assert!(valid_branch(good), "{good}");
        }
        for bad in ["", "-x", "a..b", "a.lock", "a b", "a//b", "x/", "@{u}"] {
            assert!(!valid_branch(bad), "{bad}");
        }
    }

    /// `git` for the test's own helper clones, with an identity.
    fn helper(directory: &Path, args: &[&str]) -> String {
        let mut command = git_command(directory);
        // The helper clone stands for the wiki's own checkout; keep its
        // bytes exact whatever the machine's `core.autocrlf` says.
        command.args([
            "-c",
            "user.name=Tester",
            "-c",
            "user.email=tester@example.invalid",
            "-c",
            "core.autocrlf=false",
        ]);
        run_git(command, "run a test command", args).expect("helper git")
    }

    /// A bare `main` repository with one page, and a helper clone of it.
    fn wiki() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let bare = dir.path().join("wiki.git");
        let work = dir.path().join("work");
        std::fs::create_dir_all(&bare).unwrap();
        helper(&bare, &["init", "--quiet", "--bare", "-b", "main"]);
        helper(
            dir.path(),
            &["clone", "--quiet", bare.to_str().unwrap(), "work"],
        );
        helper(&work, &["checkout", "--quiet", "-B", "main"]);
        std::fs::create_dir_all(work.join("Pages")).unwrap();
        std::fs::write(work.join("Pages/Home.md"), "# Home\n").unwrap();
        helper(&work, &["add", "--all"]);
        helper(&work, &["commit", "--quiet", "-m", "seed"]);
        helper(&work, &["push", "--quiet", "origin", "main"]);
        (dir, bare, work)
    }

    fn vault(dir: &Path) -> VaultPaths {
        let root = dir.join("vault");
        std::fs::create_dir_all(root.join(".vulcan")).unwrap();
        VaultPaths::new(root)
    }

    fn remote_file(work: &Path, path: &str) -> Option<String> {
        helper(work, &["pull", "--quiet", "--rebase", "origin", "main"]);
        std::fs::read_to_string(work.join(path)).ok()
    }

    #[test]
    fn a_clone_reads_writes_commits_and_pushes() {
        let (dir, bare, work) = wiki();
        let paths = vault(dir.path());
        let clone = GitWikiClone::for_route(&paths, "wiki", bare.to_str().unwrap(), None).unwrap();
        clone.prepare().unwrap();
        assert!(clone.root().starts_with(paths.vault_root().join(".vulcan")));
        let listing = clone.list().unwrap();
        assert_eq!(
            listing
                .iter()
                .map(|file| file.name.as_str())
                .collect::<Vec<_>>(),
            ["Pages/Home.md"]
        );
        let home = clone.read("Pages/Home.md").unwrap();
        assert_eq!(home.bytes, b"# Home\n");

        // Writes hold to their preconditions.
        assert!(matches!(
            clone.write("Pages/Home.md", b"x", &WriteCondition::Create),
            Err(SpaceError::PreconditionFailed { .. })
        ));
        assert!(matches!(
            clone.write(
                "Pages/Home.md",
                b"x",
                &WriteCondition::Matches("0".repeat(64))
            ),
            Err(SpaceError::PreconditionFailed { .. })
        ));
        clone
            .write(
                "Pages/Home.md",
                b"# Home\n\nedited\n",
                &WriteCondition::Matches(home.revision),
            )
            .unwrap();
        let new = clone
            .write("Pages/Deep/New.md", b"new\n", &WriteCondition::Create)
            .unwrap();
        assert!(clone
            .write(".git/config", b"x", &WriteCondition::Create)
            .is_err());
        assert!(clone
            .write("../escape.md", b"x", &WriteCondition::Create)
            .is_err());

        let finish = clone.finish("Vulcan test run", true).unwrap();
        assert!(finish.commit.is_some());
        assert_eq!(finish.pushed, 1);
        assert_eq!(remote_file(&work, "Pages/Deep/New.md").unwrap(), "new\n");
        assert_eq!(
            remote_file(&work, "Pages/Home.md").unwrap(),
            "# Home\n\nedited\n"
        );

        // Deleting removes the emptied folder too, and nothing is left to push
        // twice.
        clone.delete("Pages/Deep/New.md", &new).unwrap();
        assert!(!clone.root().join("Pages/Deep").exists());
        assert_eq!(clone.finish("Vulcan test run", true).unwrap().pushed, 1);
        assert_eq!(
            clone.finish("Vulcan test run", true).unwrap(),
            GitWikiFinish::default()
        );
        assert!(remote_file(&work, "Pages/Deep/New.md").is_none());
    }

    #[test]
    fn one_run_at_a_time_holds_a_clone() {
        let (dir, bare, _work) = wiki();
        let paths = vault(dir.path());
        let clone = GitWikiClone::for_route(&paths, "wiki", bare.to_str().unwrap(), None).unwrap();
        let held = clone.lock().unwrap();
        let other = GitWikiClone::for_route(&paths, "wiki", bare.to_str().unwrap(), None).unwrap();
        let refused = other.lock().unwrap_err();
        assert_eq!(refused.code(), Some(crate::state_lock::STATE_LOCKED));
        // Another route's clone is independent.
        GitWikiClone::for_route(&paths, "other", bare.to_str().unwrap(), None)
            .unwrap()
            .lock()
            .unwrap();
        drop(held);
        other.lock().unwrap();
    }

    #[test]
    fn prepare_brings_in_remote_commits_and_rebases_unpushed_ones() {
        let (dir, bare, work) = wiki();
        let paths = vault(dir.path());
        let clone = GitWikiClone::for_route(&paths, "wiki", bare.to_str().unwrap(), None).unwrap();
        clone.prepare().unwrap();
        // A commit kept back (push = false), then someone else edits another page.
        clone
            .write("Local.md", b"local\n", &WriteCondition::Create)
            .unwrap();
        assert_eq!(clone.finish("kept", false).unwrap().unpushed, 1);
        std::fs::write(work.join("Remote.md"), "remote\n").unwrap();
        helper(&work, &["add", "--all"]);
        helper(&work, &["commit", "--quiet", "-m", "remote"]);
        helper(&work, &["push", "--quiet", "origin", "main"]);

        clone.prepare().unwrap();
        assert_eq!(clone.read("Remote.md").unwrap().bytes, b"remote\n");
        assert_eq!(clone.read("Local.md").unwrap().bytes, b"local\n");
        assert_eq!(clone.finish("kept", true).unwrap().pushed, 1);
        assert_eq!(remote_file(&work, "Local.md").unwrap(), "local\n");
    }

    #[test]
    fn conflicting_unpushed_commits_stop_the_run_and_are_kept() {
        let (dir, bare, work) = wiki();
        let paths = vault(dir.path());
        let clone = GitWikiClone::for_route(&paths, "wiki", bare.to_str().unwrap(), None).unwrap();
        clone.prepare().unwrap();
        let home = clone.read("Pages/Home.md").unwrap().revision;
        clone
            .write("Pages/Home.md", b"# Ours\n", &WriteCondition::Matches(home))
            .unwrap();
        clone.finish("ours", false).unwrap();
        std::fs::write(work.join("Pages/Home.md"), "# Theirs\n").unwrap();
        helper(&work, &["commit", "--quiet", "-am", "theirs"]);
        helper(&work, &["push", "--quiet", "origin", "main"]);

        let error = clone.prepare().unwrap_err();
        assert_eq!(error.code(), Some("gitwiki_diverged"));
        assert_eq!(clone.read("Pages/Home.md").unwrap().bytes, b"# Ours\n");
        assert!(!clone.root().join(".git/rebase-merge").exists());
    }

    #[test]
    fn pulls_keep_merged_local_edits_on_later_wiki_commits() {
        let (dir, bare, work) = wiki();
        let paths = vault(dir.path());
        let clone = GitWikiClone::for_route(&paths, "wiki", bare.to_str().unwrap(), None).unwrap();
        let commit = |text: &str| {
            std::fs::write(work.join("Pages/Home.md"), text).unwrap();
            helper(&work, &["commit", "--quiet", "-am", "edit"]);
            helper(&work, &["push", "--quiet", "origin", "main"]);
        };
        let pull = || {
            clone.prepare().unwrap();
            crate::silverbullet::pull_space(
                &paths,
                &clone,
                &crate::silverbullet::SpacePullRequest {
                    route: "wiki",
                    space_url: clone.binding(),
                    remote_root: None,
                    local_root: "Wiki",
                    excluded: &[],
                    authority: crate::silverbullet::SpacePullAuthority::Review,
                    missing: crate::silverbullet::SpaceMissingPolicy::Retain,
                    apply_remote_moves: true,
                    conflict_markers: false,
                    link_transforms: false,
                    max_files: 100,
                    max_content_bytes: 1_000_000,
                    dry_run: false,
                },
                &|_| Ok(()),
            )
            .unwrap()
        };
        commit("one\ntwo\nthree\n");
        assert_eq!(pull().created, 1);
        let note = paths.vault_root().join("Wiki/Pages/Home.md");
        std::fs::write(&note, "ONE\ntwo\nthree\n").unwrap();
        for last in ["THREE", "3"] {
            commit(&format!("one\ntwo\n{last}\n"));
            let report = pull();
            assert_eq!((report.merged, report.updated), (1, 0), "{last}");
            assert_eq!(
                std::fs::read_to_string(&note).unwrap(),
                format!("ONE\ntwo\n{last}\n")
            );
        }
    }

    #[test]
    fn a_push_refused_because_the_wiki_moved_is_rebased_and_retried() {
        let (dir, bare, work) = wiki();
        let paths = vault(dir.path());
        let clone = GitWikiClone::for_route(&paths, "wiki", bare.to_str().unwrap(), None).unwrap();
        clone.prepare().unwrap();
        clone
            .write("Ours.md", b"ours\n", &WriteCondition::Create)
            .unwrap();
        // The wiki moves after the clone was prepared.
        std::fs::write(work.join("Theirs.md"), "theirs\n").unwrap();
        helper(&work, &["add", "--all"]);
        helper(&work, &["commit", "--quiet", "-m", "theirs"]);
        helper(&work, &["push", "--quiet", "origin", "main"]);

        assert_eq!(clone.finish("ours", true).unwrap().pushed, 1);
        assert_eq!(remote_file(&work, "Ours.md").unwrap(), "ours\n");
        assert_eq!(remote_file(&work, "Theirs.md").unwrap(), "theirs\n");
    }

    #[test]
    fn new_wikis_start_their_branch_and_links_stay_plain_files() {
        let dir = tempfile::tempdir().unwrap();
        let bare = dir.path().join("empty.git");
        std::fs::create_dir_all(&bare).unwrap();
        helper(&bare, &["init", "--quiet", "--bare", "-b", "trunk"]);
        let paths = vault(dir.path());
        let clone =
            GitWikiClone::for_route(&paths, "wiki", bare.to_str().unwrap(), Some("pages")).unwrap();
        clone.prepare().unwrap();
        assert!(clone.list().unwrap().is_empty());
        clone
            .write("A.md", b"a\n", &WriteCondition::Create)
            .unwrap();
        assert_eq!(clone.finish("first", true).unwrap().pushed, 1);
        assert!(!helper(&bare, &["rev-parse", "refs/heads/pages"]).is_empty());

        // A link committed to the wiki is checked out as a plain file.
        #[cfg(unix)]
        {
            let work = dir.path().join("work");
            helper(
                dir.path(),
                &[
                    "clone",
                    "--quiet",
                    "-b",
                    "pages",
                    bare.to_str().unwrap(),
                    "work",
                ],
            );
            std::os::unix::fs::symlink("/etc/hostname", work.join("Link.md")).unwrap();
            helper(&work, &["add", "--all"]);
            helper(&work, &["commit", "--quiet", "-m", "link"]);
            helper(&work, &["push", "--quiet", "origin", "pages"]);
            clone.prepare().unwrap();
            assert!(!std::fs::symlink_metadata(clone.root().join("Link.md"))
                .unwrap()
                .file_type()
                .is_symlink());
            assert_eq!(clone.read("Link.md").unwrap().bytes, b"/etc/hostname");
        }
    }

    #[test]
    fn hyphenated_wikis_name_pages_as_their_titles() {
        let (dir, bare, work) = wiki();
        std::fs::write(work.join("Getting-Started.md"), "start\n").unwrap();
        std::fs::write(work.join("Two Ways.md"), "spaces\n").unwrap();
        std::fs::write(work.join("Two-Ways.md"), "hyphens\n").unwrap();
        std::fs::write(work.join("logo-dark.png"), [1_u8, 2]).unwrap();
        helper(&work, &["add", "--all"]);
        helper(&work, &["commit", "--quiet", "-m", "pages"]);
        helper(&work, &["push", "--quiet", "origin", "main"]);
        let paths = vault(dir.path());
        let clone = GitWikiClone::for_route(&paths, "wiki", bare.to_str().unwrap(), None)
            .unwrap()
            .with_page_names(GitWikiPageNamesConfig::Hyphenated);
        clone.prepare().unwrap();
        let names = || {
            clone
                .list()
                .unwrap()
                .into_iter()
                .map(|file| file.name)
                .collect::<Vec<_>>()
        };
        // A file named with spaces keeps its name; the hyphenated file
        // beside it, which would take the same title, keeps its own.
        assert_eq!(
            names(),
            [
                "Getting Started.md",
                "Pages/Home.md",
                "Two Ways.md",
                "Two-Ways.md",
                "logo-dark.png"
            ]
        );
        assert_eq!(clone.read("Getting Started.md").unwrap().bytes, b"start\n");
        assert_eq!(clone.read("Two Ways.md").unwrap().bytes, b"spaces\n");
        assert_eq!(clone.read("Two-Ways.md").unwrap().bytes, b"hyphens\n");

        // New notes are written under their wiki names; a name the
        // convention cannot reproduce is remembered.
        clone
            .write("Release Notes.md", b"notes\n", &WriteCondition::Create)
            .unwrap();
        clone
            .write("2026-11-30.md", b"daily\n", &WriteCondition::Create)
            .unwrap();
        assert!(clone.root().join("Release-Notes.md").is_file());
        assert!(clone.root().join("2026-11-30.md").is_file());
        assert!(names().contains(&"Release Notes.md".to_string()));
        assert!(names().contains(&"2026-11-30.md".to_string()));
        assert!(!names().contains(&"2026 11 30.md".to_string()));

        // The same title from both sides is one page: creating it again
        // fails its precondition instead of writing a second file.
        assert!(matches!(
            clone.write("Release-Notes.md", b"again\n", &WriteCondition::Create),
            Err(SpaceError::PreconditionFailed { .. })
        ));

        // Deleting forgets the remembered name; a fresh clone keeps it.
        let daily = clone.read("2026-11-30.md").unwrap();
        clone.delete("2026-11-30.md", &daily.revision).unwrap();
        assert!(!clone.root().join("2026-11-30.md").exists());
        clone
            .write("2026-11-30.md", b"daily\n", &WriteCondition::Create)
            .unwrap();
        clone.finish("pages", true).unwrap();
        std::fs::remove_dir_all(clone.root()).unwrap();
        clone.prepare().unwrap();
        assert!(names().contains(&"2026-11-30.md".to_string()));
        assert_eq!(
            remote_file(&work, "Release-Notes.md").as_deref(),
            Some("notes\n")
        );
    }

    #[test]
    fn verbatim_wikis_keep_file_names() {
        let (dir, bare, _work) = wiki();
        let paths = vault(dir.path());
        let clone = GitWikiClone::for_route(&paths, "wiki", bare.to_str().unwrap(), None).unwrap();
        clone.prepare().unwrap();
        clone
            .write("Release Notes.md", b"notes\n", &WriteCondition::Create)
            .unwrap();
        assert!(clone.root().join("Release Notes.md").is_file());
        assert!(!paths
            .vulcan_dir()
            .join("integrations/gitwiki/wiki.names.json")
            .exists());
    }
}
