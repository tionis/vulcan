//! The binding projection (roadmap 15.2; `docs/specs/binding-graph.md`):
//! every relationship between a vault note and a remote object, whether
//! authored in frontmatter (`vulcan.bindings`, connector-native properties
//! such as HedgeSync's) or kept only in a route's durable state (Outline
//! mappings, pulled pages), as typed graph edges.
//!
//! The projection is derived data. It is rebuilt from the cached
//! frontmatter plus the routes' state whenever a scan or a binding report
//! asks for it, and stored in the cache's `binding_edges` table so
//! `file.bindings` and the graph surfaces can read it without the
//! connectors. Authored frontmatter is never written: each edge keeps the
//! entry as authored beside its parsed and resolved forms.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::bindings::{
    parse_note_bindings, validate_vault_bindings, BindingDiagnostic, BindingIssue, BindingRelation,
    NoteBindings,
};
use crate::cache::{CacheDatabase, CacheError};
use crate::config::VaultConfig;
use crate::permissions::PermissionFilter;
use crate::VaultPaths;

/// The typed edge a relation projects to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BindingEdgeKind {
    PublishedTo,
    ImportedFrom,
    Mirrors,
    References,
    Proxies,
}

impl BindingEdgeKind {
    #[must_use]
    pub const fn from_relation(relation: BindingRelation) -> Self {
        match relation {
            BindingRelation::Publication => Self::PublishedTo,
            BindingRelation::Import => Self::ImportedFrom,
            BindingRelation::Mirror => Self::Mirrors,
            BindingRelation::Reference => Self::References,
            BindingRelation::Proxy => Self::Proxies,
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PublishedTo => "published_to",
            Self::ImportedFrom => "imported_from",
            Self::Mirrors => "mirrors",
            Self::References => "references",
            Self::Proxies => "proxies",
        }
    }

    /// Every kind, in a stable order.
    pub const ALL: [Self; 5] = [
        Self::PublishedTo,
        Self::ImportedFrom,
        Self::Mirrors,
        Self::References,
        Self::Proxies,
    ];

    /// The kind spelled `value` (as [`Self::as_str`], or by its relation).
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|kind| kind.as_str() == value || kind.relation().as_str() == value)
    }

    #[must_use]
    pub const fn relation(self) -> BindingRelation {
        match self {
            Self::PublishedTo => BindingRelation::Publication,
            Self::ImportedFrom => BindingRelation::Import,
            Self::Mirrors => BindingRelation::Mirror,
            Self::References => BindingRelation::Reference,
            Self::Proxies => BindingRelation::Proxy,
        }
    }
}

/// Where an edge comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BindingOrigin {
    /// A `vulcan.bindings` entry.
    Frontmatter,
    /// A connector-native frontmatter property read through an adapter
    /// (HedgeSync's `hedgedoc`).
    Property,
    /// A route's durable state only (Outline mappings, pulled pages).
    RouteState,
}

impl BindingOrigin {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Frontmatter => "frontmatter",
            Self::Property => "property",
            Self::RouteState => "route_state",
        }
    }
}

/// One note-to-remote-object relationship.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BindingEdge {
    /// The vault note, or `None` for a remote object a route still maps to
    /// a note that is gone (`unbound-remote`).
    pub path: Option<String>,
    pub edge: BindingEdgeKind,
    pub relation: BindingRelation,
    /// The route (or, for Outline publication, the publish profile).
    pub route: String,
    /// The route's connector, when the route is configured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connector: Option<String>,
    /// The remote ID as authored or recorded.
    pub remote_id: String,
    /// The connector's comparison form of `remote_id`.
    pub remote_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recurrence_id: Option<String>,
    pub origin: BindingOrigin,
    /// Where an authored binding sits: `vulcan.bindings[index]` or the
    /// property name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// The frontmatter value exactly as authored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authored: Option<Value>,
    /// What Vulcan resolved from it or from route state (a URL, the remote
    /// title, the route's last-synced revision), never identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved: Option<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub issues: Vec<BindingIssue>,
}

