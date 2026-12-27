use super::*;
use crate::config::LinkResolutionMode;
use crate::parser::LinkKind;
use crate::resolver::{ResolverDocument, ResolverIndex, ResolverLink};
use serde_json::json;
use std::cell::RefCell;

fn note(path: &str) -> NoteRecord {
    let name = path.trim_end_matches(".md").to_string();
    NoteRecord {
        bindings: Vec::new(),
        relationships: Vec::new(),
        derived: crate::properties::NoteDerived::default(),
        document_id: format!("id-{name}"),
        document_path: path.to_string(),
        file_name: name,
        file_ext: "md".to_string(),
        file_mtime: 0,
        file_ctime: 0,
        file_size: 0,
        properties: json!({}),
        tags: Vec::new(),
        links: Vec::new(),
        body_links: Vec::new(),
        starred: false,
        inlinks: Vec::new(),
        aliases: Vec::new(),
        frontmatter: json!({}),
        periodic_type: None,
        periodic_date: None,
        list_items: Vec::new(),
        tasks: Vec::new(),
        raw_inline_expressions: Vec::new(),
        inline_expressions: Vec::new(),
        property_order: Vec::new(),
    }
}

fn identities(count: usize) -> Vec<IndexedIdentity> {
    (0..count)
        .map(|index| IndexedIdentity {
            path: format!("n{index}.md"),
            key: format!("n{index}"),
            file_name: format!("n{index}"),
            aliases: vec![format!("alias{index}")],
            row_version: 0,
            document_id: String::new(),
        })
        .collect()
}

struct Calls {
    stored: RefCell<Vec<usize>>,
    hydrated: RefCell<Vec<usize>>,
}

fn lookup(count: usize, calls: &Calls) -> IndexedNoteLookup<'_> {
    IndexedNoteLookup::new(
        identities(count),
        Box::new(move |paths: Option<&[&str]>| {
            let paths = paths.map_or_else(
                || {
                    (0..count)
                        .map(|index| format!("n{index}.md"))
                        .collect::<Vec<_>>()
                },
                |paths| paths.iter().map(ToString::to_string).collect(),
            );
            calls.stored.borrow_mut().push(paths.len());
            Ok(paths.iter().map(|path| Arc::new(note(path))).collect())
        }),
        Box::new(move |notes| {
            calls.hydrated.borrow_mut().push(notes.len());
            Ok(notes
                .into_iter()
                .map(|mut note| {
                    Arc::make_mut(&mut note).tags.push("#hydrated".to_string());
                    note
                })
                .collect())
        }),
    )
}

fn calls() -> Calls {
    Calls {
        stored: RefCell::new(Vec::new()),
        hydrated: RefCell::new(Vec::new()),
    }
}

#[test]
fn resolves_links_from_identities_without_loading_other_notes() {
    let calls = calls();
    let lookup = lookup(4, &calls);
    // Resolution reads identity facts; only the resolved note loads.
    let resolved = lookup.resolve("n0.md", "alias2").unwrap();
    assert_eq!(resolved.document_path, "n2.md");
    assert_eq!(resolved.aliases, ["alias2"]);
    assert_eq!(*calls.stored.borrow(), [1]);
    assert!(calls.hydrated.borrow().is_empty());
    assert_eq!(lookup.paths().count(), 4);
    // A file-object dereference hydrates just that note, once.
    assert_eq!(lookup.hydrated(resolved).tags, ["#hydrated"]);
    assert_eq!(lookup.hydrated(resolved).tags, ["#hydrated"]);
    assert_eq!(*calls.hydrated.borrow(), [1]);
    // Notes outside the universe are returned unchanged.
    let outside = note("other.md");
    assert!(lookup.hydrated(&outside).tags.is_empty());
    assert!(lookup.take_error().is_none());
}

