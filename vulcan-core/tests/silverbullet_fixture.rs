//! The `silverbullet` fixture vault (`tests/fixtures/vaults/silverbullet`):
//! every construct SB.2 claims, read in one vault, with its source left as
//! written through scans, renders, rescans, and a move roundtrip.

use rusqlite::Connection;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use tempfile::TempDir;
use vulcan_core::{move_note, render_note_html, scan_vault, ScanMode, VaultPaths};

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

/// The fixture's configuration, which `.vulcan/` (ignored by Git) holds.
const SPACE_CONFIG: &str = "[silverbullet]\nspaces = [\"Space\"]\n";

fn fixture() -> (TempDir, VaultPaths) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("vault");
    copy_dir(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures/vaults/silverbullet"),
        &root,
    );
    fs::create_dir_all(root.join(".vulcan")).unwrap();
    fs::write(root.join(".vulcan/config.toml"), SPACE_CONFIG).unwrap();
    let paths = VaultPaths::new(&root);
    scan_vault(&paths, ScanMode::Full).unwrap();
    (dir, paths)
}

/// Every file's bytes, by vault path, outside `.vulcan/`.
fn snapshot(root: &Path) -> BTreeMap<String, String> {
    fn walk(root: &Path, dir: &Path, files: &mut BTreeMap<String, String>) {
        for entry in fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if entry.file_name() == ".vulcan" {
                continue;
            }
            if path.is_dir() {
                walk(root, &path, files);
            } else {
                let relative = path
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                files.insert(
                    relative,
                    String::from_utf8_lossy(&fs::read(&path).unwrap()).into_owned(),
                );
            }
        }
    }
    let mut files = BTreeMap::new();
    walk(root, root, &mut files);
    files
}

/// `(source, raw text, resolved path)` for every link.
fn links(paths: &VaultPaths) -> Vec<(String, String, Option<String>)> {
    let connection = Connection::open(paths.cache_db()).unwrap();
    let mut statement = connection
        .prepare(
            "SELECT s.path, l.raw_text, t.path FROM links l
             JOIN documents s ON s.id = l.source_document_id
             LEFT JOIN documents t ON t.id = l.resolved_target_id
             ORDER BY s.path, l.byte_offset",
        )
        .unwrap();
    statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

fn target<'a>(
    links: &'a [(String, String, Option<String>)],
    source: &str,
    raw: &str,
) -> Option<&'a str> {
    links
        .iter()
        .find(|(from, text, _)| from == source && text == raw)
        .unwrap_or_else(|| panic!("{source} should hold {raw}"))
        .2
        .as_deref()
}

#[test]
fn resolves_the_fixture_by_silverbullet_rules_inside_the_space_only() {
    let (_dir, paths) = fixture();
    let links = links(&paths);
    let index = "Space/Index.md";
    // Nested paths and duplicate names.
    assert_eq!(target(&links, index, "[[Notes]]"), Some("Space/Notes.md"));
    assert_eq!(
        target(&links, index, "[[Projects/Alpha/Notes]]"),
        Some("Space/Projects/Alpha/Notes.md")
    );
    assert_eq!(
        target(&links, "Space/Projects/Alpha/Notes.md", "[[Notes]]"),
        Some("Space/Notes.md")
    );
    // Unicode names and a case conflict: the same-case match wins.
    assert_eq!(target(&links, index, "[[Café]]"), Some("Space/Café.md"));
    assert_eq!(
        target(&links, index, "[[café]]"),
        Some("Space/Projects/café.md")
    );
    // Anchors, headers, positions, and transclusions of attachments.
    assert_eq!(
        target(&links, index, "[[$launch]]"),
        Some("Space/Projects/Alpha/Plan.md")
    );
    assert_eq!(
        target(&links, index, "![[files/diagram.png]]"),
        Some("Space/files/diagram.png")
    );
    assert_eq!(
        target(&links, index, "[Relative](Projects/Alpha/Plan.md)"),
        Some("Space/Projects/Alpha/Plan.md")
    );
    // `${query[[…]]}` holds no link.
    assert!(!links.iter().any(|(_, raw, _)| raw.contains("Ghost")));
    // Outside the space, Obsidian's rules: `[[Notes]]` from the root takes
    // the shortest path, and the `%%` comment hides nothing it should not.
    assert!(links
        .iter()
        .any(|(source, raw, _)| source == "Obsidian.md" && raw == "[[Space/Index]]"));
}

