use super::{
    compose_mdbase_type_behavior, resolve_match_field_locations, MdbaseCollection,
    MdbaseRecordDiagnostic, MdbaseRecordDiagnosticSeverity, MdbaseRecordDocument,
    MdbaseTypeRegistry, MdbaseValidationLevel,
};
use crate::config::VaultConfig;
use crate::parser::{parse_document, LinkKind, RawLink};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MdbaseLinkFormat {
    Wikilink,
    Markdown,
    Path,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MdbaseLinkSource {
    Frontmatter,
    Body,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MdbaseLinkResolution {
    Resolved,
    NotFound,
    Ambiguous,
    Invalid,
    TargetTypeMismatch,
}

/// A loss-preserving mdbase link occurrence. `raw` is suitable for future
/// round-trip rewrites; the remaining members are parsed or derived.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MdbaseLink {
    pub raw: String,
    pub target: String,
    pub alias: Option<String>,
    pub anchor: Option<String>,
    pub format: MdbaseLinkFormat,
    pub is_relative: bool,
    pub source: MdbaseLinkSource,
    pub field: Option<String>,
    /// Where in the frontmatter this occurrence was found, with list
    /// positions filled in (`placements[1].map` for the field
    /// `placements[].map`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
    pub target_type: Option<MdbaseLinkTargetType>,
    pub validate_exists: bool,
    pub embed: bool,
    pub resolved_path: Option<String>,
    pub resolution: MdbaseLinkResolution,
    /// The other records a basename or path-suffix link could also mean.
    /// The link resolves to `resolved_path` as Obsidian does (notes under the
    /// linking note's folder first, then the shortest path), and the
    /// ambiguity is reported as a `link_ambiguous_basename` diagnostic.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ambiguous_with: Vec<String>,
}

/// A link rule's `target_type`: one type name or a list of them, as written.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum MdbaseLinkTargetType {
    One(String),
    Many(Vec<String>),
}

impl MdbaseLinkTargetType {
    #[must_use]
    pub fn names(&self) -> Vec<&str> {
        match self {
            Self::One(name) => vec![name.as_str()],
            Self::Many(names) => names.iter().map(String::as_str).collect(),
        }
    }

    /// Whether this accepts every target (`any`, alone or in a list).
    #[must_use]
    pub fn is_any(&self) -> bool {
        self.names().contains(&"any")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ParsedLink {
    raw: String,
    target: String,
    alias: Option<String>,
    anchor: Option<String>,
    format: MdbaseLinkFormat,
    embed: bool,
}

/// Source-local parse facts only: no target resolution or visible-scope answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct BodyLinkFacts {
    links: Vec<ParsedLink>,
    tags: Vec<String>,
}

#[cfg(test)]
thread_local! {
    static BODY_FACT_PARSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(super) fn take_body_fact_parse_count() -> usize {
    BODY_FACT_PARSES.with(|count| count.replace(0))
}

impl BodyLinkFacts {
    pub(super) fn parse(body: &str) -> Self {
        #[cfg(test)]
        BODY_FACT_PARSES.with(|count| count.set(count.get() + 1));
        let parsed = parse_document(body, &VaultConfig::default());
        Self {
            links: parsed.links.iter().filter_map(parsed_body_link).collect(),
            tags: parsed.tags.into_iter().map(|tag| tag.tag_text).collect(),
        }
    }
}

#[derive(Debug, Clone)]
struct LinkRule<'a> {
    field: &'a str,
    target_type: Option<MdbaseLinkTargetType>,
    validate_exists: bool,
}

/// Resolution-only data from the caller's visible snapshot. Never retain note
/// bodies, exact source, arbitrary fields, diagnostics, or contract views here.
/// Link targets of a record set. A record contributes only its path, types,
/// basename, and authored ID, so resolution against an unchanged index is
/// unchanged however else other records change.
#[derive(Default)]
pub(super) struct LinkTargetIndex {
    types_by_path: BTreeMap<String, Vec<String>>,
    paths_by_basename: BTreeMap<String, Vec<String>>,
    paths_by_id: BTreeMap<String, Vec<String>>,
    /// Records every key resolution asks for, when collecting the keys a
    /// partial index must cover (see [`LinkLookupKeys`]).
    recorder: Option<std::sync::Mutex<LinkLookupKeys>>,
}

/// The index keys some resolutions consult. An index holding every record
/// that has one of these paths, basenames, or IDs resolves those links
/// exactly as the full index does, because resolution reads nothing else.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct LinkLookupKeys {
    pub(super) paths: std::collections::BTreeSet<String>,
    pub(super) basenames: std::collections::BTreeSet<String>,
    pub(super) ids: std::collections::BTreeSet<String>,
}