#[test]
fn prefetches_load_in_batches_and_many_misses_load_the_rest() {
    let calls = calls();
    let lookup = lookup(LAZY_LOAD_LIMIT + 10, &calls);
    lookup.prefetch_hydrated(["n0.md", "n1.md", "n2.md"]);
    assert_eq!(*calls.stored.borrow(), [3]);
    assert_eq!(*calls.hydrated.borrow(), [3]);
    assert!(lookup.is_hydrated("n1.md"));
    for index in 3..(LAZY_LOAD_LIMIT + 10) {
        let _ = lookup.note_at(&format!("n{index}.md"));
    }
    let stored = calls.stored.borrow();
    // One batch, then one load per miss up to the limit, then the rest.
    assert_eq!(stored.len(), 1 + LAZY_LOAD_LIMIT + 1);
    assert_eq!(stored[1..=LAZY_LOAD_LIMIT], vec![1; LAZY_LOAD_LIMIT][..]);
    assert_eq!(*stored.last().unwrap(), 10 - 3);
}

#[test]
fn loading_most_of_the_universe_scans_it() {
    let calls = calls();
    let lookup = lookup(10, &calls);
    lookup.prefetch_stored(
        (0..8)
            .map(|index| format!("n{index}.md"))
            .collect::<Vec<_>>()
            .iter()
            .map(String::as_str),
    );
    // Eight of ten notes load through one scan of every readable note.
    assert_eq!(*calls.stored.borrow(), [10]);
    assert!(lookup.note_at("n9.md").is_some());
    assert_eq!(*calls.stored.borrow(), [10]);
}

#[test]
fn load_failures_are_reported_not_hidden() {
    let lookup = IndexedNoteLookup::new(
        identities(2),
        Box::new(|_| Err(PropertyError::CacheMissing)),
        Box::new(Ok),
    );
    assert!(lookup.note_at("n0.md").is_none());
    assert!(matches!(
        lookup.take_error(),
        Some(PropertyError::CacheMissing)
    ));
    assert!(lookup.take_error().is_none());
}

#[test]
fn explicit_relative_targets_resolve_against_the_source_folder() {
    let notes = ["People/Sven.md", "a/b/Sven.md", "a/Other.md"]
        .map(|path| {
            let mut record = note(path);
            record.file_name = path
                .rsplit('/')
                .next()
                .unwrap()
                .trim_end_matches(".md")
                .to_string();
            (path.to_string(), record)
        })
        .into_iter()
        .collect::<HashMap<_, _>>();
    let resolve = |source: &str, target: &str| {
        notes
            .resolve(source, target)
            .map(|note| note.document_path.as_str())
    };

    assert_eq!(
        resolve("a/b/Debt.md", "../../People/Sven"),
        Some("People/Sven.md")
    );
    assert_eq!(resolve("a/b/Debt.md", "./Sven.md"), Some("a/b/Sven.md"));
    assert_eq!(resolve("a/b/Debt.md", "../Other"), Some("a/Other.md"));
    // A relative target that names no note does not fall back to the name.
    assert_eq!(resolve("a/b/Debt.md", "../Sven"), None);
    assert_eq!(resolve("a/b/Debt.md", "../../../People/Sven"), None);
}

/// What the link index resolves `target` written in `source` to.
fn link_index_resolves(links: &ResolverIndex, source: &str, target: &str) -> Option<String> {
    links
        .resolve(
            &ResolverLink {
                source_document_id: String::new(),
                source_path: source.to_string(),
                target_path_candidate: Some(target.trim().to_string()),
                link_kind: LinkKind::Wikilink,
            },
            LinkResolutionMode::Shortest,
        )
        .resolved_target_id
}