impl BindingEdge {
    /// Whether this edge and `other` name the same remote object.
    #[must_use]
    pub fn same_object(&self, other: &Self) -> bool {
        self.route == other.route
            && self.remote_key == other.remote_key
            && self.recurrence_id == other.recurrence_id
    }

    fn add_issue(&mut self, issue: BindingIssue) {
        if !self.issues.contains(&issue) {
            self.issues.push(issue);
            self.issues.sort();
        }
    }
}

/// The `vulcan.bindings` edges of the notes `bindings` (as
/// [`crate::bindings::load_vault_bindings`] gives them) with `frontmatter`
/// looking up each note's cached frontmatter, annotated with the issues
/// vault validation finds.
#[must_use]
pub fn frontmatter_edges(
    config: &VaultConfig,
    notes: &[NoteBindings],
    frontmatter: impl Fn(&str) -> Option<Value>,
) -> Vec<BindingEdge> {
    let mut edges = Vec::new();
    for note in notes {
        let authored = frontmatter(&note.path)
            .and_then(|value| value.get("vulcan")?.get("bindings").cloned())
            .and_then(|value| value.as_array().cloned())
            .unwrap_or_default();
        for (position, binding) in note.bindings.iter().enumerate() {
            let index = note.authored_index(position);
            let connector = config
                .integrations
                .routes
                .get(&binding.route)
                .map(|route| route.connector);
            edges.push(BindingEdge {
                path: Some(note.path.clone()),
                edge: BindingEdgeKind::from_relation(binding.relation),
                relation: binding.relation,
                route: binding.route.clone(),
                connector: connector.map(|connector| connector.as_str().to_string()),
                remote_id: binding.remote_id.clone(),
                remote_key: connector.map_or_else(
                    || binding.remote_id.clone(),
                    |connector| connector.remote_id_key(&binding.remote_id).into_owned(),
                ),
                remote_type: binding.remote_type.clone(),
                recurrence_id: binding.recurrence_id.clone(),
                origin: BindingOrigin::Frontmatter,
                source: Some(format!("vulcan.bindings[{index}]")),
                authored: authored.get(index).cloned(),
                resolved: None,
                issues: Vec::new(),
            });
        }
    }
    let mut diagnostics: Vec<BindingDiagnostic> = notes
        .iter()
        .flat_map(|note| note.diagnostics.iter().cloned())
        .collect();
    diagnostics.extend(validate_vault_bindings(config, notes));
    annotate(&mut edges, &diagnostics);
    edges
}

/// Attaches each diagnostic's code to the frontmatter edge it names.
/// Diagnostics about entries that did not parse have no edge.
pub fn annotate(edges: &mut [BindingEdge], diagnostics: &[BindingDiagnostic]) {
    for diagnostic in diagnostics {
        let Some(index) = diagnostic.index else {
            continue;
        };
        let source = format!("vulcan.bindings[{index}]");
        for edge in edges.iter_mut().filter(|edge| {
            edge.origin == BindingOrigin::Frontmatter
                && edge.path.as_deref() == Some(diagnostic.path.as_str())
                && edge.source.as_deref() == Some(source.as_str())
        }) {
            edge.add_issue(diagnostic.code);
        }
    }
}

