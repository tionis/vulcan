//! External document bindings (roadmap 15.2; design document §4.2):
//! authored relationship intent between one note and one remote object,
//! kept in frontmatter under `vulcan.bindings`:
//!
//! ```yaml
//! vulcan:
//!   bindings:
//!     - route: team-calendar
//!       remote_id: standup@example.com
//!       remote_type: event
//!       relation: reference
//!       recurrence_id: 2026-12-01T09:00:00   # one occurrence, as `calendar agenda` reports it
//! ```
//!
//! A binding names a configured route and an immutable remote ID, never a
//! URL. Direction, authority and credentials stay in the route. Bindings are
//! read from the cached frontmatter, so they are rebuildable; operational
//! state (revisions, hashes, journals) never lives here.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::VaultConfig;
use crate::permissions::PermissionFilter;
use crate::properties::{load_note_index_with_filter, PropertyError};
use crate::VaultPaths;

/// The binding schema this version reads and writes.
pub const BINDINGS_VERSION: u64 = 1;

const KNOWN_KEYS: [&str; 6] = [
    "route",
    "remote_id",
    "remote_type",
    "relation",
    "recurrence_id",
    "version",
];

/// How a note relates to the remote object.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BindingRelation {
    /// The note is about the remote object, which stays remote (an event, a
    /// contact). Any number of notes may reference one object.
    Reference,
    /// The note is published as the remote object.
    Publication,
    /// The note was imported from the remote object.
    Import,
    /// The note and the remote object are kept as reviewed mirrors.
    Mirror,
    /// The note stands in for a remote object that is not Markdown.
    Proxy,
}

impl BindingRelation {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Reference => "reference",
            Self::Publication => "publication",
            Self::Import => "import",
            Self::Mirror => "mirror",
            Self::Proxy => "proxy",
        }
    }

    /// Whether one remote object may belong to only one note.
    #[must_use]
    pub const fn is_exclusive(self) -> bool {
        !matches!(self, Self::Reference)
    }

    fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "reference" => Self::Reference,
            "publication" => Self::Publication,
            "import" => Self::Import,
            "mirror" => Self::Mirror,
            "proxy" => Self::Proxy,
            _ => return None,
        })
    }
}

/// One binding as authored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalBinding {
    pub route: String,
    pub remote_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_type: Option<String>,
    pub relation: BindingRelation,
    /// One occurrence of a recurring event (its `RECURRENCE-ID`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recurrence_id: Option<String>,
}

impl ExternalBinding {
    /// Whether `self` and `other` name the same remote object.
    #[must_use]
    pub fn same_target(&self, other: &Self) -> bool {
        self.route == other.route
            && self.remote_id == other.remote_id
            && self.recurrence_id == other.recurrence_id
    }

    /// The YAML mapping this binding is stored as.
    #[must_use]
    pub fn to_json(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BindingSeverity {
    Error,
    Warning,
}

/// What a [`BindingDiagnostic`] is about: a stable code that `vulcan
/// doctor` and the binding projection report.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BindingIssue {
    /// An entry that cannot be read (missing or invalid keys, a newer
    /// version).
    MalformedBinding,
    /// A key this version does not know, kept as authored.
    UnknownBindingKey,
    /// A second binding of one note to the same remote object.
    DuplicateBinding,
    /// A binding to a route the vault does not configure.
    UnknownRoute,
    /// A relation the route cannot take.
    RelationNotAllowed,
    /// One remote object claimed by several notes under an exclusive
    /// relation.
    MultiplyBound,
    /// A binding to a remote object its source no longer has.
    StaleBinding,
    /// A remote object a route's state still maps to a note that is gone.
    UnboundRemote,
    /// A note whose frontmatter and route state name different remote
    /// objects on one route.
    ConflictingBinding,
    /// A binding whose route recorded a conflict it has not resolved.
    PendingConflict,
}

impl BindingIssue {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MalformedBinding => "malformed-binding",
            Self::UnknownBindingKey => "unknown-binding-key",
            Self::DuplicateBinding => "duplicate-binding",
            Self::UnknownRoute => "unknown-route",
            Self::RelationNotAllowed => "relation-not-allowed",
            Self::MultiplyBound => "multiply-bound",
            Self::StaleBinding => "stale-binding",
            Self::UnboundRemote => "unbound-remote",
            Self::ConflictingBinding => "conflicting-binding",
            Self::PendingConflict => "pending-conflict",
        }
    }

    /// Every code, in a stable order.
    pub const ALL: [Self; 10] = [
        Self::MalformedBinding,
        Self::UnknownBindingKey,
        Self::DuplicateBinding,
        Self::UnknownRoute,
        Self::RelationNotAllowed,
        Self::MultiplyBound,
        Self::StaleBinding,
        Self::UnboundRemote,
        Self::ConflictingBinding,
        Self::PendingConflict,
    ];

    /// The code for `value`, as [`Self::as_str`] spells it.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|issue| issue.as_str() == value)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BindingDiagnostic {
    pub severity: BindingSeverity,
    pub code: BindingIssue,
    pub path: String,
    /// Index of the binding in `vulcan.bindings`, when one is at fault.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub index: Option<usize>,
    pub message: String,
}

