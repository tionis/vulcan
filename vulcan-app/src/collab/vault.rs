//! The host's view of a real vault: [`VaultNoteFile`] writes flushes through
//! the note-write workflow, and [`ProfileAuthority`] decides access from
//! permission profiles re-resolved from configuration on every check.

use super::host::{Access, CollabAuthority, FileStat, FlushRequest, NoteFile, Principal};
use crate::commit::{record_commit_failure, AutoCommitPolicy};
use crate::notes::{apply_note_set_expecting, NoteSetRequest};
use crate::AppError;
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Mutex;
use vulcan_core::git::CommitWriter;
use vulcan_core::paths::secure_read;
use vulcan_core::{
    load_vault_config, parse_document, resolve_permission_profile, PermissionError,
    PermissionGrant, PermissionGuard, ProfilePermissionGuard, VaultPaths, Verbosity,
};

fn missing_as_none<T>(result: std::io::Result<T>) -> std::io::Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// A vault note, written through `notes::apply_note_set_expecting`.
#[derive(Debug, Clone)]
pub struct VaultNoteFile {
    paths: VaultPaths,
    path: String,
}

impl VaultNoteFile {
    /// `path` is the note's resolved path.
    #[must_use]
    pub fn new(paths: &VaultPaths, path: &str) -> Self {
        Self {
            paths: paths.clone(),
            path: path.to_string(),
        }
    }
}

impl NoteFile for VaultNoteFile {
    fn stat(&self) -> std::io::Result<Option<FileStat>> {
        missing_as_none(std::fs::metadata(self.paths.vault_root().join(&self.path))).map(
            |metadata| {
                metadata.map(|metadata| FileStat {
                    len: metadata.len(),
                    modified: metadata.modified().ok(),
                })
            },
        )
    }

    fn read(&self) -> std::io::Result<Option<Vec<u8>>> {
        missing_as_none(secure_read(self.paths.vault_root(), Path::new(&self.path)))
    }

    /// The note-write workflow directly, not the MCP wrapper (which drops
    /// the written content and stringifies error codes): permission check,
    /// hooks and mdbase under the flush's profile, and a compare-and-swap
    /// write. Returns `W`, which mdbase lifecycle rules may have extended.
    fn write(&self, request: &FlushRequest) -> Result<String, AppError> {
        let profile = request.principal.profile.as_deref();
        let selection = resolve_permission_profile(&self.paths, profile)
            .map_err(|error| AppError::operation_with_code("permission_denied", error))?;
        ProfilePermissionGuard::new(&self.paths, selection)
            .check_write_path(&request.path)
            .map_err(|error| AppError::operation_with_code("permission_denied", error))?;
        let report = apply_note_set_expecting(
            &self.paths,
            &NoteSetRequest {
                note: request.path.clone(),
                replacement: request.text.clone().unwrap_or_default(),
                preserve_frontmatter: false,
            },
            Some(&request.expected_hash),
            profile,
            Verbosity::Quiet,
        )?;
        Ok(report.content)
    }

    /// Refreshes the cache, records every contributor in the attribution
    /// ledger (so a batched commit names them), and commits per policy: the
    /// commit-bearing flush is the last-leave one, intermediate flushes pass
    /// `no_commit`.
    fn after_write(&self, request: &FlushRequest) -> Option<String> {
        let changed = vec![request.path.clone()];
        let mut errors = Vec::new();
        if request.text.is_some() {
            if let Err(error) = crate::scan::refresh_cache_for_paths(&self.paths, &changed) {
                errors.push(format!("the index was not refreshed: {error}"));
            }
            let written: BTreeSet<String> = changed.iter().cloned().collect();
            for contributor in request.contributors.iter().rev() {
                crate::write_attribution::record_batched_writes(
                    &self.paths,
                    &written,
                    &Vec::new(),
                    &CommitWriter {
                        profile: contributor.profile.clone(),
                        grant: contributor.grant.clone(),
                    },
                );
            }
        }
        let (result, failure) = record_commit_failure(|| {
            AutoCommitPolicy::for_mutation(&self.paths, !request.commit).commit(
                &self.paths,
                "collab-flush",
                &changed,
                request.principal.profile.as_deref(),
                Verbosity::Quiet,
            )
        });
        if let Err(error) = result {
            errors.push(format!("the commit failed: {error}"));
        } else if let Some(failure) = failure {
            errors.push(format!("the commit failed: {failure}"));
        }
        (!errors.is_empty()).then(|| errors.join("; "))
    }
}