/// Cross-checks a projection whose edges come from several origins:
///
/// - an exclusive remote object held by edges of several notes is
///   `multiply-bound` (frontmatter-only claims are already marked by
///   validation; this adds the ones route state takes part in);
/// - a note whose authored binding and route state name different objects
///   on one route, under an exclusive relation, is `conflicting-binding`
///   on both edges;
/// - a route-state edge without a note is `unbound-remote`.
///
/// Route-state edges that repeat an authored binding of the same note are
/// folded into it (the authored edge gains the route's `resolved` data).
#[must_use]
pub fn cross_check(edges: Vec<BindingEdge>) -> Vec<BindingEdge> {
    let mut merged: Vec<BindingEdge> = Vec::with_capacity(edges.len());
    for edge in edges {
        if edge.origin == BindingOrigin::RouteState {
            if let Some(existing) = merged.iter_mut().find(|existing| {
                existing.origin != BindingOrigin::RouteState
                    && existing.path == edge.path
                    && existing.same_object(&edge)
            }) {
                if existing.resolved.is_none() {
                    existing.resolved = edge.resolved;
                }
                for issue in edge.issues {
                    existing.add_issue(issue);
                }
                continue;
            }
        }
        merged.push(edge);
    }
    let mut edges = merged;
    for edge in &mut edges {
        if edge.path.is_none() {
            edge.add_issue(BindingIssue::UnboundRemote);
        }
    }
    let count = edges.len();
    for left in 0..count {
        for right in left + 1..count {
            let (a, b) = (&edges[left], &edges[right]);
            if !a.relation.is_exclusive() || !b.relation.is_exclusive() {
                continue;
            }
            let mixed =
                a.origin == BindingOrigin::RouteState || b.origin == BindingOrigin::RouteState;
            let issue = if a.same_object(b) && a.path.is_some() && b.path.is_some() {
                (a.path != b.path && mixed).then_some(BindingIssue::MultiplyBound)
            } else if a.route == b.route
                && a.path.is_some()
                && a.path == b.path
                && mixed
                && a.origin != b.origin
            {
                Some(BindingIssue::ConflictingBinding)
            } else {
                None
            };
            if let Some(issue) = issue {
                edges[left].add_issue(issue);
                edges[right].add_issue(issue);
            }
        }
    }
    edges
}

/// The projection's edges, sorted by note path (unbound remote objects
/// last), route and remote ID.
pub fn sort_edges(edges: &mut [BindingEdge]) {
    edges.sort_by(|left, right| {
        (
            left.path.is_none(),
            &left.path,
            &left.route,
            &left.remote_key,
            left.origin,
        )
            .cmp(&(
                right.path.is_none(),
                &right.path,
                &right.route,
                &right.remote_key,
                right.origin,
            ))
    });
}

/// The `vulcan.bindings` edges for every note in the cache, from the
/// cached frontmatter alone (no route state). The application layer adds
/// connector properties and route state before storing a projection.
pub fn load_frontmatter_edges(
    paths: &VaultPaths,
    config: &VaultConfig,
) -> Result<Vec<BindingEdge>, crate::properties::PropertyError> {
    let index = crate::properties::load_note_index_with_filter(paths, None)?;
    let notes: Vec<NoteBindings> = index
        .values()
        .map(|note| parse_note_bindings(&note.document_path, &note.frontmatter))
        .filter(|note| !note.bindings.is_empty() || !note.diagnostics.is_empty())
        .collect();
    let frontmatter = |path: &str| {
        index
            .values()
            .find(|note| note.document_path == path)
            .map(|note| note.frontmatter.clone())
    };
    Ok(frontmatter_edges(config, &notes, frontmatter))
}

