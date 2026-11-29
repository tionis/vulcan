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

use std::collections::HashMap;
use std::sync::Mutex;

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

/// What a long-lived host without other retained state keeps for
/// rendering one vault: a note-store session for the store clock and the
/// universes it keys. An MCP server shares one between its sessions.
pub struct RetainedRenders {
    paths: VaultPaths,
    session: NoteStoreSession,
    universes: RetainedJsUniverses,
}

impl RetainedRenders {
    #[must_use]
    pub fn new(paths: &VaultPaths) -> Self {
        Self {
            paths: paths.clone(),
            session: NoteStoreSession::new(paths.clone()),
            universes: RetainedJsUniverses::default(),
        }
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
        ```\n";

    fn vault() -> (tempfile::TempDir, VaultPaths) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("vault");
        std::fs::create_dir_all(root.join("Notes")).unwrap();
        std::fs::create_dir_all(root.join(".vulcan")).unwrap();
        std::fs::write(root.join("Dashboard.md"), DASHBOARD).unwrap();
        std::fs::write(
            root.join("Notes/Alpha.md"),
            "---\nstatus: open\n---\n#work\n",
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
            let report =
                read_note_with_universe(&paths, options(&guard, mode), Some(universe.clone()))
                    .unwrap();
            let direct = read_note(&paths, options(&guard, mode)).unwrap();
            assert_eq!(report.content, direct.content);
            assert!(universe.is_loaded(), "the render did not use the universe");
            (report.content, universe)
        };

        let (first, universe) = render(NoteReadMode::Markdown);
        assert!(first.contains("Alpha: #work open"), "{first}");
        let (again, reused) = render(NoteReadMode::Html);
        assert!(again.contains("Alpha: #work open"), "{again}");
        assert!(reused.same(&universe), "an unchanged cache reloaded");

        std::fs::write(
            paths.vault_root().join("Notes/Alpha.md"),
            "---\nstatus: done\n---\n#work #urgent\n",
        )
        .unwrap();
        scan_vault(&paths, ScanMode::Incremental).unwrap();
        let (edited, after_edit) = render(NoteReadMode::Markdown);
        assert!(edited.contains("Alpha: #work #urgent done"), "{edited}");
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
}
