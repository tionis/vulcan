//! What the web app's live stream (`docs/specs/web-app.md` §5) reports:
//! vault changes as the index takes them in, a person's hub activity, and
//! the vault's sync state.
//!
//! All are polled, so they work wherever the API does (a daemon or a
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
        self.poll_site(paths, guard, None)
    }

    /// [`Self::poll`] for a reader following `site`: a changed note is
    /// reported only when it was or is one of the site's pages (so notes
    /// leaving the site are seen to go); other files as for [`Self::poll`].
    ///
    /// # Errors
    ///
    /// When the index cannot be read.
    pub fn poll_site(
        &mut self,
        paths: &VaultPaths,
        guard: Option<&dyn PermissionGuard>,
        site: Option<&mut LiveSitePages>,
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
        let mut changes = changes
            .into_iter()
            .filter(|(path, _)| guard.check_read_path(path).is_ok())
            .collect::<Vec<_>>();
        if let Some(site) = site.filter(|_| !changes.is_empty()) {
            let previous = site.refresh(paths);
            changes.retain(|(path, _)| {
                !is_note(path) || previous.contains(*path) || site.pages.contains(*path)
            });
        }
        let paths: Vec<LiveVaultChange> = changes
            .into_iter()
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

fn is_note(path: &str) -> bool {
    std::path::Path::new(path)
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
}

/// The pages of the site a live stream follows, recomputed when the vault
/// changes.
#[derive(Debug)]
pub struct LiveSitePages {
    site: vulcan_core::sites::ResolvedSite,
    guard: vulcan_core::ProfilePermissionGuard,
    pages: std::collections::BTreeSet<String>,
}

impl LiveSitePages {
    /// The pages of `site` for the reader `guard` bounds, as they are now;
    /// `None` for `all`, whose events need no narrowing.
    ///
    /// # Errors
    ///
    /// When the site's selection cannot be evaluated.
    pub fn start(
        paths: &VaultPaths,
        site: vulcan_core::sites::ResolvedSite,
        guard: vulcan_core::ProfilePermissionGuard,
    ) -> Result<Option<Self>, vulcan_core::SelectionError> {
        let filter = guard.read_filter();
        let Some(pages) = vulcan_core::sites::site_pages(paths, &site, Some(&filter))? else {
            return Ok(None);
        };
        Ok(Some(Self { site, guard, pages }))
    }

    /// Recomputes the pages and returns the previous ones. A selection that
    /// fails now keeps the previous pages.
    fn refresh(&mut self, paths: &VaultPaths) -> std::collections::BTreeSet<String> {
        let filter = self.guard.read_filter();
        match vulcan_core::sites::site_pages(paths, &self.site, Some(&filter)) {
            Ok(Some(pages)) => std::mem::replace(&mut self.pages, pages),
            Ok(None) | Err(_) => self.pages.clone(),
        }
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

/// A `sync.status` event's data: the vault's sync state as the app shows
/// it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LiveSyncStatus {
    /// `idle`, `syncing`, `error` or `paused`.
    pub state: &'static str,
    /// The sync engine's own state (`fetching`, `conflicted`, …).
    pub phase: vulcan_sync::SyncState,
    /// What the engine says about it; only for readers with Git access,
    /// since it can name remotes and errors.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl LiveSyncStatus {
    /// The app's view of `status`, with its detail when `detailed`.
    #[must_use]
    pub fn new(status: &vulcan_sync::SyncStatus, detailed: bool) -> Self {
        use vulcan_sync::SyncState;
        let state = match status.state {
            SyncState::Clean => "idle",
            SyncState::Paused => "paused",
            SyncState::Conflicted | SyncState::Offline | SyncState::Error => "error",
            SyncState::Dirty
            | SyncState::CapturePending
            | SyncState::Capturing
            | SyncState::CapturedUnpushed
            | SyncState::Fetching
            | SyncState::Fetched
            | SyncState::Merging
            | SyncState::Pushing
            | SyncState::Applying => "syncing",
        };
        Self {
            state,
            phase: status.state,
            detail: status.detail.clone().filter(|_| detailed),
        }
    }
}

/// Watches one vault's sync state, reporting it when it changes.
#[derive(Debug, Default)]
pub struct SyncWatch {
    last: Option<LiveSyncStatus>,
}

impl SyncWatch {
    /// `current` when it differs from what was last reported, the first
    /// state included. A vault Vulcan does not synchronize (`None`) reports
    /// nothing.
    pub fn poll(&mut self, current: Option<LiveSyncStatus>) -> Option<LiveSyncStatus> {
        let current = current?;
        if self.last.as_ref() == Some(&current) {
            return None;
        }
        self.last = Some(current.clone());
        Some(current)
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
    fn a_site_watch_reports_its_pages_including_notes_that_leave_it() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path();
        fs::create_dir_all(root.join(".vulcan")).unwrap();
        fs::create_dir_all(root.join("wiki")).unwrap();
        fs::write(root.join("wiki/A.md"), "# A\n").unwrap();
        fs::write(root.join("wiki/B.md"), "# B\n").unwrap();
        fs::write(root.join("Other.md"), "# Other\n").unwrap();
        fs::write(
            root.join(".vulcan/config.toml"),
            "[sites.wiki]\nroot = \"wiki\"\n\
             selection = { exclusions = { query = \"from notes where tags contains draft\" } }\n",
        )
        .unwrap();
        let paths = VaultPaths::new(root);
        scan_vault(&paths, ScanMode::Full).unwrap();
        let guard = ProfilePermissionGuard::new(
            &paths,
            vulcan_core::resolve_permission_profile(&paths, None).unwrap(),
        );
        let sites = vulcan_core::load_vault_config(&paths).config.sites;
        let wiki = vulcan_core::sites::resolve_site(&sites, Some("wiki")).unwrap();
        let all = vulcan_core::sites::resolve_site(&sites, None).unwrap();
        assert!(LiveSitePages::start(&paths, all, guard.clone())
            .unwrap()
            .is_none());
        let mut site = LiveSitePages::start(&paths, wiki, guard.clone())
            .unwrap()
            .expect("a named site narrows events");
        let mut watch = VaultWatch::start(&paths).unwrap();

        fs::write(root.join("wiki/A.md"), "# A\n\nChanged.\n").unwrap();
        fs::write(root.join("Other.md"), "# Other\n\nChanged.\n").unwrap();
        // B leaves the site: its change is still reported, so it goes.
        fs::write(root.join("wiki/B.md"), "---\ntags: [draft]\n---\n# B\n").unwrap();
        scan_vault(&paths, ScanMode::Incremental).unwrap();
        let changes = watch
            .poll_site(&paths, Some(&guard), Some(&mut site))
            .unwrap()
            .expect("changes");
        let reported = changes
            .paths
            .iter()
            .map(|change| change.path.as_str())
            .collect::<Vec<_>>();
        assert_eq!(reported, ["wiki/A.md", "wiki/B.md"]);

        // A change to the draft now outside the site, or to a note outside
        // the root, reports nothing.
        fs::write(root.join("wiki/B.md"), "---\ntags: [draft]\n---\n# B2\n").unwrap();
        fs::write(root.join("Other.md"), "# Other\n\nAgain.\n").unwrap();
        scan_vault(&paths, ScanMode::Incremental).unwrap();
        assert_eq!(
            watch
                .poll_site(&paths, Some(&guard), Some(&mut site))
                .unwrap(),
            None
        );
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

    fn status(state: vulcan_sync::SyncState, detail: Option<&str>) -> vulcan_sync::SyncStatus {
        vulcan_sync::SyncStatus {
            state,
            backend: "git".into(),
            vault: "/vault".into(),
            local_revision: None,
            remote_revision: None,
            accepted_revision: None,
            unresolved_conflicts: 0,
            detail: detail.map(str::to_string),
        }
    }

    #[test]
    fn sync_states_read_as_idle_syncing_error_or_paused() {
        use vulcan_sync::SyncState;
        for (state, shown) in [
            (SyncState::Clean, "idle"),
            (SyncState::Fetching, "syncing"),
            (SyncState::CapturePending, "syncing"),
            (SyncState::Pushing, "syncing"),
            (SyncState::Error, "error"),
            (SyncState::Offline, "error"),
            (SyncState::Conflicted, "error"),
            (SyncState::Paused, "paused"),
        ] {
            assert_eq!(LiveSyncStatus::new(&status(state, None), true).state, shown);
        }
        let failed = status(SyncState::Error, Some("push to origin failed"));
        assert_eq!(
            LiveSyncStatus::new(&failed, true).detail.as_deref(),
            Some("push to origin failed")
        );
        assert_eq!(LiveSyncStatus::new(&failed, false).detail, None);
        assert_eq!(
            serde_json::to_value(LiveSyncStatus::new(&failed, false)).unwrap(),
            serde_json::json!({ "state": "error", "phase": "error" })
        );
    }

    #[test]
    fn a_sync_watch_reports_the_first_state_and_then_changes() {
        use vulcan_sync::SyncState;
        let live = |state| Some(LiveSyncStatus::new(&status(state, None), false));
        let mut watch = SyncWatch::default();
        assert_eq!(watch.poll(None), None, "not synchronized: nothing");
        assert_eq!(watch.poll(live(SyncState::Clean)), live(SyncState::Clean));
        assert_eq!(watch.poll(live(SyncState::Clean)), None);
        assert_eq!(
            watch.poll(live(SyncState::Fetching)),
            live(SyncState::Fetching)
        );
        assert_eq!(
            watch.poll(live(SyncState::Pushing)),
            live(SyncState::Pushing)
        );
        assert_eq!(watch.poll(live(SyncState::Clean)), live(SyncState::Clean));
    }
}
