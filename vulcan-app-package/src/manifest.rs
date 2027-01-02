//! The v1 manifest model (SPEC §4) and its validation: strict canonical
//! bytes, the closed JSON Schema, and the semantic rules the schema cannot
//! express (`IMPLEMENTATION_CONTRACTS` §1 and §7).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::canonical_json::parse_canonical_json;
use super::error::{semantic, AppPackageError, AppPackageErrorCode};
use super::identity::{AppContentId, PayloadDigest};
use super::path::{
    case_fold_key, find_file_directory_collision, is_signature_path, validate_package_path,
    MANIFEST_PATH, SIGNATURE_DIRECTORY,
};

/// The closed v1 manifest schema, normative in `docs/specs/vulcan-app/v1/`.
pub const MANIFEST_SCHEMA_JSON: &str =
    include_str!("../../docs/specs/vulcan-app/v1/manifest.schema.json");

/// The only package format version this host reads.
pub const FORMAT_VERSION: u64 = 1;
/// The only major version of each App API surface this host supports.
pub const API_MAJOR_VERSION: &str = "1";

/// Media type packaged JSON Schemas must declare.
pub const SCHEMA_MEDIA_TYPE: &str = "application/schema+json";
/// Media type view documents must declare.
pub const HTML_MEDIA_TYPE: &str = "text/html";
/// Media type `QuickJS` function modules must declare.
pub const JAVASCRIPT_MEDIA_TYPE: &str = "text/javascript";
/// Media type server-WASM components must declare.
pub const WASM_MEDIA_TYPE: &str = "application/wasm";
/// Media type SQL migrations must declare.
pub const SQL_MEDIA_TYPE: &str = "application/sql";

/// A parsed manifest together with its exact canonical bytes and identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedManifest {
    manifest: AppPackageManifest,
    bytes: Vec<u8>,
    content_id: AppContentId,
}

impl ValidatedManifest {
    #[must_use]
    pub fn manifest(&self) -> &AppPackageManifest {
        &self.manifest
    }

    /// The exact canonical manifest bytes `AppContentId` is computed over.
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    #[must_use]
    pub fn content_id(&self) -> AppContentId {
        self.content_id
    }
}

/// Validate `manifest.json` bytes: canonical strict JSON, supported format
/// and API versions, the closed schema, and every semantic rule.
///
/// Payload-dependent checks (archive bijection, digests, packaged schemas)
/// belong to the package boundary and are not performed here.
///
/// # Errors
///
/// Returns the first violation in the fixed validation order.
pub fn validate_manifest_bytes(bytes: &[u8]) -> Result<ValidatedManifest, AppPackageError> {
    let value = parse_canonical_json(bytes, MANIFEST_PATH)?;
    check_versions(&value)?;
    check_schema(&value)?;
    let manifest: AppPackageManifest = serde_json::from_value(value).map_err(|error| {
        AppPackageError::new(AppPackageErrorCode::ManifestSchema, error.to_string())
            .at(MANIFEST_PATH)
    })?;
    validate_manifest_semantics(&manifest)?;
    Ok(ValidatedManifest {
        manifest,
        bytes: bytes.to_vec(),
        content_id: AppContentId::compute(bytes),
    })
}

/// Unknown major versions fail closed before schema validation so they get
/// a stable code rather than a schema diagnostic.
fn check_versions(value: &Value) -> Result<(), AppPackageError> {
    let unsupported = |location: &str, message: String| {
        AppPackageError::new(AppPackageErrorCode::UnsupportedVersion, message).at(location)
    };
    match value.get("format_version") {
        Some(Value::Number(number)) if number.as_u64() == Some(FORMAT_VERSION) => {}
        Some(Value::Number(number)) => {
            return Err(unsupported(
                "/format_version",
                format!("package format version {number} is not supported (expected 1)"),
            ))
        }
        _ => {}
    }
    if let Some(Value::Object(versions)) = value.get("api_versions") {
        for (surface, version) in versions {
            if let Value::String(version) = version {
                if version != API_MAJOR_VERSION {
                    return Err(unsupported(
                        &format!("/api_versions/{surface}"),
                        format!("{surface} API major version {version:?} is not supported"),
                    ));
                }
            }
        }
    }
    Ok(())
}