impl LinkTargetIndex {
    /// An empty index that records the keys looked up in it.
    pub(super) fn recording() -> Self {
        Self {
            recorder: Some(std::sync::Mutex::new(LinkLookupKeys::default())),
            ..Self::default()
        }
    }

    pub(super) fn recorded_keys(self) -> LinkLookupKeys {
        self.recorder
            .and_then(|recorder| recorder.into_inner().ok())
            .unwrap_or_default()
    }

    fn record(&self, update: impl FnOnce(&mut LinkLookupKeys)) {
        if let Some(recorder) = &self.recorder {
            if let Ok(mut keys) = recorder.lock() {
                update(&mut keys);
            }
        }
    }

    fn types_of(&self, path: &str) -> Option<&Vec<String>> {
        self.record(|keys| {
            keys.paths.insert(path.to_string());
        });
        self.types_by_path.get(path)
    }

    fn paths_with_basename(&self, basename: &str) -> Option<&Vec<String>> {
        self.record(|keys| {
            keys.basenames.insert(basename.to_string());
        });
        self.paths_by_basename.get(basename)
    }

    fn paths_with_id(&self, id: &str) -> Option<&Vec<String>> {
        self.record(|keys| {
            keys.ids.insert(id.to_string());
        });
        self.paths_by_id.get(id)
    }

    fn new(records: &[MdbaseRecordDocument], id_field: &str) -> Self {
        let mut index = Self::default();
        for record in records {
            // IDs intentionally come from authored values, never read defaults.
            index.insert(
                &record.path,
                &record.types,
                &record.file.basename,
                record
                    .frontmatter
                    .get(id_field)
                    .and_then(serde_json::Value::as_str),
            );
        }
        index
    }

    /// Add one record; callers insert records in path order.
    pub(super) fn insert(
        &mut self,
        path: &str,
        types: &[String],
        basename: &str,
        id: Option<&str>,
    ) {
        self.types_by_path
            .entry(path.to_string())
            .or_insert_with(|| types.to_vec());
        self.paths_by_basename
            .entry(basename.to_string())
            .or_default()
            .push(path.to_string());
        if let Some(id) = id {
            self.paths_by_id
                .entry(id.to_string())
                .or_default()
                .push(path.to_string());
        }
    }
}

pub(crate) fn resolve_collection_links(
    collection: &MdbaseCollection,
    types: &MdbaseTypeRegistry,
    records: &mut [MdbaseRecordDocument],
) {
    use rayon::prelude::*;
    // Body parsing is independent per record; resolution then uses one index.
    let facts = records
        .par_iter()
        .map(|record| (record.path.clone(), BodyLinkFacts::parse(&record.body)))
        .collect::<Vec<_>>()
        .into_iter()
        .collect();
    resolve_collection_links_with_body_facts(collection, types, records, &facts);
}

pub(super) fn resolve_collection_links_with_body_facts(
    collection: &MdbaseCollection,
    types: &MdbaseTypeRegistry,
    records: &mut [MdbaseRecordDocument],
    body_facts: &BTreeMap<String, BodyLinkFacts>,
) {
    use rayon::prelude::*;
    let id_field = collection.config.settings.id_field.as_str();
    let index = LinkTargetIndex::new(records, id_field);
    // Each record resolves only its own links against the shared index.
    records.par_iter_mut().for_each(|record| {
        let facts = body_facts.get(&record.path);
        resolve_record_links(collection, types, record, facts, &index);
    });
}

/// Resolve one record's frontmatter and body links against `index`.
pub(super) fn resolve_record_links(
    collection: &MdbaseCollection,
    types: &MdbaseTypeRegistry,
    record: &mut MdbaseRecordDocument,
    body_facts: Option<&BodyLinkFacts>,
    index: &LinkTargetIndex,
) {
    let fallback;
    let facts = if let Some(facts) = body_facts {
        facts
    } else {
        fallback = BodyLinkFacts::parse(&record.body);
        &fallback
    };
    let links = record_links(types, record, facts, index);
    add_link_diagnostics(collection, record, &links);
    record.links = links;
    record.tags = collect_record_tags(record, facts.tags.iter().cloned());
}

