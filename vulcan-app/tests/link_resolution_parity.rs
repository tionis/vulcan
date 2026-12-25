//! Every surface that resolves Obsidian links agrees on each link of the
//! `path-links` fixture, whose notes share the file names `Notes` and `Leaf`:
//! the link index (which exports read), `doctor`, the HTML renderer, the
//! editor (LSP definition), DQL and `DataviewJS` link objects, and move
//! rewrites. Bare, path-qualified, partial-path, case-variant, relative, and
//! Markdown links each resolve to the same note everywhere, or nowhere.

use std::collections::HashMap;
use std::fs;
use std::path::Path;
use tempfile::TempDir;
use vulcan_app::editor::EditorSession;
use vulcan_core::editor::{PositionEncoding, TextPosition};
use vulcan_core::{
    doctor_vault, evaluate_dataview_js, evaluate_dql, move_note, query_links, render_vault_html,
    scan_vault, HtmlLinkTargets, HtmlRenderOptions, ScanMode, VaultPaths,
};

/// A source note's inline fields, in order: the field, the link it holds,
/// and the note that resolves to (`None`: unresolved or ambiguous).
type Expected = &'static [(&'static str, &'static str, Option<&'static str>)];

const SOURCES: [(&str, Expected); 2] = [
    (
        "space/Index.md",
        &[
            // The namesake in the source's own folder.
            ("bare", "[[Notes]]", Some("space/Notes.md")),
            // That namesake is as near as the path's file, but the path
            // names only files whose path ends with it.
            (
                "qualified",
                "[[Projects/Alpha/Notes]]",
                Some("space/Projects/Alpha/Notes.md"),
            ),
            // `Archive/Alpha/Notes.md` ends with the path too, farther away.
            (
                "partial",
                "[[Alpha/Notes]]",
                Some("space/Projects/Alpha/Notes.md"),
            ),
            (
                "cased",
                "[[projects/beta/notes]]",
                Some("space/Projects/Beta/Notes.md"),
            ),
            (
                "relative",
                "[[./Projects/Beta/Notes]]",
                Some("space/Projects/Beta/Notes.md"),
            ),
            (
                "parent",
                "[[../Archive/Alpha/Notes]]",
                Some("Archive/Alpha/Notes.md"),
            ),
            // No file ends with `Gamma/Notes`; its namesakes do not count.
            ("missing", "[[Gamma/Notes]]", None),
            // Two files end with `Sub/Leaf`, equally near.
            ("tied", "[[Sub/Leaf]]", None),
            (
                "markdown",
                "[Alpha notes](Projects/Alpha/Notes.md)",
                Some("space/Projects/Alpha/Notes.md"),
            ),
        ],
    ),
    (
        "space/Projects/Alpha/Plan.md",
        &[
            ("bare", "[[Notes]]", Some("space/Projects/Alpha/Notes.md")),
            // From here one `Sub/Leaf` is nearer.
            (
                "tied",
                "[[Sub/Leaf]]",
                Some("space/Projects/Alpha/Sub/Leaf.md"),
            ),
            (
                "sibling",
                "[[Beta/Notes]]",
                Some("space/Projects/Beta/Notes.md"),
            ),
            (
                "cased",
                "[[sub/leaf]]",
                Some("space/Projects/Alpha/Sub/Leaf.md"),
            ),
        ],
    ),
];

fn fixture() -> (TempDir, VaultPaths) {
    let temp_dir = TempDir::new().expect("temp dir");
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures/vaults/path-links");
    copy_dir(&source, temp_dir.path());
    fs::create_dir_all(temp_dir.path().join(".vulcan")).expect(".vulcan dir");
    let paths = VaultPaths::new(temp_dir.path());
    scan_vault(&paths, ScanMode::Full).expect("scan");
    (temp_dir, paths)
}

fn copy_dir(source: &Path, destination: &Path) {
    fs::create_dir_all(destination).expect("destination dir");
    for entry in fs::read_dir(source).expect("fixture dir") {
        let entry = entry.expect("entry");
        let target = destination.join(entry.file_name());
        if entry.file_type().expect("file type").is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).expect("copy");
        }
    }
}

/// Fields holding wikilinks, which DQL and `DataviewJS` read as links.
fn wikilink_fields(
    expected: Expected,
) -> impl Iterator<Item = (&'static str, Option<&'static str>)> {
    expected
        .iter()
        .filter(|(_, link, _)| link.starts_with("[["))
        .map(|(field, _, resolved)| (*field, *resolved))
}

#[test]
fn the_link_index_and_doctor_agree() {
    let (_dir, paths) = fixture();
    let doctor = doctor_vault(&paths).expect("doctor");
    for (source, expected) in SOURCES {
        let links = query_links(&paths, source).expect("links");
        let resolved = links
            .links
            .iter()
            .map(|link| (link.raw_text.as_str(), link.resolved_target_path.as_deref()))
            .collect::<Vec<_>>();
        let wanted = expected
            .iter()
            .map(|(_, link, resolved)| (*link, *resolved))
            .collect::<Vec<_>>();
        assert_eq!(resolved, wanted, "{source}");

        let reported = doctor
            .unresolved_links
            .iter()
            .chain(&doctor.ambiguous_links)
            .filter(|issue| issue.document_path.as_deref() == Some(source))
            .filter_map(|issue| issue.raw_text.as_deref())
            .collect::<Vec<_>>();
        let unresolved = expected
            .iter()
            .filter(|(_, _, resolved)| resolved.is_none())
            .map(|(_, link, _)| *link)
            .collect::<Vec<_>>();
        assert_eq!(reported, unresolved, "{source}");
    }
    assert_eq!(
        doctor.ambiguous_links[0].matches,
        [
            "space/Projects/Alpha/Sub/Leaf.md",
            "space/Projects/Beta/Sub/Leaf.md"
        ]
    );
}

