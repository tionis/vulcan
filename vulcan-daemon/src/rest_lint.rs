//! REST routes for language checks (`vulcan lint language` and `vulcan
//! lint apply`): a check that answers with the report, and applying
//! accepted suggestions behind the host's mutation gate. See
//! `docs/specs/daemon-rest-api.md`.

use crate::http::CompanionHttpState;
use crate::rest::{read_vault, Principal, RestError};
use crate::rest_writes::{arguments, mcp_failure, report, write_vault};
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::Response;
use axum::{Extension, Json};
use serde::Deserialize;
use serde_json::{json, Value};
use vulcan_app::mcp_protocol::{McpLintApplyArgs, McpLintLanguageArgs};

/// The query parameters of `GET /{id}/lint/language`; the rule and
/// category lists are comma-separated.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LintLanguageParameters {
    query: Option<String>,
    profile: Option<String>,
    language: Option<String>,
    picky: Option<bool>,
    disabled_rules: Option<String>,
    disabled_categories: Option<String>,
}

fn list(value: Option<String>) -> Vec<String> {
    value
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(str::to_string)
        .collect()
}

/// The query parameters `lint/language` takes, for the API document.
pub(crate) fn lint_language_parameters() -> Vec<Value> {
    vec![
        json!({"name": "query", "in": "query", "required": false, "schema": {"type": "string"}}),
        json!({"name": "profile", "in": "query", "required": false, "schema": {"type": "string"}}),
        json!({"name": "language", "in": "query", "required": false, "schema": {"type": "string"}}),
        json!({"name": "picky", "in": "query", "required": false, "schema": {"type": "boolean"}}),
        json!({"name": "disabled_rules", "in": "query", "required": false, "schema": {"type": "string"}}),
        json!({"name": "disabled_categories", "in": "query", "required": false, "schema": {"type": "string"}}),
    ]
}

/// `GET /{id}/lint/language`: check the selected notes the profile reads
/// with the vault's language checker, which the profile's network rules
/// must allow, and answer with the report. Nothing is written.
pub(crate) async fn language(
    State(state): State<CompanionHttpState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
    query: Result<Query<LintLanguageParameters>, axum::extract::rejection::QueryRejection>,
) -> Result<Json<Value>, RestError> {
    let Query(parameters) =
        query.map_err(|error| RestError::new(StatusCode::BAD_REQUEST, error.body_text()))?;
    let args = McpLintLanguageArgs {
        query: parameters.query,
        profile: parameters.profile,
        language: parameters.language,
        picky: parameters.picky,
        disabled_rules: list(parameters.disabled_rules),
        disabled_categories: list(parameters.disabled_categories),
    };
    read_vault(&state, &principal, &id, move |vault, guard| {
        let profile = vault
            .permissions_profile
            .clone()
            .unwrap_or_else(|| "unrestricted".to_string());
        vulcan_app::mcp_lint::lint_language(&vault.paths, guard, &profile, args)
            .map_err(mcp_failure)
    })
    .await
}

/// `POST /{id}/lint/apply`: apply accepted suggestions from a `lint/language`
/// report (`vulcan lint apply`); previews unless `dry_run` is false.
pub(crate) async fn apply(
    State(state): State<CompanionHttpState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    write_vault(
        &state,
        &principal,
        &id,
        &method,
        &uri,
        &headers,
        &body,
        Box::new(|request| {
            let args: McpLintApplyArgs = arguments(request.body, &[])?;
            report(
                vulcan_app::mcp_lint::lint_apply(
                    request.paths,
                    request.guard,
                    request.profile,
                    args,
                )
                .map_err(mcp_failure)?,
            )
        }),
    )
    .await
}
