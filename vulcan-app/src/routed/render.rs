//! Rendering in long-lived hosts: the `DataviewJS` page universe a host
//! keeps per reader scope while the cache is unchanged.
//!
//! A `DataviewJS` block reads its page universe (every readable note's
//! stored fields, with file objects hydrated on demand). Loading it is most
//! of a dashboard's cost, and a one-shot render pays it every time. A host
//! such as the daemon keeps one per permission profile in
//! [`RetainedJsUniverses`], reused while the cache's store clock
//! (`NoteStoreSnapshot::state_key`) and the effective vault configuration
//! are unchanged: any cache write, by this host or another process,
//! advances the clock, so the next render loads a fresh universe and a
//! render never sees an older cache state than a direct one would.
//!
//! [`RenderCache`] goes further and keeps whole rendered notes. A render
//! records what it read besides the cache ([`vulcan_core::render_inputs`]);
//! one that read the time of day, randomness, the network, or host
//! commands is never kept, and a kept one is returned only while the store
//! clock, configuration, permission profile, request, time zone, and every
//! file it read are unchanged, and, when it read today's date, on the same
//! local day.

use std::collections::HashMap;
use std::sync::Mutex;

use vulcan_core::render_inputs::{capture, local_days, ClockRead, RenderInputs};

use crate::notes::NoteGetReport;

use vulcan_core::note_session::NoteStoreSession;
use vulcan_core::{
    load_vault_config, resolve_permission_profile, DataviewJsUniverse, PermissionGuard,
    ProfilePermissionGuard, ResolvedPermissionProfile, VaultConfig, VaultPaths,
};

/// One scope's universe and what it was loaded under.
struct Retained {
    /// The cache state (`NoteStoreSnapshot::state_key`) read before the
    /// universe could load, so a write racing the load only causes an extra
    /// reload, never a stale universe under a newer key.
    state: (String, i64),
    /// The effective configuration, which defines permission profiles and
    /// how notes are read.
    config: VaultConfig,
    /// The profile as `DataviewJS` resolves it, so a changed definition
    /// under the same name is a different scope.
    profile: Option<ResolvedPermissionProfile>,
    universe: DataviewJsUniverse,
}

/// A host's `DataviewJS` universes, one per permission profile name.
#[derive(Default)]
pub struct RetainedJsUniverses {
    slots: Mutex<HashMap<Option<String>, Retained>>,
}

impl RetainedJsUniverses {
    /// The universe for renders whose `DataviewJS` runs under
    /// `permission_profile` (the name a render hands to `DataviewJS`), or
    /// `None` when none may be kept: the session has no snapshot, or the
    /// profile has a policy hook, whose decisions can change without the
    /// cache changing. Pass the result to
    /// [`crate::notes::read_note_with_universe`].
    pub fn universe(
        &self,
        session: &NoteStoreSession,
        paths: &VaultPaths,
        permission_profile: Option<&str>,
    ) -> Option<DataviewJsUniverse> {
        let state = session.snapshot()?.state_key();
        let config = load_vault_config(paths).config;
        let profile = match permission_profile {
            Some(name) => {
                let selection = resolve_permission_profile(paths, Some(name)).ok()?;
                if ProfilePermissionGuard::new(paths, selection.clone()).has_policy_hook() {
                    return None;
                }
                Some(selection)
            }
            None => None,
        };
        let mut slots = self
            .slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let key = permission_profile.map(ToOwned::to_owned);
        if let Some(retained) = slots.get(&key).filter(|retained| {
            retained.state == state && retained.config == config && retained.profile == profile
        }) {
            return Some(retained.universe.clone());
        }
        // Loaded lazily by the first render that runs a script.
        let universe = DataviewJsUniverse::new();
        slots.insert(
            key,
            Retained {
                state,
                config,
                profile,
                universe: universe.clone(),
            },
        );
        Some(universe)
    }
}

/// How many rendered notes a [`RenderCache`] keeps, least recently used
/// first out: enough for every dashboard a person keeps open.
const RENDER_CACHE_CAPACITY: usize = 128;

