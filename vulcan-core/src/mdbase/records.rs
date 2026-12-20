use super::{
    compose_mdbase_type_behavior, discover_mdbase_files, match_mdbase_record_types_with_context,
    mdbase_glob, project_mdbase_contract_view, resolve_match_field, MdbaseCelClock,
    MdbaseCollection, MdbaseContractRegistry, MdbaseContractView, MdbaseTypeRegistry,
    MdbaseValidationLevel,
};
use crate::config::VaultConfig;
use crate::parser::{parse_document, ParseDiagnosticKind};
use crate::paths::secure_read_to_string;
use crate::permissions::PermissionFilter;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt::{Display, Formatter};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

mod draft;
pub use draft::*;
#[cfg(test)]
mod snapshot_tests;

// Version 7 adds required source-local body parse facts to private cache payloads.
// Older rows must be rederived before cached overlays can avoid body parsing.
// Version 8 adds stat fingerprints and query-input evidence for indexed reads.
pub const MDBASE_RECORD_MODEL_VERSION: u32 = 8;

/// Derive the opaque revision used for compare-and-swap record writes.
///
/// Callers must compare this value for equality and must not interpret its
/// current encoding.
#[must_use]
pub fn mdbase_content_revision(source: &str) -> String {
    format!("sha256:{:x}", Sha256::digest(source.as_bytes()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MdbaseRecordDiagnosticSeverity {
    Warning,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MdbaseRecordDiagnostic {
    pub severity: MdbaseRecordDiagnosticSeverity,
    pub code: String,
    pub message: String,
    pub path: String,
    pub field: String,
    pub type_name: Option<String>,
    pub schema_path: Option<String>,
    pub related_paths: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MdbaseRecordFileMetadata {
    pub path: String,
    pub name: String,
    pub basename: String,
    pub ext: String,
    pub folder: String,
    pub size: u64,
    pub mtime: Option<String>,
    pub ctime: Option<String>,
}

/// One complete mdbase record, with persisted and derived values kept apart.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MdbaseRecordDocument {
    pub path: String,
    pub revision: String,
    pub types: Vec<String>,
    pub frontmatter: serde_json::Value,
    pub effective_frontmatter: serde_json::Value,
    pub body: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub document: Option<String>,
    pub file: MdbaseRecordFileMetadata,
    #[serde(default)]
    pub links: Vec<super::MdbaseLink>,
    #[serde(default)]
    pub tags: Vec<String>,
    /// Advisory metadata from the first matched type, never a validator.
    pub display: Option<serde_json::Value>,
    #[serde(default)]
    pub contract_views: Vec<MdbaseContractView>,
    pub diagnostics: Vec<MdbaseRecordDiagnostic>,
}

impl MdbaseRecordDocument {
    #[must_use]
    pub fn is_valid(&self) -> bool {
        !self
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.severity == MdbaseRecordDiagnosticSeverity::Error)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct MdbaseRecordSet {
    pub records: Vec<MdbaseRecordDocument>,
}

/// Proposed-source analysis used by managed write routing before persistence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MdbaseRecordDraftAnalysis {
    pub types: Vec<String>,
    pub diagnostics: Vec<MdbaseRecordDiagnostic>,
}

impl MdbaseRecordDraftAnalysis {
    #[must_use]
    pub fn is_valid(&self) -> bool {
        !self
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.severity == MdbaseRecordDiagnosticSeverity::Error)
    }
}

impl MdbaseRecordSet {
    #[must_use]
    pub fn get(&self, path: &str) -> Option<&MdbaseRecordDocument> {
        self.records.iter().find(|record| record.path == path)
    }
}

#[derive(Debug)]
pub enum MdbaseRecordError {
    Discovery(super::MdbaseDiscoveryError),
    Read {
        path: PathBuf,
        source: std::io::Error,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MdbasePathDiagnostic {
    pub code: String,
    pub message: String,
    pub field: String,
}

impl Display for MdbaseRecordError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Discovery(error) => {
                write!(formatter, "failed to discover mdbase records: {error}")
            }
            Self::Read { path, source } => {
                write!(
                    formatter,
                    "failed to read mdbase record {}: {source}",
                    path.display()
                )
            }
        }
    }
}

impl std::error::Error for MdbaseRecordError {}

/// Load every discovered record in deterministic collection-path order.
pub fn load_mdbase_records(
    collection: &MdbaseCollection,
    types: &MdbaseTypeRegistry,
    include_source: bool,
) -> Result<MdbaseRecordSet, MdbaseRecordError> {
    load_mdbase_records_filtered(collection, types, include_source, None)
}

/// Load every readable record in deterministic collection-path order.
///
/// Filtering happens before collection-wide validation so diagnostics cannot
/// reveal denied records through uniqueness relationships.
pub fn load_mdbase_records_filtered(
    collection: &MdbaseCollection,
    types: &MdbaseTypeRegistry,
    include_source: bool,
    filter: Option<&PermissionFilter>,
) -> Result<MdbaseRecordSet, MdbaseRecordError> {
    let discovery = discover_mdbase_files(collection).map_err(MdbaseRecordError::Discovery)?;
    let clock = operation_clock(collection);
    let records = discovery
        .records
        .iter()
        .filter(|path| match filter {
            Some(filter) => filter.is_allowed(path),
            None => true,
        })
        .map(|path| load_mdbase_record_at_clock(collection, types, path, include_source, &clock))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(finish_record_set(collection, types, records))
}

/// Analyze an explicitly supplied complete proposed snapshot without reading
/// record files from disk. The caller must prove read authority over the full
/// constraint scope before assembling this map; a filtered read result is not
/// write-integrity evidence. Include creations/replacements and omit deletions
/// so uniqueness and link validation observe the final batch, not intermediates.
/// Type schemas are validated using the supplied registry's compiled snapshot;
/// this function does not reopen schema references or recompile validators.
#[must_use]
pub fn analyze_mdbase_record_set_sources(
    collection: &MdbaseCollection,
    types: &MdbaseTypeRegistry,
    sources: &BTreeMap<String, String>,
    clock: &MdbaseCelClock,
) -> MdbaseRecordSet {
    use rayon::prelude::*;
    // Records analyze independently; collection overlays follow in order.
    let records = sources
        .par_iter()
        .map(|(path, source)| {
            build_mdbase_record(collection, types, path, source.clone(), None, true, clock)
        })
        .collect();
    finish_record_set(collection, types, records)
}

fn finish_record_set(
    collection: &MdbaseCollection,
    types: &MdbaseTypeRegistry,
    records: Vec<MdbaseRecordDocument>,
) -> MdbaseRecordSet {
    finish_record_set_with_body_facts(collection, types, records, None)
}

fn finish_record_set_with_body_facts(
    collection: &MdbaseCollection,
    types: &MdbaseTypeRegistry,
    mut records: Vec<MdbaseRecordDocument>,
    body_facts: Option<&BTreeMap<String, super::links::BodyLinkFacts>>,
) -> MdbaseRecordSet {
    if collection.config.settings.validation != MdbaseValidationLevel::Off {
        validate_cross_file_uniqueness(collection, types, &mut records);
    }
    if let Some(facts) = body_facts {
        super::links::resolve_collection_links_with_body_facts(
            collection,
            types,
            &mut records,
            facts,
        );
    } else {
        super::resolve_collection_links(collection, types, &mut records);
    }
    for record in &mut records {
        sort_record_diagnostics(&mut record.diagnostics);
    }
    MdbaseRecordSet { records }
}

/// Load records and materialize every exact record-contract view implemented by their types.
pub fn load_mdbase_records_with_contracts(
    collection: &MdbaseCollection,
    types: &MdbaseTypeRegistry,
    contracts: &MdbaseContractRegistry,
    include_source: bool,
) -> Result<MdbaseRecordSet, MdbaseRecordError> {
    load_mdbase_records_with_contracts_filtered(collection, types, contracts, include_source, None)
}

/// Load readable records and their exact-version contract projections.
pub fn load_mdbase_records_with_contracts_filtered(
    collection: &MdbaseCollection,
    types: &MdbaseTypeRegistry,
    contracts: &MdbaseContractRegistry,
    include_source: bool,
    filter: Option<&PermissionFilter>,
) -> Result<MdbaseRecordSet, MdbaseRecordError> {
    let set = load_mdbase_records_filtered(collection, types, include_source, filter)?;
    Ok(apply_record_set_contracts(collection, contracts, set))
}

/// Collection overlays without contract views, as source analysis applies
/// them, over records whose body facts are already parsed.
pub(super) fn finish_record_set_with_facts(
    collection: &MdbaseCollection,
    types: &MdbaseTypeRegistry,
    records: Vec<MdbaseRecordDocument>,
    body_facts: &BTreeMap<String, super::links::BodyLinkFacts>,
) -> MdbaseRecordSet {
    finish_record_set_with_body_facts(collection, types, records, Some(body_facts))
}

pub(super) fn finish_local_record_set(
    collection: &MdbaseCollection,
    types: &MdbaseTypeRegistry,
    contracts: &MdbaseContractRegistry,
    records: Vec<MdbaseRecordDocument>,
    body_facts: &BTreeMap<String, super::links::BodyLinkFacts>,
) -> MdbaseRecordSet {
    apply_record_set_contracts(
        collection,
        contracts,
        finish_record_set_with_body_facts(collection, types, records, Some(body_facts)),
    )
}

/// The facts through which a record affects other records' overlays: link
/// targets (path, types, basename, authored ID) and the authored values of
/// every uniqueness-rule field. Its path is the record's key.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct MdbaseRecordIdentity {
    pub(super) types: Vec<String>,
    pub(super) basename: String,
    pub(super) id: Option<String>,
    pub(super) unique: BTreeMap<String, Vec<serde_json::Value>>,
}

/// Fields named by any uniqueness rule in `types`.
pub(super) fn uniqueness_fields(types: &MdbaseTypeRegistry) -> std::collections::BTreeSet<String> {
    types
        .iter()
        .filter_map(|definition| {
            definition
                .frontmatter
                .pointer("/collection/unique")
                .and_then(serde_json::Value::as_array)
        })
        .flatten()
        .filter_map(|rule| rule.get("field").and_then(serde_json::Value::as_str))
        .map(ToString::to_string)
        .collect()
}

pub(super) fn record_identity(
    collection: &MdbaseCollection,
    unique_fields: &std::collections::BTreeSet<String>,
    record: &MdbaseRecordDocument,
) -> MdbaseRecordIdentity {
    MdbaseRecordIdentity {
        types: record.types.clone(),
        basename: record.file.basename.clone(),
        id: record
            .frontmatter
            .get(collection.config.settings.id_field.as_str())
            .and_then(serde_json::Value::as_str)
            .map(ToString::to_string),
        unique: unique_fields
            .iter()
            .map(|field| {
                let values = record_field_values(record, field)
                    .into_iter()
                    .cloned()
                    .collect();
                (field.clone(), values)
            })
            .collect(),
    }
}

/// Overlay one local record exactly as [`finish_local_record_set`] would,
/// given that no record's identity changed since `uniqueness` (its published
/// `duplicate_value` diagnostics) was derived and `index` holds every
/// record's current identity.
pub(super) fn finish_identity_stable_record(
    collection: &MdbaseCollection,
    types: &MdbaseTypeRegistry,
    contracts: &MdbaseContractRegistry,
    mut record: MdbaseRecordDocument,
    uniqueness: impl IntoIterator<Item = MdbaseRecordDiagnostic>,
    body_facts: &super::links::BodyLinkFacts,
    index: &super::links::LinkTargetIndex,
) -> MdbaseRecordDocument {
    let validation = collection.config.settings.validation;
    if validation != MdbaseValidationLevel::Off {
        record.diagnostics.extend(uniqueness);
        sort_record_diagnostics(&mut record.diagnostics);
    }
    super::links::resolve_record_links(collection, types, &mut record, Some(body_facts), index);
    sort_record_diagnostics(&mut record.diagnostics);
    apply_contract_views(
        collection,
        &mut record,
        contracts,
        validation_severity(validation),
    );
    record
}

fn apply_record_set_contracts(
    collection: &MdbaseCollection,
    contracts: &MdbaseContractRegistry,
    mut set: MdbaseRecordSet,
) -> MdbaseRecordSet {
    for record in &mut set.records {
        apply_contract_views(
            collection,
            record,
            contracts,
            validation_severity(collection.config.settings.validation),
        );
    }
    set
}

/// Load one collection-relative record without consulting Dataview inline fields.
pub fn load_mdbase_record(
    collection: &MdbaseCollection,
    types: &MdbaseTypeRegistry,
    path: &str,
    include_source: bool,
) -> Result<MdbaseRecordDocument, MdbaseRecordError> {
    let clock = operation_clock(collection);
    load_mdbase_record_at_clock(collection, types, path, include_source, &clock)
}

/// Analyze exact proposed record source without writing it to the collection.
#[must_use]
pub fn analyze_mdbase_record_source(
    collection: &MdbaseCollection,
    types: &MdbaseTypeRegistry,
    path: &str,
    source: &str,
) -> MdbaseRecordDraftAnalysis {
    let clock = operation_clock(collection);
    analyze_record_source(collection, types, path, source, &clock)
}

/// Analyze an authorized draft using the planner's fixed operation clock.
#[must_use]
pub fn analyze_mdbase_record_source_with_clock(
    collection: &MdbaseCollection,
    types: &MdbaseTypeRegistry,
    path: &str,
    source: &str,
    clock: &MdbaseCelClock,
) -> MdbaseRecordDraftAnalysis {
    analyze_record_source(collection, types, path, source, clock)
}

fn load_mdbase_record_at_clock(
    collection: &MdbaseCollection,
    types: &MdbaseTypeRegistry,
    path: &str,
    include_source: bool,
    clock: &MdbaseCelClock,
) -> Result<MdbaseRecordDocument, MdbaseRecordError> {
    let source = secure_read_to_string(&collection.root, Path::new(path)).map_err(|source| {
        MdbaseRecordError::Read {
            path: collection.root.join(path),
            source,
        }
    })?;
    let metadata =
        fs::metadata(collection.root.join(path)).map_err(|source| MdbaseRecordError::Read {
            path: collection.root.join(path),
            source,
        })?;
    Ok(build_mdbase_record(
        collection,
        types,
        path,
        source,
        Some(&metadata),
        include_source,
        clock,
    ))
}

pub(super) fn build_mdbase_record(
    collection: &MdbaseCollection,
    types: &MdbaseTypeRegistry,
    path: &str,
    source: String,
    metadata: Option<&fs::Metadata>,
    include_source: bool,
    clock: &MdbaseCelClock,
) -> MdbaseRecordDocument {
    // One Markdown parse yields both the analysis and the frontmatter.
    let (analysis, frontmatter) =
        analyze_record_source_with_frontmatter(collection, types, path, &source, clock);

    let body = record_body(&source).to_string();
    let behavior = compose_mdbase_type_behavior(types, &analysis.types);
    let effective_frontmatter = apply_mdbase_read_defaults(&frontmatter, &behavior.read_defaults);
    let revision = mdbase_content_revision(&source);
    let file = file_metadata(path, source.len() as u64, metadata);
    MdbaseRecordDocument {
        path: path.to_string(),
        revision,
        types: analysis.types,
        frontmatter,
        effective_frontmatter,
        body,
        document: include_source.then_some(source),
        file,
        links: Vec::new(),
        tags: Vec::new(),
        display: behavior.display,
        contract_views: Vec::new(),
        diagnostics: analysis.diagnostics,
    }
}

fn analyze_record_source(
    collection: &MdbaseCollection,
    types: &MdbaseTypeRegistry,
    path: &str,
    source: &str,
    clock: &MdbaseCelClock,
) -> MdbaseRecordDraftAnalysis {
    analyze_record_source_with_frontmatter(collection, types, path, source, clock).0
}

/// [`analyze_record_source`] plus the persisted frontmatter it parsed (an
/// empty object when absent or malformed).
fn analyze_record_source_with_frontmatter(
    collection: &MdbaseCollection,
    types: &MdbaseTypeRegistry,
    path: &str,
    source: &str,
    clock: &MdbaseCelClock,
) -> (MdbaseRecordDraftAnalysis, serde_json::Value) {
    let parse_source = source.strip_prefix('\u{feff}').unwrap_or(source);
    let parsed = parse_document(parse_source, &VaultConfig::default());
    let severity = validation_severity(collection.config.settings.validation);
    let mut diagnostics = Vec::new();
    let frontmatter = if parsed.raw_frontmatter.is_some() {
        if let Some(frontmatter) = parsed.frontmatter.as_ref().and_then(yaml_mapping_to_json) {
            frontmatter
        } else {
            let message = parsed
                .diagnostics
                .iter()
                .find(|diagnostic| diagnostic.kind == ParseDiagnosticKind::MalformedFrontmatter)
                .map_or_else(
                    || "frontmatter must be a YAML mapping".to_string(),
                    |diagnostic| diagnostic.message.clone(),
                );
            diagnostics.push(record_diagnostic(
                severity,
                "frontmatter_invalid",
                message,
                path,
                "",
                None,
            ));
            serde_json::json!({})
        }
    } else {
        serde_json::json!({})
    };
    let body = record_body(source);
    let matched =
        match_mdbase_record_types_with_context(collection, types, path, &frontmatter, body, clock);
    diagnostics.extend(matched.diagnostics.into_iter().map(|diagnostic| {
        record_diagnostic(
            severity,
            &diagnostic.code,
            diagnostic.message,
            &diagnostic.path,
            &diagnostic.field,
            diagnostic.type_name,
        )
    }));
    let behavior = compose_mdbase_type_behavior(types, &matched.types);
    diagnostics.extend(
        behavior
            .diagnostics
            .into_iter()
            .map(|diagnostic| MdbaseRecordDiagnostic {
                severity,
                code: diagnostic.code,
                message: diagnostic.message,
                path: path.to_string(),
                field: diagnostic.field,
                type_name: None,
                schema_path: None,
                related_paths: diagnostic.locations,
            }),
    );
    if collection.config.settings.validation != MdbaseValidationLevel::Off {
        validate_record_schemas(
            collection,
            types,
            path,
            &frontmatter,
            &matched.types,
            &mut diagnostics,
        );
    }
    sort_record_diagnostics(&mut diagnostics);
    (
        MdbaseRecordDraftAnalysis {
            types: matched.types,
            diagnostics,
        },
        frontmatter,
    )
}

pub(super) fn operation_clock(collection: &MdbaseCollection) -> MdbaseCelClock {
    MdbaseCelClock::new(
        jiff::Timestamp::now(),
        &collection
            .config
            .settings
            .timezone
            .as_deref()
            .map_or_else(crate::mdbase::default_mdbase_timezone, str::to_string),
    )
    .expect("collection loading validates its IANA timezone")
}

fn apply_contract_views(
    collection: &MdbaseCollection,
    record: &mut MdbaseRecordDocument,
    contracts: &MdbaseContractRegistry,
    severity: MdbaseRecordDiagnosticSeverity,
) {
    for contract in contracts.iter() {
        for implementation in
            contracts.implementations(&contract.identity.id, &contract.identity.version)
        {
            if !record
                .types
                .iter()
                .any(|name| name.eq_ignore_ascii_case(&implementation.type_name))
            {
                continue;
            }
            let view = project_mdbase_contract_view(
                collection,
                contracts,
                &contract.identity.id,
                &contract.identity.version,
                &implementation.type_name,
                &record.effective_frontmatter,
            );
            record
                .diagnostics
                .extend(
                    view.diagnostics
                        .iter()
                        .map(|diagnostic| MdbaseRecordDiagnostic {
                            severity,
                            code: diagnostic.code.clone(),
                            message: diagnostic.message.clone(),
                            path: record.path.clone(),
                            field: diagnostic.field.clone(),
                            type_name: diagnostic.type_name.clone(),
                            schema_path: None,
                            related_paths: diagnostic.related_paths.clone(),
                        }),
                );
            record.contract_views.push(view);
        }
    }
    record.contract_views.sort_by(|left, right| {
        left.contract
            .cmp(&right.contract)
            .then_with(|| {
                left.type_name
                    .to_ascii_lowercase()
                    .cmp(&right.type_name.to_ascii_lowercase())
            })
            .then_with(|| left.implementation_digest.cmp(&right.implementation_digest))
    });
    sort_record_diagnostics(&mut record.diagnostics);
}

/// Render and validate the portable `{field}` path-pattern grammar.
pub fn render_mdbase_path_pattern(
    pattern: &str,
    frontmatter: &serde_json::Value,
) -> Result<String, MdbasePathDiagnostic> {
    let object = frontmatter
        .as_object()
        .ok_or_else(|| MdbasePathDiagnostic {
            code: "frontmatter_invalid".to_string(),
            message: "path policy requires a frontmatter mapping".to_string(),
            field: String::new(),
        })?;
    if pattern.is_empty() || pattern.starts_with('/') || pattern.contains('\\') {
        return Err(path_diagnostic(
            "path_pattern_invalid",
            "path pattern must be a non-empty relative forward-slash path",
            "collection.path.pattern",
        ));
    }

    let mut output = String::new();
    let mut remaining = pattern;
    while let Some(open) = remaining.find('{') {
        output.push_str(&remaining[..open]);
        let after_open = &remaining[open + 1..];
        let Some(close) = after_open.find('}') else {
            return Err(path_diagnostic(
                "path_pattern_invalid",
                "path pattern contains an unclosed placeholder",
                "collection.path.pattern",
            ));
        };
        let field = &after_open[..close];
        if field.is_empty() || field.contains(['{', '}', '.', '/', '\\']) {
            return Err(path_diagnostic(
                "path_pattern_invalid",
                "path placeholders must name one top-level frontmatter field",
                "collection.path.pattern",
            ));
        }
        let value = object
            .get(field)
            .filter(|value| !value.is_null())
            .ok_or_else(|| {
                path_diagnostic(
                    "path_value_missing",
                    format!("path placeholder `{field}` has no persisted value"),
                    field,
                )
            })?;
        let value = path_value_string(value).ok_or_else(|| {
            path_diagnostic(
                "path_value_invalid",
                format!("path placeholder `{field}` must resolve to a scalar value"),
                field,
            )
        })?;
        if value.is_empty() || value == "." || value == ".." || value.contains(['/', '\\']) {
            return Err(path_diagnostic(
                "path_value_invalid",
                format!("path placeholder `{field}` produces an unsafe path component"),
                field,
            ));
        }
        output.push_str(&value);
        remaining = &after_open[close + 1..];
    }
    if remaining.contains('}') {
        return Err(path_diagnostic(
            "path_pattern_invalid",
            "path pattern contains an unmatched closing brace",
            "collection.path.pattern",
        ));
    }
    output.push_str(remaining);
    validate_portable_record_path(&output)?;
    Ok(output)
}

fn path_value_string(value: &serde_json::Value) -> Option<String> {
    match value {
        serde_json::Value::String(value) => Some(value.clone()),
        serde_json::Value::Number(value) => Some(value.to_string()),
        serde_json::Value::Bool(value) => Some(value.to_string()),
        serde_json::Value::Null | serde_json::Value::Array(_) | serde_json::Value::Object(_) => {
            None
        }
    }
}

fn validate_portable_record_path(path: &str) -> Result<(), MdbasePathDiagnostic> {
    if path.is_empty()
        || path.starts_with('/')
        || path.contains('\\')
        || path
            .split('/')
            .any(|component| component.is_empty() || component == "." || component == "..")
    {
        return Err(path_diagnostic(
            "path_traversal",
            "generated path must remain a normalized collection-relative path",
            "path",
        ));
    }
    Ok(())
}

fn path_diagnostic(code: &str, message: impl Into<String>, field: &str) -> MdbasePathDiagnostic {
    MdbasePathDiagnostic {
        code: code.to_string(),
        message: message.into(),
        field: field.to_string(),
    }
}

fn validate_cross_file_uniqueness(
    collection: &MdbaseCollection,
    types: &MdbaseTypeRegistry,
    records: &mut [MdbaseRecordDocument],
) {
    let severity = validation_severity(collection.config.settings.validation);
    for definition in types.iter() {
        let Some(rules) = definition
            .frontmatter
            .pointer("/collection/unique")
            .and_then(serde_json::Value::as_array)
        else {
            continue;
        };
        for rule in rules {
            validate_uniqueness_rule(records, definition.name.as_str(), rule, severity);
        }
    }
    for record in records {
        sort_record_diagnostics(&mut record.diagnostics);
    }
}

fn validate_uniqueness_rule(
    records: &mut [MdbaseRecordDocument],
    declaring_type: &str,
    rule: &serde_json::Value,
    severity: MdbaseRecordDiagnosticSeverity,
) {
    let field = rule
        .get("field")
        .and_then(serde_json::Value::as_str)
        .expect("validated uniqueness rule has a field");
    let scope = rule
        .get("scope")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("collection");
    let path_glob = rule
        .get("path_glob")
        .and_then(serde_json::Value::as_str)
        .and_then(|pattern| mdbase_glob(pattern).ok())
        .map(|pattern| pattern.compile_matcher());

    let candidate_indices = records
        .iter()
        .enumerate()
        .filter(|(_, record)| match scope {
            "type" => record
                .types
                .iter()
                .any(|name| name.eq_ignore_ascii_case(declaring_type)),
            "path_glob" => path_glob
                .as_ref()
                .is_some_and(|matcher| matcher.is_match(&record.path)),
            _ => true,
        })
        .map(|(index, _)| index)
        .collect::<Vec<_>>();

    let owners = candidate_indices
        .iter()
        .copied()
        .filter(|index| {
            records[*index]
                .types
                .iter()
                .any(|name| name.eq_ignore_ascii_case(declaring_type))
        })
        .collect::<Vec<_>>();
    // Index candidates by value once; scanning every candidate per owner is
    // quadratic in the collection size.
    let mut by_value = std::collections::HashMap::<String, Vec<usize>>::new();
    for candidate in &candidate_indices {
        for value in record_field_values(&records[*candidate], field) {
            let holders = by_value.entry(uniqueness_key(value)).or_default();
            if holders.last() != Some(candidate) {
                holders.push(*candidate);
            }
        }
    }
    for owner in owners {
        let mut related_paths = record_field_values(&records[owner], field)
            .into_iter()
            .filter_map(|value| by_value.get(&uniqueness_key(value)))
            .flatten()
            .copied()
            .filter(|candidate| *candidate != owner)
            .map(|candidate| records[candidate].path.clone())
            .collect::<Vec<_>>();
        related_paths.sort();
        related_paths.dedup();
        if !related_paths.is_empty() {
            records[owner].diagnostics.push(MdbaseRecordDiagnostic {
                severity,
                code: "duplicate_value".to_string(),
                message: format!(
                    "field `{field}` duplicates another record in `{scope}` uniqueness scope"
                ),
                path: records[owner].path.clone(),
                field: field.to_string(),
                type_name: Some(declaring_type.to_string()),
                schema_path: None,
                related_paths,
            });
        }
    }
}

/// `duplicate_value` diagnostics for `owners`, computed from identities as
/// [`validate_cross_file_uniqueness`] computes them from documents. Exact when
/// `group` holds every record that shares a unique value with an owner (and
/// the owners themselves): an owner's diagnostics involve no other record.
pub(super) fn uniqueness_diagnostics_from_identities(
    collection: &MdbaseCollection,
    types: &MdbaseTypeRegistry,
    group: &BTreeMap<String, MdbaseRecordIdentity>,
    owners: &std::collections::BTreeSet<String>,
) -> BTreeMap<String, Vec<MdbaseRecordDiagnostic>> {
    let severity = validation_severity(collection.config.settings.validation);
    let mut diagnostics = BTreeMap::<String, Vec<MdbaseRecordDiagnostic>>::new();
    let has_type = |identity: &MdbaseRecordIdentity, name: &str| {
        identity
            .types
            .iter()
            .any(|candidate| candidate.eq_ignore_ascii_case(name))
    };
    for definition in types.iter() {
        let Some(rules) = definition
            .frontmatter
            .pointer("/collection/unique")
            .and_then(serde_json::Value::as_array)
        else {
            continue;
        };
        let declaring_type = definition.name.as_str();
        for rule in rules {
            let field = rule
                .get("field")
                .and_then(serde_json::Value::as_str)
                .expect("validated uniqueness rule has a field");
            let scope = rule
                .get("scope")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("collection");
            let path_glob = rule
                .get("path_glob")
                .and_then(serde_json::Value::as_str)
                .and_then(|pattern| mdbase_glob(pattern).ok())
                .map(|pattern| pattern.compile_matcher());
            let in_scope = |path: &str, identity: &MdbaseRecordIdentity| match scope {
                "type" => has_type(identity, declaring_type),
                "path_glob" => path_glob
                    .as_ref()
                    .is_some_and(|matcher| matcher.is_match(path)),
                _ => true,
            };
            let values = |identity: &MdbaseRecordIdentity| {
                identity.unique.get(field).cloned().unwrap_or_default()
            };
            let mut by_value = std::collections::HashMap::<String, Vec<&str>>::new();
            for (path, identity) in group {
                if in_scope(path, identity) {
                    for value in values(identity) {
                        let holders = by_value.entry(uniqueness_key(&value)).or_default();
                        if holders.last() != Some(&path.as_str()) {
                            holders.push(path);
                        }
                    }
                }
            }
            for owner in owners {
                let Some(identity) = group.get(owner) else {
                    continue;
                };
                if !(in_scope(owner, identity) && has_type(identity, declaring_type)) {
                    continue;
                }
                let mut related_paths = values(identity)
                    .iter()
                    .filter_map(|value| by_value.get(&uniqueness_key(value)))
                    .flatten()
                    .filter(|candidate| **candidate != owner)
                    .map(|candidate| (*candidate).to_string())
                    .collect::<Vec<_>>();
                related_paths.sort();
                related_paths.dedup();
                if !related_paths.is_empty() {
                    diagnostics
                        .entry(owner.clone())
                        .or_default()
                        .push(MdbaseRecordDiagnostic {
                            severity,
                            code: "duplicate_value".to_string(),
                            message: format!(
                                "field `{field}` duplicates another record in `{scope}` uniqueness scope"
                            ),
                            path: owner.clone(),
                            field: field.to_string(),
                            type_name: Some(declaring_type.to_string()),
                            schema_path: None,
                            related_paths,
                        });
                }
            }
        }
    }
    diagnostics
}

/// A key equal for exactly the values `serde_json::Value` equality treats
/// as equal. Object keys are already sorted; only negative zero needs care.
pub(super) fn uniqueness_key(value: &serde_json::Value) -> String {
    fn write(value: &serde_json::Value, out: &mut String) {
        match value {
            serde_json::Value::Number(number)
                if number.as_f64() == Some(0.0) && number.is_f64() =>
            {
                out.push_str("0.0");
            }
            serde_json::Value::Array(items) => {
                out.push('[');
                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    write(item, out);
                }
                out.push(']');
            }
            serde_json::Value::Object(map) => {
                out.push('{');
                for (index, (key, item)) in map.iter().enumerate() {
                    if index > 0 {
                        out.push(',');
                    }
                    out.push_str(&serde_json::Value::String(key.clone()).to_string());
                    out.push(':');
                    write(item, out);
                }
                out.push('}');
            }
            other => out.push_str(&other.to_string()),
        }
    }
    let mut key = String::new();
    write(value, &mut key);
    key
}