/// Every index key resolving `record`'s links consults. A record whose keys
/// meet none of a change's old and new paths, basenames, and IDs resolves
/// exactly as before that change.
pub(super) fn record_link_lookup_keys(
    types: &MdbaseTypeRegistry,
    record: &MdbaseRecordDocument,
    body_facts: &BodyLinkFacts,
) -> LinkLookupKeys {
    let recording = LinkTargetIndex::recording();
    record_links(types, record, body_facts, &recording);
    recording.recorded_keys()
}

/// `record`'s frontmatter and body links resolved against `index`, sorted.
fn record_links(
    types: &MdbaseTypeRegistry,
    record: &MdbaseRecordDocument,
    facts: &BodyLinkFacts,
    index: &LinkTargetIndex,
) -> Vec<MdbaseLink> {
    let behavior = compose_mdbase_type_behavior(types, &record.types);
    let mut links = Vec::new();
    if let Some(frontmatter) = record.effective_frontmatter.as_object() {
        for (field, value) in &behavior.links {
            let rule = link_rule(field, value);
            for (location, value) in resolve_match_field_locations(frontmatter, field) {
                for (location, value) in link_strings(location, value) {
                    if let Some(parsed) = parse_link_value(value) {
                        links.push(resolve_link(parsed, record, Some((&rule, location)), index));
                    }
                }
            }
        }
    }
    links.extend(
        facts
            .links
            .iter()
            .cloned()
            .map(|parsed| resolve_link(parsed, record, None, index)),
    );
    links.sort_by(|left, right| {
        left.source
            .cmp(&right.source)
            .then_with(|| left.field.cmp(&right.field))
            .then_with(|| left.raw.cmp(&right.raw))
    });
    links
}

/// The rule for one `collection.links` field. Type-file validation has
/// already refused a `target_type` that is neither a name nor a list of them.
fn link_rule<'a>(field: &'a str, value: &'a serde_json::Value) -> LinkRule<'a> {
    LinkRule {
        field,
        target_type: value
            .get("target_type")
            .and_then(|declared| serde_json::from_value(declared.clone()).ok()),
        validate_exists: value
            .get("validate_exists")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false),
    }
}

/// The link strings in a selected value, each with its location: the value
/// itself, or the string items of a list (`related[0]`, `related[1]`, ...).
fn link_strings(location: String, value: &serde_json::Value) -> Vec<(String, &str)> {
    match value {
        serde_json::Value::String(value) => vec![(location, value.as_str())],
        serde_json::Value::Array(values) => values
            .iter()
            .enumerate()
            .filter_map(|(position, value)| {
                value
                    .as_str()
                    .map(|value| (format!("{location}[{position}]"), value))
            })
            .collect(),
        _ => Vec::new(),
    }
}

pub(crate) fn parse_mdbase_link_value(value: &str) -> Option<MdbaseLink> {
    let parsed = parse_link_value(value)?;
    Some(MdbaseLink {
        is_relative: !parsed.target.starts_with('/'),
        raw: parsed.raw,
        target: parsed.target,
        alias: parsed.alias,
        anchor: parsed.anchor,
        format: parsed.format,
        source: MdbaseLinkSource::Body,
        field: None,
        location: None,
        target_type: None,
        validate_exists: false,
        embed: parsed.embed,
        resolved_path: None,
        resolution: MdbaseLinkResolution::NotFound,
        ambiguous_with: Vec::new(),
    })
}

fn parse_link_value(value: &str) -> Option<ParsedLink> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    let parsed = parse_document(trimmed, &VaultConfig::default());
    if let Some(link) = parsed.links.first() {
        if let Some(link) = parsed_body_link(link) {
            return Some(link);
        }
    }
    let (target, anchor) = split_anchor(trimmed);
    Some(ParsedLink {
        raw: value.to_string(),
        target: target.to_string(),
        alias: None,
        anchor: anchor.map(ToString::to_string),
        format: MdbaseLinkFormat::Path,
        embed: false,
    })
}

fn parsed_body_link(link: &RawLink) -> Option<ParsedLink> {
    if link.link_kind == LinkKind::External {
        return None;
    }
    let target = link.target_path_candidate.as_deref()?;
    let anchor = link
        .target_heading
        .as_deref()
        .map(ToString::to_string)
        .or_else(|| {
            link.target_block
                .as_deref()
                .map(|block| format!("^{block}"))
        });
    Some(ParsedLink {
        raw: link.raw_text.clone(),
        target: target.to_string(),
        alias: link.display_text.clone(),
        anchor,
        format: match link.link_kind {
            LinkKind::Wikilink | LinkKind::Embed => MdbaseLinkFormat::Wikilink,
            LinkKind::Markdown => MdbaseLinkFormat::Markdown,
            LinkKind::External | LinkKind::CanvasFileRef => return None,
        },
        embed: link.link_kind == LinkKind::Embed,
    })
}