#[test]
fn the_html_renderer_agrees() {
    let (_dir, paths) = fixture();
    let note_paths = [
        "space/Notes.md",
        "space/Projects/Alpha/Notes.md",
        "space/Projects/Beta/Notes.md",
        "Archive/Alpha/Notes.md",
        "space/Projects/Alpha/Sub/Leaf.md",
        "space/Projects/Beta/Sub/Leaf.md",
        "space/Index.md",
        "space/Projects/Alpha/Plan.md",
    ];
    let targets = HtmlLinkTargets {
        note_hrefs: note_paths
            .iter()
            .map(|path| ((*path).to_string(), format!("/{path}.html")))
            .collect(),
        asset_hrefs: HashMap::new(),
        tag_hrefs: HashMap::new(),
    };
    for (source, expected) in SOURCES {
        let text = fs::read_to_string(paths.vault_root().join(source)).expect("source");
        let html = render_vault_html(
            &paths,
            &text,
            &HtmlRenderOptions {
                source_path: Some(source),
                link_targets: Some(&targets),
                ..HtmlRenderOptions::default()
            },
        )
        .html;
        // One list item per field, each with one link.
        let rendered = html
            .split("<li")
            .skip(1)
            .map(|item| {
                let anchor = &item[item.find("<a ").expect("link")..];
                let anchor = &anchor[..anchor.find('>').expect("anchor")];
                anchor
                    .split_once("href=\"/")
                    .map(|(_, href)| href.split_once(".html\"").expect("note href").0.to_string())
            })
            .collect::<Vec<_>>();
        let wanted = expected
            .iter()
            .map(|(_, _, resolved)| resolved.map(ToString::to_string))
            .collect::<Vec<_>>();
        assert_eq!(rendered, wanted, "{source}\n{html}");
    }
}

#[test]
fn the_editor_agrees() {
    let (_dir, paths) = fixture();
    let mut session = EditorSession::new(paths.clone(), PositionEncoding::Utf16);
    for (source, expected) in SOURCES {
        let text = fs::read_to_string(paths.vault_root().join(source)).expect("source");
        session.open(source, 1, text.clone());
        for (field, link, resolved) in expected {
            let (line, column) = text
                .lines()
                .enumerate()
                .find_map(|(line, content)| {
                    content
                        .find(link)
                        .map(|column| (u32::try_from(line).unwrap(), column))
                })
                .expect("link line");
            let position = TextPosition {
                line,
                column: u32::try_from(column + 3).unwrap(),
            };
            let definition = session
                .definition(source, position)
                .expect("definition")
                .map(|location| location.path);
            assert_eq!(definition.as_deref(), *resolved, "{source}: {field}");
        }
    }
}

#[test]
fn dql_link_objects_agree() {
    let (_dir, paths) = fixture();
    for (source, expected) in SOURCES {
        let columns = wikilink_fields(expected)
            .map(|(field, _)| format!("{field}.file.path AS {field}"))
            .collect::<Vec<_>>()
            .join(", ");
        let result = evaluate_dql(
            &paths,
            &format!("TABLE WITHOUT ID {columns} WHERE file.path = \"{source}\""),
            Some(source),
        )
        .expect("dql");
        let row = &result.rows[0];
        for (field, resolved) in wikilink_fields(expected) {
            assert_eq!(row[field].as_str(), resolved, "{source}: {field}");
        }
    }
}

#[test]
fn dataview_js_link_objects_agree() {
    let (_dir, paths) = fixture();
    for (source, expected) in SOURCES {
        let entries = wikilink_fields(expected)
            .map(|(field, _)| format!("{field}: dv.page(page.{field})?.file.path ?? null"))
            .collect::<Vec<_>>()
            .join(", ");
        let result = evaluate_dataview_js(
            &paths,
            &format!("const page = dv.current(); ({{{entries}}})"),
            Some(source),
        )
        .expect("dataviewjs");
        let value = result.value.expect("value");
        for (field, resolved) in wikilink_fields(expected) {
            assert_eq!(value[field].as_str(), resolved, "{source}: {field}");
        }
    }
}

#[test]
fn move_rewrites_exactly_the_links_that_resolve_to_the_moved_note() {
    let (_dir, paths) = fixture();
    for target in [
        "space/Projects/Alpha/Notes.md",
        "space/Projects/Alpha/Sub/Leaf.md",
        "space/Notes.md",
    ] {
        let summary = move_note(&paths, target, "Elsewhere/Moved.md", true).expect("move");
        for (source, expected) in SOURCES {
            let rewritten = summary
                .rewritten_files
                .iter()
                .filter(|file| file.path == source)
                .flat_map(|file| &file.changes)
                .map(|change| change.before.as_str())
                .collect::<Vec<_>>();
            let wanted = expected
                .iter()
                .filter(|(_, _, resolved)| *resolved == Some(target))
                .map(|(_, link, _)| *link)
                .collect::<Vec<_>>();
            assert_eq!(rewritten, wanted, "{target} from {source}");
        }
    }
}