/// Everything outside a render's recorded inputs that its output follows
/// from.
#[derive(Clone, PartialEq)]
struct RenderScope {
    state: (String, i64),
    config: VaultConfig,
    profile: Option<ResolvedPermissionProfile>,
    /// `TZ` and `VULCAN_FIXED_NOW`, which set the zone and clock.
    environment: [Option<String>; 2],
    /// `.obsidian/bookmarks.json`'s size and modification time: bookmarks
    /// are read with the note index, not recorded per render.
    bookmarks: Option<(u64, std::time::SystemTime)>,
}

struct CachedRender<T> {
    scope: RenderScope,
    inputs: RenderInputs,
    /// The local days ([`local_days`]) when the render began.
    days: [i64; 2],
    report: T,
    used: u64,
}

/// Rendered notes a long-lived host reuses while nothing they read has
/// changed (see the module documentation): `note_get` reports, or what
/// another render path produces, such as an editor's evaluated regions.
pub struct RenderCache<T = NoteGetReport> {
    entries: Mutex<RenderEntries<T>>,
}

impl<T> Default for RenderCache<T> {
    fn default() -> Self {
        Self {
            entries: Mutex::new(RenderEntries {
                by_request: HashMap::new(),
                clock: 0,
            }),
        }
    }
}

struct RenderEntries<T> {
    by_request: HashMap<(String, String), CachedRender<T>>,
    clock: u64,
}

impl<T: Clone> RenderCache<T> {
    /// The kept render of `request` (a description of everything the
    /// request asks for) under `guard`, or the result of `render`, kept
    /// when it may be. Profiles with a policy hook, whose decisions can
    /// change without the cache changing, are never cached.
    pub fn render<E>(
        &self,
        session: &NoteStoreSession,
        paths: &VaultPaths,
        guard: &ProfilePermissionGuard,
        request: String,
        render: impl FnOnce() -> Result<T, E>,
    ) -> Result<T, E> {
        self.render_under(session, paths, Some(guard), request, render)
    }

    /// [`Self::render`] for a render under `guard`, or under no permission
    /// profile at all.
    pub fn render_under<E>(
        &self,
        session: &NoteStoreSession,
        paths: &VaultPaths,
        guard: Option<&ProfilePermissionGuard>,
        request: String,
        render: impl FnOnce() -> Result<T, E>,
    ) -> Result<T, E> {
        let Some(scope) = render_scope(session, paths, guard) else {
            return render();
        };
        // No profile name is empty, so it never shares an entry with one.
        let key = (
            guard.map_or_else(String::new, |guard| guard.profile_name().to_owned()),
            request,
        );
        let days = local_days(&scope.config);
        if let Some(report) = self.lookup(&key, &scope, days, paths) {
            return Ok(report);
        }
        let (result, inputs) = capture(render);
        let report = result?;
        if inputs.reusable() {
            let mut entries = self.lock();
            entries.clock += 1;
            let used = entries.clock;
            if entries.by_request.len() >= RENDER_CACHE_CAPACITY
                && !entries.by_request.contains_key(&key)
            {
                if let Some(oldest) = entries
                    .by_request
                    .iter()
                    .min_by_key(|(_, cached)| cached.used)
                    .map(|(key, _)| key.clone())
                {
                    entries.by_request.remove(&oldest);
                }
            }
            entries.by_request.insert(
                key,
                CachedRender {
                    scope,
                    inputs,
                    days,
                    report: report.clone(),
                    used,
                },
            );
        }
        Ok(report)
    }

    /// How many rendered notes are kept.
    #[must_use]
    pub fn len(&self) -> usize {
        self.lock().by_request.len()
    }

