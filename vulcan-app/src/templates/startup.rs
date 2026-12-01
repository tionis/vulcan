//! `vulcan template run-startup`: Templater's startup templates.
//!
//! Templater runs each template in `startup_templates` once when it starts,
//! with the template file as both template and target, in run mode
//! `StartupTemplate` (5), and discards the output: only side effects count,
//! such as notes a template creates. A missing template or a failing one is
//! reported and the next one still runs. Vulcan has no "on start", so the
//! command is the explicit trigger; it never rewrites a template's source.

use super::{
    load_named_template, load_vault_config, render_loaded_template_with_staged_creates,
    staged_template_creates, validate_template_batch, LoadedTemplateRenderRequest,
    StagedTemplateCreates, TemplateEngineKind, TemplateRunMode,
};
use crate::AppError;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use vulcan_core::{PermissionFilter, VaultPaths};

/// What happened to one configured startup template.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StartupTemplateStatus {
    /// Rendered; a live run applied its side effects.
    Ran,
    /// No template of that name exists.
    Missing,
    /// Rendering failed or its side effects were refused; nothing of it was
    /// applied.
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StartupTemplateRun {
    /// The name as configured in `templates.startup_templates`.
    pub template: String,
    /// The template file, when it was found.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    pub status: StartupTemplateStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Notes the template created (or, in a dry run, would create).
    pub changed_paths: Vec<String>,
    pub warnings: Vec<String>,
    pub diagnostics: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StartupTemplateReport {
    pub dry_run: bool,
    pub templates: Vec<StartupTemplateRun>,
    /// Every note a live run created, for refresh and auto-commit.
    pub changed_paths: Vec<String>,
}

impl StartupTemplateReport {
    /// Whether any configured template was missing or failed.
    #[must_use]
    pub fn has_failures(&self) -> bool {
        self.templates
            .iter()
            .any(|run| run.status != StartupTemplateStatus::Ran)
    }
}

/// Runs the configured startup templates in order. A dry run renders them
/// without side effects (side-effect APIs are refused as in `template
/// preview`); a live run needs a trusted vault, because the templates run
/// with side effects nobody reviews first.
///
/// # Errors
///
/// `untrusted_vault` for a live run in an untrusted vault. A missing or
/// failing template is reported in its entry, not as an error.
pub fn run_startup_templates(
    paths: &VaultPaths,
    read_filter: Option<&PermissionFilter>,
    permission_profile: Option<&str>,
    dry_run: bool,
) -> Result<StartupTemplateReport, AppError> {
    if !dry_run && !crate::trust::is_trusted(paths.vault_root()) {
        return Err(AppError::operation_with_code(
            "untrusted_vault",
            "startup templates run with side effects, so they need a trusted vault: review them, then run `vulcan trust add`, or use `--dry-run`",
        ));
    }
    let config = load_vault_config(paths).config;
    let vars = HashMap::new();
    let mut templates = Vec::new();
    let mut changed = BTreeSet::new();
    for name in &config.templates.startup_templates {
        let loaded = match load_named_template(paths, &config, name) {
            Ok(loaded) => loaded,
            Err(error) => {
                templates.push(StartupTemplateRun {
                    template: name.clone(),
                    path: None,
                    status: StartupTemplateStatus::Missing,
                    error: Some(error.to_string()),
                    changed_paths: Vec::new(),
                    warnings: Vec::new(),
                    diagnostics: Vec::new(),
                });
                continue;
            }
        };
        let path = loaded.template.display_path.replace('\\', "/");
        let staged = staged_template_creates();
        let rendered = render_loaded_template_with_staged_creates(
            paths,
            &config,
            &loaded,
            &LoadedTemplateRenderRequest {
                target_path: &path,
                target_contents: Some(&loaded.source),
                engine: TemplateEngineKind::Auto,
                vars: &vars,
                allow_mutations: !dry_run,
                run_mode: TemplateRunMode::Startup,
                reference_date: None,
            },
            read_filter,
            None,
            Some(staged.clone()),
        );
        let mut run = StartupTemplateRun {
            template: name.clone(),
            path: Some(path),
            status: StartupTemplateStatus::Ran,
            error: None,
            changed_paths: Vec::new(),
            warnings: loaded.template.warning.clone().into_iter().collect(),
            diagnostics: Vec::new(),
        };
        let outcome = rendered.and_then(|rendered| {
            run.warnings.extend(rendered.warnings);
            run.diagnostics = rendered.diagnostics;
            // The rendered text is discarded, as in Templater.
            apply_side_effects(paths, &staged, permission_profile, dry_run)
        });
        match outcome {
            Ok(created) => {
                changed.extend(created.iter().cloned());
                run.changed_paths = created;
            }
            Err(error) => {
                run.status = StartupTemplateStatus::Failed;
                run.error = Some(error.to_string());
            }
        }
        templates.push(run);
    }
    Ok(StartupTemplateReport {
        dry_run,
        templates,
        changed_paths: if dry_run {
            Vec::new()
        } else {
            changed.into_iter().collect()
        },
    })
}

/// Writes the notes a startup template staged, in one checked batch, and
/// returns their paths. A startup template has no note of its own to move.
fn apply_side_effects(
    paths: &VaultPaths,
    staged: &StagedTemplateCreates,
    permission_profile: Option<&str>,
    dry_run: bool,
) -> Result<Vec<String>, AppError> {
    let staged = staged
        .lock()
        .map_err(|_| AppError::operation("template staging lock poisoned"))?
        .clone();
    if staged.moved.is_some() {
        return Err(AppError::operation(
            "a startup template cannot move files: it has no note of its own",
        ));
    }
    let created = staged.creates.keys().cloned().collect::<Vec<_>>();
    if dry_run || created.is_empty() {
        return Ok(created);
    }
    let changes = staged
        .creates
        .into_iter()
        .map(
            |(path, content)| vulcan_core::ordinary_write::OrdinaryWriteChange {
                path,
                before: None,
                after: Some(content),
            },
        )
        .collect::<Vec<_>>();
    vulcan_core::ordinary_write::apply_ordinary_write_batch_with_renames_and_preflight(
        paths,
        &changes,
        &BTreeMap::new(),
        || validate_template_batch(paths, &changes, &BTreeSet::new(), permission_profile),
    )
    .map_err(|error| AppError::operation_with_code(error.code, error.message))?;
    Ok(created)
}
