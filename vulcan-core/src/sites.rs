//! Sites at read time (`docs/specs/wiki-shell.md` §2.2): which notes are a
//! site's pages for one reader, and which note is its home.
//!
//! A site's **pages** are the reader's universe (the notes their profile
//! may read) under the site's root, picked by its `selection`. The live app
//! scopes navigation (explorer, search, graph, tags, properties, live
//! events) to them; reads of single notes stay bounded by the profile
//! alone, so a page's links and embeds keep working.

use std::collections::BTreeSet;
use std::fmt::{Display, Formatter};

use crate::config::{SiteDefinition, SitesConfig, ALL_SITE};
use crate::permissions::PermissionFilter;
use crate::selection::{execute_site_selection, SelectionError};
use crate::VaultPaths;

/// A site as a request uses it: its name and definition. The implicit
/// [`ALL_SITE`] has an empty definition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedSite {
    pub name: String,
    pub definition: SiteDefinition,
}

impl ResolvedSite {
    /// The implicit site of the whole vault.
    #[must_use]
    pub fn all() -> Self {
        Self {
            name: ALL_SITE.to_string(),
            definition: SiteDefinition::default(),
        }
    }

    /// Whether this is the implicit [`ALL_SITE`], whose pages are every
    /// note the reader may read.
    #[must_use]
    pub fn is_all(&self) -> bool {
        self.name == ALL_SITE
    }

    /// The title readers see: the definition's, else the name (`All notes`
    /// for [`ALL_SITE`]).
    #[must_use]
    pub fn title(&self) -> String {
        match &self.definition.title {
            Some(title) => title.clone(),
            None if self.is_all() => "All notes".to_string(),
            None => self.name.clone(),
        }
    }
}

/// A site name that names no site.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownSite(pub String);

impl Display for UnknownSite {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "no site `{}` in this vault", self.0)
    }
}

impl std::error::Error for UnknownSite {}

/// The site `name` names, or the default site when `None`.
///
/// # Errors
///
/// When `name` names no site.
pub fn resolve_site(sites: &SitesConfig, name: Option<&str>) -> Result<ResolvedSite, UnknownSite> {
    let name = name
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| sites.default_site());
    if name == ALL_SITE {
        return Ok(ResolvedSite::all());
    }
    sites
        .definitions
        .get(name)
        .map(|definition| ResolvedSite {
            name: name.to_string(),
            definition: definition.clone(),
        })
        .ok_or_else(|| UnknownSite(name.to_string()))
}

/// Every site of the vault, [`ALL_SITE`] first.
#[must_use]
pub fn list_sites(sites: &SitesConfig) -> Vec<ResolvedSite> {
    std::iter::once(ResolvedSite::all())
        .chain(
            sites
                .definitions
                .iter()
                .map(|(name, definition)| ResolvedSite {
                    name: name.clone(),
                    definition: definition.clone(),
                }),
        )
        .collect()
}

/// The vault paths of `site`'s pages for a reader whose reads `filter`
/// bounds (`None`: everything). `None` for [`ALL_SITE`], whose pages are
/// every note the reader may read.
///
/// # Errors
///
/// When the selection cannot be evaluated (a failing query, a graph clause
/// over `max_nodes`, a missing index).
pub fn site_pages(
    paths: &VaultPaths,
    site: &ResolvedSite,
    filter: Option<&PermissionFilter>,
) -> Result<Option<BTreeSet<String>>, SelectionError> {
    if site.is_all() {
        return Ok(None);
    }
    let plan = site.definition.selection.clone().unwrap_or_default();
    let mut pages = execute_site_selection(paths, &plan, filter)?;
    pages.retain(|path| site.definition.contains_path(path));
    Ok(Some(pages))
}

/// The note `site` opens on, among `notes` (those it may open): its `home`,
/// else `index.md`, `README.md` or `Home.md` in its root (any case). `None`
/// when there is none: the root's folder page stands in.
#[must_use]
pub fn site_home<'a>(
    site: &ResolvedSite,
    notes: impl IntoIterator<Item = &'a str>,
) -> Option<String> {
    let notes = notes.into_iter().collect::<Vec<_>>();
    if let Some(home) = site.definition.configured_home() {
        if let Some(found) = notes.iter().find(|note| note.eq_ignore_ascii_case(&home)) {
            return Some((*found).to_string());
        }
    }
    let root = site.definition.root.as_str();
    ["index.md", "readme.md", "home.md"]
        .into_iter()
        .find_map(|wanted| {
            notes.iter().find(|path| {
                let (folder, name) = path.rsplit_once('/').unwrap_or(("", path));
                folder == root && name.eq_ignore_ascii_case(wanted)
            })
        })
        .map(|path| (*path).to_string())
}