    /// Whether no rendered note is kept.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The kept report for `key`, if it is still what a render would give.
    fn lookup(
        &self,
        key: &(String, String),
        scope: &RenderScope,
        days: [i64; 2],
        paths: &VaultPaths,
    ) -> Option<T> {
        let (inputs, report) = {
            let mut entries = self.lock();
            entries.clock += 1;
            let used = entries.clock;
            let cached = entries.by_request.get_mut(key)?;
            let fresh = cached.scope == *scope
                && (cached.inputs.clock != Some(ClockRead::Date) || cached.days == days);
            if !fresh {
                entries.by_request.remove(key);
                return None;
            }
            cached.used = used;
            (cached.inputs.clone(), cached.report.clone())
        };
        // Files are re-read outside the lock, so other requests don't wait.
        if inputs
            .dependencies()
            .all(|dependency| dependency.is_current(paths.vault_root()))
        {
            Some(report)
        } else {
            self.lock().by_request.remove(key);
            None
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, RenderEntries<T>> {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl<T: Clone> std::fmt::Debug for RenderCache<T> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RenderCache")
            .field("entries", &self.len())
            .finish()
    }
}

/// The scope a render under `guard` runs in, or `None` when its renders may
/// not be kept: no store snapshot, or a profile with a policy hook.
fn render_scope(
    session: &NoteStoreSession,
    paths: &VaultPaths,
    guard: Option<&ProfilePermissionGuard>,
) -> Option<RenderScope> {
    if guard.is_some_and(ProfilePermissionGuard::has_policy_hook) {
        return None;
    }
    let state = session.snapshot()?.state_key();
    let profile =
        guard.and_then(|guard| resolve_permission_profile(paths, Some(guard.profile_name())).ok());
    let bookmarks = std::fs::metadata(paths.vault_root().join(".obsidian/bookmarks.json"))
        .ok()
        .and_then(|metadata| Some((metadata.len(), metadata.modified().ok()?)));
    Some(RenderScope {
        state,
        config: load_vault_config(paths).config,
        profile,
        environment: ["TZ", "VULCAN_FIXED_NOW"].map(|name| std::env::var(name).ok()),
        bookmarks,
    })
}

/// What a long-lived host without other retained state keeps for
/// rendering one vault: a note-store session for the store clock, the
/// universes it keys, and rendered notes. An MCP server shares one between
/// its sessions.
pub struct RetainedRenders {
    paths: VaultPaths,
    session: NoteStoreSession,
    universes: RetainedJsUniverses,
    cache: RenderCache,
    /// The web app's universes and site pages, for every vault this host
    /// serves.
    sites: crate::web_api::sites::SiteCache,
}

impl RetainedRenders {
    #[must_use]
    pub fn new(paths: &VaultPaths) -> Self {
        Self {
            paths: paths.clone(),
            session: NoteStoreSession::new(paths.clone()),
            universes: RetainedJsUniverses::default(),
            cache: RenderCache::default(),
            sites: crate::web_api::sites::SiteCache::default(),
        }
    }

    /// The web app's universes and site pages, kept per vault, so every
    /// vault of a named remote shares them.
    #[must_use]
    pub fn site_cache(&self) -> &crate::web_api::sites::SiteCache {
        &self.sites
    }

    /// The rendered-note cache and the session whose clock keys it, for
    /// renders of `paths`; `None` for any tree but this vault's.
    #[must_use]
    pub fn render_cache(&self, paths: &VaultPaths) -> Option<(&RenderCache, &NoteStoreSession)> {
        (paths == &self.paths).then_some((&self.cache, &self.session))
    }

    /// The universe a render of `paths` under `guard` shares, as
    /// [`RetainedJsUniverses::universe`] decides. `None` for any tree but
    /// this vault's, such as a changeset's worktree.
    #[must_use]
    pub fn js_universe(
        &self,
        paths: &VaultPaths,
        guard: &ProfilePermissionGuard,
    ) -> Option<DataviewJsUniverse> {
        if paths != &self.paths {
            return None;
        }
        self.universes
            .universe(&self.session, &self.paths, Some(guard.profile_name()))
    }
}

impl std::fmt::Debug for RetainedRenders {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RetainedRenders")
            .field("paths", &self.paths)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notes::{read_note, read_note_with_universe, NoteGetOptions, NoteReadMode};
    use vulcan_core::{scan_vault, DataviewJsRenderPolicy, ScanMode};

    const DASHBOARD: &str = "# Dashboard\n\n```dataviewjs\n\
        dv.list(dv.pages('\"Notes\"').sort((page) => page.file.name)\n  \
        .map((page) => `${page.file.name}: ${page.file.tags.join(\" \")} ${page.status ?? \"\"}`))\n\
        ```\n\n```dataview\nTABLE status, length(file.tasks) AS Tasks FROM \"Notes\"\n```\n\n\
        ```tasks\nnot done\n```\n";

    fn vault() -> (tempfile::TempDir, VaultPaths) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("vault");
        std::fs::create_dir_all(root.join("Notes")).unwrap();
        std::fs::create_dir_all(root.join(".vulcan")).unwrap();
        std::fs::write(root.join("Dashboard.md"), DASHBOARD).unwrap();
        std::fs::write(
            root.join("Notes/Alpha.md"),
            "---\nstatus: open\n---\n#work\n- [ ] Ship alpha\n",
        )
        .unwrap();
        std::fs::write(root.join("Notes/Beta.md"), "#home\n").unwrap();
        let paths = VaultPaths::new(&root);
        scan_vault(&paths, ScanMode::Full).unwrap();
        (temp, paths)
    }

    fn options(guard: &ProfilePermissionGuard, mode: NoteReadMode) -> NoteGetOptions<'_> {
        NoteGetOptions {
            note: "Dashboard.md",
            mode,
            section_id: None,
            heading: None,
            block_ref: None,
            lines: None,
            match_pattern: None,
            context: 0,
            no_frontmatter: false,
            raw: false,
            evaluate: true,
            dataview_js: DataviewJsRenderPolicy::Static,
            guard: Some(guard),
        }
    }