fn record_field_values<'a>(
    record: &'a MdbaseRecordDocument,
    field: &str,
) -> Vec<&'a serde_json::Value> {
    let Some(frontmatter) = record.frontmatter.as_object() else {
        return Vec::new();
    };
    let resolved = resolve_match_field(frontmatter, field);
    if !resolved.exists {
        return Vec::new();
    }
    resolved
        .values
        .into_iter()
        .filter(|value| !value.is_null())
        .collect()
}

/// Apply static read defaults only where the persisted top-level key is missing.
#[must_use]
pub fn apply_mdbase_read_defaults(
    persisted: &serde_json::Value,
    defaults: &std::collections::BTreeMap<String, serde_json::Value>,
) -> serde_json::Value {
    let mut effective = persisted.clone();
    let Some(object) = effective.as_object_mut() else {
        return effective;
    };
    for (field, value) in defaults {
        if !object.contains_key(field) {
            object.insert(field.clone(), value.clone());
        }
    }
    effective
}

fn validate_record_schemas(
    collection: &MdbaseCollection,
    types: &MdbaseTypeRegistry,
    path: &str,
    frontmatter: &serde_json::Value,
    matched_types: &[String],
    diagnostics: &mut Vec<MdbaseRecordDiagnostic>,
) {
    let severity = validation_severity(collection.config.settings.validation);
    for type_name in matched_types {
        let Some(definition) = types.get(type_name) else {
            continue;
        };
        match types.compiled_schema(type_name) {
            Some(schema) => {
                let schema_diagnostics = schema.validate(frontmatter);
                diagnostics.extend(schema_diagnostics.into_iter().map(|diagnostic| {
                    let field = schema_diagnostic_field(&diagnostic);
                    MdbaseRecordDiagnostic {
                        severity,
                        code: diagnostic.code,
                        message: diagnostic.message,
                        path: path.to_string(),
                        field,
                        type_name: Some(definition.name.clone()),
                        schema_path: Some(diagnostic.schema_path),
                        related_paths: Vec::new(),
                    }
                }));
            }
            None => diagnostics.push(MdbaseRecordDiagnostic {
                severity,
                code: "schema_invalid".to_string(),
                message: format!(
                    "compiled schema is unavailable for type `{}`",
                    definition.name
                ),
                path: path.to_string(),
                field: String::new(),
                type_name: Some(definition.name.clone()),
                schema_path: None,
                related_paths: vec![definition.path.clone()],
            }),
        }
    }
}

