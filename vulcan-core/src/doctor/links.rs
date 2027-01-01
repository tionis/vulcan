//! Broken Links-style views over a doctor report: filtering link issues by
//! code, source path, and target, and grouping them by folder, file, or
//! target. Pure functions of the report; nothing is stored in the cache.

use super::{DoctorLinkIssue, DoctorReport};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// The codes a link issue can carry, for validating `--code`.
pub const DOCTOR_LINK_CODES: &[&str] = &[
    "unresolved-link",
    "outside-vault-link",
    "ambiguous-link",
    "missing-heading",
    "missing-block",
    "malformed-subpath",
    "missing-anchor",
    "position-out-of-range",
    "broken-embed",
    "broken-canvas-ref",
];

/// How `vulcan doctor --group-by` groups link issues.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DoctorLinkGroupBy {
    /// The folder of the note holding the link (`/` for the vault root).
    Folder,
    /// The note holding the link.
    File,
    /// What the link points at, as written.
    Target,
}

impl DoctorLinkGroupBy {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Folder => "folder",
            Self::File => "file",
            Self::Target => "target",
        }
    }
}

/// Which issues a doctor report keeps. Empty fields keep everything.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DoctorFilter {
    /// Keep only link issues with one of these codes; the sections without
    /// link codes are emptied.
    pub codes: Vec<String>,
    /// Keep only issues in this note or folder (vault-relative, matched on
    /// path components), in every section.
    pub path: Option<String>,
    /// Keep only link issues whose target is this, case-insensitively; the
    /// sections without link targets are emptied.
    pub target: Option<String>,
}

impl DoctorFilter {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.codes.is_empty() && self.path.is_none() && self.target.is_none()
    }

    /// The codes this filter names that no link issue can carry.
    #[must_use]
    pub fn unknown_codes(&self) -> Vec<&str> {
        self.codes
            .iter()
            .map(String::as_str)
            .filter(|code| !DOCTOR_LINK_CODES.contains(code))
            .collect()
    }

    fn links_only(&self) -> bool {
        !self.codes.is_empty() || self.target.is_some()
    }

    fn keeps_path(&self, path: Option<&str>) -> bool {
        let Some(prefix) = self.path.as_deref() else {
            return true;
        };
        let prefix = prefix.trim_start_matches("./").trim_matches('/');
        if prefix.is_empty() {
            return true;
        }
        path.is_some_and(|path| {
            path == prefix
                || path
                    .strip_prefix(prefix)
                    .is_some_and(|rest| rest.starts_with('/'))
        })
    }

    fn keeps_link(&self, issue: &DoctorLinkIssue) -> bool {
        self.keeps_path(issue.document_path.as_deref())
            && (self.codes.is_empty()
                || issue
                    .code
                    .as_deref()
                    .is_some_and(|code| self.codes.iter().any(|wanted| wanted == code)))
            && self
                .target
                .as_deref()
                .is_none_or(|wanted| link_target_key(issue).eq_ignore_ascii_case(wanted))
    }
}

/// Link issues grouped for a Broken Links-style view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DoctorLinkGroups {
    pub group_by: DoctorLinkGroupBy,
    pub groups: Vec<DoctorLinkGroup>,
}

/// The link issues sharing one folder, file, or target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DoctorLinkGroup {
    pub key: String,
    pub count: usize,
    pub issues: Vec<DoctorGroupedLinkIssue>,
}

/// A link issue with the report section it comes from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DoctorGroupedLinkIssue {
    /// `unresolved_links`, `ambiguous_links`, `broken_subpaths`,
    /// `broken_embeds`, `broken_canvas_refs`, or `link_title_placeholders`.
    pub section: &'static str,
    #[serde(flatten)]
    pub issue: DoctorLinkIssue,
}

/// What a link points at, for grouping and `--target`: the target as
/// written, else the note it resolved to, else the raw link.
#[must_use]
pub fn link_target_key(issue: &DoctorLinkIssue) -> &str {
    issue
        .target
        .as_deref()
        .filter(|target| !target.is_empty())
        .or(issue.resolved_path.as_deref())
        .or(issue.raw_text.as_deref())
        .unwrap_or("")
}

fn folder_key(path: Option<&str>) -> String {
    match path.and_then(|path| path.rsplit_once('/')) {
        Some((folder, _)) => folder.to_string(),
        None => "/".to_string(),
    }
}