/// A profile's guard that reads the note's tags from the live document
/// instead of the file, so a tag typed in the editor counts before it is
/// flushed (design §8.1, review B9).
struct LiveGuard<'a> {
    inner: ProfilePermissionGuard,
    path: &'a str,
    tags: &'a [String],
}

impl PermissionGuard for LiveGuard<'_> {
    fn profile_name(&self) -> &str {
        self.inner.profile_name()
    }

    fn grant(&self) -> &PermissionGrant {
        self.inner.grant()
    }

    fn has_policy_hook(&self) -> bool {
        self.inner.has_policy_hook()
    }

    fn check_policy_decision(
        &self,
        action: &'static str,
        resource: Option<&str>,
    ) -> Result<(), PermissionError> {
        self.inner.check_policy_decision(action, resource)
    }

    fn path_tags(&self, path: &str) -> Option<Vec<String>> {
        if path == self.path {
            Some(self.tags.to_vec())
        } else {
            self.inner.path_tags(path)
        }
    }
}

/// Access from permission profiles, re-resolved from configuration (not
/// just compared by name) on every check.
pub struct ProfileAuthority {
    paths: VaultPaths,
    /// The tags of the last text looked at, by its hash.
    tags: Mutex<Option<(blake3::Hash, Vec<String>)>>,
}

impl ProfileAuthority {
    #[must_use]
    pub fn new(paths: &VaultPaths) -> Self {
        Self {
            paths: paths.clone(),
            tags: Mutex::new(None),
        }
    }

    fn tags_of(&self, text: &str) -> Vec<String> {
        let hash = blake3::hash(text.as_bytes());
        let mut cache = self
            .tags
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((known, tags)) = cache.as_ref() {
            if *known == hash {
                return tags.clone();
            }
        }
        let config = load_vault_config(&self.paths).config;
        let tags: Vec<String> = parse_document(text, &config)
            .tags
            .into_iter()
            .map(|tag| tag.tag_text)
            .collect();
        *cache = Some((hash, tags.clone()));
        tags
    }
}

impl CollabAuthority for ProfileAuthority {
    fn access(&self, principal: &Principal, path: &str, text: &str) -> Access {
        let Ok(selection) = resolve_permission_profile(&self.paths, principal.profile.as_deref())
        else {
            return Access::Gone;
        };
        let tags = if selection.grant.read.mentions_tags() || selection.grant.write.mentions_tags()
        {
            self.tags_of(text)
        } else {
            Vec::new()
        };
        let guard = LiveGuard {
            inner: ProfilePermissionGuard::new(&self.paths, selection),
            path,
            tags: &tags,
        };
        if guard.check_read_path(path).is_err() {
            Access::None
        } else if guard.check_write_path(path).is_err() {
            Access::Read
        } else {
            Access::Write
        }
    }

    fn depends_on_content(&self, principal: &Principal) -> bool {
        resolve_permission_profile(&self.paths, principal.profile.as_deref()).is_ok_and(
            |selection| {
                selection.grant.read.mentions_tags() || selection.grant.write.mentions_tags()
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::super::host::is_stale;
    use super::*;

    fn vault(config: &str) -> (tempfile::TempDir, VaultPaths) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".vulcan")).unwrap();
        std::fs::write(dir.path().join(".vulcan/config.toml"), config).unwrap();
        let paths = VaultPaths::new(dir.path());
        (dir, paths)
    }

    fn principal(profile: Option<&str>) -> Principal {
        Principal {
            key: "human:alice".into(),
            name: "Alice".into(),
            profile: profile.map(str::to_string),
            grant: None,
        }
    }