fn schema_diagnostic_field(diagnostic: &crate::mdbase::MdbaseSchemaDiagnostic) -> String {
    if let Some(field) = &diagnostic.property {
        let escaped = field.replace('~', "~0").replace('/', "~1");
        if diagnostic.instance_path.is_empty() {
            escaped
        } else {
            format!("{}/{escaped}", diagnostic.instance_path)
        }
    } else {
        diagnostic.instance_path.clone()
    }
}

fn yaml_mapping_to_json(value: &yaml_serde::Value) -> Option<serde_json::Value> {
    if !value.is_mapping() {
        return None;
    }
    serde_json::to_value(value)
        .ok()
        .filter(serde_json::Value::is_object)
}

fn record_body(source: &str) -> &str {
    let without_bom = source.strip_prefix('\u{feff}').unwrap_or(source);
    let opening_len = if without_bom.starts_with("---\r\n") {
        5
    } else if without_bom.starts_with("---\n") {
        4
    } else {
        return source;
    };
    let mut offset = opening_len;
    for line in without_bom[opening_len..].split_inclusive('\n') {
        let marker = line.trim_end_matches(['\r', '\n']);
        offset += line.len();
        if marker == "---" || marker == "..." {
            return &without_bom[offset..];
        }
    }
    // An opening thematic break without a closing metadata delimiter is body,
    // not an empty record. In particular, write preparation must not drop it.
    source
}

