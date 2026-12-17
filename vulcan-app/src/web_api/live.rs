//! What the web app's live stream (`docs/specs/web-app.md` §5) reports:
//! vault changes as the index takes them in, and a person's hub activity.
//!
//! Both are polled, so they work wherever the API does (a daemon or a
//! standalone listener) and need no producer to cooperate. The vault side
//! compares a cheap fingerprint of the index each time and diffs the
//! document list only when it moved; the hub side follows the person's push
//! feed by stream position.

use std::collections::BTreeMap;

use serde::Serialize;
use vulcan_core::{PermissionGuard, VaultPaths};

use crate::hub::{FeedEvent, Hub, HubCaller, HubError};

/// One changed path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LiveVaultChange {
    pub path: String,
    /// `added`, `modified` or `deleted`.
    pub change: &'static str,
}

/// A `vault.changed` event's data.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LiveVaultChanges {
    pub paths: Vec<LiveVaultChange>,
    /// Counts the changes this watch reported.
    pub generation: u64,
}

/// Watches one vault's index for changed documents.
#[derive(Debug, Default)]
pub struct VaultWatch {
    /// Every indexed document's path and content hash; `None` before the
    /// first poll.
    documents: Option<BTreeMap<String, Vec<u8>>>,
    generation: u64,
}

impl VaultWatch {
    /// A watch starting from the index as it is now.
    ///
    /// # Errors
    ///
    /// When the index cannot be read.
    pub fn start(paths: &VaultPaths) -> Result<Self, rusqlite::Error> {
        let mut watch = Self::default();
        watch.poll(paths, None)?;
        Ok(watch)
    }

    /// The documents that changed since the last poll and that `guard` may
    /// read; `None` when nothing it may read changed. Without a guard, or on
    /// the first poll, the snapshot is refreshed and nothing is reported.
    ///
    /// # Errors
    ///
    /// When the index cannot be read.
    pub fn poll(
        &mut self,
        paths: &VaultPaths,
        guard: Option<&dyn PermissionGuard>,
    ) -> Result<Option<LiveVaultChanges>, rusqlite::Error> {
        if !paths.cache_db().exists() {
            return Ok(None);
        }
        // The index has no change marker that survives second-resolution
        // timestamps and same-size edits, so every poll compares hashes:
        // a few milliseconds even for a large vault.
        let connection = vulcan_core::open_cache_connection(paths)?;
        let mut statement = connection.prepare("SELECT path, content_hash FROM documents")?;
        let documents = statement
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, Vec<u8>>(1)?))
            })?
            .collect::<Result<BTreeMap<_, _>, _>>()?;
        let Some(previous) = self.documents.replace(documents) else {
            return Ok(None);
        };
        let Some(guard) = guard else {
            return Ok(None);
        };
        let current = self.documents.as_ref().expect("just stored");
        let mut changes = Vec::new();
        for (path, hash) in current {
            match previous.get(path) {
                None => changes.push((path, "added")),
                Some(before) if before != hash => changes.push((path, "modified")),
                Some(_) => {}
            }
        }
        for path in previous.keys() {
            if !current.contains_key(path) {
                changes.push((path, "deleted"));
            }
        }
        let paths: Vec<LiveVaultChange> = changes
            .into_iter()
            .filter(|(path, _)| guard.check_read_path(path).is_ok())
            .map(|(path, change)| LiveVaultChange {
                path: path.clone(),
                change,
            })
            .collect();
        if paths.is_empty() {
            return Ok(None);
        }
        self.generation += 1;
        let mut paths = paths;
        paths.sort_by(|left, right| left.path.cmp(&right.path));
        Ok(Some(LiveVaultChanges {
            paths,
            generation: self.generation,
        }))
    }
}

/// What a person's hub did since the last poll.
#[derive(Debug, Default, PartialEq)]
pub struct LiveHubUpdate {
    pub events: Vec<FeedEvent>,
    /// The unread count, when it changed (always on the first poll).
    pub unread: Option<u64>,
}

/// Follows one person's hub feed.
#[derive(Debug)]
pub struct HubWatch {
    caller: HubCaller,
    after: Option<u64>,
    unread: Option<u64>,
}

impl HubWatch {
    /// Follows the feed of `caller` (a person, from
    /// [`HubCaller::for_person`]), after the stream position `after`, or
    /// from the current end when `None`.
    #[must_use]
    pub fn new(caller: HubCaller, after: Option<u64>) -> Self {
        Self {
            caller,
            after,
            unread: None,
        }
    }

