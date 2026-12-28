//! MCP language checks (`vulcan lint language` and `vulcan lint apply`)
//! under a connection's guard, shared by transports.

use serde_json::Value;
use vulcan_core::{ProfilePermissionGuard, VaultPaths, Verbosity};

use crate::commit::AutoCommitPolicy;
use crate::language_check::{
    AcceptedSuggestion, ApplySuggestionsReport, ApplySuggestionsRequest, LanguageLintReport,
    LanguageLintRequest,
};
use crate::mcp_protocol::{McpLintApplyArgs, McpLintLanguageArgs, McpMethodError};

/// Check the selected notes with the configured checker. Refused without
/// a configured endpoint or when the guard's network rules do not allow it.
pub fn lint_language(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
    profile_name: &str,
    args: McpLintLanguageArgs,
) -> Result<Value, McpMethodError> {
    let request = LanguageLintRequest {
        query: args.query,
        query_json: None,
        profile: args.profile,
        language: args.language,
        picky: args.picky,
        disabled_rules: args.disabled_rules,
        disabled_categories: args.disabled_categories,
        permission_profile: Some(profile_name.to_string()),
    };
    #[cfg(feature = "web")]
    {
        let report = crate::language_check::lint_language_with_guard(paths, &request, guard)
            .map_err(|error| McpMethodError::tool(error.to_string()))?;
        serde_json::to_value(report).map_err(|error| McpMethodError::internal(error.to_string()))
    }
    #[cfg(not(feature = "web"))]
    {
        let _ = (paths, guard, request);
        Err(McpMethodError::tool(
            "language checks require a build with the `web` feature enabled",
        ))
    }
}

/// Apply accepted suggestions from a `lint_language` report; a write
/// refreshes the cache and auto-commits.
pub fn lint_apply(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
    profile_name: &str,
    args: McpLintApplyArgs,
) -> Result<ApplySuggestionsReport, McpMethodError> {
    let report: LanguageLintReport = serde_json::from_value(args.report).map_err(|error| {
        McpMethodError::invalid_argument(
            format!("`report` is not a lint_language result: {error}"),
            Some("report".to_string()),
        )
    })?;
    let request = ApplySuggestionsRequest {
        report,
        accept: args
            .accept
            .into_iter()
            .map(|accepted| AcceptedSuggestion {
                id: accepted.id,
                replacement: accepted.replacement,
            })
            .collect(),
        all: args.all,
        dry_run: args.dry_run,
        permission_profile: Some(profile_name.to_string()),
    };
    let result =
        crate::language_check::apply_language_suggestions_with_guard(paths, &request, guard)
            .map_err(|error| McpMethodError::tool(error.to_string()))?;
    if !args.dry_run && !result.changed_paths.is_empty() {
        crate::scan::refresh_cache_for_paths(paths, &result.changed_paths)
            .map_err(|error| McpMethodError::tool(error.to_string()))?;
        AutoCommitPolicy::for_mutation(paths, args.no_commit)
            .commit(
                paths,
                "lint-apply",
                &result.changed_paths,
                Some(profile_name),
                Verbosity::Quiet,
            )
            .map_err(|error| McpMethodError::tool(error.clone()))?;
    }
    Ok(result)
}