    /// Renders through a retained universe answer as direct renders do,
    /// across repeated requests, a note edit, a configuration change, and
    /// per profile, and reuse the loaded universe only while nothing
    /// changed.
    #[test]
    fn retained_universes_render_like_direct_renders_until_the_cache_changes() {
        let (_temp, paths) = vault();
        let session = NoteStoreSession::new(paths.clone());
        let retained = RetainedJsUniverses::default();
        let guard =
            ProfilePermissionGuard::new(&paths, resolve_permission_profile(&paths, None).unwrap());
        let profile = Some(guard.profile_name());
        let render = |mode| {
            let universe = retained.universe(&session, &paths, profile).unwrap();
            let report = read_note_with_universe(
                &paths,
                options(&guard, mode),
                Some(universe.clone()),
                Some(&session),
            )
            .unwrap();
            let direct = read_note(&paths, options(&guard, mode)).unwrap();
            assert_eq!(report.content, direct.content);
            assert!(universe.is_loaded(), "the render did not use the universe");
            (report.content, universe)
        };

        let (first, universe) = render(NoteReadMode::Markdown);
        assert!(first.contains("Alpha: #work open"), "{first}");
        assert!(first.contains("- [ ] Ship alpha"), "{first}");
        let (again, reused) = render(NoteReadMode::Html);
        assert!(
            again.contains("Alpha: <span class=\"tag\">#work</span> open"),
            "{again}"
        );
        assert!(reused.same(&universe), "an unchanged cache reloaded");

        std::fs::write(
            paths.vault_root().join("Notes/Alpha.md"),
            "---\nstatus: done\n---\n#work #urgent\n- [ ] Ship alpha later\n- [x] Planned\n",
        )
        .unwrap();
        scan_vault(&paths, ScanMode::Incremental).unwrap();
        let (edited, after_edit) = render(NoteReadMode::Markdown);
        assert!(edited.contains("Alpha: #work #urgent done"), "{edited}");
        assert!(edited.contains("- [ ] Ship alpha later"), "{edited}");
        assert!(!edited.contains("- [x] Planned"), "{edited}");
        assert!(
            !after_edit.same(&universe),
            "a changed cache kept the universe"
        );

        // A profile this scope does not use leaves its universe alone.
        let notes_profile = |folder: &str| {
            format!("[permissions.profiles.notes]\nread = {{ allow = [\"folder:{folder}/**\"] }}\n")
        };
        std::fs::write(paths.config_file(), notes_profile("Notes")).unwrap();
        let (_, unrelated) = render(NoteReadMode::Markdown);
        assert!(unrelated.same(&after_edit), "an unrelated profile reloaded");

        std::fs::write(
            paths.config_file(),
            format!(
                "{}[dataview]\ndisplay_result_count = false\n",
                notes_profile("Notes")
            ),
        )
        .unwrap();
        let (_, after_config) = render(NoteReadMode::Markdown);
        assert!(
            !after_config.same(&after_edit),
            "a changed configuration kept the universe"
        );

        let other = retained.universe(&session, &paths, Some("notes")).unwrap();
        assert!(!other.same(&after_config));
        assert!(retained
            .universe(&session, &paths, Some("notes"))
            .unwrap()
            .same(&other));
        let (_, still) = render(NoteReadMode::Markdown);
        assert!(
            still.same(&after_config),
            "another profile replaced this one's universe"
        );

        // Redefining a profile under the same name is another scope.
        std::fs::write(
            paths.config_file(),
            format!(
                "{}[dataview]\ndisplay_result_count = false\n",
                notes_profile("Elsewhere")
            ),
        )
        .unwrap();
        let redefined = retained.universe(&session, &paths, Some("notes")).unwrap();
        assert!(
            !redefined.same(&other),
            "a redefined profile kept its universe"
        );
    }

