//! Compilation of packaged JSON Schemas (SPEC §4): every referenced schema
//! compiles as JSON Schema 2020-12 at validation time, and `$ref` resolves
//! only against inventoried `application/schema+json` payloads. Remote
//! references, `$id` redirection outside the package, and other drafts are
//! rejected. [`check_schema_bounds`] bounds nesting and `$ref` chains first.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use serde_json::{json, Value};

use super::error::{AppPackageError, AppPackageErrorCode};
use super::limits::PackageLimits;
use super::manifest::{AppPackageManifest, ScalarDefault};
use super::schema_bounds::check_schema_bounds;

/// Base URI packaged schemas resolve against. `.invalid` never resolves.
pub const PACKAGE_SCHEMA_BASE: &str = "https://package.vulcan-app.invalid/";
/// Stack of the thread that runs the schema compiler and validator.
const COMPILER_STACK_BYTES: usize = 64 << 20;
const WRAPPER_BASE: &str = "https://wrapper.vulcan-app.invalid/";
const DRAFT_2020_12: &str = "https://json-schema.org/draft/2020-12/schema";

fn schema_error(location: &str, message: impl Into<String>) -> AppPackageError {
    AppPackageError::new(AppPackageErrorCode::PayloadSchema, message).at(location.to_owned())
}

/// Resolves `$ref` only to inventoried schema payloads, parsing each on
/// demand; payloads nothing references are never parsed.
struct PackageRetriever {
    payloads: Arc<BTreeMap<String, Vec<u8>>>,
}

impl jsonschema::Retrieve for PackageRetriever {
    fn retrieve(
        &self,
        uri: &jsonschema::Uri<String>,
    ) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
        let bytes = uri
            .as_str()
            .strip_prefix(PACKAGE_SCHEMA_BASE)
            .and_then(|path| self.payloads.get(path))
            .ok_or_else(|| format!("{uri} is not an inventoried package schema"))?;
        Ok(serde_json::from_slice(bytes)?)
    }
}

/// Compiles packaged schemas against one verified payload snapshot, whose
/// size the package limits already bound.
pub struct PackagedSchemas {
    payloads: Arc<BTreeMap<String, Vec<u8>>>,
    max_depth: usize,
    max_nodes: usize,
    max_refs: usize,
}

impl PackagedSchemas {
    /// Wrap the verified schema payloads (path to bytes). Nothing is parsed yet.
    #[must_use]
    pub fn new(payloads: BTreeMap<String, Vec<u8>>, limits: &PackageLimits) -> Self {
        Self {
            payloads: Arc::new(payloads),
            max_depth: limits.schema_depth as usize,
            max_nodes: limits.schema_nodes as usize,
            max_refs: limits.schema_refs as usize,
        }
    }

    fn compile(
        &self,
        location: &str,
        schema: &Value,
    ) -> Result<jsonschema::Validator, AppPackageError> {
        self.compile_at(
            location,
            &format!("{PACKAGE_SCHEMA_BASE}{location}"),
            schema,
        )
    }

    fn compile_at(
        &self,
        location: &str,
        base_uri: &str,
        schema: &Value,
    ) -> Result<jsonschema::Validator, AppPackageError> {
        jsonschema::draft202012::options()
            .with_base_uri(base_uri.to_owned())
            .with_retriever(PackageRetriever {
                payloads: Arc::clone(&self.payloads),
            })
            .build(schema)
            .map_err(|error| schema_error(location, format!("schema does not compile: {error}")))
    }

    /// A validator for the subschema at `pointer` inside the packaged `path`.
    fn compile_pointer(
        &self,
        path: &str,
        pointer: &str,
    ) -> Result<jsonschema::Validator, AppPackageError> {
        let wrapper = json!({ "$ref": format!("{PACKAGE_SCHEMA_BASE}{path}#{pointer}") });
        // The wrapper gets its own base so it does not shadow the packaged document.
        self.compile_at(path, WRAPPER_BASE, &wrapper)
    }

    /// Parse one referenced schema document.
    fn root(&self, path: &str) -> Result<Value, AppPackageError> {
        let bytes = self
            .payloads
            .get(path)
            .ok_or_else(|| schema_error(path, "referenced schema is not a schema payload"))?;
        let root: Value = serde_json::from_slice(bytes)
            .map_err(|error| schema_error(path, format!("schema is not JSON: {error}")))?;
        if let Some(draft) = root.get("$schema") {
            if draft != DRAFT_2020_12 {
                return Err(schema_error(path, "only JSON Schema 2020-12 is supported"));
            }
        }
        Ok(root)
    }