fn split_anchor(value: &str) -> (&str, Option<&str>) {
    value
        .split_once('#')
        .map_or((value, None), |(target, anchor)| (target, Some(anchor)))
}

fn resolve_link(
    parsed: ParsedLink,
    source: &MdbaseRecordDocument,
    rule: Option<(&LinkRule<'_>, String)>,
    index: &LinkTargetIndex,
) -> MdbaseLink {
    let is_relative = !parsed.target.starts_with('/');
    let (resolved_path, mut resolution, ambiguous_with) =
        resolve_target(&parsed, &source.path, index);
    let target_type = rule.as_ref().and_then(|(rule, _)| rule.target_type.clone());
    if let (Some(target_type), Some(path)) = (&target_type, &resolved_path) {
        let matches = target_type.is_any()
            || index.types_of(path).is_some_and(|types| {
                types.iter().any(|name| {
                    target_type
                        .names()
                        .iter()
                        .any(|wanted| name.eq_ignore_ascii_case(wanted))
                })
            });
        if !matches {
            resolution = MdbaseLinkResolution::TargetTypeMismatch;
        }
    }
    let (field, location) = match &rule {
        Some((rule, location)) => (Some(rule.field.to_string()), Some(location.clone())),
        None => (None, None),
    };
    MdbaseLink {
        raw: parsed.raw,
        target: parsed.target,
        alias: parsed.alias,
        anchor: parsed.anchor,
        format: parsed.format,
        is_relative,
        source: if rule.is_some() {
            MdbaseLinkSource::Frontmatter
        } else {
            MdbaseLinkSource::Body
        },
        field,
        location,
        target_type,
        validate_exists: rule.is_some_and(|(rule, _)| rule.validate_exists),
        embed: parsed.embed,
        resolved_path,
        resolution,
        ambiguous_with,
    }
}

fn resolve_target(
    parsed: &ParsedLink,
    source_path: &str,
    index: &LinkTargetIndex,
) -> (Option<String>, MdbaseLinkResolution, Vec<String>) {
    let simple_wikilink = parsed.format == MdbaseLinkFormat::Wikilink
        && !parsed.target.contains('/')
        && !parsed.target.starts_with('.');
    if simple_wikilink {
        if let Some(paths) = index.paths_with_id(&parsed.target) {
            return match paths.as_slice() {
                [path] => (
                    Some(path.clone()),
                    MdbaseLinkResolution::Resolved,
                    Vec::new(),
                ),
                [] => unreachable!("ID index never stores empty entries"),
                _ => (None, MdbaseLinkResolution::Ambiguous, Vec::new()),
            };
        }
    }
    if parsed.format == MdbaseLinkFormat::Path {
        // Bare paths are not links to Obsidian; mdbase reads them relative
        // to the linking record.
        let Some(candidate) = normalize_target_path(source_path, &parsed.target) else {
            return (None, MdbaseLinkResolution::Invalid, Vec::new());
        };
        let (path, resolution) = resolve_exact(candidate, index);
        return (path, resolution, Vec::new());
    }
    let resolution = resolve_obsidian_link(&parsed.target, source_path, |basename| {
        index
            .paths_with_basename(basename)
            .cloned()
            .unwrap_or_default()
    });
    match resolution {
        ObsidianLinkResolution::Invalid => (None, MdbaseLinkResolution::Invalid, Vec::new()),
        ObsidianLinkResolution::Found(mut candidates) => {
            if candidates.is_empty() {
                return (None, MdbaseLinkResolution::NotFound, Vec::new());
            }
            let path = candidates.remove(0);
            // Record the resolved path so incremental type lookups see it.
            index.types_of(&path);
            (Some(path), MdbaseLinkResolution::Resolved, candidates)
        }
    }
}

/// What [`resolve_obsidian_link`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ObsidianLinkResolution {
    /// Candidate records in Obsidian's order: the link resolves to the first,
    /// and more than one means the link is ambiguous. Empty when nothing
    /// matches.
    Found(Vec<String>),
    /// A relative link that climbs out of the collection, or a target with a
    /// backslash or NUL.
    Invalid,
}

