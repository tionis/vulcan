//! REST routes for canvases and Excalidraw drawings (`vulcan canvas`,
//! roadmap 18.7): the listing and one canvas or drawing in a view, both the
//! CLI's `--output json` reports. A canvas the registration's profile hides
//! is the same 404 as a missing one, and a file it names that the profile
//! hides reads as `missing`. See `docs/specs/daemon-rest-api.md`.

use crate::http::CompanionHttpState;
use crate::rest::{read_vault, vault_relative, Principal, RestError};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use serde::Deserialize;
use serde_json::Value;
use vulcan_app::canvas::{canvas_report, list_canvases, CanvasError, CanvasView};

#[allow(clippy::needless_pass_by_value)] // for `map_err(canvas_error)`
fn canvas_error(error: CanvasError) -> RestError {
    let status = match error.code {
        "not_found" => StatusCode::NOT_FOUND,
        "ambiguous" | "wrong_kind" => StatusCode::BAD_REQUEST,
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    };
    RestError::new(status, error.message)
}

/// `GET /{id}/canvas`: the canvases and drawings the profile can read, as
/// `vulcan canvas list` reports them (one array of its JSON lines).
pub(crate) async fn list(
    State(state): State<CompanionHttpState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
) -> Result<Json<Value>, RestError> {
    read_vault(&state, &principal, &id, move |vault, guard| {
        list_canvases(&vault.paths, guard).map_err(canvas_error)
    })
    .await
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CanvasQuery {
    view: Option<String>,
}

/// `GET /{id}/canvas/{path}?view=`: one canvas or drawing, as `vulcan
/// canvas <view> <path>` reports it; `view` is `summary` (the default),
/// `nodes`, `edges`, `refs`, or `validate`. `path` is a vault path, the
/// path without its extension, or a unique name, as on the command line.
pub(crate) async fn show(
    State(state): State<CompanionHttpState>,
    Extension(principal): Extension<Principal>,
    Path((id, path)): Path<(String, String)>,
    query: Result<Query<CanvasQuery>, axum::extract::rejection::QueryRejection>,
) -> Result<Json<Value>, RestError> {
    let Query(query) =
        query.map_err(|error| RestError::new(StatusCode::BAD_REQUEST, error.body_text()))?;
    let view = match query.view.as_deref() {
        None => CanvasView::Summary,
        Some(name) => CanvasView::parse(name).ok_or_else(|| {
            RestError::new(
                StatusCode::BAD_REQUEST,
                format!("unknown view `{name}`: use summary, nodes, edges, refs, or validate"),
            )
        })?,
    };
    let reference = vault_relative(&path)?;
    read_vault(&state, &principal, &id, move |vault, guard| {
        canvas_report(&vault.paths, guard, &reference, view)
            .map(|report| report.to_json())
            .map_err(canvas_error)
    })
    .await
}