/// Replaces the stored projection with `edges`.
pub fn store_binding_edges(paths: &VaultPaths, edges: &[BindingEdge]) -> Result<(), CacheError> {
    let mut database = CacheDatabase::open(paths)?;
    database.with_transaction(|transaction| {
        transaction.execute("DELETE FROM binding_edges", [])?;
        let mut statement = transaction.prepare(
            "INSERT INTO binding_edges
                (ordinal, document_path, route, remote_key, edge, origin, issues, data)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        )?;
        for (ordinal, edge) in edges.iter().enumerate() {
            let issues = edge
                .issues
                .iter()
                .map(|issue| issue.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            statement.execute(rusqlite::params![
                i64::try_from(ordinal).unwrap_or(i64::MAX),
                edge.path,
                edge.route,
                edge.remote_key,
                edge.edge.as_str(),
                edge.origin.as_str(),
                issues,
                serde_json::to_string(edge).unwrap_or_default(),
            ])?;
        }
        transaction.execute(
            "INSERT INTO meta (key, value) VALUES ('binding_edges_computed_at',
                strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            [],
        )?;
        Ok::<_, CacheError>(())
    })
}

/// The stored projection, as of [`stored_projection_time`]. Under
/// `filter`, only edges of readable notes (unbound remote objects belong
/// to no note and are left out).
pub fn load_binding_edges(
    connection: &rusqlite::Connection,
    filter: Option<&PermissionFilter>,
) -> Result<Vec<BindingEdge>, rusqlite::Error> {
    let mut statement =
        connection.prepare("SELECT document_path, data FROM binding_edges ORDER BY ordinal")?;
    let rows = statement.query_map([], |row| {
        Ok((row.get::<_, Option<String>>(0)?, row.get::<_, String>(1)?))
    })?;
    let mut edges = Vec::new();
    for row in rows {
        let (path, data) = row?;
        if let Some(filter) = filter {
            if !path.as_deref().is_some_and(|path| filter.is_allowed(path)) {
                continue;
            }
        }
        if let Ok(edge) = serde_json::from_str::<BindingEdge>(&data) {
            edges.push(edge);
        }
    }
    Ok(edges)
}

/// The stored edges of the note at `path`, as `file.bindings` objects.
pub fn note_binding_values(
    connection: &rusqlite::Connection,
    path: &str,
) -> Result<Vec<Value>, rusqlite::Error> {
    let mut statement = connection.prepare_cached(
        "SELECT data FROM binding_edges WHERE document_path = ?1 ORDER BY ordinal",
    )?;
    let rows = statement.query_map([path], |row| row.get::<_, String>(0))?;
    let mut values = Vec::new();
    for row in rows {
        if let Ok(value) = serde_json::from_str::<Value>(&row?) {
            values.push(value);
        }
    }
    Ok(values)
}

/// When the stored projection was computed, if ever.
pub fn stored_projection_time(
    connection: &rusqlite::Connection,
) -> Result<Option<String>, rusqlite::Error> {
    use rusqlite::OptionalExtension;
    connection
        .query_row(
            "SELECT value FROM meta WHERE key = 'binding_edges_computed_at'",
            [],
            |row| row.get(0),
        )
        .optional()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{IntegrationConnectorConfig, IntegrationRouteConfig};
    use serde_json::json;

    fn config() -> VaultConfig {
        let mut config = VaultConfig::default();
        for (name, connector) in [
            ("wiki", IntegrationConnectorConfig::Outline),
            ("team", IntegrationConnectorConfig::Caldav),
        ] {
            config.integrations.routes.insert(
                name.into(),
                IntegrationRouteConfig {
                    connector,
                    profile: name.into(),
                    ..IntegrationRouteConfig::default()
                },
            );
        }
        config
    }

    fn frontmatter(bindings: &Value) -> Value {
        json!({ "title": "x", "vulcan": { "bindings": bindings } })
    }

    fn route_edge(path: Option<&str>, remote: &str, relation: BindingRelation) -> BindingEdge {
        BindingEdge {
            path: path.map(str::to_string),
            edge: BindingEdgeKind::from_relation(relation),
            relation,
            route: "wiki".into(),
            connector: Some("outline".into()),
            remote_id: remote.into(),
            remote_key: remote.to_ascii_lowercase(),
            remote_type: Some("document".into()),
            recurrence_id: None,
            origin: BindingOrigin::RouteState,
            source: None,
            authored: None,
            resolved: Some(json!({ "title": remote })),
            issues: Vec::new(),
        }
    }

    #[test]
    fn frontmatter_edges_keep_the_authored_entry_and_validation_codes() {
        let config = config();
        let a = frontmatter(&json!([
            42,
            {"route": "wiki", "remote_id": "DOC-1", "relation": "publication", "colour": "red"},
            {"route": "team", "remote_id": "standup", "relation": "reference", "recurrence_id": "20261201T090000Z"},
            {"route": "nowhere", "remote_id": "x", "relation": "import"},
        ]));
        let b = frontmatter(&json!([
            {"route": "wiki", "remote_id": "doc-1", "relation": "mirror"},
            {"route": "team", "remote_id": "standup", "relation": "import"},
        ]));
        let notes = [
            parse_note_bindings("A.md", &a),
            parse_note_bindings("B.md", &b),
        ];
        let lookup = |path: &str| match path {
            "A.md" => Some(a.clone()),
            "B.md" => Some(b.clone()),
            _ => None,
        };
        let edges = frontmatter_edges(&config, &notes, lookup);
        let summary: Vec<(&str, &str, &str, Vec<&str>)> = edges
            .iter()
            .map(|edge| {
                (
                    edge.path.as_deref().unwrap(),
                    edge.source.as_deref().unwrap(),
                    edge.edge.as_str(),
                    edge.issues.iter().map(|issue| issue.as_str()).collect(),
                )
            })
            .collect();
        assert_eq!(
            summary,
            [
                (
                    "A.md",
                    "vulcan.bindings[1]",
                    "published_to",
                    vec!["unknown-binding-key", "multiply-bound"]
                ),
                ("A.md", "vulcan.bindings[2]", "references", vec![]),
                (
                    "A.md",
                    "vulcan.bindings[3]",
                    "imported_from",
                    vec!["unknown-route"]
                ),
                (
                    "B.md",
                    "vulcan.bindings[0]",
                    "mirrors",
                    vec!["multiply-bound"]
                ),
                (
                    "B.md",
                    "vulcan.bindings[1]",
                    "imported_from",
                    vec!["relation-not-allowed"]
                ),
            ]
        );
        // Authored, parsed and resolved forms side by side.
        assert_eq!(
            edges[0].authored,
            Some(
                json!({"route": "wiki", "remote_id": "DOC-1", "relation": "publication", "colour": "red"})
            )
        );
        assert_eq!(edges[0].remote_id, "DOC-1");
        assert_eq!(edges[0].remote_key, "doc-1");
        assert_eq!(edges[0].connector.as_deref(), Some("outline"));
        assert_eq!(edges[2].connector, None);
        assert_eq!(edges[2].remote_key, "x");
    }

    #[test]
    fn cross_check_folds_route_state_and_finds_unbound_multiple_and_conflicting() {
        let config = config();
        let a = frontmatter(&json!([
            {"route": "wiki", "remote_id": "DOC-1", "relation": "publication"},
        ]));
        let notes = [parse_note_bindings("A.md", &a)];
        let mut edges = frontmatter_edges(&config, &notes, |_| Some(a.clone()));
        edges.extend([
            // Repeats A's authored binding: folded in.
            route_edge(Some("A.md"), "doc-1", BindingRelation::Publication),
            // A different object for A on the same route: conflicting.
            route_edge(Some("A.md"), "doc-2", BindingRelation::Publication),
            // C holds doc-1 in route state as well: multiply bound.
            route_edge(Some("C.md"), "DOC-1", BindingRelation::Publication),
            // The note is gone.
            route_edge(None, "doc-9", BindingRelation::Import),
            // References never conflict.
            BindingEdge {
                relation: BindingRelation::Reference,
                edge: BindingEdgeKind::References,
                ..route_edge(Some("D.md"), "doc-1", BindingRelation::Reference)
            },
        ]);
        let mut edges = cross_check(edges);
        sort_edges(&mut edges);
        let summary: Vec<(Option<&str>, &str, BindingOrigin, Vec<&str>)> = edges
            .iter()
            .map(|edge| {
                (
                    edge.path.as_deref(),
                    edge.remote_key.as_str(),
                    edge.origin,
                    edge.issues.iter().map(|issue| issue.as_str()).collect(),
                )
            })
            .collect();
        assert_eq!(
            summary,
            [
                (
                    Some("A.md"),
                    "doc-1",
                    BindingOrigin::Frontmatter,
                    vec!["multiply-bound", "conflicting-binding"]
                ),
                (
                    Some("A.md"),
                    "doc-2",
                    BindingOrigin::RouteState,
                    vec!["conflicting-binding"]
                ),
                (
                    Some("C.md"),
                    "doc-1",
                    BindingOrigin::RouteState,
                    vec!["multiply-bound"]
                ),
                (Some("D.md"), "doc-1", BindingOrigin::RouteState, vec![]),
                (
                    None,
                    "doc-9",
                    BindingOrigin::RouteState,
                    vec!["unbound-remote"]
                ),
            ]
        );
        // The folded edge carries the route's resolved data.
        assert_eq!(edges[0].resolved, Some(json!({"title": "doc-1"})));
    }

    #[test]
    fn stored_edges_reach_file_bindings_and_dql() {
        use crate::file_metadata::FileMetadataResolver;
        use crate::{scan_vault, ScanMode};

        let temp_dir = tempfile::TempDir::new().unwrap();
        let root = temp_dir.path();
        std::fs::create_dir_all(root.join(".vulcan")).unwrap();
        std::fs::write(
            root.join("Published.md"),
            "---\nvulcan:\n  bindings:\n    - {route: wiki, remote_id: DOC-1, relation: publication}\n---\nBody\n",
        )
        .unwrap();
        std::fs::write(root.join("Pulled.md"), "Body\n").unwrap();
        std::fs::write(root.join("Plain.md"), "Body\n").unwrap();
        let paths = VaultPaths::new(root);
        scan_vault(&paths, ScanMode::Full).unwrap();

        let mut edges = load_frontmatter_edges(&paths, &config()).unwrap();
        assert_eq!(edges.len(), 1);
        edges.push(route_edge(
            Some("Pulled.md"),
            "doc-7",
            BindingRelation::Import,
        ));
        edges.push(route_edge(None, "doc-9", BindingRelation::Import));
        let mut edges = cross_check(edges);
        sort_edges(&mut edges);
        store_binding_edges(&paths, &edges).unwrap();

        let database = CacheDatabase::open(&paths).unwrap();
        assert_eq!(
            load_binding_edges(database.connection(), None).unwrap(),
            edges
        );
        let filter = PermissionFilter::new(crate::permissions::PathPermission {
            allow: vec![crate::permissions::ResourceSpecifier::Note(
                "Pulled.md".to_string(),
            )],
            deny: Vec::new(),
        });
        let scoped = load_binding_edges(database.connection(), Some(&filter)).unwrap();
        assert_eq!(scoped.len(), 1);
        assert_eq!(scoped[0].path.as_deref(), Some("Pulled.md"));
        assert!(stored_projection_time(database.connection())
            .unwrap()
            .is_some());

        let index = crate::properties::load_note_index_with_filter(&paths, None).unwrap();
        let published = FileMetadataResolver::field(&index["Published"], "bindings");
        assert_eq!(published[0]["edge"], "published_to");
        assert_eq!(published[0]["remote_id"], "DOC-1");
        assert_eq!(
            published[0]["authored"],
            json!({"route": "wiki", "remote_id": "DOC-1", "relation": "publication"})
        );
        assert_eq!(
            FileMetadataResolver::field(&index["Plain"], "bindings"),
            json!([])
        );

        let result = crate::dql::evaluate_dql(
            &paths,
            "LIST WHERE any(map(file.bindings, (b) => b.edge = \"imported_from\"))",
            None,
        )
        .unwrap();
        assert_eq!(result.result_count, 1);
        assert_eq!(result.rows[0]["File"], json!("[[Pulled]]"));

        // A full rebuild clears the projection with the rest of the cache.
        crate::rebuild_vault(&paths, &crate::RebuildQuery { dry_run: false }).unwrap();
        let database = CacheDatabase::open(&paths).unwrap();
        assert!(load_binding_edges(database.connection(), None)
            .unwrap()
            .is_empty());
    }

    #[test]
    fn edge_kinds_parse_by_name_or_relation() {
        for kind in BindingEdgeKind::ALL {
            assert_eq!(BindingEdgeKind::parse(kind.as_str()), Some(kind));
            assert_eq!(BindingEdgeKind::parse(kind.relation().as_str()), Some(kind));
            assert_eq!(
                serde_json::to_value(kind).unwrap(),
                Value::String(kind.as_str().to_string())
            );
        }
        assert_eq!(BindingEdgeKind::parse("sideways"), None);
    }
}