/// Resolves a wikilink or Markdown link target the way Obsidian's
/// `MetadataCache.getLinkpathDest` does, over Markdown records:
///
/// 1. candidates are the records whose basename is the target's;
/// 2. `./` and `../` targets are joined to the linking note's folder;
/// 3. a record at exactly that vault path wins;
/// 4. a target starting with `/` matches nothing else;
/// 5. otherwise every candidate whose path ends with the target matches,
///    those under the linking note's folder first, each group shortest path
///    first.
///
/// Unlike Obsidian, matching is case-sensitive, as the rest of mdbase is.
/// `paths_with_basename` lists the records with a basename (no extension).
pub(crate) fn resolve_obsidian_link(
    target: &str,
    source_path: &str,
    paths_with_basename: impl FnOnce(&str) -> Vec<String>,
) -> ObsidianLinkResolution {
    if target.contains(['\\', '\0']) {
        return ObsidianLinkResolution::Invalid;
    }
    let wanted = if std::path::Path::new(target)
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
    {
        target.to_string()
    } else {
        format!("{target}.md")
    };
    let file_name = wanted
        .rsplit_once('/')
        .map_or(wanted.as_str(), |(_, name)| name);
    let basename = &file_name[..file_name.len() - ".md".len()];
    let candidates = paths_with_basename(basename);
    if candidates.is_empty() {
        return ObsidianLinkResolution::Found(Vec::new());
    }
    let source_folder = source_path
        .rsplit_once('/')
        .map_or("", |(folder, _)| folder);
    let mut wanted = wanted;
    if wanted.starts_with("./") || wanted.starts_with("../") {
        let Some(joined) = normalize_target_path(source_path, &wanted) else {
            return ObsidianLinkResolution::Invalid;
        };
        wanted = joined;
    }
    let wanted = wanted.strip_prefix('/').unwrap_or(&wanted);
    if let Some(exact) = candidates.iter().find(|path| path.as_str() == wanted) {
        return ObsidianLinkResolution::Found(vec![exact.clone()]);
    }
    if target.starts_with('/') {
        return ObsidianLinkResolution::Found(Vec::new());
    }
    let (mut near, mut far): (Vec<String>, Vec<String>) = candidates
        .into_iter()
        .filter(|path| path.ends_with(wanted))
        .partition(|path| path.starts_with(source_folder));
    let by_length =
        |left: &String, right: &String| left.len().cmp(&right.len()).then_with(|| left.cmp(right));
    near.sort_by(by_length);
    far.sort_by(by_length);
    near.extend(far);
    ObsidianLinkResolution::Found(near)
}

fn resolve_exact(
    candidate: String,
    index: &LinkTargetIndex,
) -> (Option<String>, MdbaseLinkResolution) {
    let candidates = if std::path::Path::new(&candidate)
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
    {
        vec![candidate]
    } else {
        vec![candidate.clone(), format!("{candidate}.md")]
    };
    candidates
        .into_iter()
        .find(|candidate| index.types_of(candidate).is_some())
        .map_or((None, MdbaseLinkResolution::NotFound), |path| {
            (Some(path), MdbaseLinkResolution::Resolved)
        })
}

fn normalize_target_path(source_path: &str, target: &str) -> Option<String> {
    let mut components = Vec::new();
    if !target.starts_with('/') {
        if let Some((folder, _)) = source_path.rsplit_once('/') {
            components.extend(folder.split('/').filter(|value| !value.is_empty()));
        }
    }
    for component in target.trim_start_matches('/').split('/') {
        match component {
            "" | "." => {}
            ".." => {
                components.pop()?;
            }
            value if value.contains(['\\', '\0']) => return None,
            value => components.push(value),
        }
    }
    (!components.is_empty()).then(|| components.join("/"))
}