    fn request(path: &str, text: &str, expected: &str, profile: Option<&str>) -> FlushRequest {
        FlushRequest {
            path: path.into(),
            text: Some(text.into()),
            expected_hash: expected.into(),
            principal: principal(profile),
            contributors: vec![principal(profile)],
            commit: false,
        }
    }

    #[test]
    fn a_flush_writes_through_the_workflow_and_a_moved_file_is_stale() {
        let (dir, paths) = vault("");
        std::fs::write(dir.path().join("Plan.md"), "one\n").unwrap();
        let file = VaultNoteFile::new(&paths, "Plan.md");
        let stat = file.stat().unwrap().unwrap();
        assert_eq!(stat.len, 4);
        let base = super::super::doc::file_hash(b"one\n");
        let written = file
            .write(&request("Plan.md", "one\ntwo\n", &base, None))
            .unwrap();
        assert_eq!(written, "one\ntwo\n");
        assert_eq!(file.read().unwrap().unwrap(), b"one\ntwo\n");
        // The base no longer matches: stale, and the file is untouched.
        let error = file
            .write(&request("Plan.md", "lost\n", &base, None))
            .unwrap_err();
        assert!(is_stale(&error), "{error:?}");
        assert_eq!(file.read().unwrap().unwrap(), b"one\ntwo\n");
        assert_eq!(
            file.after_write(&request("Plan.md", "x", &base, None)),
            None
        );
        std::fs::remove_file(dir.path().join("Plan.md")).unwrap();
        assert_eq!(file.stat().unwrap(), None);
        assert_eq!(file.read().unwrap(), None);
    }

    #[test]
    fn a_profile_that_may_not_write_refuses_the_flush() {
        let (dir, paths) = vault(concat!(
            "[permissions.profiles.reader]\n",
            "read = \"all\"\n",
            "write = \"none\"\n",
        ));
        std::fs::write(dir.path().join("Plan.md"), "one\n").unwrap();
        let file = VaultNoteFile::new(&paths, "Plan.md");
        let base = super::super::doc::file_hash(b"one\n");
        let error = file
            .write(&request("Plan.md", "two\n", &base, Some("reader")))
            .unwrap_err();
        assert!(!is_stale(&error));
        assert_eq!(error.code(), Some("permission_denied"));
        assert_eq!(file.read().unwrap().unwrap(), b"one\n");
    }

    #[test]
    fn tag_rules_read_the_live_text_and_profiles_are_re_resolved() {
        let (dir, paths) = vault(concat!(
            "[permissions.profiles.guest]\n",
            "read = { allow = [\"**\"], deny = [\"tag:private\"] }\n",
            "write = { allow = [\"**\"], deny = [\"tag:private\"] }\n",
            "[permissions.profiles.plain]\n",
            "read = \"all\"\n",
            "write = \"none\"\n",
        ));
        std::fs::write(dir.path().join("Plan.md"), "open\n").unwrap();
        let authority = ProfileAuthority::new(&paths);
        let guest = principal(Some("guest"));
        assert!(authority.depends_on_content(&guest));
        assert!(!authority.depends_on_content(&principal(Some("plain"))));
        assert_eq!(authority.access(&guest, "Plan.md", "open\n"), Access::Write);
        // The tag exists only in the live document, not in the file.
        assert_eq!(
            authority.access(&guest, "Plan.md", "---\ntags: [private]\n---\nopen\n"),
            Access::None
        );
        assert_eq!(
            authority.access(&guest, "Plan.md", "open #private\n"),
            Access::None
        );
        assert_eq!(
            authority.access(&principal(Some("plain")), "Plan.md", "open\n"),
            Access::Read
        );
        // An edited rule is noticed on the next check.
        std::fs::write(
            dir.path().join(".vulcan/config.toml"),
            "[permissions.profiles.guest]\nread = \"all\"\nwrite = \"none\"\n",
        )
        .unwrap();
        assert_eq!(authority.access(&guest, "Plan.md", "open\n"), Access::Read);
        assert_eq!(
            authority.access(&principal(Some("nobody")), "Plan.md", "open\n"),
            Access::Gone
        );
    }
}
