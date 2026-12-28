//! What the Obsidian plugins OBS covers leave in a vault, read without the
//! plugins: one fixture vault per persisted format in
//! `tests/fixtures/vaults/obsidian-plugins/` (`docs/design/obsidian-plugins.md`).
//! Every vault scans and passes doctor, plugin markup stays ordinary
//! Markdown, and settings holding credentials never reach the cache.

use rusqlite::Connection;
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use tempfile::TempDir;
use vulcan_app::hedgedoc::read_binding;
use vulcan_app::navigation::navigation_doctor_issues;
use vulcan_core::config::{
    import_auto_link_title_plugin_config, import_languagetool_plugin_config,
    import_quickadd_plugin_config, import_wayback_archiver_plugin_config,
    import_waypoint_plugin_config,
};
use vulcan_core::{doctor_vault, query_links, scan_vault, DoctorReport, ScanMode, VaultPaths};

fn copy_dir(source: &Path, destination: &Path) {
    fs::create_dir_all(destination).unwrap();
    for entry in fs::read_dir(source).unwrap() {
        let entry = entry.unwrap();
        let target = destination.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

/// A scanned copy of the fixture vault `name`.
fn fixture(name: &str) -> (TempDir, VaultPaths) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("vault");
    copy_dir(
        &Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/fixtures/vaults/obsidian-plugins")
            .join(name),
        &root,
    );
    fs::create_dir_all(root.join(".vulcan")).unwrap();
    let paths = VaultPaths::new(&root);
    scan_vault(&paths, ScanMode::Full).unwrap();
    (dir, paths)
}

/// Doctor finds no broken links or embeds, parse failures, or unsupported
/// syntax.
fn assert_links_and_parse_clean(report: &DoctorReport) {
    assert!(report.unresolved_links.is_empty(), "{report:?}");
    assert!(report.ambiguous_links.is_empty(), "{report:?}");
    assert!(report.broken_embeds.is_empty(), "{report:?}");
    assert!(report.parse_failures.is_empty(), "{report:?}");
    assert!(report.unsupported_syntax.is_empty(), "{report:?}");
}

/// `(raw text, display text, resolved path)` for each link in `note`.
fn links_of(paths: &VaultPaths, note: &str) -> Vec<(String, Option<String>, Option<String>)> {
    query_links(paths, note)
        .unwrap()
        .links
        .into_iter()
        .map(|link| (link.raw_text, link.display_text, link.resolved_target_path))
        .collect()
}

/// The indexed property keys of `note`.
fn property_keys(paths: &VaultPaths, note: &str) -> BTreeSet<String> {
    let connection = Connection::open(paths.cache_db()).unwrap();
    let mut statement = connection
        .prepare(
            "SELECT p.key FROM property_values p
             JOIN documents d ON d.id = p.document_id WHERE d.path = ?1",
        )
        .unwrap();
    statement
        .query_map([note], |row| row.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

/// Indexed document paths.
fn documents(paths: &VaultPaths) -> BTreeSet<String> {
    let connection = Connection::open(paths.cache_db()).unwrap();
    let mut statement = connection.prepare("SELECT path FROM documents").unwrap();
    statement
        .query_map([], |row| row.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

fn assert_cache_lacks(paths: &VaultPaths, secrets: &[&str]) {
    let cache = String::from_utf8_lossy(&fs::read(paths.cache_db()).unwrap()).into_owned();
    for secret in secrets {
        assert!(!cache.contains(secret), "the cache holds `{secret}`");
    }
}

#[test]
fn waypoint_regions_are_current_once_its_settings_are_imported() {
    let (_dir, paths) = fixture("waypoint");
    // Vulcan's defaults list `_attachments`, which Waypoint's settings
    // exclude: the generated regions differ until those are imported.
    let before = navigation_doctor_issues(&paths).unwrap();
    assert!(!before.is_empty(), "{before:?}");

    import_waypoint_plugin_config(&paths).unwrap();
    let after = navigation_doctor_issues(&paths).unwrap();
    assert!(after.is_empty(), "{after:?}");
    assert_links_and_parse_clean(&doctor_vault(&paths).unwrap());
}

#[test]
fn wikilink_types_annotations_stay_alias_text_and_link_properties() {
    let (_dir, paths) = fixture("wikilink-types");
    let links = links_of(&paths, "Decisions/ADR 2.md");
    let display = |raw: &str| {
        links
            .iter()
            .find(|(text, _, _)| text == raw)
            .unwrap_or_else(|| panic!("no link {raw}: {links:?}"))
            .1
            .clone()
    };
    assert_eq!(
        display("[[ADR 1|@supersedes the first decision]]").as_deref(),
        Some("@supersedes the first decision")
    );
    assert_eq!(
        display("[[Library|@depends_on @references]]").as_deref(),
        Some("@depends_on @references")
    );
    assert_eq!(
        display("[[Café|mail ops@example.com]]").as_deref(),
        Some("mail ops@example.com")
    );
    assert!(
        links.iter().all(|(_, _, resolved)| resolved.is_some()),
        "{links:?}"
    );
    assert!(
        links
            .iter()
            .all(|(raw, _, _)| raw != "[[ADR 1|@supersedes]]"),
        "links in code are not links: {links:?}"
    );
    // The frontmatter lists the plugin keeps in sync are link properties.
    for property in ["[[ADR 1]]", "[[Library]]", "[[Café]]"] {
        assert!(
            links.iter().any(|(raw, _, _)| raw == property),
            "{property}: {links:?}"
        );
    }
    let keys = property_keys(&paths, "Decisions/ADR 2.md");
    assert!(["supersedes", "depends_on", "references"]
        .iter()
        .all(|key| keys.contains(*key)));
    assert_links_and_parse_clean(&doctor_vault(&paths).unwrap());
}

#[test]
fn vcf_contacts_keep_their_vcard_keys_as_written() {
    let (_dir, paths) = fixture("vcf-contacts");
    let keys = property_keys(&paths, "Contacts/Ada Lovelace.md");
    for key in [
        "N.GN",
        "N.FN",
        "FN",
        "EMAIL[HOME]",
        "EMAIL[1:WORK,PREF]",
        "TEL[CELL]",
        "ADR[HOME].STREET",
        "BDAY",
        "UID",
        "X-CUSTOM-FIELD",
        "PHOTO",
    ] {
        assert!(keys.contains(key), "{key}: {keys:?}");
    }
    assert!(property_keys(&paths, "Contacts/Organizations/Zürich Instruments.md").contains("KIND"));
    assert_links_and_parse_clean(&doctor_vault(&paths).unwrap());
    assert_cache_lacks(&paths, &["fixture-secret-not-a-key"]);
}

#[test]
fn hedgesync_bindings_read_in_every_form() {
    let (_dir, paths) = fixture("hedgesync");
    let binding = |note: &str| {
        let markdown = fs::read_to_string(paths.vault_root().join(note)).unwrap();
        read_binding(&markdown, "hedgedoc", "https://md.example.com")
            .unwrap()
            .map(|note| (note.server_url, note.note_id))
    };
    let pair = |server: &str, id: &str| Some((server.to_string(), id.to_string()));
    assert_eq!(
        binding("Shared/Full URL.md"),
        pair("https://md.example.com", "abc123")
    );
    assert_eq!(
        binding("Shared/Bare ID.md"),
        pair("https://md.example.com", "def456")
    );
    assert_eq!(
        binding("Shared/Published.md"),
        pair("https://md.example.com", "pub789")
    );
    assert_eq!(
        binding("Shared/Object.md"),
        pair("https://pad.example.org", "ghi012")
    );
    assert_eq!(binding("Shared/Unbound.md"), None);
    assert_links_and_parse_clean(&doctor_vault(&paths).unwrap());
    assert_cache_lacks(&paths, &["fixture-not-a-cookie", "legacy-0.1-cookie"]);
}

#[test]
fn localized_images_are_ordinary_attachments() {
    let (_dir, paths) = fixture("local-images-plus");
    let image = "_resources/Field Notes/5d41402abc4b2a76_MD5.png";
    let links = links_of(&paths, "Field Notes.md");
    let local = links
        .iter()
        .filter(|(_, _, resolved)| resolved.as_deref() == Some(image))
        .count();
    // Two embeds and the frontmatter link.
    assert_eq!(local, 3, "{links:?}");
    assert!(documents(&paths).contains(image));
    assert_links_and_parse_clean(&doctor_vault(&paths).unwrap());
}

#[test]
fn languagetool_properties_are_ordinary_properties() {
    let (_dir, paths) = fixture("languagetool");
    let keys = property_keys(&paths, "Notes/Deutsch.md");
    for key in [
        "lt-language",
        "lt-picky",
        "lt-dictionary",
        "lt-disabledRules",
    ] {
        assert!(keys.contains(key), "{key}: {keys:?}");
    }
    assert!(property_keys(&paths, "Notes/Legacy.md").contains("lt_language"));
    assert_links_and_parse_clean(&doctor_vault(&paths).unwrap());
    assert_cache_lacks(&paths, &["legacy-fixture-key"]);
}

#[test]
fn languagetool_properties_are_per_note_check_options() {
    use vulcan_core::language_check::{checkable_note, note_check_options, LanguageCheckConfig};
    let (_dir, paths) = fixture("languagetool");
    let config = LanguageCheckConfig::default();
    let read = |path: &str| {
        let text = fs::read_to_string(paths.vault_root().join(path)).unwrap();
        let note = checkable_note(
            &text,
            &config,
            &vulcan_core::navigation::NavigationConfig::default(),
        )
        .unwrap();
        note_check_options(note.frontmatter.as_ref(), &config)
    };
    let deutsch = read("Notes/Deutsch.md");
    assert_eq!(deutsch.language.as_deref(), Some("de-DE"));
    assert_eq!(deutsch.picky, Some(true));
    assert_eq!(deutsch.dictionary, vec!["Wikilink"]);
    assert_eq!(deutsch.disabled_rules, vec!["GERMAN_SPELLER_RULE"]);
    assert_eq!(read("Notes/Legacy.md").language.as_deref(), Some("en-GB"));
}

#[test]
fn languagetool_settings_import_without_the_api_key() {
    let (_dir, paths) = fixture("languagetool");
    let report = import_languagetool_plugin_config(&paths).unwrap();
    let config = vulcan_core::load_vault_config(&paths).config.language_check;
    assert_eq!(
        config.endpoint.as_deref(),
        Some("https://api.languagetool.org")
    );
    assert_eq!(config.username.as_deref(), Some("eric@example.com"));
    assert_eq!(config.mother_tongue.as_deref(), Some("de-DE"));
    assert_eq!(config.language, "auto");
    assert!(!config.picky);
    assert_eq!(config.disabled_rules, vec!["WHITESPACE_RULE", "EN_QUOTES"]);
    assert_eq!(config.dictionary, vec!["Vulcan", "Grimoire"]);
    assert_eq!(config.api_key_env, None);
    let skipped = report
        .skipped
        .iter()
        .map(|setting| setting.source.as_str())
        .collect::<BTreeSet<_>>();
    assert!(skipped.contains("apikey"), "{skipped:?}");
    assert!(skipped.contains("remoteDictionary"), "{skipped:?}");
    assert!(skipped.contains("shouldAutoCheck"), "{skipped:?}");
    let written = fs::read_to_string(paths.vault_root().join(".vulcan/config.toml")).unwrap();
    assert!(!written.contains("legacy-fixture-key"));
    assert_cache_lacks(&paths, &["legacy-fixture-key"]);
}

#[test]
fn seafile_conflict_copies_and_policy_files_are_not_notes() {
    let (_dir, paths) = fixture("seafile-improved");
    let documents = documents(&paths);
    assert!(documents.contains("Notes/Plan.md"));
    assert!(
        documents
            .iter()
            .filter(|path| path.contains("SFConflict"))
            .all(|path| Path::new(path)
                .extension()
                .is_none_or(|extension| !extension.eq_ignore_ascii_case("md"))),
        "{documents:?}"
    );
    assert_eq!(
        links_of(&paths, "Index.md")[0].2.as_deref(),
        Some("Notes/Plan.md")
    );
    let doctor = doctor_vault(&paths).unwrap();
    assert_links_and_parse_clean(&doctor);
    assert_eq!(
        doctor.sync_conflict_copies,
        vec!["Notes/Plan.md (SFConflict eric@example.com 2026-12-20-10-00-00)".to_string()],
        "doctor lists the conflict copy for merging"
    );
}

#[test]
fn malformed_and_legacy_plugin_settings_never_break_the_vault() {
    let (_dir, paths) = fixture("mixed");
    assert!(import_waypoint_plugin_config(&paths).is_err());
    assert!(import_quickadd_plugin_config(&paths).is_err());

    let links = links_of(&paths, "Projects/Alpha/Alpha.md");
    let resolved = |raw: &str| {
        links
            .iter()
            .find(|(text, _, _)| text == raw)
            .and_then(|(_, _, resolved)| resolved.clone())
    };
    assert_eq!(
        resolved("[[Evan|@Evan]]").as_deref(),
        Some("People/Evan.md")
    );
    assert_eq!(
        resolved("[[PEOPLE/EVAN|@Evan]]").as_deref(),
        Some("People/Evan.md")
    );
    assert_eq!(
        resolved("[[projects/alpha/spec]]").as_deref(),
        Some("Projects/Alpha/Spec.md")
    );
    assert_eq!(
        resolved("[[Projects|@part_of]]").as_deref(),
        Some("Projects/Projects.md")
    );

    let doctor = doctor_vault(&paths).unwrap();
    assert_links_and_parse_clean(&doctor);
    // QuickAdd settings seed the configuration, so doctor reports them;
    // Waypoint's are read only by an explicit import, which fails above.
    assert!(
        doctor
            .config
            .iter()
            .any(|issue| issue.document_path.as_deref()
                == Some(".obsidian/plugins/quickadd/data.json")),
        "{doctor:?}"
    );
    // Auto Link Title's placeholder is reported; finished titles are not.
    let placeholders = doctor
        .link_title_placeholders
        .iter()
        .map(|issue| {
            (
                issue.document_path.as_deref(),
                issue.target.as_deref(),
                issue.code.as_deref(),
                issue.line,
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        placeholders,
        vec![(
            Some("Projects/Alpha/Alpha.md"),
            Some("https://example.org/"),
            Some("link-title-placeholder"),
            Some(8),
        )]
    );
    // The trigger in `Projects/Projects.md` has not been expanded yet.
    let navigation = navigation_doctor_issues(&paths).unwrap();
    assert!(
        navigation
            .iter()
            .any(|issue| issue.document_path.as_deref() == Some("Projects/Projects.md")),
        "{navigation:?}"
    );
    assert_cache_lacks(&paths, &["0123456789abcdef0123456789abcdef"]);
}

#[test]
fn auto_link_title_settings_import_without_the_api_key() {
    let (_dir, paths) = fixture("mixed");
    let report = import_auto_link_title_plugin_config(&paths).unwrap();
    assert_eq!(
        vulcan_core::load_vault_config(&paths)
            .config
            .link_titles
            .exclude,
        vec!["example.net".to_string()]
    );
    assert!(report
        .skipped
        .iter()
        .any(|setting| setting.source == "linkPreviewApiKey"));
    let config = std::fs::read_to_string(paths.vault_root().join(".vulcan/config.toml")).unwrap();
    assert!(!config.contains("0123456789abcdef"));
    assert_cache_lacks(&paths, &["0123456789abcdef0123456789abcdef"]);
}

#[test]
fn wayback_archiver_settings_import_without_the_keys() {
    let (_dir, paths) = fixture("wayback-archiver");
    let report = import_wayback_archiver_plugin_config(&paths).unwrap();
    let archive = vulcan_core::load_vault_config(&paths).config.web.archive;
    assert_eq!(archive.default_profile, "default");
    let profile = &archive.profiles["default"];
    assert_eq!(profile.date_format, "%Y-%m-%d");
    assert_eq!(
        profile.exclude_domains,
        vec!["intranet.example".to_string()]
    );
    assert!(profile.properties);
    assert_eq!(
        profile.providers,
        vec![
            vulcan_core::web_archive::ArchiveProviderId::Wayback,
            vulcan_core::web_archive::ArchiveProviderId::ArchiveToday
        ]
    );
    for key in ["spnAccessKey", "spnSecretKey"] {
        assert!(
            report.skipped.iter().any(|setting| setting.source == key),
            "{key} should be reported"
        );
    }
    let config = fs::read_to_string(paths.vault_root().join(".vulcan/config.toml")).unwrap();
    assert!(!config.contains("WAYBACK-FIXTURE"));
    assert_cache_lacks(
        &paths,
        &["WAYBACK-FIXTURE-ACCESS", "WAYBACK-FIXTURE-SECRET"],
    );
}

#[cfg(feature = "web")]
#[test]
fn wayback_archiver_annotations_read_as_current_and_drift_is_reported() {
    use vulcan_app::web_archive::{archive_web_links_with, ArchiveItemStatus, WebArchiveRequest};
    use vulcan_core::web_archive::{ArchiveProfile, ArchiveSkipReason};
    let (_dir, paths) = fixture("wayback-archiver");
    assert_links_and_parse_clean(&doctor_vault(&paths).unwrap());
    assert_cache_lacks(
        &paths,
        &["WAYBACK-FIXTURE-ACCESS", "WAYBACK-FIXTURE-SECRET"],
    );
    let before = fs::read_to_string(paths.vault_root().join("Sources.md")).unwrap();
    let profile = ArchiveProfile {
        properties: true,
        ..ArchiveProfile::default()
    };
    let report = archive_web_links_with(
        &paths,
        &WebArchiveRequest {
            dry_run: true,
            ..WebArchiveRequest::default()
        },
        "default",
        &profile,
        &[],
    )
    .unwrap();
    let items = report
        .files
        .iter()
        .flat_map(|file| {
            file.items
                .iter()
                .map(move |item| (file.path.as_str(), item.url.as_str(), item.status))
        })
        .collect::<Vec<_>>();
    assert_eq!(
        items,
        vec![
            (
                "Reading/Café/Notes.md",
                "https://café.example/menü",
                ArchiveItemStatus::Current
            ),
            (
                "Sources.md",
                "https://example.com/report",
                ArchiveItemStatus::Current
            ),
            (
                "Sources.md",
                "https://example.org/a",
                ArchiveItemStatus::Current
            ),
            (
                "Sources.md",
                "https://example.org/b",
                ArchiveItemStatus::Planned
            ),
            (
                "Sources.md",
                "https://spec.example/v2",
                ArchiveItemStatus::Current
            ),
            (
                "Sources.md",
                "https://blog.example/post",
                ArchiveItemStatus::Current
            ),
            (
                "Sources.md",
                "https://news.example/story",
                ArchiveItemStatus::Current
            ),
            (
                "Sources.md",
                "https://mirror.example/x",
                ArchiveItemStatus::Current
            ),
            (
                "Sources.md",
                "https://moved.example/new",
                ArchiveItemStatus::Mismatched
            ),
            (
                "Sources.md",
                "https://pending.example/",
                ArchiveItemStatus::Planned
            ),
        ]
    );
    assert_eq!(report.skipped.len(), 1);
    assert_eq!(report.skipped[0].reason, ArchiveSkipReason::ArchiveUrl);
    assert!(report.changed_paths.is_empty());
    assert_eq!(
        fs::read_to_string(paths.vault_root().join("Sources.md")).unwrap(),
        before
    );
}