/// The indexed resolver picks what the scanning one does for every target
/// and source folder: duplicate basenames, aliases that are other notes'
/// basenames, folder-qualified and relative targets, `.md` and other
/// extensions; and both pick what the link index does.
#[test]
#[allow(clippy::too_many_lines)]
fn indexed_resolution_agrees_with_the_scan() {
    let identity = |path: &str, aliases: &[&str]| {
        let file = path.rsplit('/').next().unwrap();
        IndexedIdentity {
            path: path.to_string(),
            key: String::new(),
            file_name: file.strip_suffix(".md").unwrap_or(file).to_string(),
            aliases: aliases.iter().map(ToString::to_string).collect(),
            row_version: 0,
            document_id: String::new(),
        }
    };
    let mut identities = vec![
        identity("a.md", &["Alpha"]),
        identity("x/a.md", &[]),
        identity("x/y/a.md", &["b"]),
        identity("z/a.md", &["Alpha"]),
        identity("b.md", &[]),
        identity("x/b.md", &["a"]),
        identity("Hub/topic.md", &[]),
        identity("Other/topic.md", &["hub"]),
        identity("Deep/A/target.md", &["t"]),
        identity("Deep/A/sib.md", &[]),
        identity("img/pic.png", &[]),
        identity("notes/c", &[]),
        identity("solo.md", &["Solo Alias", "x/a"]),
    ];
    identities.sort_by(|left, right| left.path.cmp(&right.path));
    assign_lookup_keys(&mut identities);
    let index = IdentityIndex::new(identities.clone());
    let links = ResolverIndex::build(
        &identities
            .iter()
            .map(|identity| ResolverDocument {
                id: identity.path.clone(),
                path: identity.path.clone(),
                filename: identity.file_name.clone(),
                aliases: identity.aliases.clone(),
            })
            .collect::<Vec<_>>(),
    );
    let targets = [
        "a",
        "a.md",
        "x/a",
        "y/a",
        "x/y/a.md",
        "z/a",
        "b",
        "x/b",
        "Alpha",
        "Solo Alias",
        "x/a",
        "topic",
        "Hub/topic",
        "Other/topic.md",
        "hub",
        "target",
        "t",
        "Deep/A/target",
        "sib",
        "../Deep/A/target",
        "./sib",
        "../A/sib.md",
        "../../a",
        "img/pic.png",
        "pic.png",
        "pic",
        "notes/c",
        "c",
        "missing",
        "x/missing",
        " a ",
        "solo",
        "/x/a.md",
        "X/A",
        "HUB/Topic",
        "alpha",
        "Y/A.md",
    ];
    let sources = [
        "root.md",
        "x/note.md",
        "x/y/note.md",
        "z/note.md",
        "Hub/hub.md",
        "Deep/A/note.md",
        "Deep/B/note.md",
        "",
    ];
    for source in sources {
        for target in targets {
            let scanned = resolve_identity(
                || {
                    identities.iter().map(|identity| NoteIdentity {
                        path: &identity.path,
                        file_name: &identity.file_name,
                        aliases: &identity.aliases,
                    })
                },
                source,
                target,
            );
            assert_eq!(
                index.resolve(source, target),
                scanned,
                "{target:?} from {source:?}"
            );
            let indexed = link_index_resolves(&links, source, target);
            assert_eq!(scanned, indexed.as_deref(), "{target:?} from {source:?}");
        }
    }
}

#[test]
fn indexed_lookups_resolve_links_in_silverbullet_spaces_by_silverbullet_rules() {
    use crate::properties::{load_indexed_note_lookup, NoteIndexReadScope};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for (path, text) in [
        (
            ".vulcan/config.toml",
            "[silverbullet]\nspaces = [\"Space\"]\n",
        ),
        ("Space/Notes.md", "root\n"),
        ("Space/docs/Notes.md", "near\n"),
        ("Space/Anchors.md", "Pete $top\n"),
        ("Other/Notes.md", "other\n"),
        ("Other/docs/Notes.md", "other near\n"),
    ] {
        let target = root.join(path);
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        std::fs::write(target, text).unwrap();
    }
    let paths = crate::VaultPaths::new(root);
    crate::scan_vault(&paths, crate::ScanMode::Full).unwrap();
    let lookup = load_indexed_note_lookup(&paths, NoteIndexReadScope::Filter(None)).unwrap();
    // The exact path from the space root wins in a space, and anchors
    // resolve; elsewhere the nearest note does.
    assert_eq!(
        lookup.resolve_path("Space/docs/Page.md", "Notes"),
        Some("Space/Notes.md")
    );
    assert_eq!(
        lookup.resolve_path("Space/docs/Page.md", "$top"),
        Some("Space/Anchors.md")
    );
    assert_eq!(
        lookup.resolve_path("Other/docs/Page.md", "Notes"),
        Some("Other/docs/Notes.md")
    );
}
