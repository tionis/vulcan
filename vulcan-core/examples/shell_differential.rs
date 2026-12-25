//! The categorised differential run of wiki shell slice 5
//! (docs/specs/wiki-shell.md §9): over a scanned vault, compare the
//! renderer before and after the document tree, and the parser's index
//! rows with the rows derived from the tree. Prints counts only, never
//! note text or paths, so the report can be shared from a private vault.
//!
//! ```sh
//! cp -r ~/vault /tmp/vault-copy && vulcan --root /tmp/vault-copy scan
//! cargo run --release -p vulcan-core --example shell_differential -- /tmp/vault-copy
//! ```
//!
//! For looking into a class locally, `SHELL_DIFF_SHOW=<class prefix>`
//! prints the paths and differing words of its notes to stderr.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::{Duration, Instant};

use vulcan_core::html::{HtmlRenderOptions, VaultHtmlRenderer};
use vulcan_core::parser::tree::parse_tree;
use vulcan_core::{load_vault_config, parse_document, VaultPaths};

#[derive(Default)]
struct Report {
    notes: usize,
    /// Notes with a difference of the class, and the differing items.
    classes: BTreeMap<String, (usize, usize)>,
    legacy_time: Duration,
    tree_time: Duration,
}

impl Report {
    fn add(&mut self, counts: BTreeMap<String, usize>) {
        for (class, items) in counts {
            let entry = self.classes.entry(class).or_default();
            entry.0 += 1;
            entry.1 += items;
        }
    }
}

fn main() {
    let root = std::env::args()
        .nth(1)
        .expect("usage: shell_differential <scanned vault>");
    let paths = VaultPaths::new(Path::new(&root));
    let config = load_vault_config(&paths).config;
    let renderer = VaultHtmlRenderer::load(&paths);
    let notes = vulcan_core::properties::load_note_index(&paths)
        .expect("the vault must be scanned")
        .into_values()
        .map(|note| note.document_path)
        .filter(|path| path.to_ascii_lowercase().ends_with(".md"))
        .collect::<Vec<_>>();
    let mut report = Report::default();
    for path in notes {
        let Ok(source) = std::fs::read_to_string(paths.vault_root().join(&path)) else {
            continue;
        };
        report.notes += 1;
        let options = HtmlRenderOptions {
            source_path: Some(&path),
            full_document: true,
            ..HtmlRenderOptions::default()
        };
        let started = Instant::now();
        let legacy = renderer.render_legacy(&source, &options);
        report.legacy_time += started.elapsed();
        let started = Instant::now();
        let tree = renderer.render(&source, &options);
        report.tree_time += started.elapsed();
        let mut counts = BTreeMap::new();
        html_differences(&legacy.html, &tree.html, &mut counts);
        if legacy.headings.len() != tree.headings.len() {
            *counts.entry("html: heading count".to_string()).or_default() += 1;
        }
        row_differences(&source, &config, &mut counts);
        if let Ok(prefix) = std::env::var("SHELL_DIFF_SHOW") {
            if counts.keys().any(|class| class.starts_with(&prefix)) {
                eprintln!("{path}: {:?}", counts.keys().collect::<Vec<_>>());
                let before = visible_words(&legacy.html);
                let after = visible_words(&tree.html);
                let only = |a: &[String], b: &[String]| {
                    a.iter()
                        .filter(|word| !b.contains(word))
                        .take(12)
                        .cloned()
                        .collect::<Vec<_>>()
                };
                eprintln!("  only before: {:?}", only(&before, &after));
                eprintln!("  only after: {:?}", only(&after, &before));
                for (old, new) in anchors(&legacy.html).iter().zip(anchors(&tree.html)) {
                    if old.0.as_deref().map(|href| href.split('#').next())
                        != new.0.as_deref().map(|href| href.split('#').next())
                    {
                        eprintln!("  link {:?} -> {:?}", old.0, new.0);
                    }
                }
            }
        }
        report.add(counts);
    }
    println!("notes compared: {}", report.notes);
    println!(
        "render time: legacy {:.2?}, tree {:.2?}",
        report.legacy_time, report.tree_time
    );
    println!("class: notes, items");
    for (class, (notes, items)) in &report.classes {
        println!("{class}: {notes}, {items}");
    }
}

/// The text a reader sees, as words.
fn visible_words(html: &str) -> Vec<String> {
    let mut text = String::new();
    let mut in_tag = false;
    for character in html.chars() {
        match character {
            '<' => {
                in_tag = true;
                text.push(' ');
            }
            '>' => in_tag = false,
            _ if !in_tag => text.push(character),
            _ => {}
        }
    }
    let text = text
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&nbsp;", " ");
    text.split_whitespace().map(ToOwned::to_owned).collect()
}

/// `<a …>` elements as (href or none, class) pairs.
fn anchors(html: &str) -> Vec<(Option<String>, bool)> {
    let mut found = Vec::new();
    let mut rest = html;
    while let Some(at) = rest.find("<a") {
        let tag_end = rest[at..].find('>').map_or(rest.len(), |end| at + end);
        let tag = &rest[at..tag_end];
        if tag.starts_with("<a ") || tag == "<a" {
            let href = tag.split_once("href=\"").map(|(_, value)| {
                value
                    .split_once('"')
                    .map_or(value, |(href, _)| href)
                    .replace("&amp;", "&")
            });
            found.push((href, tag.contains("is-unresolved")));
        }
        rest = &rest[tag_end..];
    }
    found
}