fn add_link_diagnostics(
    collection: &MdbaseCollection,
    record: &mut MdbaseRecordDocument,
    links: &[MdbaseLink],
) {
    if collection.config.settings.validation == MdbaseValidationLevel::Off {
        return;
    }
    let severity = if collection.config.settings.validation == MdbaseValidationLevel::Error {
        MdbaseRecordDiagnosticSeverity::Error
    } else {
        MdbaseRecordDiagnosticSeverity::Warning
    };
    for link in links
        .iter()
        .filter(|link| link.source == MdbaseLinkSource::Frontmatter)
    {
        let location = link
            .location
            .clone()
            .or_else(|| link.field.clone())
            .unwrap_or_default();
        let diagnostic = match link.resolution {
            MdbaseLinkResolution::NotFound if link.validate_exists => Some((
                "link_not_found",
                format!("link target was not found at {location}: {}", link.target),
            )),
            MdbaseLinkResolution::Ambiguous if link.validate_exists => Some((
                "link_ambiguous",
                format!("link target is ambiguous at {location}: {}", link.target),
            )),
            MdbaseLinkResolution::Invalid => Some((
                "link_invalid",
                format!(
                    "link target escapes the collection at {location}: {}",
                    link.target
                ),
            )),
            MdbaseLinkResolution::TargetTypeMismatch => Some((
                "link_target_type_mismatch",
                format!(
                    "link target at {location} has the wrong type: {} (expected {})",
                    link.target,
                    link.target_type
                        .as_ref()
                        .map_or_else(String::new, |target_type| {
                            target_type.names().join(" or ")
                        })
                ),
            )),
            _ => None,
        };
        if let Some((code, message)) = diagnostic {
            record.diagnostics.push(MdbaseRecordDiagnostic {
                severity,
                code: code.to_string(),
                message,
                path: record.path.clone(),
                field: location.clone(),
                type_name: None,
                schema_path: None,
                related_paths: link.resolved_path.iter().cloned().collect(),
            });
        }
        if !link.ambiguous_with.is_empty() {
            // The link still resolves, as in Obsidian, so this only warns.
            record.diagnostics.push(MdbaseRecordDiagnostic {
                severity: MdbaseRecordDiagnosticSeverity::Warning,
                code: "link_ambiguous_basename".to_string(),
                message: format!(
                    "link target at {location} matches {} notes and resolves to {}: {}",
                    link.ambiguous_with.len() + 1,
                    link.resolved_path.as_deref().unwrap_or_default(),
                    link.target
                ),
                path: record.path.clone(),
                field: location,
                type_name: None,
                schema_path: None,
                related_paths: link
                    .resolved_path
                    .iter()
                    .chain(&link.ambiguous_with)
                    .cloned()
                    .collect(),
            });
        }
    }
}

fn collect_record_tags(
    record: &MdbaseRecordDocument,
    body_tags: impl IntoIterator<Item = String>,
) -> Vec<String> {
    let mut tags = std::collections::BTreeSet::new();
    if let Some(value) = record.effective_frontmatter.get("tags") {
        match value {
            serde_json::Value::String(value) => {
                tags.extend(value.split([',', ' ']).filter_map(normalize_tag));
            }
            serde_json::Value::Array(values) => tags.extend(
                values
                    .iter()
                    .filter_map(serde_json::Value::as_str)
                    .filter_map(normalize_tag),
            ),
            _ => {}
        }
    }
    tags.extend(body_tags.into_iter().filter_map(|tag| normalize_tag(&tag)));
    tags.into_iter().collect()
}

