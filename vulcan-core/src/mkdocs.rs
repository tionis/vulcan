//! MkDocs `nav`: the page order, titles, and sections an enclosing MkDocs
//! project gives the vault it publishes. `vulcan doctor` checks the entries
//! (`doctor/mkdocs.rs`); `vulcan site build` orders its explorer and its
//! previous and next links by them.
//!
//! The configuration is read as untyped YAML: MkDocs files commonly carry
//! Python and `!ENV` tags, which parse as tagged values that `nav` never
//! needs.

use crate::vault_discovery::{enclosing_mkdocs_project, MkDocsProject};
use serde::Serialize;
use std::collections::HashSet;
use std::fs;
use std::path::{Component, Path, PathBuf};
use yaml_serde::Value;

/// One `nav` item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MkDocsNavItem {
    /// A page or a link: `path.md`, `Title: path.md`, or `Title: https://…`.
    Entry {
        title: Option<String>,
        target: String,
    },
    /// `Title: [...]`.
    Section {
        title: String,
        children: Vec<MkDocsNavItem>,
    },
}

/// What a nav entry's target names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MkDocsNavTarget {
    /// A URL or an absolute path, which MkDocs links to as written.
    External,
    /// A file path relative to `docs_dir`, normalized (no `.` or `..`).
    Page(String),
    /// A path climbing out of `docs_dir`.
    Outside,
}

/// The `nav` of the MkDocs configuration in `source`: `None` without a
/// `nav` key, an error when the configuration does not parse.
pub fn parse_mkdocs_nav(source: &str) -> Result<Option<Vec<MkDocsNavItem>>, String> {
    let config = yaml_serde::from_str::<Value>(source).map_err(|error| error.to_string())?;
    Ok(config.get("nav").map(|nav| {
        let mut items = Vec::new();
        collect_items(nav, &mut items);
        items
    }))
}

/// Bare strings are entries, `Title: value` mappings are titled entries or,
/// with a list value, sections; nested lists are flattened. Tagged and other
/// values are skipped.
fn collect_items(value: &Value, out: &mut Vec<MkDocsNavItem>) {
    match value {
        Value::String(target) => out.push(MkDocsNavItem::Entry {
            title: None,
            target: target.clone(),
        }),
        Value::Sequence(items) => {
            for item in items {
                collect_items(item, out);
            }
        }
        Value::Mapping(mapping) => {
            for (key, item) in mapping {
                let title = key.as_str().map(str::to_string);
                match (title, item) {
                    (title, Value::String(target)) => out.push(MkDocsNavItem::Entry {
                        title,
                        target: target.clone(),
                    }),
                    (Some(title), Value::Sequence(_)) => {
                        let mut children = Vec::new();
                        collect_items(item, &mut children);
                        out.push(MkDocsNavItem::Section { title, children });
                    }
                    (None, item) => collect_items(item, out),
                    _ => {}
                }
            }
        }
        _ => {}
    }
}

/// Every entry of `items` in nav order, sections walked: `(title, target)`.
#[must_use]
pub fn nav_entries(items: &[MkDocsNavItem]) -> Vec<(Option<&str>, &str)> {
    fn walk<'a>(items: &'a [MkDocsNavItem], out: &mut Vec<(Option<&'a str>, &'a str)>) {
        for item in items {
            match item {
                MkDocsNavItem::Entry { title, target } => out.push((title.as_deref(), target)),
                MkDocsNavItem::Section { children, .. } => walk(children, out),
            }
        }
    }
    let mut out = Vec::new();
    walk(items, &mut out);
    out
}

/// Classifies a nav entry's target.
#[must_use]
pub fn classify_nav_target(target: &str) -> MkDocsNavTarget {
    if target.starts_with('/') || target.starts_with('#') || has_scheme(target) {
        return MkDocsNavTarget::External;
    }
    let mut parts = Vec::new();
    for component in Path::new(target).components() {
        match component {
            Component::Normal(part) => parts.push(part.to_string_lossy().into_owned()),
            Component::ParentDir => {
                if parts.pop().is_none() {
                    return MkDocsNavTarget::Outside;
                }
            }
            Component::CurDir => {}
            Component::RootDir | Component::Prefix(_) => return MkDocsNavTarget::External,
        }
    }
    MkDocsNavTarget::Page(parts.join("/"))
}

fn has_scheme(entry: &str) -> bool {
    let Some((scheme, _)) = entry.split_once(':') else {
        return false;
    };
    scheme
        .chars()
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || "+.-".contains(character))
}

/// The MkDocs project that publishes the vault at `vault_root`: the vault is
/// its `docs_dir` or contains it. Returns the project with `docs_dir`
/// relative to the vault root (empty when the vault is the `docs_dir`).
#[must_use]
pub fn publishing_mkdocs_project(vault_root: &Path) -> Option<(MkDocsProject, String)> {
    let vault_root = canonical(vault_root);
    let project = enclosing_mkdocs_project(&vault_root)?;
    let docs_dir = canonical(&project.docs_dir);
    let prefix = slash_path(docs_dir.strip_prefix(&vault_root).ok()?);
    Some((project, prefix))
}

/// The `nav` of the MkDocs project publishing a vault.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VaultMkDocsNav {
    pub project: MkDocsProject,
    /// `docs_dir` relative to the vault root; empty when the vault is the
    /// `docs_dir`.
    pub docs_prefix: String,
    pub items: Vec<MkDocsNavItem>,
}

impl VaultMkDocsNav {
    /// Whether the vault is the project's `docs_dir`.
    #[must_use]
    pub fn vault_is_docs_dir(&self) -> bool {
        self.docs_prefix.is_empty()
    }