    /// MCP `note_get` renders through a host's retained renders as it does
    /// without them, reusing the universe across calls until the cache
    /// changes, and never for another tree such as a changeset's worktree.
    #[test]
    fn mcp_note_get_shares_the_hosts_retained_universe() {
        use crate::mcp_authority::{McpAuthority, McpCallHost, McpClientAttribution};

        let (_temp, paths) = vault();
        let authority = McpAuthority::new(&paths, None).unwrap();
        let renders = RetainedRenders::new(&paths);
        let client = McpClientAttribution::default();
        let arguments = serde_json::json!({
            "note": "Dashboard.md",
            "evaluate": true,
            "dataview_js": "static",
        });
        let arguments = arguments.as_object().unwrap();
        let call = |renders: Option<&RetainedRenders>| {
            let host = McpCallHost {
                renders,
                ..McpCallHost::default()
            };
            let result = authority
                .call_tool_with(&client, &host, "note_get", arguments)
                .unwrap();
            result["structuredContent"]["content"]
                .as_str()
                .unwrap_or_else(|| panic!("no content in {result}"))
                .to_string()
        };
        let universe = || renders.js_universe(&paths, authority.guard()).unwrap();

        let first = call(Some(&renders));
        assert!(first.contains("Alpha: #work open"), "{first}");
        assert_eq!(first, call(None));
        let loaded = universe();
        assert!(loaded.is_loaded(), "note_get did not use the universe");
        assert_eq!(call(Some(&renders)), first);
        assert!(universe().same(&loaded), "an unchanged cache reloaded");

        std::fs::write(
            paths.vault_root().join("Notes/Alpha.md"),
            "---\nstatus: done\n---\n#work\n",
        )
        .unwrap();
        scan_vault(&paths, ScanMode::Incremental).unwrap();
        let edited = call(Some(&renders));
        assert!(edited.contains("Alpha: #work done"), "{edited}");
        assert_eq!(edited, call(None));
        assert!(
            !universe().same(&loaded),
            "a changed cache kept the universe"
        );

        let (_other_temp, other) = vault();
        assert!(renders.js_universe(&other, authority.guard()).is_none());
    }