/// What is wrong with the vault's sites that loading the configuration
/// cannot see, for `vulcan doctor`: a root with no notes, a configured home
/// that is no note, and a selection that fails for a reader who sees
/// everything (a seed or excluded path naming no single note, a query that
/// does not run, a graph over `max_nodes`). A reader only ever skips seeds
/// hidden from them, so these fail for every reader.
#[must_use]
pub fn site_diagnostics(paths: &VaultPaths, sites: &SitesConfig) -> Vec<String> {
    let everything = PermissionFilter::new(crate::permissions::PathPermission {
        allow: vec![crate::permissions::ResourceSpecifier::All],
        deny: Vec::new(),
    });
    let Ok(notes) = crate::properties::load_readable_note_paths(paths, &everything) else {
        return Vec::new();
    };
    let mut problems = Vec::new();
    for site in list_sites(sites).into_iter().filter(|site| !site.is_all()) {
        let (name, definition) = (&site.name, &site.definition);
        if !definition.root.is_empty() && !notes.iter().any(|note| definition.contains_path(note)) {
            problems.push(format!(
                "site `{name}`: root `{}` holds no notes; is the folder missing or spelled differently?",
                definition.root
            ));
        }
        if let Some(home) = definition.configured_home() {
            if !notes.iter().any(|note| note.eq_ignore_ascii_case(&home)) {
                problems.push(format!("site `{name}`: home `{home}` is not a note"));
            }
        }
        if let Err(error) = site_pages(paths, &site, None) {
            problems.push(format!("site `{name}`: its selection fails: {error}"));
        }
    }
    problems
}

