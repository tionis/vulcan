//! `vulcan doctor --compat silverbullet`: what a vault's SilverBullet space
//! folders hold that SilverBullet and Vulcan read differently, or that
//! only SilverBullet acts on.
//!
//! Read-only and inert: pages are read from disk and scanned with
//! [`super::constructs::page_constructs`]; nothing is evaluated.

use super::constructs::{construct_line, DirectiveKind, FenceKind};
use super::scope::SpaceScopes;
use crate::doctor::{DoctorError, DoctorSilverBulletLink};
use crate::permissions::PermissionFilter;
use crate::VaultPaths;
use serde::Serialize;
use std::path::Path;

/// One place in a page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CompatSite {
    pub document_path: String,
    pub line: usize,
    pub message: String,
}

/// A baked section: generated Markdown that goes stale when its
/// expression's result changes. Vulcan indexes and publishes the body as
/// written and keeps the expression.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CompatGeneratedRegion {
    pub document_path: String,
    pub line: usize,
    pub expression: String,
}

/// A `${…}` directive, whose output only SilverBullet computes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CompatRuntimeOutput {
    pub document_path: String,
    pub line: usize,
    /// The directive as written.
    pub source: String,
    /// The page variable it assigns, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub variable: Option<String>,
}

/// A page carrying SilverBullet's `share.*` frontmatter, which routes and
/// rewrites must keep.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CompatShareMetadata {
    pub document_path: String,
    pub keys: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct SilverBulletCompatSummary {
    pub links: usize,
    pub unsupported_syntax: usize,
    pub generated_regions: usize,
    pub runtime_output: usize,
    pub inactive_blocks: usize,
    pub control_files: usize,
    pub share_metadata: usize,
}

/// The report `vulcan doctor --compat silverbullet` prints.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct SilverBulletCompatReport {
    /// The vault folders read as spaces.
    pub space_folders: Vec<String>,
    pub summary: SilverBulletCompatSummary,
    /// Links SilverBullet and Obsidian resolve differently.
    pub links: Vec<DoctorSilverBulletLink>,
    /// Constructs SilverBullet would not read as written: unclosed
    /// directives and baked sections, data blocks shadowing a built-in tag.
    pub unsupported_syntax: Vec<CompatSite>,
    pub generated_regions: Vec<CompatGeneratedRegion>,
    pub runtime_output: Vec<CompatRuntimeOutput>,
    /// `space-lua` and `space-style` blocks outside `Library/`, which
    /// SilverBullet 3.0 does not load (its `lint.inactiveBlocks`).
    pub inactive_blocks: Vec<CompatSite>,
    /// Files under a space's `Library/`: SilverBullet's configuration,
    /// scripts, and plugs, which only SilverBullet runs.
    pub control_files: Vec<String>,
    pub share_metadata: Vec<CompatShareMetadata>,
}

/// Builds the report over the indexed files in space folders that `filter`
/// lets the caller read.
pub fn silverbullet_compat_report(
    paths: &VaultPaths,
    filter: Option<&PermissionFilter>,
) -> Result<SilverBulletCompatReport, DoctorError> {
    let config = crate::load_vault_config(paths).config;
    let scopes = SpaceScopes::from_config(&config);
    let mut report = SilverBulletCompatReport {
        space_folders: scopes
            .scopes()
            .iter()
            .map(|scope| scope.folder.clone())
            .collect(),
        ..SilverBulletCompatReport::default()
    };
    if scopes.is_empty() {
        return Ok(report);
    }
    let readable = |path: &str| filter.is_none_or(|filter| filter.is_allowed(path));
    report.links = crate::doctor::doctor_vault(paths)?
        .silverbullet_links
        .into_iter()
        .filter(|link| readable(&link.document_path))
        .collect();

    let Some(connection) = crate::doctor::open_existing_cache(paths)? else {
        return Ok(report);
    };
    let mut statement = connection.prepare("SELECT path FROM documents ORDER BY path")?;
    let files = statement
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    for path in files {
        let Some(scope) = scopes.scope_of(&path) else {
            continue;
        };
        if !readable(&path) {
            continue;
        }
        let library = scope.space_path(&path).starts_with("Library/");
        if library {
            report.control_files.push(path.clone());
        }
        if !Path::new(&path)
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
        {
            continue;
        }
        let Ok(source) = crate::paths::secure_read_to_string(paths.vault_root(), Path::new(&path))
        else {
            continue;
        };
        add_page(&mut report, &path, &source, library, &config);
    }
    report.summary = SilverBulletCompatSummary {
        links: report.links.len(),
        unsupported_syntax: report.unsupported_syntax.len(),
        generated_regions: report.generated_regions.len(),
        runtime_output: report.runtime_output.len(),
        inactive_blocks: report.inactive_blocks.len(),
        control_files: report.control_files.len(),
        share_metadata: report.share_metadata.len(),
    };
    Ok(report)
}