fn normalize_tag(value: &str) -> Option<String> {
    let value = value.trim().trim_start_matches('#');
    (!value.is_empty()).then(|| value.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(path: &str, id: serde_json::Value) -> MdbaseRecordDocument {
        MdbaseRecordDocument {
            path: path.to_string(),
            revision: String::new(),
            types: vec!["task".to_string()],
            frontmatter: serde_json::Value::Object(serde_json::Map::from_iter([(
                "key".to_string(),
                id,
            )])),
            effective_frontmatter: serde_json::json!({"key": "default-id"}),
            body: String::new(),
            document: None,
            file: super::super::records::file_metadata(path, 0, None),
            links: vec![],
            tags: vec![],
            display: None,
            contract_views: vec![],
            diagnostics: vec![],
        }
    }

    // Independent scan-based oracle: IDs first for bare wikilinks, then
    // Obsidian's `getLinkpathDest` transcribed step by step (case-sensitive),
    // and bare paths relative to the source.
    #[allow(clippy::many_single_char_names)] // Named as in Obsidian's code.
    fn scan_target(
        parsed: &ParsedLink,
        source: &str,
        records: &[MdbaseRecordDocument],
    ) -> (Option<String>, MdbaseLinkResolution, Vec<String>) {
        let found = |path: String| (Some(path), MdbaseLinkResolution::Resolved, Vec::new());
        let not_found = (None, MdbaseLinkResolution::NotFound, Vec::new());
        if parsed.format == MdbaseLinkFormat::Wikilink
            && !parsed.target.contains('/')
            && !parsed.target.starts_with('.')
        {
            let ids = records
                .iter()
                .filter(|record| {
                    record
                        .frontmatter
                        .get("key")
                        .and_then(serde_json::Value::as_str)
                        == Some(parsed.target.as_str())
                })
                .collect::<Vec<_>>();
            if ids.len() > 1 {
                return (None, MdbaseLinkResolution::Ambiguous, Vec::new());
            }
            if let Some(record) = ids.first() {
                return found(record.path.clone());
            }
        }
        if parsed.format == MdbaseLinkFormat::Path {
            let Some(candidate) = normalize_target_path(source, &parsed.target) else {
                return (None, MdbaseLinkResolution::Invalid, Vec::new());
            };
            let candidates = if std::path::Path::new(&candidate)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
            {
                vec![candidate]
            } else {
                vec![candidate.clone(), format!("{candidate}.md")]
            };
            return candidates
                .into_iter()
                .find(|path| records.iter().any(|record| &record.path == path))
                .map_or(not_found, found);
        }
        if parsed.target.contains(['\\', '\0']) {
            return (None, MdbaseLinkResolution::Invalid, Vec::new());
        }
        let mut r = if std::path::Path::new(&parsed.target)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
        {
            parsed.target.clone()
        } else {
            format!("{}.md", parsed.target)
        };
        let n = r.rsplit('/').next().unwrap_or(&r).to_string();
        let stem = &n[..n.len() - ".md".len()];
        let a = records
            .iter()
            .filter(|record| record.file.basename == stem)
            .map(|record| record.path.clone())
            .collect::<Vec<_>>();
        if a.is_empty() {
            return not_found;
        }
        let s = source.rsplit_once('/').map_or("", |(folder, _)| folder);
        if r.starts_with("./") || r.starts_with("../") {
            let Some(joined) = normalize_target_path(source, &r) else {
                return (None, MdbaseLinkResolution::Invalid, Vec::new());
            };
            r = joined;
        }
        let r = r.strip_prefix('/').unwrap_or(&r).to_string();
        if let Some(exact) = a.iter().find(|path| **path == r) {
            return found(exact.clone());
        }
        if parsed.target.starts_with('/') {
            return not_found;
        }
        let mut l = a
            .iter()
            .filter(|path| path.ends_with(&r) && path.starts_with(s))
            .cloned()
            .collect::<Vec<_>>();
        let mut c = a
            .iter()
            .filter(|path| path.ends_with(&r) && !path.starts_with(s))
            .cloned()
            .collect::<Vec<_>>();
        l.sort_by_key(|path| (path.len(), path.clone()));
        c.sort_by_key(|path| (path.len(), path.clone()));
        l.extend(c);
        if l.is_empty() {
            return not_found;
        }
        let first = l.remove(0);
        (Some(first), MdbaseLinkResolution::Resolved, l)
    }

    #[test]
    fn indexed_targets_match_scan_precedence_ties_scope_and_type_rules() {
        let records = vec![
            target("long-folder/item.md", serde_json::json!("unique")),
            target("a/item.md", serde_json::json!("duplicate")),
            target("b/item.md", serde_json::json!("duplicate")),
            target("item.md", serde_json::Value::Null),
            target("unique.md", serde_json::json!(42)),
            target("Case.MD", serde_json::Value::Null),
            target("other/α.md", serde_json::json!("unicode")),
            target("a/direct", serde_json::Value::Null),
            target("a/direct.md", serde_json::Value::Null),
        ];
        for visible in [records.as_slice(), &records[1..], &records[..0]] {
            let index = LinkTargetIndex::new(visible, "key");
            for source in [
                "a/source.md",
                "b/source.md",
                "source.md",
                "long-folder/source.md",
            ] {
                for raw in [
                    "[[unique|Alias]]",
                    "[[duplicate]]",
                    "[[item]]",
                    "[[item.md#Anchor]]",
                    "[[Case.MD]]",
                    "[[case]]",
                    "[[unicode]]",
                    "[[default-id]]",
                    "[[42]]",
                    "[[missing]]",
                    "[[../item]]",
                    "[x](/a/direct)",
                    "[x](direct)",
                    "[x](/Case.MD)",
                    "[x](../../escape.md)",
                    "[x](/other/α.md)",
                ] {
                    let parsed = parse_link_value(raw).unwrap();
                    let expected = scan_target(&parsed, source, visible);
                    assert_eq!(
                        resolve_target(&parsed, source, &index),
                        expected,
                        "{source} {raw}"
                    );
                    for wanted_type in ["task", "TASK", "contact", "any"] {
                        let link = resolve_link(
                            parsed.clone(),
                            &target(source, serde_json::Value::Null),
                            Some((
                                &LinkRule {
                                    field: "parent",
                                    target_type: Some(MdbaseLinkTargetType::One(
                                        wanted_type.to_string(),
                                    )),
                                    validate_exists: true,
                                },
                                "parent".to_string(),
                            )),
                            &index,
                        );
                        let status = if expected.0.is_some() && wanted_type == "contact" {
                            MdbaseLinkResolution::TargetTypeMismatch
                        } else {
                            expected.1
                        };
                        assert_eq!(
                            (link.resolved_path, link.resolution),
                            (expected.0.clone(), status)
                        );
                        assert_eq!(link.raw, parsed.raw);
                        assert_eq!(link.alias, parsed.alias);
                        assert_eq!(link.anchor, parsed.anchor);
                    }
                }
            }
        }
    }

    #[test]
    fn ten_thousand_targets_index_only_matching_basename_candidates() {
        let mut records = (0..10_000)
            .map(|i| {
                target(
                    &format!("notes/n{i:05}.md"),
                    serde_json::json!(format!("id-{i}")),
                )
            })
            .collect::<Vec<_>>();
        records[9999].body = "body must not be retained".repeat(4096);
        let index = LinkTargetIndex::new(&records, "key");
        assert_eq!(index.types_by_path.len(), 10_000);
        assert_eq!(
            index.paths_by_basename.get("n09999").unwrap(),
            &["notes/n09999.md"]
        );
        assert_eq!(
            index.paths_by_id.get("id-9999").unwrap(),
            &["notes/n09999.md"]
        );
        // The index owns only resolution keys; record lifetimes/body size do not
        // constrain it. A new visible snapshot rebuilds its own index.
        drop(records);
        assert_eq!(
            resolve_obsidian_link("n09999", "source.md", |basename| index
                .paths_with_basename(basename)
                .cloned()
                .unwrap_or_default()),
            ObsidianLinkResolution::Found(vec!["notes/n09999.md".to_string()])
        );
        assert_eq!(
            resolve_obsidian_link("n09999", "source.md", |_| Vec::new()),
            ObsidianLinkResolution::Found(Vec::new())
        );
    }

    #[test]
    #[ignore = "release component benchmark; run serialized with --nocapture"]
    fn link_target_index_component_benchmark() {
        let records = (0..10_000)
            .map(|i| {
                let mut record = target(&format!("notes/n{i:05}.md"), serde_json::Value::Null);
                record.body = "x".repeat(4096);
                record
            })
            .collect::<Vec<_>>();
        let index = LinkTargetIndex::new(&records, "key");
        let targets = (9990..10_000)
            .map(|i| parse_link_value(&format!("[Target](/notes/n{i:05}.md)")).unwrap())
            .collect::<Vec<_>>();
        for indexed in [false, true] {
            let mut samples = Vec::new();
            for iteration in 0..1020 {
                let start = std::time::Instant::now();
                for parsed in &targets {
                    let result = if indexed {
                        resolve_target(std::hint::black_box(parsed), "source.md", &index)
                    } else {
                        scan_target(std::hint::black_box(parsed), "source.md", &records)
                    };
                    assert_eq!(result.1, MdbaseLinkResolution::Resolved);
                    std::hint::black_box(result);
                }
                if iteration >= 20 {
                    samples.push(start.elapsed().as_secs_f64() * 1_000_000.0);
                }
            }
            samples.sort_by(f64::total_cmp);
            println!(
                "{}",
                serde_json::json!({"mode": if indexed {"indexed"} else {"linear_scan"}, "records": 10000, "targets_per_sample": 10, "samples": 1000, "warmup": 20, "unit": "microseconds", "p50": samples[499], "p95": samples[949], "p99": samples[989]})
            );
        }
    }

    #[test]
    fn parses_all_portable_link_value_forms() {
        let wiki = parse_link_value("[[task-1|Parent]]").expect("wikilink");
        assert_eq!(wiki.target, "task-1");
        assert_eq!(wiki.alias.as_deref(), Some("Parent"));
        assert_eq!(wiki.format, MdbaseLinkFormat::Wikilink);

        let markdown = parse_link_value("[Parent](../tasks/parent.md#Details)").expect("markdown");
        assert_eq!(markdown.target, "../tasks/parent.md");
        assert_eq!(markdown.anchor.as_deref(), Some("Details"));
        assert_eq!(markdown.format, MdbaseLinkFormat::Markdown);

        let path = parse_link_value("../tasks/parent.md").expect("path");
        assert_eq!(path.format, MdbaseLinkFormat::Path);
    }

    #[test]
    fn path_normalization_is_file_relative_root_relative_and_escape_safe() {
        assert_eq!(
            normalize_target_path("projects/child.md", "../tasks/parent.md").as_deref(),
            Some("tasks/parent.md")
        );
        assert_eq!(
            normalize_target_path("projects/child.md", "/tasks/parent.md").as_deref(),
            Some("tasks/parent.md")
        );
        assert!(normalize_target_path("child.md", "../secret.md").is_none());
    }
}