fn manifest_schema() -> &'static jsonschema::Validator {
    static VALIDATOR: OnceLock<jsonschema::Validator> = OnceLock::new();
    VALIDATOR.get_or_init(|| {
        let schema: Value =
            serde_json::from_str(MANIFEST_SCHEMA_JSON).expect("bundled manifest schema is JSON");
        jsonschema::draft202012::options()
            .should_validate_formats(true)
            .build(&schema)
            .expect("bundled manifest schema compiles")
    })
}

fn check_schema(value: &Value) -> Result<(), AppPackageError> {
    if let Some(error) = manifest_schema().iter_errors(value).next() {
        let pointer = error.instance_path().to_string();
        return Err(
            AppPackageError::new(AppPackageErrorCode::ManifestSchema, error.to_string()).at(
                if pointer.is_empty() {
                    "/".to_owned()
                } else {
                    pointer
                },
            ),
        );
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Model. Optional members stay `Option` so the model round-trips to the
// exact canonical bytes: an omitted member and an empty one are distinct
// content.
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppPackageManifest {
    pub format_version: u64,
    pub app: AppMetadata,
    pub api_versions: ApiVersions,
    pub entrypoints: Entrypoints,
    pub capability_requests: Vec<CapabilityRequest>,
    pub stores: BTreeMap<String, AppStoreDeclaration>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature_policy: Option<SignaturePolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub configuration: Option<ConfigurationDeclaration>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings: Option<SettingsDeclaration>,
    pub resources: ResourceCeilings,
    pub files: BTreeMap<String, PayloadEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppMetadata {
    /// Stable reverse-DNS app ID, independent of the display name.
    pub id: String,
    /// Publisher release coordinate (`SemVer`); never a content identity.
    pub version: String,
    pub name: String,
    pub description: String,
    /// SPDX license expression.
    pub license: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub homepage: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApiVersions {
    pub app: String,
    pub bridge: String,
    pub cli: String,
    pub quickjs: String,
    pub wasm: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Entrypoints {
    pub views: BTreeMap<String, ViewEntrypoint>,
    pub functions: BTreeMap<String, FunctionEntrypoint>,
    pub commands: BTreeMap<String, CommandEntrypoint>,
    pub jobs: BTreeMap<String, JobEntrypoint>,
    pub event_handlers: BTreeMap<String, EventHandlerEntrypoint>,
}

pub type StoreRequirements = BTreeMap<String, Vec<String>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ViewMode {
    FullPage,
    Embed,
    Both,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ViewEntrypoint {
    pub path: String,
    pub title: String,
    pub mode: ViewMode,
    pub static_export: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capability_requests: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store_requirements: Option<StoreRequirements>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FunctionRuntime {
    Quickjs,
    Wasm,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FunctionEntrypoint {
    pub runtime: FunctionRuntime,
    pub path: String,
    /// Named ESM export (`QuickJS` only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub export: Option<String>,
    /// Logical entry passed to the component's `invoke` (server WASM only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry: Option<String>,
    pub input_schema: String,
    pub output_schema: String,
    pub capability_requests: Vec<String>,
    pub timeout_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub store_requirements: Option<StoreRequirements>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ValueKind {
    String,
    Integer,
    Boolean,
    Path,
    Json,
    Bytes,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommandStdin {
    None,
    Text,
    Json,
    Bytes,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommandEntrypoint {
    pub summary: String,
    pub function: String,
    pub positionals: Vec<CommandPositional>,
    pub options: Vec<CommandOption>,
    pub stdin: CommandStdin,
    pub mutating: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommandPositional {
    pub name: String,
    pub kind: ValueKind,
    pub required: bool,
    pub repeatable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ScalarDefault {
    Boolean(bool),
    Integer(i64),
    String(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommandOption {
    pub name: String,
    pub long: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub short: Option<String>,
    pub kind: ValueKind,
    pub required: bool,
    pub repeatable: bool,
    /// Allowed values, in authored presentation order.
    #[serde(default, rename = "enum", skip_serializing_if = "Option::is_none")]
    pub allowed: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minimum: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub maximum: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conflicts_with: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<ScalarDefault>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobRetry {
    Never,
    Idempotent,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobEntrypoint {
    pub function: String,
    pub retry: JobRetry,
    pub max_attempts: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EventHandlerEntrypoint {
    pub function: String,
    pub capability_request: String,
    pub events: Vec<String>,
}

/// Selector dimensions (`ANDed`) to allowed values (`ORed`).
pub type CapabilitySelector = BTreeMap<String, Vec<String>>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CapabilityRequest {
    pub id: String,
    pub name: String,
    pub required: bool,
    pub selector: CapabilitySelector,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum StoreProfile {
    Temporary,
    DerivedCache,
    DeviceLocal,
    VaultCollection,
    CanonicalArtifact,
    LiveSession,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StoreEngine {
    Kv,
    Sqlite,
    Mdbase,
    Blob,
    CanonicalArtifact,
    LiveSession,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StoreAuthority {
    Temporary,
    Derived,
    Authoritative,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StoreScope {
    Invocation,
    Device,
    Vault,
    User,
    Group,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StoreReplication {
    None,
    FileTree,
    External,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StoreVisibility {
    Private,
    Admin,
    Vault,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StoreRetention {
    Disposable,
    Preserve,
    Archive,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppStoreDeclaration {
    pub profile: StoreProfile,
    pub engine: StoreEngine,
    pub authority: StoreAuthority,
    pub scope: StoreScope,
    pub replication: StoreReplication,
    pub visibility: StoreVisibility,
    pub retention: StoreRetention,
    /// Exact required schema version in v1.
    pub schema_version: u64,
    pub quota_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binding_required: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub migrations: Option<Vec<StoreMigration>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adapter: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_function: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StoreMigration {
    pub id: String,
    pub from_version: u64,
    pub to_version: u64,
    pub kind: String,
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignaturePolicy {
    /// All listed signers are required (no threshold).
    pub required_signers: Vec<RequiredSigner>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RequiredSigner {
    pub publisher: String,
    pub key_id: String,
    /// Lowercase hex of the 32-byte Ed25519 public key.
    pub public_key: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigurationDeclaration {
    pub version: u64,
    pub schema: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SettingScope {
    Shared,
    Local,
    SharedAndLocal,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SettingsDeclaration {
    pub version: u64,
    pub schema: String,
    pub scopes: BTreeMap<String, SettingScope>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResourceCeilings {
    pub quickjs_heap_bytes: u64,
    pub wasm_memory_bytes: u64,
    pub interactive_timeout_ms: u64,
    pub job_timeout_ms: u64,
    pub input_bytes: u64,
    pub output_bytes: u64,
    pub concurrent_invocations: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PayloadDelivery {
    Whole,
    /// Served with HTTP byte ranges; the entry must be Stored.
    ByteRange,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PayloadEntry {
    pub size: u64,
    pub digest: PayloadDigest,
    pub media_type: String,
    pub delivery: PayloadDelivery,
}

impl PayloadEntry {
    /// The media type without parameters.
    #[must_use]
    pub fn media_essence(&self) -> &str {
        self.media_type
            .split_once(';')
            .map_or(self.media_type.as_str(), |(essence, _)| essence)
    }
}

impl AppPackageManifest {
    /// Every JSON Schema payload the manifest references, with where it is referenced.
    #[must_use]
    pub fn schema_references(&self) -> Vec<(String, &str)> {
        let mut references = Vec::new();
        for (id, function) in &self.entrypoints.functions {
            references.push((
                format!("/entrypoints/functions/{id}/input_schema"),
                function.input_schema.as_str(),
            ));
            references.push((
                format!("/entrypoints/functions/{id}/output_schema"),
                function.output_schema.as_str(),
            ));
        }
        for (id, store) in &self.stores {
            if let Some(schema) = &store.schema {
                references.push((format!("/stores/{id}/schema"), schema.as_str()));
            }
        }
        if let Some(configuration) = &self.configuration {
            references.push(("/configuration/schema".to_owned(), &configuration.schema));
        }
        if let Some(settings) = &self.settings {
            references.push(("/settings/schema".to_owned(), &settings.schema));
        }
        references
    }
}

// ---------------------------------------------------------------------------
// Semantic validation
// ---------------------------------------------------------------------------

/// Host CLI flags app commands may not shadow (`IMPLEMENTATION_CONTRACTS` §7).
const RESERVED_LONG_FLAGS: [&str; 3] = ["--output", "--dry-run", "--help"];
/// Input name reserved for command stdin.
const RESERVED_INPUT_NAME: &str = "stdin";

/// Check the rules the closed schema cannot express.
///
/// # Errors
///
/// Returns the first [`AppPackageErrorCode::ManifestSemantic`] violation.
pub fn validate_manifest_semantics(manifest: &AppPackageManifest) -> Result<(), AppPackageError> {
    validate_license_expression(&manifest.app.license)
        .map_err(|message| semantic("/app/license", message))?;
    check_files(manifest)?;
    check_file_directory_collisions(manifest)?;
    check_capability_requests(manifest)?;
    check_entrypoints(manifest)?;
    check_stores(manifest)?;
    if let Some(policy) = &manifest.signature_policy {
        check_strictly_sorted(
            policy
                .required_signers
                .iter()
                .map(|signer| signer.key_id.as_str()),
            "/signature_policy/required_signers",
            "required signers must be sorted by unique key_id",
        )?;
    }
    if let Some(configuration) = &manifest.configuration {
        check_payload_reference(
            manifest,
            "/configuration/schema",
            &configuration.schema,
            &[SCHEMA_MEDIA_TYPE],
        )?;
    }
    if let Some(settings) = &manifest.settings {
        check_payload_reference(
            manifest,
            "/settings/schema",
            &settings.schema,
            &[SCHEMA_MEDIA_TYPE],
        )?;
    }
    Ok(())
}

fn check_files(manifest: &AppPackageManifest) -> Result<(), AppPackageError> {
    let mut folded = BTreeSet::new();
    for path in manifest.files.keys() {
        let location = format!("/files/{path}");
        validate_package_path(path.as_bytes()).map_err(|error| error.at(location.clone()))?;
        if path == MANIFEST_PATH || is_signature_path(path) {
            return Err(semantic(
                location,
                "manifest.json and signature records must not be listed in files",
            ));
        }
        let key = case_fold_key(path);
        if key == MANIFEST_PATH || key.starts_with(&case_fold_key(SIGNATURE_DIRECTORY)) {
            return Err(AppPackageError::new(
                AppPackageErrorCode::PathCollision,
                "path collides with a reserved path under ASCII case folding",
            )
            .at(location));
        }
        if !folded.insert(key) {
            return Err(AppPackageError::new(
                AppPackageErrorCode::PathCollision,
                "path collides with another file under ASCII case folding",
            )
            .at(location));
        }
    }
    Ok(())
}

fn check_file_directory_collisions(manifest: &AppPackageManifest) -> Result<(), AppPackageError> {
    if let Some(path) = find_file_directory_collision(manifest.files.keys().map(String::as_str)) {
        return Err(AppPackageError::new(
            AppPackageErrorCode::PathCollision,
            "path is also a directory of another file",
        )
        .at(format!("/files/{path}")));
    }
    Ok(())
}

fn check_capability_requests(manifest: &AppPackageManifest) -> Result<(), AppPackageError> {
    check_strictly_sorted(
        manifest
            .capability_requests
            .iter()
            .map(|request| request.id.as_str()),
        "/capability_requests",
        "capability requests must be sorted by unique id",
    )?;
    let setting_keys: BTreeSet<&str> = manifest
        .settings
        .iter()
        .flat_map(|settings| settings.scopes.keys().map(String::as_str))
        .collect();
    for (index, request) in manifest.capability_requests.iter().enumerate() {
        for (dimension, values) in &request.selector {
            let location = format!("/capability_requests/{index}/selector/{dimension}");
            check_strictly_sorted(
                values.iter().map(String::as_str),
                &location,
                "selector values must be sorted and unique",
            )?;
            if values.len() > 1 && values.iter().any(|value| value == "*") {
                return Err(semantic(
                    location,
                    "`*` cannot be combined with other values",
                ));
            }
            let declared: Option<(&str, BTreeSet<&str>)> = match dimension.as_str() {
                "stores" => Some((
                    "store",
                    manifest.stores.keys().map(String::as_str).collect(),
                )),
                "functions" => Some((
                    "function",
                    manifest
                        .entrypoints
                        .functions
                        .keys()
                        .map(String::as_str)
                        .collect(),
                )),
                "keys" => Some(("setting", setting_keys.clone())),
                _ => None,
            };
            if let Some((kind, declared)) = declared {
                for value in values {
                    if value != "*" && !declared.contains(value.as_str()) {
                        return Err(semantic(
                            location.clone(),
                            format!("selector names undeclared {kind} {value:?}"),
                        ));
                    }
                }
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_lines)] // One pass over every entrypoint kind.
fn check_entrypoints(manifest: &AppPackageManifest) -> Result<(), AppPackageError> {
    let entrypoints = &manifest.entrypoints;
    let request_ids: BTreeSet<&str> = manifest
        .capability_requests
        .iter()
        .map(|request| request.id.as_str())
        .collect();
    let check_requests = |location: String, ids: &[String]| -> Result<(), AppPackageError> {
        check_strictly_sorted(
            ids.iter().map(String::as_str),
            &location,
            "capability request IDs must be sorted and unique",
        )?;
        for id in ids {
            if !request_ids.contains(id.as_str()) {
                return Err(semantic(
                    location.clone(),
                    format!("undeclared capability request {id:?}"),
                ));
            }
        }
        Ok(())
    };
    let function = |location: String, id: &str| -> Result<(), AppPackageError> {
        if entrypoints.functions.contains_key(id) {
            Ok(())
        } else {
            Err(semantic(location, format!("undeclared function {id:?}")))
        }
    };

    for (id, view) in &entrypoints.views {
        let base = format!("/entrypoints/views/{id}");
        check_payload_reference(
            manifest,
            &format!("{base}/path"),
            &view.path,
            &[HTML_MEDIA_TYPE],
        )?;
        if let Some(ids) = &view.capability_requests {
            check_requests(format!("{base}/capability_requests"), ids)?;
        }
        if let Some(requirements) = &view.store_requirements {
            check_store_requirements(
                manifest,
                &format!("{base}/store_requirements"),
                requirements,
            )?;
        }
    }
    for (id, function) in &entrypoints.functions {
        let base = format!("/entrypoints/functions/{id}");
        let (media, expected_name, unexpected_name) = match function.runtime {
            FunctionRuntime::Quickjs => (JAVASCRIPT_MEDIA_TYPE, &function.export, &function.entry),
            FunctionRuntime::Wasm => (WASM_MEDIA_TYPE, &function.entry, &function.export),
        };
        if expected_name.is_none() || unexpected_name.is_some() {
            return Err(semantic(
                base,
                "QuickJS functions declare only `export`; WASM functions only `entry`",
            ));
        }
        check_payload_reference(manifest, &format!("{base}/path"), &function.path, &[media])?;
        check_payload_reference(
            manifest,
            &format!("{base}/input_schema"),
            &function.input_schema,
            &[SCHEMA_MEDIA_TYPE],
        )?;
        check_payload_reference(
            manifest,
            &format!("{base}/output_schema"),
            &function.output_schema,
            &[SCHEMA_MEDIA_TYPE],
        )?;
        check_requests(
            format!("{base}/capability_requests"),
            &function.capability_requests,
        )?;
        if let Some(requirements) = &function.store_requirements {
            check_store_requirements(
                manifest,
                &format!("{base}/store_requirements"),
                requirements,
            )?;
        }
    }
    for (id, command) in &entrypoints.commands {
        let base = format!("/entrypoints/commands/{id}");
        function(format!("{base}/function"), &command.function)?;
        check_command(&base, command)?;
    }
    for (id, job) in &entrypoints.jobs {
        function(format!("/entrypoints/jobs/{id}/function"), &job.function)?;
    }
    for (id, handler) in &entrypoints.event_handlers {
        let base = format!("/entrypoints/event_handlers/{id}");
        function(format!("{base}/function"), &handler.function)?;
        if !request_ids.contains(handler.capability_request.as_str()) {
            return Err(semantic(
                format!("{base}/capability_request"),
                format!(
                    "undeclared capability request {:?}",
                    handler.capability_request
                ),
            ));
        }
        check_strictly_sorted(
            handler.events.iter().map(String::as_str),
            &format!("{base}/events"),
            "event names must be sorted and unique",
        )?;
    }
    Ok(())
}

fn check_store_requirements(
    manifest: &AppPackageManifest,
    location: &str,
    requirements: &StoreRequirements,
) -> Result<(), AppPackageError> {
    for (store, features) in requirements {
        let location = format!("{location}/{store}");
        match manifest.stores.get(store) {
            Some(declaration) if declaration.engine == StoreEngine::Mdbase => {}
            Some(_) => {
                return Err(semantic(
                    location,
                    "store requirements apply only to mdbase stores",
                ))
            }
            None => return Err(semantic(location, format!("undeclared store {store:?}"))),
        }
        check_strictly_sorted(
            features.iter().map(String::as_str),
            &location,
            "required profile names must be sorted and unique",
        )?;
    }
    Ok(())
}

fn check_command(base: &str, command: &CommandEntrypoint) -> Result<(), AppPackageError> {
    let mut names = BTreeSet::new();
    let mut longs = BTreeSet::new();
    let mut shorts = BTreeSet::new();
    let mut seen_optional = false;
    for (index, positional) in command.positionals.iter().enumerate() {
        let location = format!("{base}/positionals/{index}");
        if positional.name == RESERVED_INPUT_NAME || !names.insert(positional.name.as_str()) {
            return Err(semantic(
                location,
                format!("input name {:?} is reserved or repeated", positional.name),
            ));
        }
        if positional.repeatable && index + 1 != command.positionals.len() {
            return Err(semantic(location, "only the last positional can repeat"));
        }
        if positional.required && seen_optional {
            return Err(semantic(
                location,
                "a required positional cannot follow an optional one",
            ));
        }
        seen_optional |= !positional.required;
    }
    let option_names: BTreeSet<&str> = command
        .options
        .iter()
        .map(|option| option.name.as_str())
        .collect();
    for (index, option) in command.options.iter().enumerate() {
        let location = format!("{base}/options/{index}");
        if option.name == RESERVED_INPUT_NAME || !names.insert(option.name.as_str()) {
            return Err(semantic(
                location,
                format!("input name {:?} is reserved or repeated", option.name),
            ));
        }
        if RESERVED_LONG_FLAGS.contains(&option.long.as_str())
            || !longs.insert(option.long.as_str())
        {
            return Err(semantic(
                location,
                format!("long flag {} is reserved or repeated", option.long),
            ));
        }
        if let Some(short) = &option.short {
            if !shorts.insert(short.as_str()) {
                return Err(semantic(
                    location,
                    format!("short flag {short} is repeated"),
                ));
            }
        }
        if let Some(conflicts) = &option.conflicts_with {
            check_strictly_sorted(
                conflicts.iter().map(String::as_str),
                &format!("{location}/conflicts_with"),
                "conflicting option names must be sorted and unique",
            )?;
            for name in conflicts {
                if name == &option.name || !option_names.contains(name.as_str()) {
                    return Err(semantic(
                        format!("{location}/conflicts_with"),
                        format!("{name:?} is not another option of this command"),
                    ));
                }
            }
        }
        check_option_constraints(&location, option)?;
    }
    Ok(())
}

fn check_option_constraints(location: &str, option: &CommandOption) -> Result<(), AppPackageError> {
    let textual = matches!(option.kind, ValueKind::String | ValueKind::Path);
    if option.allowed.is_some() && !textual {
        return Err(semantic(
            location,
            "`enum` applies only to string and path options",
        ));
    }
    if (option.minimum.is_some() || option.maximum.is_some()) && option.kind != ValueKind::Integer {
        return Err(semantic(
            location,
            "`minimum`/`maximum` apply only to integer options",
        ));
    }
    if let (Some(minimum), Some(maximum)) = (option.minimum, option.maximum) {
        if minimum > maximum {
            return Err(semantic(location, "`minimum` exceeds `maximum`"));
        }
    }
    for bound in [option.minimum, option.maximum].into_iter().flatten() {
        if bound.unsigned_abs() > super::canonical_json::MAX_SAFE_INTEGER as u64 {
            return Err(semantic(
                location,
                "integer bound outside the JSON-safe range",
            ));
        }
    }
    let Some(default) = &option.default else {
        return Ok(());
    };
    let location = format!("{location}/default");
    if option.required || option.repeatable {
        return Err(semantic(
            location,
            "only optional, non-repeatable options take a default",
        ));
    }
    let valid = match (default, option.kind) {
        (ScalarDefault::Boolean(_), ValueKind::Boolean) => true,
        (ScalarDefault::Integer(value), ValueKind::Integer) => {
            option.minimum.is_none_or(|minimum| *value >= minimum)
                && option.maximum.is_none_or(|maximum| *value <= maximum)
        }
        (ScalarDefault::String(value), ValueKind::String | ValueKind::Path) => option
            .allowed
            .as_ref()
            .is_none_or(|allowed| allowed.contains(value)),
        _ => false,
    };
    if valid {
        Ok(())
    } else {
        Err(semantic(
            location,
            "default does not match the option's kind, enum, or bounds",
        ))
    }
}

fn check_stores(manifest: &AppPackageManifest) -> Result<(), AppPackageError> {
    for (id, store) in &manifest.stores {
        let base = format!("/stores/{id}");
        if let Some(schema) = &store.schema {
            check_payload_reference(
                manifest,
                &format!("{base}/schema"),
                schema,
                &[SCHEMA_MEDIA_TYPE],
            )?;
        }
        if let Some(function) = &store.command_function {
            if !manifest.entrypoints.functions.contains_key(function) {
                return Err(semantic(
                    format!("{base}/command_function"),
                    format!("undeclared function {function:?}"),
                ));
            }
        }
        if let Some(migrations) = &store.migrations {
            check_migrations(
                manifest,
                &format!("{base}/migrations"),
                store.schema_version,
                migrations,
            )?;
        }
    }
    Ok(())
}

/// Migrations are adjacent ascending transitions from initialization
/// version 0 to exactly the required schema version, with no gaps.
fn check_migrations(
    manifest: &AppPackageManifest,
    location: &str,
    schema_version: u64,
    migrations: &[StoreMigration],
) -> Result<(), AppPackageError> {
    let mut ids = BTreeSet::new();
    for (index, migration) in migrations.iter().enumerate() {
        let item = format!("{location}/{index}");
        if !ids.insert(migration.id.as_str()) {
            return Err(semantic(
                item,
                format!("migration ID {:?} is repeated", migration.id),
            ));
        }
        if migration.from_version != index as u64
            || migration.to_version != migration.from_version + 1
        {
            return Err(semantic(
                item,
                "migrations must be adjacent transitions from version 0, sorted by from_version",
            ));
        }
        check_payload_reference(
            manifest,
            &format!("{item}/path"),
            &migration.path,
            &[SQL_MEDIA_TYPE],
        )?;
    }
    if migrations.len() as u64 != schema_version {
        return Err(semantic(
            location,
            format!("migrations must reach schema_version {schema_version} from 0 without gaps"),
        ));
    }
    Ok(())
}

fn check_payload_reference(
    manifest: &AppPackageManifest,
    location: &str,
    path: &str,
    media_types: &[&str],
) -> Result<(), AppPackageError> {
    let Some(entry) = manifest.files.get(path) else {
        return Err(semantic(
            location,
            format!("references {path:?}, which is not in files"),
        ));
    };
    if !media_types.contains(&entry.media_essence()) {
        return Err(semantic(
            location,
            format!(
                "references {path:?} with media type {:?}; expected {}",
                entry.media_type,
                media_types.join(" or ")
            ),
        ));
    }
    Ok(())
}

fn check_strictly_sorted<'a>(
    values: impl Iterator<Item = &'a str>,
    location: &str,
    message: &str,
) -> Result<(), AppPackageError> {
    let mut previous: Option<&str> = None;
    for value in values {
        // UTF-8 byte order equals Unicode code point order.
        if previous.is_some_and(|previous| previous >= value) {
            return Err(semantic(location, message));
        }
        previous = Some(value);
    }
    Ok(())
}

/// Check SPDX license expression syntax (SPDX 2.3 Annex D): license IDs
/// with an optional `+`, `LicenseRef-`/`DocumentRef-…:LicenseRef-`
/// references, `WITH` exceptions, `AND`/`OR`, and parentheses. Operators are
/// matched case-sensitively in upper case. IDs are not checked against the
/// SPDX license list.
fn validate_license_expression(expression: &str) -> Result<(), String> {
    let tokens = tokenize_license(expression)?;
    let mut parser = LicenseParser {
        tokens: &tokens,
        position: 0,
        depth: 0,
    };
    parser.or_expression()?;
    if parser.position != tokens.len() {
        return Err(format!(
            "unexpected {:?} in SPDX license expression",
            tokens[parser.position]
        ));
    }
    Ok(())
}

fn tokenize_license(expression: &str) -> Result<Vec<&str>, String> {
    let mut tokens = Vec::new();
    let bytes = expression.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b' ' => index += 1,
            b'(' | b')' => {
                tokens.push(&expression[index..=index]);
                index += 1;
            }
            byte if byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'+' | b':') => {
                let start = index;
                while index < bytes.len()
                    && (bytes[index].is_ascii_alphanumeric()
                        || matches!(bytes[index], b'.' | b'-' | b'+' | b':'))
                {
                    index += 1;
                }
                tokens.push(&expression[start..index]);
            }
            byte => {
                return Err(format!(
                    "character {:?} is not valid in an SPDX license expression",
                    byte as char
                ))
            }
        }
    }
    Ok(tokens)
}

struct LicenseParser<'a> {
    tokens: &'a [&'a str],
    position: usize,
    depth: usize,
}

impl LicenseParser<'_> {
    fn peek(&self) -> Option<&str> {
        self.tokens.get(self.position).copied()
    }

    fn or_expression(&mut self) -> Result<(), String> {
        self.and_expression()?;
        while self.peek() == Some("OR") {
            self.position += 1;
            self.and_expression()?;
        }
        Ok(())
    }

    fn and_expression(&mut self) -> Result<(), String> {
        self.primary()?;
        while self.peek() == Some("AND") {
            self.position += 1;
            self.primary()?;
        }
        Ok(())
    }

    fn primary(&mut self) -> Result<(), String> {
        match self.peek() {
            Some("(") => {
                self.depth += 1;
                if self.depth > 32 {
                    return Err("SPDX license expression nests too deeply".to_owned());
                }
                self.position += 1;
                self.or_expression()?;
                if self.peek() != Some(")") {
                    return Err("unbalanced parenthesis in SPDX license expression".to_owned());
                }
                self.position += 1;
                self.depth -= 1;
                Ok(())
            }
            Some(token) => {
                if !is_license_reference(token) {
                    return Err(format!("{token:?} is not an SPDX license identifier"));
                }
                self.position += 1;
                if self.peek() == Some("WITH") {
                    self.position += 1;
                    match self.peek() {
                        Some(exception) if is_idstring(exception) && !is_operator(exception) => {
                            self.position += 1;
                        }
                        _ => {
                            return Err(
                                "`WITH` must be followed by an exception identifier".to_owned()
                            )
                        }
                    }
                }
                Ok(())
            }
            None => Err("SPDX license expression is incomplete".to_owned()),
        }
    }
}

fn is_operator(token: &str) -> bool {
    matches!(token, "AND" | "OR" | "WITH")
}

fn is_idstring(token: &str) -> bool {
    !token.is_empty()
        && token
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-'))
}

fn is_license_reference(token: &str) -> bool {
    if is_operator(token) {
        return false;
    }
    if let Some((document, license)) = token.split_once(':') {
        return document
            .strip_prefix("DocumentRef-")
            .is_some_and(is_idstring)
            && license.strip_prefix("LicenseRef-").is_some_and(is_idstring);
    }
    if let Some(reference) = token.strip_prefix("LicenseRef-") {
        return is_idstring(reference);
    }
    is_idstring(token.strip_suffix('+').unwrap_or(token))
}

#[cfg(test)]
mod tests;
