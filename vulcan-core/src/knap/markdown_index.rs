//! Round trips of the Markdown-producing filters through Vulcan's parser
//! and indexer: what a template renders must be indexed as the Markdown it
//! is meant to be (links resolve with their aliases, frontmatter reads back
//! as the data it came from, tasks, headings, and comments are recognized,
//! and escaped or fenced text stays inert).

use std::fs;

use serde_json::json;
use tempfile::TempDir;

use super::*;
use crate::config::VaultConfig;
use crate::parser::{parse_document, LinkKind};
use crate::{scan_vault, CacheDatabase, ScanMode, VaultPaths};

fn rendered(template: &str, variables: &str) -> String {
    let variables = match Value::from_json(variables).expect("valid JSON") {
        Value::Object(map) => (*map).clone(),
        _ => panic!("variables must be an object"),
    };
    let result = super::render(template, &variables);
    assert!(result.errors.is_empty(), "{:?}", result.errors);
    assert!(result.warnings.is_empty(), "{:?}", result.warnings);
    result.output
}

/// Kind, target, display text, origin, and resolved path of an indexed link.
type LinkRow = (
    String,
    Option<String>,
    Option<String>,
    String,
    Option<String>,
);

/// The parsed frontmatter as JSON.
fn frontmatter(parsed: &crate::parser::ParsedDocument) -> Option<serde_json::Value> {
    parsed
        .frontmatter
        .as_ref()
        .map(|front| serde_json::to_value(front).expect("JSON-compatible frontmatter"))
}

/// `(kind, target, display)` of every body link.
fn links(source: &str) -> Vec<(LinkKind, String, Option<String>)> {
    parse_document(source, &VaultConfig::default())
        .links
        .into_iter()
        .map(|link| {
            (
                link.link_kind,
                link.target_path_candidate.unwrap_or_default(),
                link.display_text,
            )
        })
        .collect()
}

#[test]
fn yaml_frontmatter_reads_back_as_its_data() {
    let data = r##"{"meta": {
        "title": "Plain: with colon",
        "yes": "yes",
        "Yes": true,
        "count": 3,
        "ratio": 0.5,
        "none": null,
        "with space": ["a", "#not-a-tag", "- dash", "[[Page]]"],
        "nested": {"empty list": [], "empty map": {}, "deep": [[1, 2], {"k": "v"}]},
        "odd": "line break\u0085",
        "date": "2024-01-02",
        "quote": "it's \"quoted\""
    }}"##;
    let output = rendered("---\n{{ meta | yaml }}\n---\nBody\n", data);
    let parsed = parse_document(&output, &VaultConfig::default());
    assert!(parsed.diagnostics.is_empty(), "{:?}", parsed.diagnostics);
    let expected = json!({
        "title": "Plain: with colon",
        "yes": "yes",
        "Yes": true,
        "count": 3,
        "ratio": 0.5,
        "none": null,
        "with space": ["a", "#not-a-tag", "- dash", "[[Page]]"],
        "nested": {"empty list": [], "empty map": {}, "deep": [[1, 2], {"k": "v"}]},
        "odd": "line\u{2028}break\u{85}",
        "date": "2024-01-02",
        "quote": "it's \"quoted\""
    });
    assert_eq!(frontmatter(&parsed), Some(expected));
    // The flow form reads back the same.
    let flow = rendered("---\nmeta: {{ meta | yaml:flow }}\n---\n", data);
    let parsed_flow = parse_document(&flow, &VaultConfig::default());
    assert_eq!(
        frontmatter(&parsed_flow).and_then(|front| front.get("meta").cloned()),
        frontmatter(&parsed)
    );
}