    /// The vault-relative path of a page target, `None` for external and
    /// outside targets.
    #[must_use]
    pub fn vault_path(&self, target: &str) -> Option<String> {
        match classify_nav_target(target) {
            MkDocsNavTarget::Page(path) if self.docs_prefix.is_empty() => Some(path),
            MkDocsNavTarget::Page(path) => Some(format!("{}/{path}", self.docs_prefix)),
            MkDocsNavTarget::External | MkDocsNavTarget::Outside => None,
        }
    }

    /// The pages in nav order as `(vault path, nav title)`, each page once
    /// at its first entry, as MkDocs orders previous and next links.
    #[must_use]
    pub fn pages(&self) -> Vec<(String, Option<String>)> {
        let mut seen = HashSet::new();
        nav_entries(&self.items)
            .into_iter()
            .filter_map(|(title, target)| {
                let path = self.vault_path(target)?;
                seen.insert(path.clone())
                    .then(|| (path, title.map(str::to_string)))
            })
            .collect()
    }
}

/// The `nav` of the MkDocs project publishing the vault at `vault_root`:
/// `Ok(None)` when no project publishes it or its configuration has no
/// `nav` (MkDocs then orders pages by file), an error when the configuration
/// cannot be read or parsed.
pub fn load_vault_mkdocs_nav(vault_root: &Path) -> Result<Option<VaultMkDocsNav>, String> {
    let Some((project, docs_prefix)) = publishing_mkdocs_project(vault_root) else {
        return Ok(None);
    };
    let source = fs::read_to_string(&project.config_file)
        .map_err(|error| format!("{}: {error}", project.config_file.display()))?;
    let Some(items) = parse_mkdocs_nav(&source)
        .map_err(|error| format!("{}: {error}", project.config_file.display()))?
    else {
        return Ok(None);
    };
    Ok(Some(VaultMkDocsNav {
        project,
        docs_prefix,
        items,
    }))
}

fn canonical(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn slash_path(path: &Path) -> String {
    path.components()
        .map(|component| component.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(title: Option<&str>, target: &str) -> MkDocsNavItem {
        MkDocsNavItem::Entry {
            title: title.map(str::to_string),
            target: target.to_string(),
        }
    }

    #[test]
    fn nav_parses_entries_and_sections_and_skips_tags() {
        let items = parse_mkdocs_nav(
            "site_name: Demo\n\
             markdown_extensions:\n  - pymdownx.emoji:\n      emoji_index: !!python/name:material.extensions.emoji.twemoji\n\
             nav:\n  - index.md\n  - Guide:\n      - Intro: guide/intro.md\n      - guide/more.md\n  - Home: https://example.com\n",
        )
        .expect("config with Python tags parses")
        .expect("nav");
        assert_eq!(
            items,
            [
                entry(None, "index.md"),
                MkDocsNavItem::Section {
                    title: "Guide".to_string(),
                    children: vec![
                        entry(Some("Intro"), "guide/intro.md"),
                        entry(None, "guide/more.md"),
                    ],
                },
                entry(Some("Home"), "https://example.com"),
            ]
        );
        assert_eq!(
            nav_entries(&items)
                .into_iter()
                .map(|(_, target)| target)
                .collect::<Vec<_>>(),
            [
                "index.md",
                "guide/intro.md",
                "guide/more.md",
                "https://example.com"
            ]
        );
    }

    #[test]
    fn configurations_without_nav_or_unparsable_ones_are_told_apart() {
        assert_eq!(parse_mkdocs_nav("site_name: Demo\n"), Ok(None));
        assert!(parse_mkdocs_nav("nav: [\n").is_err());
    }

    #[test]
    fn targets_tell_external_outside_and_pages_apart() {
        let page = |path: &str| MkDocsNavTarget::Page(path.to_string());
        assert_eq!(
            classify_nav_target("guide/intro.md"),
            page("guide/intro.md")
        );
        assert_eq!(
            classify_nav_target("./guide/../guide/intro.md"),
            page("guide/intro.md")
        );
        assert_eq!(
            classify_nav_target("../README.md"),
            MkDocsNavTarget::Outside
        );
        assert_eq!(
            classify_nav_target("guide/../../README.md"),
            MkDocsNavTarget::Outside
        );
        for external in [
            "https://example.com",
            "mailto:me@example.com",
            "/api/",
            "#top",
        ] {
            assert_eq!(classify_nav_target(external), MkDocsNavTarget::External);
        }
    }

    #[test]
    fn vault_nav_maps_pages_through_the_docs_prefix_once_each() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        fs::create_dir_all(root.join("docs/guide")).expect("docs");
        fs::write(
            root.join("mkdocs.yml"),
            "site_name: Demo\nnav:\n  - Start: index.md\n  - Guide:\n    - guide/intro.md\n    - Again: index.md\n  - ../README.md\n  - Site: https://example.com\n",
        )
        .expect("config");

        let nav = load_vault_mkdocs_nav(&root.join("docs"))
            .expect("loads")
            .expect("docs_dir vault has a nav");
        assert!(nav.vault_is_docs_dir());
        assert_eq!(
            nav.pages(),
            [
                ("index.md".to_string(), Some("Start".to_string())),
                ("guide/intro.md".to_string(), None),
            ]
        );

        let nav = load_vault_mkdocs_nav(root)
            .expect("loads")
            .expect("project-root vault has a nav");
        assert!(!nav.vault_is_docs_dir());
        assert_eq!(nav.pages()[1].0, "docs/guide/intro.md");

        assert_eq!(load_vault_mkdocs_nav(&root.join("docs/guide")), Ok(None));
    }
}