/// The bindings of one note.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NoteBindings {
    pub path: String,
    pub bindings: Vec<ExternalBinding>,
    /// For each of `bindings`, its index in the authored `vulcan.bindings`
    /// list (entries that cannot be read or repeat one are left out of
    /// `bindings`).
    #[serde(skip)]
    pub authored_indices: Vec<usize>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<BindingDiagnostic>,
}

impl NoteBindings {
    /// The index in the authored `vulcan.bindings` list of `bindings[position]`.
    #[must_use]
    pub fn authored_index(&self, position: usize) -> usize {
        self.authored_indices
            .get(position)
            .copied()
            .unwrap_or(position)
    }
}

/// Reads `vulcan.bindings` from one note's frontmatter (as JSON). Entries
/// that cannot be read are left out with an error diagnostic.
#[must_use]
pub fn parse_note_bindings(path: &str, frontmatter: &Value) -> NoteBindings {
    let mut result = NoteBindings {
        path: path.to_string(),
        bindings: Vec::new(),
        authored_indices: Vec::new(),
        diagnostics: Vec::new(),
    };
    let Some(vulcan) = frontmatter.get("vulcan") else {
        return result;
    };
    let Some(raw) = vulcan.get("bindings") else {
        return result;
    };
    let error = |result: &mut NoteBindings, index: Option<usize>, message: String| {
        result.diagnostics.push(BindingDiagnostic {
            severity: BindingSeverity::Error,
            code: BindingIssue::MalformedBinding,
            path: path.to_string(),
            index,
            message,
        });
    };
    let Some(entries) = raw.as_array() else {
        error(
            &mut result,
            None,
            "`vulcan.bindings` must be a list".to_string(),
        );
        return result;
    };
    for (index, entry) in entries.iter().enumerate() {
        match parse_entry(entry) {
            Ok((binding, warnings)) => {
                if result
                    .bindings
                    .iter()
                    .any(|existing| existing.same_target(&binding))
                {
                    result.diagnostics.push(BindingDiagnostic {
                        severity: BindingSeverity::Warning,
                        code: BindingIssue::DuplicateBinding,
                        path: path.to_string(),
                        index: Some(index),
                        message: format!(
                            "duplicates an earlier binding to `{}` on route `{}`",
                            binding.remote_id, binding.route
                        ),
                    });
                    continue;
                }
                for message in warnings {
                    result.diagnostics.push(BindingDiagnostic {
                        severity: BindingSeverity::Warning,
                        code: BindingIssue::UnknownBindingKey,
                        path: path.to_string(),
                        index: Some(index),
                        message,
                    });
                }
                result.bindings.push(binding);
                result.authored_indices.push(index);
            }
            Err(message) => error(&mut result, Some(index), message),
        }
    }
    result
}