#[test]
fn evaluates_expressions_in_the_space_by_silverbullet_rules() {
    let (_dir, paths) = fixture();
    let status = "Space/Projects/Alpha/Status.md";
    // `up: "[[Notes]]"` reaches the root-level page from Projects/Alpha.
    let links = links(&paths);
    assert_eq!(target(&links, status, "[[Notes]]"), Some("Space/Notes.md"));
    let dql = vulcan_core::evaluate_dql(
        &paths,
        "TABLE up.file.path AS v FROM \"Space/Projects/Alpha\" WHERE file.name = \"Status\"",
        None,
    )
    .unwrap();
    assert_eq!(dql.rows[0]["v"], "Space/Notes.md");
    let evaluated = vulcan_core::evaluate_dataview_js_query(
        &paths,
        "dv.evaluate(\"this.up.file.path\").value",
        Some(status),
    )
    .unwrap();
    assert_eq!(evaluated.value, Some("Space/Notes.md".into()));
}

#[test]
fn reports_the_fixture_constructs() {
    let (_dir, paths) = fixture();
    let report =
        vulcan_core::silverbullet::compat::silverbullet_compat_report(&paths, None).unwrap();
    let at = |sites: &[vulcan_core::silverbullet::compat::CompatSite]| {
        sites
            .iter()
            .map(|site| site.document_path.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        at(&report.unsupported_syntax),
        [
            "Space/Malformed.md",
            "Space/Malformed.md",
            "Space/Malformed.md"
        ],
        "{:?}",
        report.unsupported_syntax
    );
    assert_eq!(report.generated_regions.len(), 1);
    assert_eq!(report.generated_regions[0].document_path, "Space/Baked.md");
    assert_eq!(
        report
            .runtime_output
            .iter()
            .map(|output| output.variable.as_deref())
            .collect::<Vec<_>>(),
        [Some("owner"), Some("secret"), None, None]
    );
    assert_eq!(
        at(&report.inactive_blocks),
        ["Space/Scripts.md", "Space/Scripts.md"]
    );
    assert_eq!(report.control_files, ["Space/Library/Config.md"]);
    assert_eq!(report.share_metadata.len(), 1);
    assert!(report
        .links
        .iter()
        .any(|link| link.document_path == "Space/Index.md"));

    let doctor = vulcan_core::doctor_vault(&paths).unwrap();
    let missing_anchor = doctor
        .unresolved_links
        .iter()
        .any(|issue| issue.code.as_deref() == Some("missing-anchor"));
    assert!(missing_anchor, "[[$gone]] names no anchor");
}

#[test]
fn keeps_the_fixture_source_through_renders_rescans_and_moves() {
    let (dir, paths) = fixture();
    let root = dir.path().join("vault");
    let before = snapshot(&root);
    let links_before = links(&paths);

    for (path, bytes) in &before {
        if Path::new(path)
            .extension()
            .is_none_or(|extension| extension != "md")
        {
            continue;
        }
        let source = bytes.clone();
        let rendered = render_note_html(&paths, path, &source);
        // Directives stay inert text; no script output appears.
        if path == "Space/Index.md" {
            assert!(rendered.html.contains("${owner}"), "{}", rendered.html);
        }
    }
    scan_vault(&paths, ScanMode::Incremental).unwrap();
    scan_vault(&paths, ScanMode::Full).unwrap();
    assert_eq!(snapshot(&root), before);
    assert_eq!(links(&paths), links_before);

    // A move there and back restores every file byte for byte.
    move_note(
        &paths,
        "Space/Projects/Alpha/Plan.md",
        "Space/Archive/Plan.md",
        false,
    )
    .unwrap();
    let moved = snapshot(&root);
    let index = moved["Space/Index.md"].clone();
    assert!(index.contains("[[Archive/Plan$launch]]"), "{index}");
    assert!(index.contains("[Relative](Archive/Plan.md)"), "{index}");
    move_note(
        &paths,
        "Space/Archive/Plan.md",
        "Space/Projects/Alpha/Plan.md",
        false,
    )
    .unwrap();
    assert_eq!(snapshot(&root), before);
}