    /// The feed's events since the last poll, and the unread count when it
    /// changed. A vault without a hub reports nothing.
    ///
    /// # Errors
    ///
    /// When the hub cannot be read.
    pub fn poll(&mut self, paths: &VaultPaths) -> Result<LiveHubUpdate, HubError> {
        let config = vulcan_core::load_vault_config(paths).config.hub;
        if !config.enabled {
            return Ok(LiveHubUpdate::default());
        }
        let hub = Hub::open(paths, &config)?;
        let now = jiff::Timestamp::now();
        let mut update = LiveHubUpdate::default();
        loop {
            let page = hub.feed(&self.caller, self.after.unwrap_or(u64::MAX), 100, now)?;
            if self.after.is_none() {
                // Start at the end: only what happens from now on.
                self.after = Some(page.tail);
                break;
            }
            self.after = Some(page.next);
            update.events.extend(page.events);
            if !page.has_more {
                break;
            }
        }
        let unread = hub.unread(&self.caller, now)?;
        if self.unread != Some(unread) {
            self.unread = Some(unread);
            update.unread = Some(unread);
        }
        Ok(update)
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use vulcan_core::{scan_vault, ProfilePermissionGuard, ScanMode};

    use super::*;

    #[test]
    fn a_watch_reports_what_changed_in_the_index_and_only_what_may_be_read() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path();
        fs::create_dir_all(root.join(".vulcan")).unwrap();
        fs::create_dir_all(root.join("Public")).unwrap();
        fs::create_dir_all(root.join("Private")).unwrap();
        fs::write(root.join("Public/A.md"), "# A\n").unwrap();
        fs::write(root.join("Public/Gone.md"), "# Gone\n").unwrap();
        fs::write(root.join("Private/S.md"), "# S\n").unwrap();
        fs::write(
            root.join(".vulcan/config.toml"),
            "[permissions.profiles.public]\nread = { allow = [\"folder:Public/**\"] }\n",
        )
        .unwrap();
        let paths = VaultPaths::new(root);
        scan_vault(&paths, ScanMode::Full).unwrap();
        let guard = ProfilePermissionGuard::new(
            &paths,
            vulcan_core::resolve_permission_profile(&paths, Some("public")).unwrap(),
        );
        let mut watch = VaultWatch::start(&paths).unwrap();
        assert_eq!(watch.poll(&paths, Some(&guard)).unwrap(), None);

        fs::write(root.join("Public/A.md"), "# A\n\nChanged.\n").unwrap();
        fs::write(root.join("Public/B.md"), "# B\n").unwrap();
        fs::remove_file(root.join("Public/Gone.md")).unwrap();
        fs::write(root.join("Private/S.md"), "# S\n\nSecret change.\n").unwrap();
        scan_vault(&paths, ScanMode::Incremental).unwrap();
        let changes = watch.poll(&paths, Some(&guard)).unwrap().expect("changes");
        assert_eq!(
            changes.paths,
            [
                LiveVaultChange {
                    path: "Public/A.md".into(),
                    change: "modified"
                },
                LiveVaultChange {
                    path: "Public/B.md".into(),
                    change: "added"
                },
                LiveVaultChange {
                    path: "Public/Gone.md".into(),
                    change: "deleted"
                },
            ]
        );
        assert_eq!(changes.generation, 1);
        assert_eq!(watch.poll(&paths, Some(&guard)).unwrap(), None);

        // A change only to what the reader cannot see reports nothing.
        fs::write(root.join("Private/S.md"), "# S\n\nAgain.\n").unwrap();
        scan_vault(&paths, ScanMode::Incremental).unwrap();
        assert_eq!(watch.poll(&paths, Some(&guard)).unwrap(), None);
    }

    #[test]
    fn a_hub_watch_starts_at_the_end_and_reports_new_posts_and_unread() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path();
        fs::create_dir_all(root.join(".vulcan")).unwrap();
        fs::write(
            root.join(".vulcan/config.toml"),
            "[hub]\nenabled = true\n\n[hub.topics.general]\ndescription = \"All.\"\n\n\
             [hub.humans.eric]\n\n[hub.humans.ana]\n\n[hub.roles]\nowner = [\"human:eric\"]\n",
        )
        .unwrap();
        let paths = VaultPaths::new(root);
        let config = vulcan_core::load_vault_config(&paths).config.hub;
        let ana = HubCaller::human("ana");
        let post = |body: &str| {
            let hub = Hub::open(&paths, &config).unwrap();
            hub.post(
                &ana,
                &crate::hub::PostRequest {
                    to: Some("@owner".parse().unwrap()),
                    body: body.into(),
                    ..crate::hub::PostRequest::default()
                },
                jiff::Timestamp::now(),
            )
            .unwrap();
        };
        post("before");
        let mut watch = HubWatch::new(HubCaller::human_via("eric", "web"), None);
        let first = watch.poll(&paths).unwrap();
        assert!(first.events.is_empty(), "{first:?}");
        let unread = first.unread.expect("the first poll reports the count");
        assert_eq!(watch.poll(&paths).unwrap(), LiveHubUpdate::default());

        post("after");
        let update = watch.poll(&paths).unwrap();
        assert_eq!(update.events.len(), 1, "{update:?}");
        assert_eq!(update.events[0].kind, "post.created");
        assert!(update.events[0].data.to_string().contains("after"));
        assert_eq!(update.unread, Some(unread + 1));
    }
}
