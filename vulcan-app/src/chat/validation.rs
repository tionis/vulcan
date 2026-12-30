//! Proactive mdbase validation for chat users: list what fails a vault's
//! schemas, and word the problems that are new since the last check.

use super::{ChatReply, ChatVault};
use crate::mdbase::build_mdbase_validate_report;
use crate::AppError;
use vulcan_core::mdbase::{MdbaseDiagnostic, MdbaseDiagnosticLevel};
use vulcan_core::{PermissionFilter, PermissionGuard, VaultPaths};

/// The most problems one alert lists; the rest are counted.
const MAX_LISTED: usize = 10;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatValidationCheck {
    /// Every current problem, one line each, sorted. Store these and pass
    /// them back as `reported` so each problem is announced once.
    pub problems: Vec<String>,
    /// A message about problems missing from `reported`, if any.
    pub alert: Option<ChatReply>,
}

/// Validate `vault` as its user may read it. A vault without `mdbase.yaml`
/// has no schemas and so no problems.
pub fn chat_validation_check(
    vault: &ChatVault<'_>,
    vault_name: &str,
    reported: &[String],
) -> Result<ChatValidationCheck, AppError> {
    let problems = vault_validation_problems(vault.paths, Some(&vault.guard.read_filter()))?;
    let new = new_problems(&problems, reported);
    let alert = (!new.is_empty()).then(|| {
        ChatReply::text(format!(
            "⚠️ {}",
            validation_message(vault_name, &new).join("\n")
        ))
    });
    Ok(ChatValidationCheck { problems, alert })
}

/// Every mdbase schema error in the vault as `filter` lets it be read, one
/// line each, sorted and without duplicates. A vault without `mdbase.yaml`
/// has none.
pub fn vault_validation_problems(
    paths: &VaultPaths,
    filter: Option<&PermissionFilter>,
) -> Result<Vec<String>, AppError> {
    if !paths.vault_root().join("mdbase.yaml").is_file() {
        return Ok(Vec::new());
    }
    let report = build_mdbase_validate_report(paths, None, filter)?;
    let mut problems = report
        .diagnostics
        .iter()
        .chain(report.records.iter().flat_map(|record| &record.diagnostics))
        .filter(|diagnostic| diagnostic.severity == MdbaseDiagnosticLevel::Error)
        .map(problem_line)
        .collect::<Vec<_>>();
    problems.sort();
    problems.dedup();
    Ok(problems)
}

/// The problems missing from `reported`.
#[must_use]
pub fn new_problems<'a>(problems: &'a [String], reported: &[String]) -> Vec<&'a String> {
    problems
        .iter()
        .filter(|problem| !reported.contains(problem))
        .collect()
}

/// The lines of a message about `new` problems in `vault_name`: a heading,
/// at most ten problems (the rest counted), and what to do.
#[must_use]
pub fn validation_message(vault_name: &str, new: &[&String]) -> Vec<String> {
    let mut lines = vec![format!(
        "Notes in {vault_name} that fail their mdbase schema:"
    )];
    lines.extend(
        new.iter()
            .take(MAX_LISTED)
            .map(|problem| format!("• {problem}")),
    );
    if new.len() > MAX_LISTED {
        lines.push(format!("…and {} more.", new.len() - MAX_LISTED));
    }
    lines.push(
        "Fix the frontmatter, or run `vulcan mdbase validate` in that vault for the full list."
            .to_string(),
    );
    lines
}

fn problem_line(diagnostic: &MdbaseDiagnostic) -> String {
    let field = diagnostic
        .field
        .as_deref()
        .map(|field| field.trim_start_matches('/'))
        .filter(|field| !field.is_empty())
        .map_or_default(|field| format!(" ({field})"));
    match diagnostic.path.as_deref().filter(|path| !path.is_empty()) {
        Some(path) => format!("{path}{field}: {}", diagnostic.message),
        None => format!("{}{field}", diagnostic.message),
    }
}
