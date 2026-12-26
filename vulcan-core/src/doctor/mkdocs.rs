//! MkDocs publish awareness: problems that only show on the site MkDocs
//! builds from the vault. MkDocs publishes the files inside its `docs_dir`,
//! so a `nav` entry naming a missing file or a file outside `docs_dir`, and a
//! link from a page to a vault file outside `docs_dir`, break on the site
//! while the vault itself is fine.
//!
//! The checks run when the vault is the `docs_dir` of an enclosing MkDocs
//! project or contains it (a vault at the project root). Links climbing above
//! a vault that is the `docs_dir` are already reported as
//! `outside-vault-link`, so the link check covers project-root vaults.

use super::{DoctorDiagnosticIssue, DoctorError};
use crate::vault_discovery::{enclosing_mkdocs_project, MkDocsProject};
use crate::VaultPaths;
use rusqlite::Connection;
use std::fs;
use std::path::{Component, Path, PathBuf};
use yaml_serde::Value;

/// A `nav` entry names no file inside `docs_dir`.
pub const MKDOCS_NAV_MISSING: &str = "mkdocs-nav-missing";
/// A `nav` entry climbs out of `docs_dir`.
pub const MKDOCS_NAV_OUTSIDE_DOCS: &str = "mkdocs-nav-outside-docs";
/// A link from a page inside `docs_dir` resolves to a vault file outside it.
pub const MKDOCS_LINK_OUTSIDE_DOCS: &str = "mkdocs-link-outside-docs";
/// The MkDocs configuration does not parse, so `nav` was not checked.
pub const MKDOCS_CONFIG_UNREADABLE: &str = "mkdocs-config-unreadable";

/// The MkDocs issues of the vault, empty when no enclosing MkDocs project
/// publishes it. The link check needs the cache and is skipped without one.
pub(super) fn mkdocs_issues(
    paths: &VaultPaths,
    connection: Option<&Connection>,
) -> Result<Vec<DoctorDiagnosticIssue>, DoctorError> {
    let vault_root = canonical(paths.vault_root());
    let Some(project) = enclosing_mkdocs_project(&vault_root) else {
        return Ok(Vec::new());
    };
    let docs_dir = canonical(&project.docs_dir);
    let Ok(docs_prefix) = docs_dir.strip_prefix(&vault_root) else {
        // The vault lies inside docs_dir or beside it: it is not the site.
        return Ok(Vec::new());
    };
    let docs_prefix = slash_path(docs_prefix);
    let mut issues = nav_issues(&vault_root, &project, &docs_dir, &docs_prefix);
    if let (Some(connection), false) = (connection, docs_prefix.is_empty()) {
        issues.extend(link_issues(connection, &docs_prefix)?);
    }
    Ok(issues)
}

fn nav_issues(
    vault_root: &Path,
    project: &MkDocsProject,
    docs_dir: &Path,
    docs_prefix: &str,
) -> Vec<DoctorDiagnosticIssue> {
    let config_path = display_path(vault_root, &canonical(&project.config_file));
    let docs_name = if docs_prefix.is_empty() {
        project.docs_dir.file_name().map_or_else(
            || "docs_dir".to_string(),
            |name| name.to_string_lossy().into(),
        )
    } else {
        docs_prefix.to_string()
    };
    let Ok(source) = fs::read_to_string(&project.config_file) else {
        return Vec::new();
    };
    // MkDocs configuration carries Python and `!ENV` tags; they parse as
    // tagged values, which nav never needs.
    let config = match yaml_serde::from_str::<Value>(&source) {
        Ok(config) => config,
        Err(error) => {
            return vec![DoctorDiagnosticIssue {
                document_path: Some(config_path),
                message: format!(
                    "MkDocs configuration does not parse, so its nav was not checked: {error}"
                ),
                code: Some(MKDOCS_CONFIG_UNREADABLE.to_string()),
                ..Default::default()
            }];
        }
    };
    let mut entries = Vec::new();
    if let Some(nav) = config.get("nav") {
        collect_nav_paths(nav, &mut entries);
    }
    let mut lines = NavLines::new(&source);
    let mut issues = Vec::new();
    for entry in entries {
        let line = lines.find(&entry);
        let (code, message) = match nav_target(docs_dir, &entry) {
            NavTarget::External | NavTarget::File => continue,
            NavTarget::Outside => (
                MKDOCS_NAV_OUTSIDE_DOCS,
                format!(
                    "MkDocs nav entry `{entry}` points outside `{docs_name}/`; MkDocs only publishes files inside docs_dir"
                ),
            ),
            NavTarget::Missing => (
                MKDOCS_NAV_MISSING,
                format!("MkDocs nav entry `{entry}` names no file in `{docs_name}/`"),
            ),
        };
        issues.push(DoctorDiagnosticIssue {
            document_path: Some(config_path.clone()),
            message,
            line,
            code: Some(code.to_string()),
            ..Default::default()
        });
    }
    issues
}

/// The page paths of a `nav` tree: bare strings and `Title: path` entries,
/// with sections (`Title: [...]`) walked. Tagged values are skipped.
fn collect_nav_paths(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::String(path) => out.push(path.clone()),
        Value::Sequence(items) => {
            for item in items {
                collect_nav_paths(item, out);
            }
        }
        Value::Mapping(mapping) => {
            for (_, item) in mapping {
                collect_nav_paths(item, out);
            }
        }
        _ => {}
    }
}

enum NavTarget {
    /// A URL or absolute path, which MkDocs links to as written.
    External,
    File,
    Missing,
    Outside,
}