pub(super) fn file_metadata(
    path: &str,
    size: u64,
    metadata: Option<&fs::Metadata>,
) -> MdbaseRecordFileMetadata {
    let path_object = Path::new(path);
    let name = path_object
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default()
        .to_string();
    let ext = path_object
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default()
        .to_string();
    let basename = path_object
        .file_stem()
        .and_then(|basename| basename.to_str())
        .unwrap_or_default()
        .to_string();
    let folder = path_object
        .parent()
        .and_then(|folder| folder.to_str())
        .unwrap_or_default()
        .replace('\\', "/");
    MdbaseRecordFileMetadata {
        path: path.to_string(),
        name,
        basename,
        ext,
        folder,
        size,
        mtime: metadata
            .and_then(|metadata| metadata.modified().ok())
            .map(format_system_time),
        ctime: metadata
            .and_then(|metadata| metadata.created().ok())
            .map(format_system_time),
    }
}

fn format_system_time(time: SystemTime) -> String {
    jiff::Timestamp::try_from(time)
        .unwrap_or(jiff::Timestamp::UNIX_EPOCH)
        .strftime("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string()
}

fn validation_severity(level: MdbaseValidationLevel) -> MdbaseRecordDiagnosticSeverity {
    match level {
        MdbaseValidationLevel::Off | MdbaseValidationLevel::Warn => {
            MdbaseRecordDiagnosticSeverity::Warning
        }
        MdbaseValidationLevel::Error => MdbaseRecordDiagnosticSeverity::Error,
    }
}

fn record_diagnostic(
    severity: MdbaseRecordDiagnosticSeverity,
    code: &str,
    message: String,
    path: &str,
    field: &str,
    type_name: Option<String>,
) -> MdbaseRecordDiagnostic {
    MdbaseRecordDiagnostic {
        severity,
        code: code.to_string(),
        message,
        path: path.to_string(),
        field: field.to_string(),
        type_name,
        schema_path: None,
        related_paths: Vec::new(),
    }
}

fn sort_record_diagnostics(diagnostics: &mut [MdbaseRecordDiagnostic]) {
    diagnostics.sort_by(|left, right| {
        left.path
            .cmp(&right.path)
            .then_with(|| left.field.cmp(&right.field))
            .then_with(|| left.code.cmp(&right.code))
            .then_with(|| left.type_name.cmp(&right.type_name))
            .then_with(|| left.message.cmp(&right.message))
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uniqueness_keys_match_json_value_equality() {
        let values = [
            serde_json::json!(0),
            serde_json::json!(0.0),
            serde_json::json!(-0.0),
            serde_json::json!(1),
            serde_json::json!(1.0),
            serde_json::json!(-1),
            serde_json::json!(u64::MAX),
            serde_json::json!("1"),
            serde_json::json!("a\"b"),
            serde_json::json!(true),
            serde_json::json!([1, 2]),
            serde_json::json!([2, 1]),
            serde_json::json!([[-0.0]]),
            serde_json::json!([[0.0]]),
            serde_json::json!({"a": 1, "b": [0.0]}),
            serde_json::json!({"b": [-0.0], "a": 1}),
            serde_json::json!({"a": "1"}),
            serde_json::json!({"a,b": 1}),
            serde_json::json!({"a": 1, "b": 1}),
        ];
        for left in &values {
            for right in &values {
                assert_eq!(
                    uniqueness_key(left) == uniqueness_key(right),
                    left == right,
                    "{left} vs {right}"
                );
            }
        }
    }
    use crate::mdbase::{load_mdbase_collection, load_mdbase_type_registry};
    use std::fs;
    use tempfile::tempdir;

    fn write(path: &Path, contents: &str) {
        fs::create_dir_all(path.parent().expect("fixture parent")).expect("fixture directory");
        fs::write(path, contents).expect("fixture file");
    }

    fn collection_with_type() -> (tempfile::TempDir, MdbaseCollection, MdbaseTypeRegistry) {
        let directory = tempdir().expect("collection directory");
        write(
            &directory.path().join("mdbase.yaml"),
            "spec_version: 0.3.0\n",
        );
        write(
            &directory.path().join("_types/task.md"),
            "---\nkind: mdbase.type\nname: task\nversion: 1\nschema:\n  dialect: json-schema-2020-12\n  value:\n    type: object\n---\n",
        );
        let collection = load_mdbase_collection(directory.path())
            .expect("collection should load")
            .expect("collection should exist");
        let types = load_mdbase_type_registry(&collection).expect("types should load");
        (directory, collection, types)
    }

    #[test]
    fn record_keeps_exact_source_body_persisted_values_and_metadata_distinct() {
        let (directory, collection, types) = collection_with_type();
        let source = "\u{feff}---\r\ntype: task\r\nstatus: null\r\nempty: \"\"\r\nitems: []\r\n---\r\n# Body\r\ninline:: excluded\r\n";
        write(&directory.path().join("tasks/item.md"), source);

        let record = load_mdbase_record(&collection, &types, "tasks/item.md", true)
            .expect("record should load");

        assert_eq!(record.document.as_deref(), Some(source));
        assert_eq!(record.body, "# Body\r\ninline:: excluded\r\n");
        assert_eq!(record.frontmatter["status"], serde_json::Value::Null);
        assert_eq!(record.frontmatter["empty"], "");
        assert_eq!(record.frontmatter["items"], serde_json::json!([]));
        assert!(!record
            .frontmatter
            .as_object()
            .unwrap()
            .contains_key("inline"));
        assert_eq!(record.effective_frontmatter, record.frontmatter);
        assert_eq!(record.types, vec!["task"]);
        assert_eq!(record.file.path, "tasks/item.md");
        assert_eq!(record.file.name, "item.md");
        assert_eq!(record.file.basename, "item");
        assert_eq!(record.file.ext, "md");
        assert_eq!(record.file.folder, "tasks");
        assert_eq!(record.file.size, source.len() as u64);
        assert_eq!(record.revision, mdbase_content_revision(source));
    }

    #[test]
    fn absent_frontmatter_is_empty_and_source_is_opt_in() {
        let (directory, collection, types) = collection_with_type();
        write(
            &directory.path().join("plain.md"),
            "Body before inline:: value\n",
        );

        let record =
            load_mdbase_record(&collection, &types, "plain.md", false).expect("record should load");

        assert_eq!(record.frontmatter, serde_json::json!({}));
        assert_eq!(record.body, "Body before inline:: value\n");
        assert!(record.document.is_none());
        assert!(record.types.is_empty());
    }

    #[test]
    fn proposed_source_analysis_validates_without_reading_or_writing_the_record() {
        let directory = tempdir().expect("collection directory");
        write(
            &directory.path().join("mdbase.yaml"),
            "spec_version: 0.3.0\n",
        );
        write(
            &directory.path().join("_types/task.md"),
            "---\nkind: mdbase.type\nname: task\nschema:\n  dialect: json-schema-2020-12\n  value:\n    type: object\n    required: [type, title]\n    properties:\n      type: {const: task}\n      title: {type: string}\n---\n",
        );
        let collection = load_mdbase_collection(directory.path())
            .expect("collection should load")
            .expect("collection should exist");
        let types = load_mdbase_type_registry(&collection).expect("types should load");
        let path = "tasks/proposed.md";

        let valid = analyze_mdbase_record_source(
            &collection,
            &types,
            path,
            "---\ntype: task\ntitle: Proposed\n---\nBody\n",
        );
        assert!(valid.is_valid());
        assert_eq!(valid.types, ["task"]);

        let invalid =
            analyze_mdbase_record_source(&collection, &types, path, "---\ntype: task\n---\nBody\n");
        assert!(!invalid.is_valid());
        assert_eq!(invalid.types, ["task"]);
        assert!(invalid
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "schema_required"));
        assert!(!directory.path().join(path).exists());
    }

    #[test]
    fn records_are_loaded_in_collection_path_order() {
        let (directory, collection, types) = collection_with_type();
        write(&directory.path().join("z.md"), "z\n");
        write(&directory.path().join("a.md"), "a\n");

        let records =
            load_mdbase_records(&collection, &types, false).expect("record set should load");

        assert_eq!(
            records
                .records
                .iter()
                .map(|record| record.path.as_str())
                .collect::<Vec<_>>(),
            vec!["a.md", "z.md"]
        );
    }

    #[test]
    fn collection_links_with_any_target_type_accept_typed_and_untyped_records() {
        let directory = tempdir().expect("collection directory");
        write(
            &directory.path().join("mdbase.yaml"),
            "spec_version: 0.3.0\n",
        );
        write(
            &directory.path().join("_types/task.md"),
            "---\nkind: mdbase.type\nname: task\nschema:\n  dialect: json-schema-2020-12\n  value:\n    type: object\ncollection:\n  links:\n    related[]:\n      target_type: any\n      validate_exists: true\n---\n",
        );
        write(
            &directory.path().join("source.md"),
            "---\ntype: task\nrelated: ['[[typed]]', '[[untyped]]', '[[missing]]']\n---\n",
        );
        write(&directory.path().join("typed.md"), "---\ntype: task\n---\n");
        write(&directory.path().join("untyped.md"), "# Untyped note\n");
        let collection = load_mdbase_collection(directory.path())
            .expect("collection should load")
            .expect("collection should exist");
        let types = load_mdbase_type_registry(&collection).expect("types should load");
        let records = load_mdbase_records(&collection, &types, false).expect("records should load");
        let source = records.get("source.md").expect("source record");
        for target in ["typed", "untyped"] {
            let link = source
                .links
                .iter()
                .find(|link| link.target == target)
                .expect("link");
            assert_eq!(
                link.resolution,
                super::super::MdbaseLinkResolution::Resolved
            );
            assert_eq!(
                link.target_type,
                Some(super::super::MdbaseLinkTargetType::One("any".to_string()))
            );
            assert_eq!(link.resolved_path, Some(format!("{target}.md")));
        }
        assert_eq!(source.diagnostics.len(), 1);
        assert_eq!(source.diagnostics[0].code, "link_not_found");
        assert_eq!(source.diagnostics[0].field, "related[2]");
    }

    #[test]
    fn collection_links_accept_target_type_lists_and_name_the_failing_item() {
        let directory = tempdir().expect("collection directory");
        write(
            &directory.path().join("mdbase.yaml"),
            "spec_version: 0.3.0\nsettings:\n  validation: error\n",
        );
        for name in ["npc", "faction", "place", "map"] {
            write(
                &directory.path().join(format!("_types/{name}.md")),
                &format!("---\nkind: mdbase.type\nname: {name}\nschema:\n  dialect: json-schema-2020-12\n  value:\n    type: object\n---\n"),
            );
        }
        write(
            &directory.path().join("_types/char.md"),
            "---\nkind: mdbase.type\nname: char\nschema:\n  dialect: json-schema-2020-12\n  value:\n    type: object\ncollection:\n  links:\n    relations[].target:\n      target_type: [npc, faction]\n      validate_exists: true\n    placements[].map:\n      target_type: map\n      validate_exists: true\n---\n",
        );
        write(
            &directory.path().join("People/Ada.md"),
            "---\ntype: npc\n---\n",
        );
        write(
            &directory.path().join("Factions/Guild.md"),
            "---\ntype: faction\n---\n",
        );
        write(
            &directory.path().join("Places/Port.md"),
            "---\ntype: place\n---\n",
        );
        write(
            &directory.path().join("Maps/World.md"),
            "---\ntype: map\n---\n",
        );
        write(
            &directory.path().join("People/Bo.md"),
            "---\ntype: char\nrelations:\n  - target: '[[Ada]]'\n  - target: '[[Guild]]'\n  - target: '[[Port]]'\nplacements:\n  - map: '[[World]]'\n  - map: '[[Nowhere]]'\n---\n",
        );
        let collection = load_mdbase_collection(directory.path())
            .expect("collection should load")
            .expect("collection should exist");
        let types = load_mdbase_type_registry(&collection).expect("types should load");
        let records = load_mdbase_records(&collection, &types, false).expect("records should load");
        let bo = records.get("People/Bo.md").expect("record");
        let resolution = |location: &str| {
            bo.links
                .iter()
                .find(|link| link.location.as_deref() == Some(location))
                .map(|link| link.resolution)
                .expect("link at location")
        };
        assert_eq!(
            resolution("relations[0].target"),
            super::super::MdbaseLinkResolution::Resolved
        );
        assert_eq!(
            resolution("relations[1].target"),
            super::super::MdbaseLinkResolution::Resolved
        );
        assert_eq!(
            resolution("relations[2].target"),
            super::super::MdbaseLinkResolution::TargetTypeMismatch
        );
        let diagnostics = bo
            .diagnostics
            .iter()
            .map(|diagnostic| (diagnostic.code.as_str(), diagnostic.field.as_str()))
            .collect::<Vec<_>>();
        assert!(
            diagnostics.contains(&("link_target_type_mismatch", "relations[2].target")),
            "{diagnostics:?}"
        );
        assert!(
            diagnostics.contains(&("link_not_found", "placements[1].map")),
            "{diagnostics:?}"
        );
        let mismatch = bo
            .diagnostics
            .iter()
            .find(|diagnostic| diagnostic.code == "link_target_type_mismatch")
            .expect("mismatch");
        assert!(
            mismatch.message.contains("expected npc or faction"),
            "{}",
            mismatch.message
        );
    }

    #[test]
    fn collection_links_resolve_vault_paths_and_report_ambiguous_basenames_like_obsidian() {
        let directory = tempdir().expect("collection directory");
        write(
            &directory.path().join("mdbase.yaml"),
            "spec_version: 0.3.0\n",
        );
        write(
            &directory.path().join("_types/place.md"),
            "---\nkind: mdbase.type\nname: place\nschema:\n  dialect: json-schema-2020-12\n  value:\n    type: object\ncollection:\n  links:\n    map:\n      validate_exists: true\n    near:\n      validate_exists: true\n    rel:\n      validate_exists: true\n    rooted:\n      validate_exists: true\n---\n",
        );
        write(&directory.path().join("Maps/X.md"), "# Map X\n");
        write(&directory.path().join("Old/Maps/X.md"), "# Old map X\n");
        write(&directory.path().join("Archive/Karte.md"), "# Karte\n");
        write(
            &directory.path().join("Orte/Sub/Karte.md"),
            "# Karte nearby\n",
        );
        write(&directory.path().join("Orte/Nachbar.md"), "# Nachbar\n");
        write(
            &directory.path().join("Orte/Hafen.md"),
            "---\ntype: place\nmap: '[[Maps/X]]'\nnear: '[[Karte]]'\nrel: '[[./Nachbar]]'\nrooted: '[[/Sub/Karte]]'\n---\n",
        );
        let collection = load_mdbase_collection(directory.path())
            .expect("collection should load")
            .expect("collection should exist");
        let types = load_mdbase_type_registry(&collection).expect("types should load");
        let records = load_mdbase_records(&collection, &types, false).expect("records should load");
        let hafen = records.get("Orte/Hafen.md").expect("record");
        let link = |field: &str| {
            hafen
                .links
                .iter()
                .find(|link| link.field.as_deref() == Some(field))
                .expect("link")
        };
        // A path wikilink is vault-relative, not relative to `Orte/`; the
        // exact path wins over a longer suffix match without ambiguity.
        assert_eq!(link("map").resolved_path.as_deref(), Some("Maps/X.md"));
        assert!(link("map").ambiguous_with.is_empty());
        // A basename shared by two notes resolves to the one under the
        // linking note's folder, and the ambiguity is reported.
        assert_eq!(
            link("near").resolved_path.as_deref(),
            Some("Orte/Sub/Karte.md")
        );
        assert_eq!(
            link("near").ambiguous_with,
            vec!["Archive/Karte.md".to_string()]
        );
        assert_eq!(
            link("rel").resolved_path.as_deref(),
            Some("Orte/Nachbar.md")
        );
        // A leading slash means the vault root, which has no `Sub/Karte`.
        assert_eq!(
            link("rooted").resolution,
            super::super::MdbaseLinkResolution::NotFound
        );
        let ambiguous = hafen
            .diagnostics
            .iter()
            .find(|diagnostic| diagnostic.code == "link_ambiguous_basename")
            .expect("ambiguity diagnostic");
        assert_eq!(ambiguous.field, "near");
        assert_eq!(
            ambiguous.severity,
            super::super::MdbaseRecordDiagnosticSeverity::Warning
        );
        assert_eq!(
            ambiguous.related_paths,
            vec![
                "Orte/Sub/Karte.md".to_string(),
                "Archive/Karte.md".to_string()
            ]
        );
    }

    #[test]
    fn collection_links_preserve_syntax_and_resolve_with_mdbase_rules() {
        let directory = tempdir().expect("collection directory");
        write(
            &directory.path().join("mdbase.yaml"),
            "spec_version: 0.3.0\nsettings:\n  validation: error\n",
        );
        write(
            &directory.path().join("_types/task.md"),
            "---\nkind: mdbase.type\nname: task\nversion: 1\nschema:\n  dialect: json-schema-2020-12\n  value:\n    type: object\ncollection:\n  links:\n    parent:\n      target_type: task\n      validate_exists: true\n---\n",
        );
        write(
            &directory.path().join("_types/project.md"),
            "---\nkind: mdbase.type\nname: project\nversion: 1\nschema:\n  dialect: json-schema-2020-12\n  value:\n    type: object\n---\n",
        );
        write(
            &directory.path().join("tasks/parent.md"),
            "---\ntype: task\nid: task-1\ntags: [work, '#parent']\n---\n# Parent\n",
        );
        write(
            &directory.path().join("tasks/child.md"),
            "---\ntype: task\nid: task-2\nparent: '[[task-1|Parent task]]'\n---\nSee [parent](parent.md#Details), ![[asset.png]], and #body-tag.\n\n`#not-a-tag [[not-a-link]]`\n",
        );
        write(
            &directory.path().join("projects/relative.md"),
            "---\ntype: task\nparent: ../tasks/parent.md\n---\n",
        );
        write(
            &directory.path().join("tasks/missing.md"),
            "---\ntype: task\nparent: '[[does-not-exist]]'\n---\n",
        );
        write(
            &directory.path().join("projects/wrong-type.md"),
            "---\ntype: project\nid: project-1\n---\n",
        );
        write(
            &directory.path().join("tasks/wrong-type.md"),
            "---\ntype: task\nparent: '[[project-1]]'\n---\n",
        );
        let collection = load_mdbase_collection(directory.path())
            .expect("collection should load")
            .expect("collection should exist");
        let types = load_mdbase_type_registry(&collection).expect("types should load");

        let records = load_mdbase_records(&collection, &types, false).expect("records should load");
        let child = records.get("tasks/child.md").expect("child record");
        let parent = child
            .links
            .iter()
            .find(|link| link.field.as_deref() == Some("parent"))
            .expect("declared link");
        assert_eq!(parent.raw, "[[task-1|Parent task]]");
        assert_eq!(parent.target, "task-1");
        assert_eq!(parent.alias.as_deref(), Some("Parent task"));
        assert_eq!(parent.resolved_path.as_deref(), Some("tasks/parent.md"));
        assert_eq!(
            parent.resolution,
            super::super::MdbaseLinkResolution::Resolved
        );
        assert!(child.links.iter().any(|link| {
            link.source == super::super::MdbaseLinkSource::Body
                && link.target == "parent.md"
                && link.anchor.as_deref() == Some("Details")
                && link.resolved_path.as_deref() == Some("tasks/parent.md")
        }));
        assert!(child
            .links
            .iter()
            .any(|link| link.embed && link.target == "asset.png"));
        assert!(!child.links.iter().any(|link| link.target == "not-a-link"));
        assert_eq!(child.tags, vec!["body-tag"]);

        let parent_record = records.get("tasks/parent.md").expect("parent record");
        assert_eq!(parent_record.tags, vec!["parent", "work"]);
        let relative = records
            .get("projects/relative.md")
            .expect("relative record");
        assert_eq!(
            relative.links[0].resolved_path.as_deref(),
            Some("tasks/parent.md")
        );
        let missing = records.get("tasks/missing.md").expect("missing record");
        assert!(missing.diagnostics.iter().any(|diagnostic| {
            diagnostic.code == "link_not_found" && diagnostic.field == "parent"
        }));
        let wrong_type = records
            .get("tasks/wrong-type.md")
            .expect("wrong-type record");
        assert!(wrong_type.diagnostics.iter().any(|diagnostic| {
            diagnostic.code == "link_target_type_mismatch" && diagnostic.field == "parent"
        }));
    }

    #[test]
    fn defaults_preserve_explicit_states_and_required_validates_persisted_values() {
        let directory = tempdir().expect("collection directory");
        write(
            &directory.path().join("mdbase.yaml"),
            "spec_version: 0.3.0\n",
        );
        write(
            &directory.path().join("_types/task.md"),
            "---\nkind: mdbase.type\nname: task\nversion: 1\nschema:\n  dialect: json-schema-2020-12\n  value:\n    type: object\n    required: [type, status]\n    properties:\n      type: {const: task}\n      status: {}\n      empty: {type: string}\n      items: {type: array}\ncollection:\n  read_defaults:\n    status: open\n    empty: default\n    items: [default]\n---\n",
        );
        write(
            &directory.path().join("missing.md"),
            "---\ntype: task\n---\n",
        );
        write(
            &directory.path().join("states.md"),
            "---\ntype: task\nstatus: null\nempty: \"\"\nitems: []\n---\n",
        );
        let collection = load_mdbase_collection(directory.path())
            .expect("collection should load")
            .expect("collection should exist");
        let types = load_mdbase_type_registry(&collection).expect("types should load");

        let missing = load_mdbase_record(&collection, &types, "missing.md", false)
            .expect("missing record should load");
        assert!(!missing
            .frontmatter
            .as_object()
            .unwrap()
            .contains_key("status"));
        assert_eq!(missing.effective_frontmatter["status"], "open");
        assert!(missing
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "schema_required"
                && diagnostic.type_name.as_deref() == Some("task")
                && diagnostic.field == "status"));

        let states = load_mdbase_record(&collection, &types, "states.md", false)
            .expect("states record should load");
        assert_eq!(
            states.effective_frontmatter["status"],
            serde_json::Value::Null
        );
        assert_eq!(states.effective_frontmatter["empty"], "");
        assert_eq!(states.effective_frontmatter["items"], serde_json::json!([]));
        assert!(!states
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "schema_required"));
    }

    #[test]
    fn uniqueness_display_and_portable_path_policy_are_deterministic() {
        let directory = tempdir().expect("collection directory");
        write(
            &directory.path().join("mdbase.yaml"),
            "spec_version: 0.3.0\n",
        );
        write(
            &directory.path().join("_types/task.md"),
            "---\nkind: mdbase.type\nname: task\nversion: 1\nschema:\n  dialect: json-schema-2020-12\n  value:\n    type: object\ncollection:\n  display: {name_field: title, icon: check}\n  unique:\n    - {field: id, scope: type}\n    - {field: slug, scope: path_glob, path_glob: 'published/**/*.md'}\n  path:\n    pattern: 'tasks/{id}.md'\n---\n",
        );
        for (path, id, slug) in [
            ("published/b.md", "same", "public"),
            ("published/a.md", "same", "public"),
            ("drafts/c.md", "same", "public"),
        ] {
            write(
                &directory.path().join(path),
                &format!("---\ntype: task\nid: {id}\nslug: {slug}\ntitle: {path}\n---\n"),
            );
        }
        let collection = load_mdbase_collection(directory.path())
            .expect("collection should load")
            .expect("collection should exist");
        let types = load_mdbase_type_registry(&collection).expect("types should load");

        let records = load_mdbase_records(&collection, &types, false).expect("records should load");
        let first = records.get("published/a.md").expect("first record");
        let duplicate_diagnostics = first
            .diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.code == "duplicate_value")
            .collect::<Vec<_>>();
        assert_eq!(duplicate_diagnostics.len(), 2);
        assert_eq!(
            duplicate_diagnostics[0].related_paths,
            vec!["drafts/c.md", "published/b.md"]
        );
        assert_eq!(
            duplicate_diagnostics[1].related_paths,
            vec!["published/b.md"]
        );
        assert_eq!(first.display.as_ref().unwrap()["icon"], "check");

        assert_eq!(
            render_mdbase_path_pattern("tasks/{id}.md", &serde_json::json!({"id": "new-task"}))
                .expect("safe path"),
            "tasks/new-task.md"
        );
        assert_eq!(
            render_mdbase_path_pattern("tasks/{id}.md", &serde_json::json!({"id": "../escape"}))
                .expect_err("unsafe placeholder")
                .code,
            "path_value_invalid"
        );
        assert_eq!(
            render_mdbase_path_pattern("../{id}.md", &serde_json::json!({"id": "escape"}))
                .expect_err("traversing pattern")
                .code,
            "path_traversal"
        );
    }

    #[test]
    fn contract_views_project_from_effective_values() {
        let directory = tempdir().expect("collection directory");
        write(
            &directory.path().join("mdbase.yaml"),
            "spec_version: 0.3.0\n",
        );
        write(
            &directory.path().join("_contracts/note.md"),
            "---\nkind: mdbase.contract\ncontract_type: record\nid: example.note\nversion: 1.0.0\nrecord_schema:\n  dialect: json-schema-2020-12\n  value:\n    type: object\n    required: [title, status]\n    properties:\n      title: {type: string}\n      status: {type: string}\n---\n",
        );
        write(
            &directory.path().join("_types/note.md"),
            "---\nkind: mdbase.type\nname: note\nversion: 1\nschema:\n  dialect: json-schema-2020-12\n  value:\n    type: object\n    properties:\n      type: {const: note}\n      headline: {type: string}\n      state: {type: string}\ncollection:\n  read_defaults: {state: open}\nimplements:\n  - contract: example.note\n    version: 1.0.0\n    fields: {title: headline, status: state}\n---\n",
        );
        write(
            &directory.path().join("item.md"),
            "---\ntype: note\nheadline: Hello\n---\n",
        );
        let collection = load_mdbase_collection(directory.path())
            .expect("collection should load")
            .expect("collection should exist");
        let types = load_mdbase_type_registry(&collection).expect("types should load");
        let contracts = super::super::load_mdbase_contract_registry(&collection, &types)
            .expect("contracts should load");

        let records = load_mdbase_records_with_contracts(&collection, &types, &contracts, false)
            .expect("records should load");
        let record = records.get("item.md").expect("record");

        assert_eq!(record.contract_views.len(), 1);
        assert_eq!(record.contract_views[0].view["title"], "Hello");
        assert_eq!(record.contract_views[0].view["status"], "open");
        assert!(record.contract_views[0].diagnostics.is_empty());
    }
}