#[test]
fn yaml_property_lines_compose_into_frontmatter() {
    let output = rendered(
        "---\n{{ title | yaml_property:\"title\" }}\n{{ tags | yaml_property:\"tags\" }}\n\
         {{ pages | wikilink | yaml_property:\"related\" }}\n{{ none | yaml_property:\"empty\" }}\n\
         {{ score | round:1 | yaml_property:\"on\" }}\n---\n",
        r#"{"title": "true", "tags": ["x", "y z"], "pages": ["Alpha", "Beta"], "none": [], "score": 4.26}"#,
    );
    let parsed = parse_document(&output, &VaultConfig::default());
    assert_eq!(
        frontmatter(&parsed),
        Some(json!({
            "title": "true",
            "tags": ["x", "y z"],
            "related": ["[[Alpha]]", "[[Beta]]"],
            "empty": [],
            "on": 4.3
        }))
    );
    // Wikilinks in frontmatter are indexed as property links.
    let targets: Vec<_> = parsed
        .links
        .iter()
        .filter_map(|link| link.target_path_candidate.as_deref())
        .collect();
    assert_eq!(targets, ["Alpha", "Beta"]);
}

#[test]
fn wikilinks_and_embeds_parse_with_targets_and_aliases() {
    let output = rendered(
        "{{ page | wikilink }} {{ page | wikilink:\"Shown\" }} {{ image | embed }}\n\
         {{ pages | wikilink | join:\" \" }}\n{{ captions | embed | join:\" \" }}\n",
        r#"{"page": "Notes/Project", "image": "pic.png", "pages": ["A", "B#Heading"],
            "captions": {"c.png": "Cover"}}"#,
    );
    assert_eq!(
        links(&output),
        [
            (LinkKind::Wikilink, "Notes/Project".to_owned(), None),
            (
                LinkKind::Wikilink,
                "Notes/Project".to_owned(),
                Some("Shown".to_owned())
            ),
            (LinkKind::Embed, "pic.png".to_owned(), None),
            (LinkKind::Wikilink, "A".to_owned(), None),
            (LinkKind::Wikilink, "B".to_owned(), None),
            (
                LinkKind::Embed,
                "c.png".to_owned(),
                Some("Cover".to_owned())
            ),
        ]
    );
}

/// Labels read back unescaped; destinations stay percent-encoded in the
/// parsed link and resolve decoded (the scan test below).
#[test]
fn markdown_links_and_images_keep_destinations_whole() {
    let output = rendered(
        "{{ url | link:\"a [label]\" }}\n{{ urls | link }}\n{{ src | image:\"alt *text*\" }}\n",
        r#"{"url": "Folder/My Note.md", "urls": {"https://e.x/a(b)": "Site"}, "src": "img/a b.png"}"#,
    );
    let parsed = parse_document(&output, &VaultConfig::default());
    let found: Vec<_> = parsed
        .links
        .iter()
        .map(|link| {
            (
                link.link_kind,
                link.target_path_candidate.clone(),
                link.display_text.clone(),
            )
        })
        .collect();
    assert_eq!(
        found,
        [
            (
                LinkKind::Markdown,
                Some("Folder/My%20Note.md".to_owned()),
                Some("a [label]".to_owned())
            ),
            (LinkKind::External, None, Some("Site".to_owned())),
            (
                LinkKind::Embed,
                Some("img/a%20b.png".to_owned()),
                Some("alt *text*".to_owned())
            ),
        ]
    );
}

#[test]
fn lists_tasks_headings_and_callouts_are_recognized() {
    let output = rendered(
        "{{ title | h2 }}\n\n{{ todo | list:task }}\n\n{{ steps | list:numbered }}\n\n\
         {{ note | callout:(\"tip\", \"Remember\") }}\n",
        r#"{"title": "Plan", "todo": ["Write #draft", ["Review [[Spec]]"]],
            "steps": ["One", "Two"], "note": "See [[Guide]]\nsecond line"}"#,
    );
    let parsed = parse_document(&output, &VaultConfig::default());
    let headings: Vec<_> = parsed
        .headings
        .iter()
        .map(|heading| (heading.level, heading.text.as_str()))
        .collect();
    assert_eq!(headings, [(2, "Plan")]);
    let tasks: Vec<_> = parsed
        .tasks
        .iter()
        .map(|task| (task.status_char, task.text.as_str(), task.parent_task_index))
        .collect();
    assert_eq!(
        tasks,
        [
            (' ', "Write #draft", None),
            (' ', "Review [[Spec]]", Some(0))
        ]
    );
    let tags: Vec<_> = parsed
        .tags
        .iter()
        .map(|tag| tag.tag_text.as_str())
        .collect();
    assert_eq!(tags, ["draft"]);
    let items: Vec<_> = parsed
        .list_items
        .iter()
        .filter(|item| !item.is_task)
        .map(|item| (item.symbol.as_str(), item.text.as_str()))
        .collect();
    assert_eq!(items, [("1.", "One"), ("2.", "Two")]);
    let targets: Vec<_> = links(&output)
        .into_iter()
        .map(|(_, target, _)| target)
        .collect();
    assert_eq!(targets, ["Spec", "Guide"]);
}