/// `path` with the site's root taken off, for labels; unchanged when it
/// lies outside the root.
#[must_use]
pub fn strip_site_root<'a>(site: &ResolvedSite, path: &'a str) -> &'a str {
    let root = site.definition.root.as_str();
    if root.is_empty() {
        return path;
    }
    path.strip_prefix(root)
        .and_then(|rest| rest.strip_prefix('/'))
        .unwrap_or(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::selection::{SelectionClause, SelectionExclusions, SelectionPlan};
    use crate::{scan_vault, ScanMode};
    use std::fs;

    fn site(root: &str, home: Option<&str>, selection: Option<SelectionPlan>) -> ResolvedSite {
        ResolvedSite {
            name: "wiki".to_string(),
            definition: SiteDefinition {
                root: root.to_string(),
                home: home.map(ToOwned::to_owned),
                selection,
                ..SiteDefinition::default()
            },
        }
    }

    fn vault() -> (tempfile::TempDir, VaultPaths) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("vault");
        fs::create_dir_all(root.join(".vulcan")).unwrap();
        fs::create_dir_all(root.join("wiki/Guides")).unwrap();
        fs::create_dir_all(root.join("scripts")).unwrap();
        fs::write(root.join("wiki/Home.md"), "# Home\n[[Guide]]\n").unwrap();
        fs::write(root.join("wiki/Guides/Guide.md"), "# Guide\n[[Tool]]\n").unwrap();
        fs::write(
            root.join("wiki/Draft.md"),
            "---\ntags: [draft]\n---\n# Draft\n",
        )
        .unwrap();
        fs::write(root.join("wiki-notes.md"), "# Not under the root\n").unwrap();
        fs::write(root.join("scripts/Tool.md"), "# Tool\n").unwrap();
        fs::write(root.join("AGENTS.md"), "# Agents\n").unwrap();
        let paths = VaultPaths::new(&root);
        scan_vault(&paths, ScanMode::Full).unwrap();
        (temp, paths)
    }

    #[test]
    fn pages_are_the_notes_under_the_root() {
        let (_temp, paths) = vault();
        let pages = site_pages(&paths, &site("wiki", None, None), None)
            .unwrap()
            .unwrap();
        assert_eq!(
            pages.into_iter().collect::<Vec<_>>(),
            ["wiki/Draft.md", "wiki/Guides/Guide.md", "wiki/Home.md"]
        );
        assert_eq!(
            site_pages(&paths, &ResolvedSite::all(), None).unwrap(),
            None
        );
    }

    #[test]
    fn selection_exclusions_apply_without_clauses() {
        let (_temp, paths) = vault();
        let plan = SelectionPlan {
            exclusions: SelectionExclusions {
                query: Some("from notes where tags contains draft".to_string()),
                ..SelectionExclusions::default()
            },
            ..SelectionPlan::default()
        };
        let pages = site_pages(&paths, &site("wiki", None, Some(plan)), None)
            .unwrap()
            .unwrap();
        assert_eq!(
            pages.into_iter().collect::<Vec<_>>(),
            ["wiki/Guides/Guide.md", "wiki/Home.md"]
        );
    }

    #[test]
    fn selection_clauses_are_bounded_by_the_root() {
        let (_temp, paths) = vault();
        let plan = SelectionPlan {
            clauses: vec![SelectionClause::Graph {
                seeds: vec!["wiki/Home.md".to_string(), "Tool".to_string()],
                direction: crate::selection::GraphSelectionDirection::Outgoing,
                depth: None,
                include_seeds: true,
                result_query: None,
                result_query_json: None,
                traverse_query: None,
                traverse_query_json: None,
            }],
            ..SelectionPlan::default()
        };
        let pages = site_pages(&paths, &site("wiki", None, Some(plan.clone())), None)
            .unwrap()
            .unwrap();
        // `scripts/Tool.md` is reached but lies outside the root.
        assert_eq!(
            pages.into_iter().collect::<Vec<_>>(),
            ["wiki/Guides/Guide.md", "wiki/Home.md"]
        );

        // A seed the reader cannot see selects nothing for them.
        let no_scripts = PermissionFilter::new(crate::permissions::PathPermission {
            allow: vec![crate::permissions::ResourceSpecifier::All],
            deny: vec![crate::permissions::ResourceSpecifier::Folder(
                "scripts/**".to_string(),
            )],
        });
        let pages = site_pages(
            &paths,
            &site("wiki", None, Some(plan.clone())),
            Some(&no_scripts),
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            pages.into_iter().collect::<Vec<_>>(),
            ["wiki/Guides/Guide.md", "wiki/Home.md"]
        );

        // One that names no note is an error for everyone.
        let mut typo = plan;
        if let SelectionClause::Graph { seeds, .. } = &mut typo.clauses[0] {
            seeds.push("Hoem".to_string());
        }
        for filter in [None, Some(&no_scripts)] {
            assert!(site_pages(&paths, &site("wiki", None, Some(typo.clone())), filter).is_err());
        }
    }

    #[test]
    fn doctor_finds_missing_roots_homes_and_failing_selections() {
        let (_temp, paths) = vault();
        let mut sites = SitesConfig::default();
        let typo = SelectionPlan {
            exclusions: SelectionExclusions {
                paths: vec!["Nowhere".to_string()],
                ..SelectionExclusions::default()
            },
            ..SelectionPlan::default()
        };
        for (name, root, home, selection) in [
            ("good", "wiki", Some("home"), None),
            ("cased", "Wiki", None, None),
            ("homeless", "wiki", Some("Start"), None),
            ("typo", "wiki", None, Some(typo)),
        ] {
            sites
                .definitions
                .insert(name.to_string(), site(root, home, selection).definition);
        }
        let problems = site_diagnostics(&paths, &sites);
        assert_eq!(problems.len(), 3, "{problems:?}");
        assert!(problems[0].starts_with("site `cased`: root `Wiki` holds no notes"));
        assert!(problems[1].starts_with("site `homeless`: home `wiki/Start.md`"));
        assert!(problems[2].starts_with("site `typo`: its selection fails"));
    }

    #[test]
    fn home_follows_the_lookup_order() {
        let notes = [
            "wiki/Home.md",
            "wiki/README.md",
            "wiki/Other.md",
            "index.md",
        ];
        assert_eq!(
            site_home(&site("wiki", Some("Other"), None), notes).as_deref(),
            Some("wiki/Other.md")
        );
        assert_eq!(
            site_home(&site("wiki", Some("Gone"), None), notes).as_deref(),
            Some("wiki/README.md")
        );
        assert_eq!(
            site_home(
                &site("wiki", None, None),
                ["wiki/Home.md", "wiki/x/index.md"]
            )
            .as_deref(),
            Some("wiki/Home.md")
        );
        assert_eq!(
            site_home(&ResolvedSite::all(), notes).as_deref(),
            Some("index.md")
        );
        assert_eq!(site_home(&site("wiki", None, None), ["wiki/x.md"]), None);
    }

    #[test]
    fn resolves_the_default_and_named_sites() {
        let mut sites = SitesConfig::default();
        assert!(resolve_site(&sites, None).unwrap().is_all());
        sites
            .definitions
            .insert("wiki".to_string(), site("wiki", None, None).definition);
        sites.default = Some("wiki".to_string());
        assert_eq!(resolve_site(&sites, None).unwrap().name, "wiki");
        assert!(resolve_site(&sites, Some("all")).unwrap().is_all());
        assert_eq!(
            resolve_site(&sites, Some("nope")).unwrap_err(),
            UnknownSite("nope".to_string())
        );
        let names = list_sites(&sites)
            .into_iter()
            .map(|site| site.name)
            .collect::<Vec<_>>();
        assert_eq!(names, ["all", "wiki"]);
    }

    #[test]
    fn strips_the_root_from_labels() {
        let wiki = site("wiki", None, None);
        assert_eq!(
            strip_site_root(&wiki, "wiki/Guides/Guide.md"),
            "Guides/Guide.md"
        );
        assert_eq!(strip_site_root(&wiki, "wiki-notes.md"), "wiki-notes.md");
        assert_eq!(strip_site_root(&ResolvedSite::all(), "a/b.md"), "a/b.md");
    }
}