fn add_page(
    report: &mut SilverBulletCompatReport,
    path: &str,
    source: &str,
    library: bool,
    config: &crate::VaultConfig,
) {
    let constructs = super::page_constructs(source);
    let site = |offset: usize, message: String| CompatSite {
        document_path: path.to_string(),
        line: construct_line(source, offset),
        message,
    };
    for problem in &constructs.problems {
        report
            .unsupported_syntax
            .push(site(problem.range.start, problem.message.clone()));
    }
    for section in &constructs.baked_sections {
        report.generated_regions.push(CompatGeneratedRegion {
            document_path: path.to_string(),
            line: construct_line(source, section.range.start),
            expression: section.expression.clone(),
        });
    }
    for directive in &constructs.directives {
        report.runtime_output.push(CompatRuntimeOutput {
            document_path: path.to_string(),
            line: construct_line(source, directive.range.start),
            source: source[directive.range.clone()].to_string(),
            variable: match &directive.kind {
                DirectiveKind::Assignment { name, .. } => Some(name.clone()),
                DirectiveKind::Expression => None,
            },
        });
    }
    if !library {
        for fence in &constructs.fences {
            let kind = match fence.kind {
                FenceKind::SpaceLua => "space-lua",
                FenceKind::SpaceStyle => "space-style",
                FenceKind::DataBlock { .. } => continue,
            };
            report.inactive_blocks.push(site(
                fence.range.start,
                format!("Not loaded: `{kind}` only runs from pages under Library/"),
            ));
        }
    }
    let keys = share_keys(&crate::parser::parse_document_at(source, config, path));
    if !keys.is_empty() {
        report.share_metadata.push(CompatShareMetadata {
            document_path: path.to_string(),
            keys,
        });
    }
}

/// The `share` frontmatter keys of a page: `share.*` keys at the top level
/// and the keys of a `share` mapping, as dotted names.
fn share_keys(parsed: &crate::ParsedDocument) -> Vec<String> {
    let Some(yaml_serde::Value::Mapping(mapping)) = parsed.frontmatter.as_ref() else {
        return Vec::new();
    };
    let mut keys = Vec::new();
    for (key, value) in mapping {
        let Some(key) = key.as_str() else {
            continue;
        };
        if key.starts_with("share.") {
            keys.push(key.to_string());
        } else if key == "share" {
            match value {
                yaml_serde::Value::Mapping(inner) => keys.extend(
                    inner
                        .keys()
                        .filter_map(yaml_serde::Value::as_str)
                        .map(|inner| format!("share.{inner}")),
                ),
                _ => keys.push("share".to_string()),
            }
        }
    }
    keys.sort();
    keys
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_what_only_silverbullet_reads() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for (path, text) in [
            (".vulcan/config.toml", "[silverbullet]\nspaces = [\"Space\"]\n"),
            (
                "Space/Page.md",
                "---\nshare:\n  uri: https://x\nshare.mode: pull\n---\n\
                 ${count = 2} ${open\n\n<!--#lua query[[from index.tag \"t\"]] -->\nbody\n<!--/lua-->\n\n\
                 ```space-lua\nx = 1\n```\n\n```#page\nname: a\n```\n",
            ),
            ("Space/Library/Config.md", "```space-lua\nconfig.set(\"x\", 1)\n```\n"),
            ("Space/Library/my.plug.js", "x"),
            ("Outside.md", "${outside} ```space-lua\n```\n"),
        ] {
            let target = root.join(path);
            std::fs::create_dir_all(target.parent().unwrap()).unwrap();
            std::fs::write(target, text).unwrap();
        }
        let paths = VaultPaths::new(root);
        crate::scan_vault(&paths, crate::ScanMode::Full).unwrap();
        let report = silverbullet_compat_report(&paths, None).unwrap();
        assert_eq!(report.space_folders, ["Space"]);
        assert_eq!(
            report
                .runtime_output
                .iter()
                .map(|output| (output.source.as_str(), output.variable.as_deref()))
                .collect::<Vec<_>>(),
            [("${count = 2}", Some("count"))]
        );
        assert_eq!(report.generated_regions.len(), 1);
        assert_eq!(
            report.generated_regions[0].expression,
            "query[[from index.tag \"t\"]]"
        );
        assert_eq!(report.inactive_blocks.len(), 1);
        assert_eq!(report.inactive_blocks[0].document_path, "Space/Page.md");
        assert_eq!(
            report.control_files,
            ["Space/Library/Config.md", "Space/Library/my.plug.js"]
        );
        assert_eq!(
            report.unsupported_syntax.len(),
            2,
            "{:?}",
            report.unsupported_syntax
        );
        assert_eq!(
            report.share_metadata,
            [CompatShareMetadata {
                document_path: "Space/Page.md".into(),
                keys: vec!["share.mode".into(), "share.uri".into()],
            }]
        );
        assert_eq!(report.summary.control_files, 2);

        // A vault without space folders reports nothing.
        std::fs::write(root.join(".vulcan/config.toml"), "").unwrap();
        let report = silverbullet_compat_report(&paths, None).unwrap();
        assert_eq!(report, SilverBulletCompatReport::default());
    }
}