#[test]
fn tables_keep_aliased_wikilinks_in_their_cells() {
    let output = rendered(
        "{{ rows | table }}\n\n{{ rows | table_pretty }}\n",
        r#"{"rows": [{"page": "[[Alpha|First]]", "n": 1}, {"page": "[[Beta]]", "n": 2}]}"#,
    );
    assert!(output.contains("[[Alpha\\|First]]"), "{output}");
    let found = links(&output);
    let expected = [
        (
            LinkKind::Wikilink,
            "Alpha".to_owned(),
            Some("First".to_owned()),
        ),
        (LinkKind::Wikilink, "Beta".to_owned(), None),
    ];
    assert_eq!(found, [expected.clone(), expected].concat());
}

#[test]
fn escaped_and_fenced_text_stays_inert() {
    let output = rendered(
        "{{ text | escape_md }}\n\n{{ text | code }}\n\n{{ block | code:\"md\" }}\n\n\
         {{ block | code_block }}\n\n{{ text | strip_md }}\n",
        r#"{"text": "[[Hidden]] #tag [x](y.md)", "block": "[[Fenced]]\n#fenced\n```\nnested fence"}"#,
    );
    let parsed = parse_document(&output, &VaultConfig::default());
    assert!(parsed.links.is_empty(), "{:?}\n{output}", parsed.links);
    // strip_md keeps the words and the tag; nothing else leaks one.
    let tags: Vec<_> = parsed
        .tags
        .iter()
        .map(|tag| tag.tag_text.as_str())
        .collect();
    assert_eq!(tags, ["tag"], "{output}");
}

/// The comment filter hides text from rendering. Links inside a comment are
/// still indexed, with the `LinkInComment` diagnostic Vulcan reports for
/// every commented link, and the comment's text stays out of search.
#[test]
fn commented_text_is_a_comment_region() {
    let output = rendered(
        "Before {{ text | comment }} after\n\n{{ block | comment }}\n",
        r#"{"text": "secret [[Hidden]]", "block": "line one\nline two"}"#,
    );
    let parsed = parse_document(&output, &VaultConfig::default());
    assert_eq!(parsed.comment_regions.len(), 2, "{output}");
    assert_eq!(parsed.links.len(), 1);
    assert!(parsed
        .diagnostics
        .iter()
        .any(|diagnostic| diagnostic.kind == crate::parser::ParseDiagnosticKind::LinkInComment));
    let chunks: String = parsed
        .chunk_texts
        .iter()
        .map(|chunk| chunk.content.as_str())
        .collect();
    assert!(
        !chunks.contains("secret") && !chunks.contains("line one"),
        "{chunks}"
    );
}

#[test]
fn footnotes_blockquotes_and_math_render_as_markdown() {
    let output = rendered(
        "Text[^first-note] and [^1].\n\n{{ notes | footnote }}\n\n{{ list | footnote }}\n\n\
         {{ quote | blockquote }}\n\n{{ formula | math_block }}\n",
        r#"{"notes": {"First Note": "See [[Source]]"}, "list": ["Numbered", "Second"],
            "quote": ["Outer", ["Inner [[Q]]"]], "formula": "a^2 + b^2"}"#,
    );
    assert!(output.contains("[^first-note]: See [[Source]]"), "{output}");
    assert!(
        output.contains("[^1]: Numbered\n\n[^2]: Second"),
        "{output}"
    );
    assert!(output.contains("> > Inner [[Q]]"), "{output}");
    assert!(output.contains("$$\na^2 + b^2\n$$"), "{output}");
    let targets: Vec<_> = links(&output)
        .into_iter()
        .map(|(_, target, _)| target)
        .collect();
    assert_eq!(targets, ["Source", "Q"]);
}