fn parse_entry(entry: &Value) -> Result<(ExternalBinding, Vec<String>), String> {
    let map = entry
        .as_object()
        .ok_or("a binding must be a mapping with `route`, `remote_id` and `relation`")?;
    if let Some(version) = map.get("version") {
        match version.as_u64() {
            Some(version) if version <= BINDINGS_VERSION => {}
            _ => {
                return Err(format!(
                    "binding version {version} is newer than this Vulcan reads ({BINDINGS_VERSION})"
                ))
            }
        }
    }
    let text = |key: &str| -> Result<Option<String>, String> {
        match map.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(text)) => Ok(Some(text.clone())),
            Some(Value::Number(number)) => Ok(Some(number.to_string())),
            Some(_) => Err(format!("`{key}` must be text")),
        }
    };
    let route = text("route")?.ok_or("a binding needs `route`")?;
    if !valid_name(&route) {
        return Err(format!(
            "route `{route}` is not a route name (ASCII letters, digits, `_`, `-`)"
        ));
    }
    let remote_id = text("remote_id")?.ok_or("a binding needs `remote_id`")?;
    if remote_id.trim().is_empty() || remote_id.chars().any(char::is_control) {
        return Err("`remote_id` must be non-empty text without control characters".to_string());
    }
    let relation_text = text("relation")?.ok_or("a binding needs `relation`")?;
    let relation = BindingRelation::parse(&relation_text).ok_or_else(|| {
        format!(
            "unknown relation `{relation_text}` (reference, publication, import, mirror, proxy)"
        )
    })?;
    let recurrence_id = text("recurrence_id")?;
    if recurrence_id.is_some() && relation != BindingRelation::Reference {
        return Err("`recurrence_id` only applies to `reference` bindings".to_string());
    }
    let warnings = map
        .keys()
        .filter(|key| !KNOWN_KEYS.contains(&key.as_str()))
        .map(|key| format!("unknown key `{key}` is kept but ignored"))
        .collect();
    Ok((
        ExternalBinding {
            route,
            remote_id,
            remote_type: text("remote_type")?,
            relation,
            recurrence_id,
        },
        warnings,
    ))
}

fn valid_name(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

/// Checks the vault's bindings against its routes: unknown routes,
/// relations a route cannot have (reference sources only take `reference`),
/// and one remote object claimed by several notes under an exclusive
/// relation.
#[must_use]
pub fn validate_vault_bindings(
    config: &VaultConfig,
    notes: &[NoteBindings],
) -> Vec<BindingDiagnostic> {
    let mut diagnostics = Vec::new();
    let mut claims: BTreeMap<(String, String), Vec<(&str, usize)>> = BTreeMap::new();
    for note in notes {
        let mut targets = Vec::new();
        for (position, binding) in note.bindings.iter().enumerate() {
            let index = note.authored_index(position);
            let mut error = |code: BindingIssue, message: String| {
                diagnostics.push(BindingDiagnostic {
                    severity: BindingSeverity::Error,
                    code,
                    path: note.path.clone(),
                    index: Some(index),
                    message,
                });
            };
            let Some(route) = config.integrations.routes.get(&binding.route) else {
                error(
                    BindingIssue::UnknownRoute,
                    format!("route `{}` is not configured", binding.route),
                );
                continue;
            };
            if route.connector.is_reference_source()
                && binding.relation != BindingRelation::Reference
            {
                error(
                    BindingIssue::RelationNotAllowed,
                    format!(
                        "route `{}` is a read-only `{}` source: only `reference` bindings apply",
                        binding.route,
                        route.connector.as_str()
                    ),
                );
                continue;
            }
            // Parsing already dropped exact duplicates; the connector's own
            // comparison can still find two spellings of one object.
            let key = route.connector.remote_id_key(&binding.remote_id);
            let target = (key.clone().into_owned(), binding.recurrence_id.clone());
            if targets.contains(&target) {
                diagnostics.push(BindingDiagnostic {
                    severity: BindingSeverity::Warning,
                    code: BindingIssue::DuplicateBinding,
                    path: note.path.clone(),
                    index: Some(index),
                    message: format!(
                        "`{}` names the same `{}` object as an earlier binding on route `{}`",
                        binding.remote_id,
                        route.connector.as_str(),
                        binding.route
                    ),
                });
                continue;
            }
            targets.push(target);
            if binding.relation.is_exclusive() {
                claims
                    .entry((binding.route.clone(), key.into_owned()))
                    .or_default()
                    .push((&note.path, index));
            }
        }
    }
    for ((route, remote_id), claimants) in claims {
        let mut paths: Vec<&str> = claimants.iter().map(|(path, _)| *path).collect();
        paths.dedup();
        if paths.len() > 1 {
            for (path, index) in &claimants {
                diagnostics.push(BindingDiagnostic {
                    severity: BindingSeverity::Error,
                    code: BindingIssue::MultiplyBound,
                    path: (*path).to_string(),
                    index: Some(*index),
                    message: format!(
                        "`{remote_id}` on route `{route}` is claimed by {} notes: {}",
                        paths.len(),
                        paths.join(", ")
                    ),
                });
            }
        }
    }
    diagnostics
}

/// Every readable note's bindings, from the cache. Notes without bindings
/// are left out.
pub fn load_vault_bindings(
    paths: &VaultPaths,
    filter: Option<&PermissionFilter>,
) -> Result<Vec<NoteBindings>, PropertyError> {
    let index = load_note_index_with_filter(paths, filter)?;
    let mut notes: Vec<NoteBindings> = index
        .values()
        .map(|note| parse_note_bindings(&note.document_path, &note.frontmatter))
        .filter(|note| !note.bindings.is_empty() || !note.diagnostics.is_empty())
        .collect();
    notes.sort_by(|left, right| left.path.cmp(&right.path));
    Ok(notes)
}

/// The notes with a binding to `remote_id` on `route` (any occurrence when
/// `recurrence_id` is `None`), as `(path, binding)`.
#[must_use]
pub fn notes_bound_to<'a>(
    notes: &'a [NoteBindings],
    route: &str,
    remote_id: &str,
    recurrence_id: Option<&str>,
) -> Vec<(&'a str, &'a ExternalBinding)> {
    notes
        .iter()
        .flat_map(|note| {
            note.bindings
                .iter()
                .map(move |binding| (note.path.as_str(), binding))
        })
        .filter(|(_, binding)| {
            binding.route == route
                && binding.remote_id == remote_id
                && recurrence_id.is_none_or(|wanted| {
                    binding
                        .recurrence_id
                        .as_deref()
                        .is_none_or(|own| own == wanted)
                })
        })
        .collect()
}