impl DoctorReport {
    /// The link sections with their names, in report order.
    fn link_sections(&self) -> [(&'static str, &Vec<DoctorLinkIssue>); 6] {
        [
            ("unresolved_links", &self.unresolved_links),
            ("ambiguous_links", &self.ambiguous_links),
            ("broken_subpaths", &self.broken_subpaths),
            ("broken_embeds", &self.broken_embeds),
            ("broken_canvas_refs", &self.broken_canvas_refs),
            ("link_title_placeholders", &self.link_title_placeholders),
        ]
    }

    /// Keep only the issues `filter` selects, with the summary recounted,
    /// so `--fail-on-issues` judges what is left.
    #[must_use]
    pub fn filtered(mut self, filter: &DoctorFilter) -> Self {
        if filter.is_empty() {
            return self;
        }
        for section in [
            &mut self.unresolved_links,
            &mut self.ambiguous_links,
            &mut self.broken_subpaths,
            &mut self.broken_embeds,
            &mut self.broken_canvas_refs,
            &mut self.link_title_placeholders,
        ] {
            section.retain(|issue| filter.keeps_link(issue));
        }
        if filter.links_only() {
            self.clear_non_link_sections();
        } else {
            for section in [
                &mut self.parse_failures,
                &mut self.extraction_failures,
                &mut self.type_mismatches,
                &mut self.unsupported_syntax,
                &mut self.html_links,
                &mut self.plugin_settings,
                &mut self.config,
                &mut self.bindings,
                &mut self.navigation,
                &mut self.relationships,
                &mut self.sources,
                &mut self.collab,
                &mut self.mkdocs,
            ] {
                section.retain(|issue| filter.keeps_path(issue.document_path.as_deref()));
            }
            for section in [
                &mut self.stale_index_rows,
                &mut self.missing_index_rows,
                &mut self.orphan_notes,
                &mut self.orphan_assets,
                &mut self.sync_conflict_copies,
            ] {
                section.retain(|path| filter.keeps_path(Some(path)));
            }
            self.audience
                .retain(|issue| filter.keeps_path(Some(&issue.document_path)));
            self.silverbullet_links
                .retain(|issue| filter.keeps_path(Some(&issue.document_path)));
        }
        self.recount();
        self
    }

    /// Group the link issues by folder, file, or target, keys in order.
    #[must_use]
    pub fn with_link_groups(mut self, group_by: DoctorLinkGroupBy) -> Self {
        // Targets resolve case-insensitively, so they group that way, under
        // the first spelling met.
        let mut groups = BTreeMap::<String, (String, Vec<DoctorGroupedLinkIssue>)>::new();
        for (section, issues) in self.link_sections() {
            for issue in issues {
                let (sort_key, key) = match group_by {
                    DoctorLinkGroupBy::Folder => {
                        let key = folder_key(issue.document_path.as_deref());
                        (key.clone(), key)
                    }
                    DoctorLinkGroupBy::File => {
                        let key = issue.document_path.clone().unwrap_or_default();
                        (key.clone(), key)
                    }
                    DoctorLinkGroupBy::Target => {
                        let key = link_target_key(issue);
                        (key.to_lowercase(), key.to_string())
                    }
                };
                groups
                    .entry(sort_key)
                    .or_insert_with(|| (key, Vec::new()))
                    .1
                    .push(DoctorGroupedLinkIssue {
                        section,
                        issue: issue.clone(),
                    });
            }
        }
        self.link_groups = Some(DoctorLinkGroups {
            group_by,
            groups: groups
                .into_values()
                .map(|(key, issues)| DoctorLinkGroup {
                    key,
                    count: issues.len(),
                    issues,
                })
                .collect(),
        });
        self
    }

    fn clear_non_link_sections(&mut self) {
        self.parse_failures.clear();
        self.extraction_failures.clear();
        self.type_mismatches.clear();
        self.unsupported_syntax.clear();
        self.html_links.clear();
        self.plugin_settings.clear();
        self.config.clear();
        self.bindings.clear();
        self.navigation.clear();
        self.relationships.clear();
        self.sources.clear();
        self.collab.clear();
        self.mkdocs.clear();
        self.stale_index_rows.clear();
        self.missing_index_rows.clear();
        self.orphan_notes.clear();
        self.orphan_assets.clear();
        self.sync_conflict_copies.clear();
        self.audience.clear();
        self.silverbullet_links.clear();
    }

    fn recount(&mut self) {
        let summary = &mut self.summary;
        summary.unresolved_links = self.unresolved_links.len();
        summary.ambiguous_links = self.ambiguous_links.len();
        summary.broken_subpaths = self.broken_subpaths.len();
        summary.broken_embeds = self.broken_embeds.len();
        summary.broken_canvas_refs = self.broken_canvas_refs.len();
        summary.link_title_placeholders = self.link_title_placeholders.len();
        summary.parse_failures = self.parse_failures.len();
        summary.extraction_failures = self.extraction_failures.len();
        summary.type_mismatches = self.type_mismatches.len();
        summary.unsupported_syntax = self.unsupported_syntax.len();
        summary.stale_index_rows = self.stale_index_rows.len();
        summary.missing_index_rows = self.missing_index_rows.len();
        summary.orphan_notes = self.orphan_notes.len();
        summary.orphan_assets = self.orphan_assets.len();
        summary.html_links = self.html_links.len();
        summary.sync_conflict_copies = self.sync_conflict_copies.len();
        summary.plugin_settings = self.plugin_settings.len();
        summary.config = self.config.len();
        summary.audience = self.audience.len();
        summary.bindings = self.bindings.len();
        summary.navigation = self.navigation.len();
        summary.relationships = self.relationships.len();
        summary.sources = self.sources.len();
        summary.collab = self.collab.len();
        summary.mkdocs = self.mkdocs.len();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(path: &str, target: &str, code: &str) -> DoctorLinkIssue {
        DoctorLinkIssue {
            document_path: Some(path.to_string()),
            message: format!("{code}: {target}"),
            target: Some(target.to_string()),
            code: Some(code.to_string()),
            ..DoctorLinkIssue::default()
        }
    }

    fn report() -> DoctorReport {
        let mut report = super::super::empty_report(std::collections::BTreeSet::new());
        report.unresolved_links = vec![
            link("Home.md", "Ghost", "unresolved-link"),
            link("docs/a.md", "Ghost", "unresolved-link"),
            link("docs/deep/b.md", "Other", "unresolved-link"),
            link("docsx/c.md", "ghost", "unresolved-link"),
        ];
        report.broken_subpaths = vec![link("docs/a.md", "Target", "missing-heading")];
        report.broken_embeds = vec![link("docs/a.md", "pic.png", "broken-embed")];
        report.orphan_notes = vec!["docs/lonely.md".to_string(), "Top.md".to_string()];
        report.recount();
        report
    }

    #[test]
    fn path_filter_matches_whole_components_in_every_section() {
        let filtered = report().filtered(&DoctorFilter {
            path: Some("docs/".to_string()),
            ..DoctorFilter::default()
        });
        let paths = filtered
            .unresolved_links
            .iter()
            .map(|issue| issue.document_path.as_deref().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(paths, ["docs/a.md", "docs/deep/b.md"]);
        assert_eq!(filtered.orphan_notes, ["docs/lonely.md"]);
        assert_eq!(filtered.summary.unresolved_links, 2);
        assert_eq!(filtered.summary.broken_subpaths, 1);
        assert_eq!(filtered.summary.orphan_notes, 1);

        let file = report().filtered(&DoctorFilter {
            path: Some("docs/a.md".to_string()),
            ..DoctorFilter::default()
        });
        assert_eq!(file.summary.unresolved_links, 1);
        assert_eq!(file.summary.broken_embeds, 1);
        assert!(file.orphan_notes.is_empty());
    }

    #[test]
    fn code_and_target_filters_keep_only_link_issues() {
        let filtered = report().filtered(&DoctorFilter {
            codes: vec!["missing-heading".to_string(), "broken-embed".to_string()],
            ..DoctorFilter::default()
        });
        assert!(filtered.unresolved_links.is_empty());
        assert_eq!(filtered.summary.broken_subpaths, 1);
        assert_eq!(filtered.summary.broken_embeds, 1);
        assert!(filtered.orphan_notes.is_empty());
        assert_eq!(filtered.summary.orphan_notes, 0);

        let ghost = report().filtered(&DoctorFilter {
            target: Some("GHOST".to_string()),
            ..DoctorFilter::default()
        });
        assert_eq!(ghost.summary.unresolved_links, 3);
        assert_eq!(ghost.summary.broken_subpaths, 0);
        assert_eq!(ghost.summary.orphan_notes, 0);
    }

    #[test]
    fn unknown_codes_are_named() {
        let filter = DoctorFilter {
            codes: vec!["missing-block".to_string(), "nope".to_string()],
            ..DoctorFilter::default()
        };
        assert_eq!(filter.unknown_codes(), ["nope"]);
    }

    #[test]
    fn groups_by_folder_file_and_target() {
        let keys = |group_by| {
            report()
                .with_link_groups(group_by)
                .link_groups
                .unwrap()
                .groups
                .into_iter()
                .map(|group| (group.key, group.count))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            keys(DoctorLinkGroupBy::Folder),
            [
                ("/".to_string(), 1),
                ("docs".to_string(), 3),
                ("docs/deep".to_string(), 1),
                ("docsx".to_string(), 1),
            ]
        );
        assert_eq!(
            keys(DoctorLinkGroupBy::File),
            [
                ("Home.md".to_string(), 1),
                ("docs/a.md".to_string(), 3),
                ("docs/deep/b.md".to_string(), 1),
                ("docsx/c.md".to_string(), 1),
            ]
        );
        assert_eq!(
            keys(DoctorLinkGroupBy::Target),
            [
                ("Ghost".to_string(), 3),
                ("Other".to_string(), 1),
                ("pic.png".to_string(), 1),
                ("Target".to_string(), 1),
            ]
        );
        let grouped = report().with_link_groups(DoctorLinkGroupBy::File);
        let sections = grouped.link_groups.unwrap().groups[1]
            .issues
            .iter()
            .map(|issue| issue.section)
            .collect::<Vec<_>>();
        assert_eq!(
            sections,
            ["unresolved_links", "broken_subpaths", "broken_embeds"]
        );
    }
}