/// The whole path: a rendered note in a vault, scanned, with its links
/// resolved and its properties indexed.
#[test]
#[allow(clippy::too_many_lines)]
fn a_rendered_note_indexes_with_resolved_links_and_properties() {
    let temp = TempDir::new().expect("temp dir");
    let root = temp.path();
    let paths = VaultPaths::new(root);
    fs::create_dir_all(paths.vulcan_dir()).expect("vulcan dir");
    fs::create_dir_all(root.join("People")).expect("folder");
    fs::write(root.join("People/Ada Lovelace.md"), "# Ada\n").expect("note");
    fs::write(root.join("Engines.md"), "# Engines\n").expect("note");
    fs::write(root.join("cover.png"), [0_u8; 8]).expect("image");
    let note = rendered(
        "---\n{{ meta | yaml }}\n---\n{{ title | h1 }}\n\nBy {{ author | wikilink:\"Ada\" }} ({{ file | link:\"profile\" }}).\n\n\
         {{ cover | embed }}\n\n{{ topics | wikilink | list }}\n",
        r#"{"meta": {"title": "Notes", "authors": ["[[People/Ada Lovelace]]"], "rating": 4},
            "title": "Notes", "author": "People/Ada Lovelace", "file": "People/Ada Lovelace.md",
            "cover": "cover.png",
            "topics": ["Engines", "Missing Page"]}"#,
    );
    fs::write(root.join("Rendered.md"), &note).expect("rendered note");
    scan_vault(&paths, ScanMode::Full).expect("scan");

    let database = CacheDatabase::open(&paths).expect("cache");
    let connection = database.connection();
    let mut statement = connection
        .prepare(
            "SELECT links.link_kind, links.target_path_candidate, links.display_text,
                    links.origin_context, target.path
             FROM links
             JOIN documents AS source ON source.id = links.source_document_id
             LEFT JOIN documents AS target ON target.id = links.resolved_target_id
             WHERE source.path = 'Rendered.md'
             ORDER BY links.byte_offset",
        )
        .expect("query");
    let rows: Vec<LinkRow> = statement
        .query_map([], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
            ))
        })
        .expect("rows")
        .collect::<Result<_, _>>()
        .expect("rows");
    let resolved: Vec<_> = rows
        .iter()
        .map(|(kind, target, display, _, path)| {
            (
                kind.as_str(),
                target.as_deref(),
                display.as_deref(),
                path.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        resolved,
        [
            (
                "wikilink",
                Some("People/Ada Lovelace"),
                None,
                Some("People/Ada Lovelace.md")
            ),
            (
                "wikilink",
                Some("People/Ada Lovelace"),
                Some("Ada"),
                Some("People/Ada Lovelace.md")
            ),
            (
                "markdown",
                Some("People/Ada%20Lovelace.md"),
                Some("profile"),
                Some("People/Ada Lovelace.md")
            ),
            ("embed", Some("cover.png"), None, Some("cover.png")),
            ("wikilink", Some("Engines"), None, Some("Engines.md")),
            ("wikilink", Some("Missing Page"), None, None),
        ]
    );
    assert_ne!(rows[0].3, "body", "the first link comes from frontmatter");

    let properties: String = connection
        .query_row(
            "SELECT canonical_json FROM properties
             JOIN documents ON documents.id = properties.document_id
             WHERE documents.path = 'Rendered.md'",
            [],
            |row| row.get(0),
        )
        .expect("properties");
    let properties: serde_json::Value = serde_json::from_str(&properties).expect("JSON");
    assert_eq!(
        properties,
        json!({"title": "Notes", "authors": ["[[People/Ada Lovelace]]"], "rating": 4})
    );
    let heading: String = connection
        .query_row(
            "SELECT headings.text FROM headings
             JOIN documents ON documents.id = headings.document_id
             WHERE documents.path = 'Rendered.md'",
            [],
            |row| row.get(0),
        )
        .expect("heading");
    assert_eq!(heading, "Notes");
}