fn nav_target(docs_dir: &Path, entry: &str) -> NavTarget {
    if entry.starts_with('/') || entry.starts_with('#') || has_scheme(entry) {
        return NavTarget::External;
    }
    let mut depth = 0_usize;
    for component in Path::new(entry).components() {
        match component {
            Component::Normal(_) => depth += 1,
            Component::ParentDir if depth == 0 => return NavTarget::Outside,
            Component::ParentDir => depth -= 1,
            Component::CurDir => {}
            Component::RootDir | Component::Prefix(_) => return NavTarget::External,
        }
    }
    if docs_dir.join(entry).is_file() {
        NavTarget::File
    } else {
        NavTarget::Missing
    }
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

/// Finds the 1-based lines of nav entries in order, so repeated entries get
/// successive lines.
struct NavLines<'a> {
    lines: Vec<&'a str>,
    next: usize,
}

impl<'a> NavLines<'a> {
    fn new(source: &'a str) -> Self {
        let lines = source.lines().collect::<Vec<_>>();
        let next = lines
            .iter()
            .position(|line| line.starts_with("nav:"))
            .unwrap_or_default();
        Self { lines, next }
    }

    fn find(&mut self, entry: &str) -> Option<usize> {
        let offset = self.lines[self.next..]
            .iter()
            .position(|line| line.contains(entry))?;
        let index = self.next + offset;
        self.next = index + 1;
        Some(index + 1)
    }
}

fn link_issues(
    connection: &Connection,
    docs_prefix: &str,
) -> Result<Vec<DoctorDiagnosticIssue>, DoctorError> {
    let mut statement = connection.prepare(
        "SELECT source.path, links.raw_text, links.byte_offset, target.path
         FROM links
         JOIN documents AS source ON source.id = links.source_document_id
         JOIN documents AS target ON target.id = links.resolved_target_id
         WHERE links.link_kind IN ('wikilink', 'markdown', 'embed')
           AND links.origin_context = 'body'
           AND source.extension = 'md'
         ORDER BY source.path, links.byte_offset",
    )?;
    let rows = statement.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, i64>(2)?,
            row.get::<_, String>(3)?,
        ))
    })?;
    let mut issues = Vec::new();
    for row in rows {
        let (source, raw_text, byte_offset, target) = row?;
        if !under(&source, docs_prefix) || under(&target, docs_prefix) {
            continue;
        }
        let start = usize::try_from(byte_offset).unwrap_or_default();
        issues.push(DoctorDiagnosticIssue {
            document_path: Some(source),
            message: format!(
                "Link to `{target}` leaves `{docs_prefix}/`; MkDocs does not publish it, so the link breaks on the site"
            ),
            byte_range: Some(super::DoctorByteRange {
                start,
                end: start + raw_text.len(),
            }),
            code: Some(MKDOCS_LINK_OUTSIDE_DOCS.to_string()),
            ..Default::default()
        });
    }
    Ok(issues)
}

fn under(path: &str, prefix: &str) -> bool {
    path.strip_prefix(prefix)
        .is_some_and(|rest| rest.starts_with('/'))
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

/// `path` relative to the vault root, climbing with `..` when the vault lies
/// below it (the configuration of a vault that is the `docs_dir`).
fn display_path(vault_root: &Path, path: &Path) -> String {
    let mut base = vault_root;
    let mut climbs = 0;
    loop {
        if let Ok(rest) = path.strip_prefix(base) {
            let mut parts = vec![".."; climbs];
            let rest = slash_path(rest);
            parts.push(&rest);
            return parts.join("/");
        }
        let Some(parent) = base.parent() else {
            return path.to_string_lossy().into_owned();
        };
        base = parent;
        climbs += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nav_paths_walk_sections_and_skip_tags() {
        let config: Value = yaml_serde::from_str(
            "site_name: Demo\n\
             markdown_extensions:\n  - pymdownx.emoji:\n      emoji_index: !!python/name:material.extensions.emoji.twemoji\n\
             nav:\n  - index.md\n  - Guide:\n      - Intro: guide/intro.md\n      - guide/more.md\n  - Home: https://example.com\n",
        )
        .expect("config with Python tags parses");
        let mut paths = Vec::new();
        collect_nav_paths(config.get("nav").expect("nav"), &mut paths);
        assert_eq!(
            paths,
            [
                "index.md",
                "guide/intro.md",
                "guide/more.md",
                "https://example.com"
            ]
        );
    }

    #[test]
    fn nav_targets_tell_external_outside_and_missing_apart() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::create_dir_all(dir.path().join("guide")).expect("guide");
        fs::write(dir.path().join("guide/intro.md"), "# Intro\n").expect("page");
        let target = |entry| nav_target(dir.path(), entry);
        assert!(matches!(target("guide/intro.md"), NavTarget::File));
        assert!(matches!(
            target("./guide/../guide/intro.md"),
            NavTarget::File
        ));
        assert!(matches!(target("guide/gone.md"), NavTarget::Missing));
        assert!(matches!(target("guide"), NavTarget::Missing));
        assert!(matches!(target("../README.md"), NavTarget::Outside));
        assert!(matches!(
            target("guide/../../README.md"),
            NavTarget::Outside
        ));
        assert!(matches!(target("https://example.com"), NavTarget::External));
        assert!(matches!(
            target("mailto:me@example.com"),
            NavTarget::External
        ));
        assert!(matches!(target("/api/"), NavTarget::External));
    }

    #[test]
    fn display_paths_climb_above_the_vault() {
        let root = Path::new("/repo/docs");
        assert_eq!(
            display_path(root, Path::new("/repo/mkdocs.yml")),
            "../mkdocs.yml"
        );
        assert_eq!(
            display_path(Path::new("/repo"), Path::new("/repo/mkdocs.yml")),
            "mkdocs.yml"
        );
    }
}