fn word_class(word: &str) -> &'static str {
    if word.contains("==") {
        "highlight marker"
    } else if word.starts_with("[!") {
        "callout marker"
    } else if word.starts_with('^') && word.len() > 1 {
        "block anchor"
    } else if word.len() <= 4 && word.starts_with('[') && word.ends_with(']') {
        "task status"
    } else if word.contains("%%") {
        "comment marker"
    } else if word == "↩" || word.chars().all(|c| c.is_ascii_digit()) {
        "footnote"
    } else if word.starts_with('#') {
        "tag"
    } else if word.starts_with("[^") {
        "footnote reference"
    } else {
        "other"
    }
}

fn html_differences(legacy: &str, tree: &str, counts: &mut BTreeMap<String, usize>) {
    let mut words = BTreeMap::<String, i64>::new();
    for word in visible_words(legacy) {
        *words.entry(word).or_default() += 1;
    }
    for word in visible_words(tree) {
        *words.entry(word).or_default() -= 1;
    }
    for (word, count) in words {
        if count == 0 {
            continue;
        }
        let side = if count > 0 {
            "only before"
        } else {
            "only after"
        };
        let class = format!("text {side}: {}", word_class(&word));
        *counts.entry(class).or_default() += usize::try_from(count.unsigned_abs()).unwrap_or(0);
    }
    let before = anchors(legacy);
    let after = anchors(tree);
    if before.len() != after.len() {
        *counts.entry("links: count".to_string()).or_default() +=
            before.len().abs_diff(after.len());
        return;
    }
    for ((old_href, old_unresolved), (new_href, new_unresolved)) in before.iter().zip(&after) {
        let class = match (old_href, new_href) {
            _ if old_unresolved != new_unresolved => "links: resolution",
            (Some(old), Some(new)) if old == new => continue,
            (Some(old), Some(new)) if old.split('#').next() == new.split('#').next() => {
                "links: fragment"
            }
            (Some(_), Some(_)) => "links: target",
            (Some(_), None) => "links: href dropped",
            (None, Some(_)) => "links: href added",
            (None, None) => continue,
        };
        *counts.entry(class.to_string()).or_default() += 1;
    }
}

fn row_differences(
    source: &str,
    config: &vulcan_core::VaultConfig,
    counts: &mut BTreeMap<String, usize>,
) {
    let parsed = parse_document(source, config);
    let tree = parse_tree(source);
    let rows = tree.rows(source);
    let hidden = |offset: usize| {
        tree.comments
            .iter()
            .any(|comment| comment.contains(&offset))
    };
    let mut compare = |kind: &str, index: Vec<(usize, String)>, derived: Vec<(usize, String)>| {
        let mut rows = BTreeMap::<(usize, String), i64>::new();
        for row in index {
            *rows.entry(row).or_default() += 1;
        }
        for row in derived {
            *rows.entry(row).or_default() -= 1;
        }
        for ((offset, _), count) in rows {
            if count == 0 {
                continue;
            }
            let side = if count > 0 {
                "only parser"
            } else {
                "only tree"
            };
            let reason = if hidden(offset) {
                "in a comment"
            } else {
                "other"
            };
            *counts
                .entry(format!("rows {kind} {side}: {reason}"))
                .or_default() += 1;
        }
    };
    let link = |link: &vulcan_core::RawLink| {
        (
            link.byte_offset,
            format!(
                "{:?} {:?} {:?} {:?} {}",
                link.link_kind,
                link.target_path_candidate,
                link.target_heading,
                link.target_block,
                link.is_note_embed
            ),
        )
    };
    compare(
        "link",
        parsed
            .links
            .iter()
            .filter(|link| link.origin_context != vulcan_core::OriginContext::Frontmatter)
            .map(link)
            .collect(),
        rows.links.iter().map(link).collect(),
    );
    compare(
        "tag",
        parsed
            .tags
            .iter()
            .filter(|tag| source[tag.byte_offset..].starts_with('#'))
            .map(|tag| (tag.byte_offset, tag.tag_text.clone()))
            .collect(),
        rows.tags
            .iter()
            .map(|tag| (tag.byte_offset, tag.tag_text.clone()))
            .collect(),
    );
    compare(
        "heading",
        parsed
            .headings
            .iter()
            .map(|heading| (heading.byte_offset, heading.text.clone()))
            .collect(),
        rows.headings
            .iter()
            .map(|heading| (heading.byte_offset, heading.text.clone()))
            .collect(),
    );
    compare(
        "block ref",
        parsed
            .block_refs
            .iter()
            .map(|block_ref| (0, block_ref.block_id_text.clone()))
            .collect(),
        rows.block_refs
            .iter()
            .map(|block_ref| (0, block_ref.block_id_text.clone()))
            .collect(),
    );
}