/// `frontmatter` (as JSON) with `binding` added to `vulcan.bindings`, or
/// `None` when an equal binding is already there. Other `vulcan` keys and
/// other bindings are kept.
#[must_use]
pub fn with_binding_added(frontmatter: &Value, binding: &ExternalBinding) -> Option<Value> {
    let existing = parse_note_bindings("", frontmatter);
    if existing
        .bindings
        .iter()
        .any(|current| current.same_target(binding))
    {
        return None;
    }
    let mut vulcan = frontmatter
        .get("vulcan")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut entries = vulcan
        .get("bindings")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    entries.push(binding.to_json());
    vulcan.insert("bindings".to_string(), Value::Array(entries));
    Some(Value::Object(vulcan))
}

/// The `vulcan` value with every binding to `remote_id` on `route` (and
/// `recurrence_id`, when given) removed, or `None` when there is none.
/// `Some(Value::Null)` means the `vulcan` key is left empty and can go.
#[must_use]
pub fn with_binding_removed(
    frontmatter: &Value,
    route: &str,
    remote_id: &str,
    recurrence_id: Option<&str>,
) -> Option<Value> {
    let mut vulcan = frontmatter.get("vulcan")?.as_object()?.clone();
    let entries = vulcan.get("bindings")?.as_array()?.clone();
    let kept: Vec<Value> = entries
        .iter()
        .filter(|entry| {
            let matches = entry.get("route").and_then(Value::as_str) == Some(route)
                && entry.get("remote_id").and_then(Value::as_str) == Some(remote_id)
                && recurrence_id.is_none_or(|wanted| {
                    entry.get("recurrence_id").and_then(Value::as_str) == Some(wanted)
                });
            !matches
        })
        .cloned()
        .collect();
    if kept.len() == entries.len() {
        return None;
    }
    if kept.is_empty() {
        vulcan.remove("bindings");
    } else {
        vulcan.insert("bindings".to_string(), Value::Array(kept));
    }
    Some(if vulcan.is_empty() {
        Value::Null
    } else {
        Value::Object(vulcan)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{
        IntegrationConnectorConfig, IntegrationRouteAuthorityConfig, IntegrationRouteConfig,
        IntegrationRouteDirectionConfig,
    };
    use serde_json::json;

    fn note(path: &str, bindings: &Value) -> NoteBindings {
        parse_note_bindings(path, &json!({ "vulcan": { "bindings": bindings } }))
    }

    #[test]
    fn reads_valid_bindings_and_diagnoses_bad_entries() {
        let parsed = note(
            "Meetings/Standup.md",
            &json!([
                {"route": "team", "remote_id": "standup", "remote_type": "event", "relation": "reference", "recurrence_id": "20261201T090000Z"},
                {"route": "team", "remote_id": "standup", "relation": "reference", "recurrence_id": "20261201T090000Z"},
                {"route": "wiki", "remote_id": "doc-1", "relation": "publication", "colour": "red"},
                {"route": "bad name", "remote_id": "x", "relation": "reference"},
                {"route": "wiki", "remote_id": "", "relation": "import"},
                {"route": "wiki", "remote_id": "y", "relation": "sideways"},
                {"route": "wiki", "remote_id": "z", "relation": "import", "recurrence_id": "1"},
                {"route": "wiki", "remote_id": "z", "relation": "import", "version": 9},
                "not a mapping"
            ]),
        );
        assert_eq!(parsed.bindings.len(), 2);
        assert_eq!(parsed.bindings[0].remote_type.as_deref(), Some("event"));
        let summary: Vec<(BindingSeverity, Option<usize>)> = parsed
            .diagnostics
            .iter()
            .map(|diagnostic| (diagnostic.severity, diagnostic.index))
            .collect();
        assert_eq!(
            summary,
            [
                (BindingSeverity::Warning, Some(1)),
                (BindingSeverity::Warning, Some(2)),
                (BindingSeverity::Error, Some(3)),
                (BindingSeverity::Error, Some(4)),
                (BindingSeverity::Error, Some(5)),
                (BindingSeverity::Error, Some(6)),
                (BindingSeverity::Error, Some(7)),
                (BindingSeverity::Error, Some(8)),
            ]
        );
        assert!(parse_note_bindings("a.md", &json!({"title": "x"}))
            .bindings
            .is_empty());
        assert_eq!(
            parse_note_bindings("a.md", &json!({"vulcan": {"bindings": "x"}}))
                .diagnostics
                .len(),
            1
        );
    }

    #[test]
    fn vault_validation_checks_routes_relations_and_exclusive_claims() {
        let mut config = VaultConfig::default();
        config.integrations.routes.insert(
            "team".into(),
            IntegrationRouteConfig {
                connector: IntegrationConnectorConfig::Webcal,
                profile: "team".into(),
                direction: IntegrationRouteDirectionConfig::Pull,
                authority: IntegrationRouteAuthorityConfig::Remote,
                ..IntegrationRouteConfig::default()
            },
        );
        config.integrations.routes.insert(
            "wiki".into(),
            IntegrationRouteConfig {
                profile: "wiki".into(),
                ..IntegrationRouteConfig::default()
            },
        );
        let notes = [
            note(
                "A.md",
                &json!([{"route": "team", "remote_id": "e", "relation": "reference"}]),
            ),
            note(
                "B.md",
                &json!([{"route": "team", "remote_id": "e", "relation": "reference"}]),
            ),
            note(
                "C.md",
                &json!([{"route": "team", "remote_id": "e", "relation": "import"}]),
            ),
            note(
                "D.md",
                &json!([{"route": "wiki", "remote_id": "d", "relation": "publication"}]),
            ),
            note(
                "E.md",
                &json!([{"route": "wiki", "remote_id": "d", "relation": "mirror"}]),
            ),
            note(
                "F.md",
                &json!([{"route": "gone", "remote_id": "d", "relation": "reference"}]),
            ),
        ];
        let diagnostics = validate_vault_bindings(&config, &notes);
        let paths: Vec<&str> = diagnostics
            .iter()
            .map(|diagnostic| diagnostic.path.as_str())
            .collect();
        assert_eq!(paths, ["C.md", "F.md", "D.md", "E.md"]);
        assert!(diagnostics[0].message.contains("only `reference`"));
        assert!(diagnostics[2].message.contains("claimed by 2 notes"));

        let bound = notes_bound_to(&notes, "team", "e", None);
        assert_eq!(
            bound.iter().map(|(path, _)| *path).collect::<Vec<_>>(),
            ["A.md", "B.md", "C.md"]
        );
    }

    #[test]
    fn vault_diagnostics_name_the_authored_entry_and_carry_codes() {
        let mut config = VaultConfig::default();
        config.integrations.routes.insert(
            "wiki".into(),
            IntegrationRouteConfig {
                connector: IntegrationConnectorConfig::Outline,
                profile: "wiki".into(),
                ..IntegrationRouteConfig::default()
            },
        );
        // The unreadable first entry is left out of `bindings`, so the
        // second entry's diagnostics must still say index 1.
        let notes = [
            note(
                "A.md",
                &json!([
                    "not a mapping",
                    {"route": "nowhere", "remote_id": "x", "relation": "import"},
                    {"route": "wiki", "remote_id": "doc", "relation": "publication"},
                ]),
            ),
            note(
                "B.md",
                &json!([{"route": "wiki", "remote_id": "doc", "relation": "mirror"}]),
            ),
        ];
        assert_eq!(notes[0].authored_indices, [1, 2]);
        assert_eq!(notes[0].diagnostics[0].code, BindingIssue::MalformedBinding);
        let diagnostics = validate_vault_bindings(&config, &notes);
        let summary: Vec<(&str, Option<usize>, BindingIssue)> = diagnostics
            .iter()
            .map(|diagnostic| (diagnostic.path.as_str(), diagnostic.index, diagnostic.code))
            .collect();
        assert_eq!(
            summary,
            [
                ("A.md", Some(1), BindingIssue::UnknownRoute),
                ("A.md", Some(2), BindingIssue::MultiplyBound),
                ("B.md", Some(0), BindingIssue::MultiplyBound),
            ]
        );
        for issue in BindingIssue::ALL {
            assert_eq!(BindingIssue::parse(issue.as_str()), Some(issue));
            assert_eq!(
                serde_json::to_value(issue).unwrap(),
                Value::String(issue.as_str().to_string())
            );
        }
    }

    #[test]
    fn vault_validation_compares_remote_ids_the_connector_way() {
        let mut config = VaultConfig::default();
        for (name, connector) in [
            ("wiki", IntegrationConnectorConfig::Outline),
            ("space", IntegrationConnectorConfig::SilverBullet),
            ("pad", IntegrationConnectorConfig::HedgeDoc),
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
        let uuid = "0193f7a2-5b6c-7d8e-9f00-aabbccddeeff";
        let notes = [
            // Outline UUIDs ignore ASCII case, across notes and within one.
            note(
                "A.md",
                &json!([{"route": "wiki", "remote_id": uuid, "relation": "publication"}]),
            ),
            note(
                "B.md",
                &json!([{"route": "wiki", "remote_id": uuid.to_uppercase(), "relation": "mirror"}]),
            ),
            note(
                "C.md",
                &json!([
                    {"route": "wiki", "remote_id": "AB-1", "relation": "reference"},
                    {"route": "wiki", "remote_id": "ab-1", "relation": "reference"},
                ]),
            ),
            // SilverBullet paths compare in NFC but keep case.
            note(
                "D.md",
                &json!([{"route": "space", "remote_id": "Caf\u{e9}.md", "relation": "import"}]),
            ),
            note(
                "E.md",
                &json!([{"route": "space", "remote_id": "Cafe\u{301}.md", "relation": "import"}]),
            ),
            note(
                "F.md",
                &json!([{"route": "space", "remote_id": "caf\u{e9}.md", "relation": "import"}]),
            ),
            // HedgeDoc ids are case-sensitive.
            note(
                "G.md",
                &json!([{"route": "pad", "remote_id": "aBc", "relation": "mirror"}]),
            ),
            note(
                "H.md",
                &json!([{"route": "pad", "remote_id": "abc", "relation": "mirror"}]),
            ),
        ];
        let diagnostics = validate_vault_bindings(&config, &notes);
        let summary: Vec<(&str, Option<usize>, BindingSeverity)> = diagnostics
            .iter()
            .map(|diagnostic| {
                (
                    diagnostic.path.as_str(),
                    diagnostic.index,
                    diagnostic.severity,
                )
            })
            .collect();
        assert_eq!(
            summary,
            [
                ("C.md", Some(1), BindingSeverity::Warning),
                ("D.md", Some(0), BindingSeverity::Error),
                ("E.md", Some(0), BindingSeverity::Error),
                ("A.md", Some(0), BindingSeverity::Error),
                ("B.md", Some(0), BindingSeverity::Error),
            ]
        );
        assert!(diagnostics[0].message.contains("same `outline` object"));
        // Bindings keep the ID as authored.
        assert_eq!(notes[1].bindings[0].remote_id, uuid.to_uppercase());
    }

    #[test]
    fn adding_and_removing_bindings_keeps_other_keys() {
        let binding = ExternalBinding {
            route: "team".into(),
            remote_id: "standup".into(),
            remote_type: Some("event".into()),
            relation: BindingRelation::Reference,
            recurrence_id: None,
        };
        let frontmatter = json!({"title": "x", "vulcan": {"other": 1}});
        let vulcan = with_binding_added(&frontmatter, &binding).unwrap();
        assert_eq!(vulcan["other"], 1);
        assert_eq!(vulcan["bindings"][0]["remote_id"], "standup");
        let updated = json!({"title": "x", "vulcan": vulcan});
        assert!(with_binding_added(&updated, &binding).is_none());
        let removed = with_binding_removed(&updated, "team", "standup", None).unwrap();
        assert_eq!(removed, json!({"other": 1}));
        assert!(with_binding_removed(&updated, "team", "other", None).is_none());
        let only = json!({"vulcan": {"bindings": [binding.to_json()]}});
        assert_eq!(
            with_binding_removed(&only, "team", "standup", None),
            Some(Value::Null)
        );
    }
}