    /// Profiles with a policy hook, and sessions without a snapshot, get no
    /// retained universe.
    #[test]
    fn policy_hooks_and_missing_caches_are_not_retained() {
        let (_temp, paths) = vault();
        std::fs::write(
            paths.config_file(),
            "[permissions.profiles.hooked]\nread = \"all\"\npolicy_hook = \"/bin/true\"\n",
        )
        .unwrap();
        let session = NoteStoreSession::new(paths.clone());
        let retained = RetainedJsUniverses::default();
        assert!(retained
            .universe(&session, &paths, Some("hooked"))
            .is_none());
        assert!(retained.universe(&session, &paths, None).is_some());

        let empty = tempfile::tempdir().unwrap();
        let unscanned = VaultPaths::new(empty.path());
        let session = NoteStoreSession::new(unscanned.clone());
        assert!(retained.universe(&session, &unscanned, None).is_none());
    }

    /// A kept render is returned while nothing it read changed, and
    /// rendered again after a cache write, an edit to the note or a file it
    /// embeds; renders that read the time of day are never kept.
    #[test]
    fn rendered_notes_are_reused_until_something_they_read_changes() {
        let (_temp, paths) = vault();
        let root = paths.vault_root().to_path_buf();
        std::fs::write(root.join("Embedded.md"), "Embedded text\n").unwrap();
        std::fs::write(
            root.join("Today.md"),
            "```dataview\nTABLE WITHOUT ID date(today) FROM \"Notes\"\n```\n\n![[Embedded]]\n",
        )
        .unwrap();
        std::fs::write(
            root.join("Clock.md"),
            "```dataviewjs\ndv.paragraph(Date.now() > 0)\n```\n",
        )
        .unwrap();
        scan_vault(&paths, ScanMode::Incremental).unwrap();
        let session = NoteStoreSession::new(paths.clone());
        let cache = RenderCache::default();
        let guard =
            ProfilePermissionGuard::new(&paths, resolve_permission_profile(&paths, None).unwrap());
        let renders = std::cell::Cell::new(0);
        let render = |note: &str| {
            cache
                .render(&session, &paths, &guard, note.to_string(), || {
                    renders.set(renders.get() + 1);
                    read_note(
                        &paths,
                        NoteGetOptions {
                            note,
                            ..options(&guard, NoteReadMode::Markdown)
                        },
                    )
                })
                .unwrap()
        };
        let rendered_again = |note: &str| {
            let before = renders.get();
            let report = render(note);
            (report, renders.get() > before)
        };

        let (first, rendered) = rendered_again("Dashboard.md");
        assert!(rendered);
        assert!(
            first.content.contains("Alpha: #work open"),
            "{}",
            first.content
        );
        let (second, rendered) = rendered_again("Dashboard.md");
        assert!(!rendered, "an unchanged dashboard is reused");
        assert_eq!(second, first);

        std::fs::write(
            root.join("Notes/Beta.md"),
            "---\nstatus: done\n---\n#home\n",
        )
        .unwrap();
        scan_vault(&paths, ScanMode::Incremental).unwrap();
        let (changed, rendered) = rendered_again("Dashboard.md");
        assert!(rendered, "a cache write renders again");
        assert!(
            changed.content.contains("Beta: #home done"),
            "{}",
            changed.content
        );
        assert!(!rendered_again("Dashboard.md").1);

        // An edit the index has not seen yet still shows.
        std::fs::write(root.join("Dashboard.md"), format!("{DASHBOARD}\nEdited\n")).unwrap();
        let (edited, rendered) = rendered_again("Dashboard.md");
        assert!(rendered && edited.content.contains("Edited"));

        // Today's date is kept for the day; the embed is checked each time.
        let (today, rendered) = rendered_again("Today.md");
        assert!(
            rendered && today.content.contains("Embedded text"),
            "{}",
            today.content
        );
        assert!(
            !rendered_again("Today.md").1,
            "a render that read the date is kept"
        );
        std::fs::write(root.join("Embedded.md"), "Changed text\n").unwrap();
        let (embedded, rendered) = rendered_again("Today.md");
        assert!(rendered && embedded.content.contains("Changed text"));

        assert!(rendered_again("Clock.md").1);
        assert!(
            rendered_again("Clock.md").1,
            "a render that read the time is not kept"
        );
        assert_eq!(cache.len(), 2);
    }
}
