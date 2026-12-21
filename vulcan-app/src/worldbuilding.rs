//! Worldbuilding workflows over an mdbase collection that carries the
//! worldbuilding type pack (`_worldbuilding/pack.yaml`).

use crate::AppError;
use serde::Serialize;
use vulcan_core::permissions::PermissionFilter;
use vulcan_core::worldbuilding::check::{
    check, explain, WbCheckInput, WbDiagnostic, WbExplainRequest, WbExplanation, WbPack, WbSeverity,
};
use vulcan_core::VaultPaths;

/// Whether the vault is a worldbuilding collection: an mdbase collection
/// with the worldbuilding pack beside its types. MCP lists `wb_check` only
/// there.
#[must_use]
pub fn is_worldbuilding_vault(paths: &VaultPaths) -> bool {
    let root = paths.vault_root();
    root.join("mdbase.yaml").is_file()
        && root
            .join(vulcan_core::worldbuilding::check::PACK_FOLDER)
            .join("pack.yaml")
            .is_file()
}

/// The result of `vulcan wb check`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WbCheckReport {
    /// No diagnostic of severity `error`.
    pub valid: bool,
    /// The pack version (`_worldbuilding/pack.yaml` `version`).
    pub pack: String,
    /// Model notes checked: notes whose type carries `x-worldbuilding`.
    pub notes: usize,
    pub errors: usize,
    pub warnings: usize,
    pub diagnostics: Vec<WbDiagnostic>,
}

/// Runs the rule layer over the whole collection. With `path`, only that
/// note's diagnostics are reported; the collection-wide rules (duplicate
/// ids and names, the SL direction) still see every readable note.
///
/// # Errors
///
/// Fails when the vault is not an mdbase collection, the pack cannot be
/// loaded, a path is denied, or `path` is not a record.
pub fn build_wb_check_report(
    paths: &VaultPaths,
    path: Option<&str>,
    filter: Option<&PermissionFilter>,
) -> Result<WbCheckReport, AppError> {
    if let Some(path) = path {
        if filter.is_some_and(|filter| !filter.is_allowed(path)) {
            return Err(AppError::operation(format!("permission denied: {path}")));
        }
    }
    let (collection, types, records, files) =
        crate::mdbase::load_worldbuilding_inputs(paths, filter)?;
    if let Some(path) = path {
        if records.get(path).is_none() {
            return Err(AppError::operation(format!(
                "not a collection record: {path}"
            )));
        }
    }
    let pack = WbPack::load(&collection.root)
        .map_err(|error| AppError::operation(format!("not a worldbuilding collection: {error}")))?;
    let notes = records
        .records
        .iter()
        .filter(|record| {
            record.types.first().is_some_and(|type_name| {
                types.get(type_name).is_some_and(|definition| {
                    definition.frontmatter.get("x-worldbuilding").is_some()
                })
            })
        })
        .filter(|record| path.is_none_or(|path| record.path == path))
        .count();
    let diagnostics: Vec<WbDiagnostic> = check(&WbCheckInput {
        types: &types,
        records: &records,
        pack: &pack,
        root: &collection.root,
        files: &files,
    })
    .into_iter()
    .filter(|diagnostic| path.is_none_or(|path| diagnostic.path == path))
    .collect();
    let errors = diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.severity == WbSeverity::Error)
        .count();
    Ok(WbCheckReport {
        valid: errors == 0,
        pack: pack.version,
        notes,
        errors,
        warnings: diagnostics.len() - errors,
        diagnostics,
    })
}

/// `vulcan wb explain`: an answer of the model with its reasons (algorithms
/// A.9). Only the notes `filter` may read are loaded, so an SL note the
/// profile cannot read never shapes the answer.
///
/// # Errors
///
/// Fails when the vault is not a worldbuilding collection, the note is
/// denied, missing or no model note, or the question cannot be read.
pub fn build_wb_explanation(
    paths: &VaultPaths,
    request: &WbExplainRequest,
    filter: Option<&PermissionFilter>,
) -> Result<WbExplanation, AppError> {
    let named = request.note.trim();
    for path in [named.to_string(), format!("{named}.md")] {
        if path.contains('/') && filter.is_some_and(|filter| !filter.is_allowed(&path)) {
            return Err(AppError::operation(format!("permission denied: {path}")));
        }
    }
    let (collection, types, records, files) =
        crate::mdbase::load_worldbuilding_inputs(paths, filter)?;
    let pack = WbPack::load(&collection.root)
        .map_err(|error| AppError::operation(format!("not a worldbuilding collection: {error}")))?;
    explain(
        &WbCheckInput {
            types: &types,
            records: &records,
            pack: &pack,
            root: &collection.root,
            files: &files,
        },
        request,
    )
    .map_err(|error| AppError::operation(error.to_string()))
}