    /// Compile every schema the manifest references, then check option
    /// defaults against their function's input schema and the settings
    /// schema's shape and defaults.
    ///
    /// # Errors
    ///
    /// The first [`AppPackageErrorCode::PayloadSchema`] violation.
    pub fn check_manifest(&self, manifest: &AppPackageManifest) -> Result<(), AppPackageError> {
        let referenced: BTreeSet<&str> = manifest
            .schema_references()
            .into_iter()
            .map(|(_, path)| path)
            .collect();
        // Bound nesting and `$ref` chains iteratively before any compiler,
        // which recurses through them, sees a schema.
        check_schema_bounds(
            &self.payloads,
            &referenced,
            self.max_depth,
            self.max_nodes,
            self.max_refs,
        )?;
        // Defence in depth: compile and validate on a thread with a fixed
        // large stack, so a mismatch between the walk and the compiler
        // degrades to a slow rejection rather than a stack overflow.
        std::thread::scope(|scope| {
            std::thread::Builder::new()
                .name("vulcan-app-schema".to_owned())
                .stack_size(COMPILER_STACK_BYTES)
                .spawn_scoped(scope, || self.compile_and_check(manifest, referenced))
                .map_err(|error| {
                    AppPackageError::new(
                        AppPackageErrorCode::Io,
                        format!("cannot start the schema compiler thread: {error}"),
                    )
                })?
                .join()
                .unwrap_or_else(|_| {
                    Err(AppPackageError::new(
                        AppPackageErrorCode::PayloadSchema,
                        "the schema compiler failed",
                    ))
                })
        })
    }

    fn compile_and_check(
        &self,
        manifest: &AppPackageManifest,
        referenced: BTreeSet<&str>,
    ) -> Result<(), AppPackageError> {
        for path in referenced {
            self.compile(path, &self.root(path)?)?;
        }
        for (id, command) in &manifest.entrypoints.commands {
            let Some(function) = manifest.entrypoints.functions.get(&command.function) else {
                continue;
            };
            let root = self.root(&function.input_schema)?;
            for option in &command.options {
                let Some(default) = &option.default else {
                    continue;
                };
                // A default is checked against the input property of the same
                // name when the input schema declares one.
                if root
                    .pointer(&format!("/properties/{}", option.name))
                    .is_none()
                {
                    continue;
                }
                let validator = self.compile_pointer(
                    &function.input_schema,
                    &format!("/properties/{}", option.name),
                )?;
                let value = match default {
                    ScalarDefault::Boolean(value) => json!(value),
                    ScalarDefault::Integer(value) => json!(value),
                    ScalarDefault::String(value) => json!(value),
                };
                if !validator.is_valid(&value) {
                    return Err(schema_error(
                        &format!("/entrypoints/commands/{id}/options/{}/default", option.name),
                        format!(
                            "default does not validate against {}",
                            function.input_schema
                        ),
                    ));
                }
            }
        }
        if let Some(settings) = &manifest.settings {
            self.check_settings_schema(
                &settings.schema,
                settings.scopes.keys().map(String::as_str),
            )?;
        }
        Ok(())
    }

    /// The settings schema root is a closed object whose properties are
    /// exactly the declared scope keys; declared defaults must validate.
    fn check_settings_schema<'a>(
        &self,
        path: &str,
        keys: impl Iterator<Item = &'a str>,
    ) -> Result<(), AppPackageError> {
        let root = self.root(path)?;
        let closed = root.get("type") == Some(&json!("object"))
            && root.get("additionalProperties") == Some(&json!(false));
        let properties = root.get("properties").and_then(Value::as_object);
        let Some(properties) = properties.filter(|_| closed) else {
            return Err(schema_error(
                path,
                "settings schema root must be a closed object with explicit properties",
            ));
        };
        if properties
            .keys()
            .map(String::as_str)
            .collect::<BTreeSet<_>>()
            != keys.collect()
        {
            return Err(schema_error(
                path,
                "settings schema properties must exactly match the declared scopes",
            ));
        }
        for (key, property) in properties {
            if let Some(default) = property.get("default") {
                let validator = self.compile_pointer(path, &format!("/properties/{key}"))?;
                if !validator.is_valid(default) {
                    return Err(schema_error(
                        path,
                        format!("default for setting {key:?} is invalid"),
                    ));
                }
            }
        }
        Ok(())
    }
}
