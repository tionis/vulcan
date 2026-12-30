//! The daemon REST API (Roadmap 10.3): request principals and the routes a
//! per-vault API token may reach. See `docs/specs/daemon-rest-api.md`.

use crate::companion::{CompanionError, CompanionErrorKind};
use crate::http::CompanionHttpState;
use crate::routed_reads::{RoutedReadError, RoutedVault};
use axum::extract::{Path, Query, State};
use axum::http::{Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Extension, Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;
use ulid::Ulid;
use vulcan_app::routed::graph::{GraphAnswer, GraphRequest};
use vulcan_app::serve::{
    route_request_with_sessions, ServeHealthState, ServeRequest, ServeRouteOptions, ServeSessions,
};
use vulcan_core::{PermissionGuard, ProfilePermissionGuard};

/// Who a request acts for, resolved from its bearer credential.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Principal {
    /// The companion credential: every route and registered vault.
    Device,
    /// An API token: the REST routes of one registration, or with
    /// `read_only` (a `read` token) only their reads.
    Vault {
        wiki_id: String,
        registration_id: Ulid,
        token_id: Ulid,
        read_only: bool,
    },
    /// A feed token: only the task calendar feed of one registration.
    Feed {
        wiki_id: String,
        registration_id: Ulid,
        token_id: Ulid,
    },
}

impl Principal {
    /// Whether this principal may see the registered wiki `wiki_id`.
    #[must_use]
    pub fn sees_wiki(&self, wiki_id: &str) -> bool {
        match self {
            Self::Device => true,
            Self::Vault { wiki_id: own, .. } | Self::Feed { wiki_id: own, .. } => own == wiki_id,
        }
    }

    /// What the credential is, for `GET /capabilities`, so a client can
    /// refuse a credential broader than it needs.
    #[must_use]
    pub fn credential(&self) -> crate::companion::CredentialCapabilities {
        let (scope, wiki_id) = match self {
            Self::Device => ("device", None),
            Self::Vault {
                wiki_id, read_only, ..
            } => (if *read_only { "read" } else { "vault" }, Some(wiki_id)),
            Self::Feed { wiki_id, .. } => ("feed", Some(wiki_id)),
        };
        crate::companion::CredentialCapabilities {
            scope: scope.to_string(),
            wiki_id: wiki_id.cloned(),
        }
    }

    /// The scope idempotency keys of this principal live in.
    #[must_use]
    pub fn idempotency_scope(&self, companion_credential_id: &str) -> String {
        match self {
            Self::Device => companion_credential_id.to_string(),
            Self::Vault { token_id, .. } | Self::Feed { token_id, .. } => {
                format!("api-token:{token_id}")
            }
        }
    }
}

/// Daemon-wide routes an API token may call.
const VAULT_PRINCIPAL_DAEMON_ROUTES: &[&str] = &[
    "/capabilities",
    "/health",
    "/metrics",
    "/vaults",
    "/openapi.json",
];

/// The first path segment after `/{id}/` of every per-vault REST route.
pub const REST_VAULT_SEGMENTS: &[&str] = &[
    "health",
    "doctor",
    "vectors",
    "search",
    "notes",
    "info",
    "links",
    "backlinks",
    "canvas",
    "graph",
    "query",
    "related",
    "dataview",
    "bases",
    "mdbase",
    "history",
    "diff",
    "git",
    "append",
    "update",
    "move",
    "inbox",
    "scan",
    "refactor",
    "lint",
    "metabind",
    "integrations",
    TASK_FEED_SEGMENT,
    AGENDA_FEED_SEGMENT,
    "calendar",
    "contacts",
];

/// The route segment of the task calendar feed, `GET /{id}/tasks.ics`.
pub const TASK_FEED_SEGMENT: &str = "tasks.ics";

/// The route segment of the agenda feed, `GET /{id}/agenda.ics`: the task
/// feed plus daily-note events, calendar sources, and birthdays.
pub const AGENDA_FEED_SEGMENT: &str = "agenda.ics";

/// The wiki ID of a task calendar feed request, if `method path` is one.
/// Calendar clients cannot send the protocol header or a bearer token, so
/// this route takes its credential from the URL or Basic auth instead.
#[must_use]
pub fn task_feed_wiki<'a>(method: &Method, path: &'a str) -> Option<&'a str> {
    if method != Method::GET {
        return None;
    }
    let (id, route) = path.strip_prefix('/')?.split_once('/')?;
    ((route == TASK_FEED_SEGMENT || route == AGENDA_FEED_SEGMENT) && !id.is_empty()).then_some(id)
}

/// The REST surface this module serves, for `GET /capabilities`.
#[must_use]
pub(crate) fn capabilities() -> crate::companion::RestCapabilities {
    crate::companion::RestCapabilities {
        daemon_routes: [
            "/capabilities",
            "/health",
            "/metrics",
            "/vaults",
            "/openapi.json",
        ]
        .map(str::to_string)
        .to_vec(),
        vault_route_groups: REST_VAULT_SEGMENTS
            .iter()
            .map(|segment| (*segment).to_string())
            .collect(),
        openapi: "/openapi.json".to_string(),
    }
}

/// The integration route endpoints of [`crate::rest_integrations`].
fn integration_routes() -> Router<CompanionHttpState> {
    Router::new()
        .route(
            "/{id}/integrations/routes",
            get(crate::rest_integrations::list),
        )
        .route(
            "/{id}/integrations/routes/{name}",
            get(crate::rest_integrations::status),
        )
        .route(
            "/{id}/integrations/routes/{name}/plan",
            axum::routing::post(crate::rest_integrations::plan),
        )
        .route(
            "/{id}/integrations/routes/{name}/conflicts",
            get(crate::rest_integrations::conflicts),
        )
        .route(
            "/{id}/integrations/routes/{name}/conflicts/{operation}",
            axum::routing::post(crate::rest_integrations::resolve_conflicts),
        )
        .route(
            "/{id}/integrations/routes/{name}/run",
            axum::routing::post(crate::rest_integrations::run)
                .delete(crate::rest_integrations::cancel),
        )
        .route(
            "/{id}/integrations/routes/{name}/webhook",
            axum::routing::post(crate::rest_integrations::webhook),
        )
}

/// The REST read routes, merged into the companion router so they share its
/// transport policy and principal middleware.
pub(crate) fn routes() -> Router<CompanionHttpState> {
    Router::new()
        .route("/health", get(health))
        .route("/metrics", get(metrics))
        .route("/openapi.json", get(openapi))
        .route("/{id}/health", get(vault_health))
        .route("/{id}/doctor", get(doctor))
        .route("/{id}/vectors/models", get(vector_models))
        .route("/{id}/vectors/neighbors", get(vector_neighbors))
        .route(
            "/{id}/vectors/index",
            axum::routing::post(crate::rest_writes::vector_index),
        )
        .route("/{id}/search", get(serve_route))
        .route(
            "/{id}/notes",
            get(serve_route).post(crate::rest_writes::create_note),
        )
        .route("/{id}/query", get(serve_route))
        .route("/{id}/related", get(serve_route))
        .route("/{id}/bases/eval", get(serve_route))
        .route("/{id}/dataview/{route}", get(serve_route))
        .route("/{id}/mdbase/{route}", get(serve_route))
        .route(
            "/{id}/notes/{*path}",
            get(note_get)
                .put(crate::rest_writes::set_note)
                .patch(crate::rest_writes::patch_note)
                .delete(crate::rest_writes::delete_note),
        )
        .route(
            "/{id}/append/{*path}",
            axum::routing::post(crate::rest_writes::append_note),
        )
        .route(
            "/{id}/inbox",
            axum::routing::post(crate::rest_writes::inbox),
        )
        .route(
            "/{id}/move",
            axum::routing::post(crate::rest_writes::move_note),
        )
        .route("/{id}/scan", axum::routing::post(crate::rest_writes::scan))
        .route("/{id}/lint/language", get(crate::rest_lint::language))
        .route(
            "/{id}/lint/apply",
            axum::routing::post(crate::rest_lint::apply),
        )
        .route(
            "/{id}/refactor/relationships/reconcile",
            axum::routing::post(crate::rest_writes::reconcile_relationships),
        )
        .route(
            "/{id}/refactor/link-titles",
            axum::routing::post(crate::rest_writes::link_titles),
        )
        .route(
            "/{id}/update",
            axum::routing::post(crate::rest_writes::update),
        )
        .route(
            "/{id}/metabind/fields/{*path}",
            get(crate::rest_metabind::fields),
        )
        .route(
            "/{id}/metabind/set/{*path}",
            axum::routing::post(crate::rest_metabind::set),
        )
        .route(
            "/{id}/metabind/apply/{*path}",
            axum::routing::post(crate::rest_metabind::apply),
        )
        .route(
            "/{id}/metabind/press/{*path}",
            axum::routing::post(crate::rest_metabind::press),
        )
        .merge(integration_routes())
        .route("/{id}/info/{*path}", get(note_info))
        .route("/{id}/links/{*path}", get(links))
        .route("/{id}/backlinks/{*path}", get(backlinks))
        .route("/{id}/canvas", get(crate::rest_canvas::list))
        .route("/{id}/canvas/{*path}", get(crate::rest_canvas::show))
        .route("/{id}/graph/{report}", get(graph))
        .merge(calendar_routes())
        .route("/{id}/history", get(history))
        .route("/{id}/history/{*path}", get(file_history))
        .route("/{id}/diff", get(diff))
        .route("/{id}/diff/{*path}", get(file_diff))
        .route(
            "/{id}/git/snapshot",
            axum::routing::post(crate::rest_writes::git_snapshot),
        )
}

/// The task and agenda feeds and the calendar and contact source reads.
fn calendar_routes() -> Router<CompanionHttpState> {
    Router::new()
        .route("/{id}/tasks.ics", get(task_feed))
        .route("/{id}/agenda.ics", get(agenda_feed))
        .route("/{id}/calendar/agenda", get(calendar_agenda))
        .route("/{id}/calendar/generations", get(calendar_generations))
        .route("/{id}/contacts/person", get(contact_person))
}

/// A REST failure, in the companion error shape.
pub(crate) struct RestError {
    pub(crate) status: StatusCode,
    pub(crate) error: CompanionError,
}

impl RestError {
    pub(crate) fn new(status: StatusCode, message: impl Into<String>) -> Self {
        let kind = match status {
            StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY => {
                CompanionErrorKind::InvalidRequest
            }
            StatusCode::NOT_FOUND => CompanionErrorKind::NotFound,
            StatusCode::FORBIDDEN | StatusCode::UNAUTHORIZED => {
                CompanionErrorKind::PermissionDenied
            }
            StatusCode::CONFLICT => CompanionErrorKind::Conflict,
            _ => CompanionErrorKind::Internal,
        };
        Self {
            status,
            error: CompanionError::new(kind, message),
        }
    }

    /// A workflow failure: denials are 403, missing notes 404, and anything
    /// else the caller's to correct.
    pub(crate) fn from_message(message: impl Into<String>) -> Self {
        let message = message.into();
        let lower = message.to_ascii_lowercase();
        let status = if lower.contains("denied") || lower.contains("permission profile") {
            StatusCode::FORBIDDEN
        } else if lower.contains("not found") || lower.contains("no note") {
            StatusCode::NOT_FOUND
        } else {
            StatusCode::BAD_REQUEST
        };
        Self::new(status, message)
    }
}

impl From<RoutedReadError> for RestError {
    fn from(error: RoutedReadError) -> Self {
        match error {
            RoutedReadError::Unavailable(reason) => Self::new(
                StatusCode::SERVICE_UNAVAILABLE,
                format!("the vault cannot be served right now: {reason}"),
            ),
            RoutedReadError::Failed(message) => Self::from_message(message),
        }
    }
}

impl IntoResponse for RestError {
    fn into_response(self) -> Response {
        (self.status, Json(self.error)).into_response()
    }
}

/// The served vault `id` names, as `principal` may see it.
pub(crate) fn served_vault(
    state: &CompanionHttpState,
    principal: &Principal,
    id: &str,
) -> Result<Arc<RoutedVault>, RestError> {
    let unknown = || RestError::new(StatusCode::NOT_FOUND, format!("unknown vault `{id}`"));
    if !principal.sees_wiki(id) {
        return Err(unknown());
    }
    if let Some(vault) = state
        .routed_reads
        .as_ref()
        .and_then(|routed| routed.get(id))
    {
        return Ok(vault);
    }
    let registered = state
        .registry
        .poll()
        .is_ok_and(|config| config.vaults.iter().any(|wiki| wiki.id.as_str() == id));
    if registered {
        Err(RestError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            format!(
                "vault `{id}` is not served right now: its index is not running here (a files-only directory, or the daemon is still starting)"
            ),
        ))
    } else {
        Err(unknown())
    }
}

/// Runs `read` on a blocking thread against a served vault, under the
/// registration's permission profile after an index barrier.
pub(crate) async fn read_vault<T, F>(
    state: &CompanionHttpState,
    principal: &Principal,
    id: &str,
    read: F,
) -> Result<Json<Value>, RestError>
where
    T: serde::Serialize,
    F: FnOnce(&RoutedVault, &ProfilePermissionGuard) -> Result<T, RestError> + Send + 'static,
{
    let vault = served_vault(state, principal, id)?;
    let value = tokio::task::spawn_blocking(move || {
        let guard = vault.rest_read_guard()?;
        // As the CLI does before each command: finish an interrupted mdbase
        // write this registration may touch, or leave it for the read to
        // report.
        let _ =
            vulcan_app::mdbase::recover_interrupted_mdbase_write_with_guard(&vault.paths, &guard);
        let value = read(&vault, &guard)?;
        serde_json::to_value(value)
            .map_err(|error| RestError::new(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))
    })
    .await
    .map_err(|error| RestError::new(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))??;
    Ok(Json(value))
}

/// `GET /{id}/tasks.ics`: open `TaskNotes` tasks the registration's profile can
/// read, as `vulcan tasks export-ics` writes them, for calendar subscriptions.
async fn task_feed(
    State(state): State<CompanionHttpState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
    uri: Uri,
) -> Result<Response, RestError> {
    let pairs = query_pairs(&uri);
    let first = |key: &str| pairs.get(key).and_then(|values| values.first()).cloned();
    let request = vulcan_app::tasks::TaskIcsRequest {
        from: first("from"),
        to: first("to"),
        calendar_name: first("name").or_else(|| Some(format!("{id} tasks"))),
    };
    let vault = served_vault(&state, &principal, &id)?;
    let export = tokio::task::spawn_blocking(move || {
        let guard = vault.rest_read_guard()?;
        let _ =
            vulcan_app::mdbase::recover_interrupted_mdbase_write_with_guard(&vault.paths, &guard);
        vulcan_app::tasks::build_task_ics_export_with_guard(&vault.paths, &request, Some(&guard))
            .map_err(|error| RestError::from_message(error.to_string()))
    })
    .await
    .map_err(|error| RestError::new(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))??;
    Ok((
        [
            (
                axum::http::header::CONTENT_TYPE,
                "text/calendar; charset=utf-8",
            ),
            (axum::http::header::CACHE_CONTROL, "no-store"),
        ],
        export.content,
    )
        .into_response())
}

/// `GET /{id}/agenda.ics`: the task feed plus daily-note events, events of
/// the calendar sources, and birthdays, all as the registration's profile
/// may read them (calendar and contact sources need its `sources` scope).
async fn agenda_feed(
    State(state): State<CompanionHttpState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
    uri: Uri,
) -> Result<Response, RestError> {
    let pairs = query_pairs(&uri);
    let first = |key: &str| pairs.get(key).and_then(|values| values.first()).cloned();
    let request = vulcan_app::tasks::TaskIcsRequest {
        from: first("from"),
        to: first("to"),
        calendar_name: first("name").or_else(|| Some(format!("{id} agenda"))),
    };
    let vault = served_vault(&state, &principal, &id)?;
    let export = tokio::task::spawn_blocking(move || {
        let guard = vault.rest_read_guard()?;
        let _ =
            vulcan_app::mdbase::recover_interrupted_mdbase_write_with_guard(&vault.paths, &guard);
        vulcan_app::pim::feed::build_agenda_ics_with_guard(&vault.paths, &request, &guard)
            .map_err(|error| RestError::from_message(error.to_string()))
    })
    .await
    .map_err(|error| RestError::new(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))??;
    Ok((
        [
            (
                axum::http::header::CONTENT_TYPE,
                "text/calendar; charset=utf-8",
            ),
            (axum::http::header::CACHE_CONTROL, "no-store"),
        ],
        export.content,
    )
        .into_response())
}

/// The `[from, to)` window of a calendar request: `from` and `to` as
/// `YYYY-MM-DD` in the vault's reminder timezone, default today plus
/// `days`.
fn calendar_window(
    paths: &vulcan_core::VaultPaths,
    from: Option<String>,
    to: Option<String>,
    days: i64,
) -> Result<(jiff::Timestamp, jiff::Timestamp, jiff::tz::TimeZone), RestError> {
    let config = vulcan_core::load_vault_config(paths).config;
    let zone = vulcan_app::pim::vault_time_zone(&config)
        .map_err(|error| RestError::from_message(error.to_string()))?;
    let bad = |text: &str| {
        RestError::new(
            StatusCode::BAD_REQUEST,
            format!("`{text}` is not a YYYY-MM-DD date"),
        )
    };
    let day = |text: Option<String>,
               default: jiff::civil::Date|
     -> Result<jiff::civil::Date, RestError> {
        text.map_or(Ok(default), |text| text.parse().map_err(|_| bad(&text)))
    };
    let today = jiff::Timestamp::now().to_zoned(zone.clone()).date();
    let start = day(from, today)?;
    let end = day(
        to,
        start
            .checked_add(jiff::Span::new().days(days))
            .unwrap_or(start),
    )?;
    if end <= start || start.until(end).map_or(true, |span| span.get_days() > 366) {
        return Err(RestError::new(
            StatusCode::BAD_REQUEST,
            "`to` must be after `from`, at most 366 days later",
        ));
    }
    let instant = |date: jiff::civil::Date| {
        zone.to_ambiguous_timestamp(date.to_datetime(jiff::civil::Time::midnight()))
            .compatible()
            .map_err(|error| RestError::from_message(error.to_string()))
    };
    Ok((instant(start)?, instant(end)?, zone))
}

/// `GET /{id}/calendar/agenda?from=&to=`: events of the calendar sources the
/// profile may read, as `vulcan calendar agenda` reports them.
async fn calendar_agenda(
    State(state): State<CompanionHttpState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
    uri: Uri,
) -> Result<Json<Value>, RestError> {
    let pairs = query_pairs(&uri);
    let first = |key: &str| pairs.get(key).and_then(|values| values.first()).cloned();
    let (from, to) = (first("from"), first("to"));
    let vault = served_vault(&state, &principal, &id)?;
    let value = tokio::task::spawn_blocking(move || {
        let guard = vault.rest_read_guard()?;
        let (from, to, zone) = calendar_window(&vault.paths, from, to, 7)?;
        let config = vulcan_core::load_vault_config(&vault.paths).config;
        let agenda = vulcan_app::pim::source_agenda(
            &vault.paths,
            &config,
            &guard,
            &[],
            from,
            to,
            &zone,
            vulcan_core::pim::occurrences::DEFAULT_SERIES_LIMIT,
        )
        .map_err(|error| RestError::from_message(error.to_string()))?;
        serde_json::to_value(agenda).map_err(|error| RestError::from_message(error.to_string()))
    })
    .await
    .map_err(|error| RestError::new(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))??;
    Ok(Json(value))
}

/// `GET /{id}/calendar/generations`: the generation and refresh time of every
/// calendar and contact source the profile may read, without their items.
/// Live views poll it and refetch the agenda or person panel when a
/// generation moves, whichever process refreshed the source.
async fn calendar_generations(
    State(state): State<CompanionHttpState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
) -> Result<Json<Value>, RestError> {
    let vault = served_vault(&state, &principal, &id)?;
    let value = tokio::task::spawn_blocking(move || {
        let guard = vault.rest_read_guard()?;
        let config = vulcan_core::load_vault_config(&vault.paths).config;
        let sources = vulcan_app::pim::source_generations(&vault.paths, &config, &guard)
            .map_err(|error| RestError::from_message(error.to_string()))?;
        Ok::<_, RestError>(serde_json::json!({ "sources": sources }))
    })
    .await
    .map_err(|error| RestError::new(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))??;
    Ok(Json(value))
}

/// `GET /{id}/contacts/person?path=&from=&to=`: the contacts matching the
/// note at `path` and their upcoming events, for the companion's person panel.
async fn contact_person(
    State(state): State<CompanionHttpState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
    uri: Uri,
) -> Result<Json<Value>, RestError> {
    let pairs = query_pairs(&uri);
    let first = |key: &str| pairs.get(key).and_then(|values| values.first()).cloned();
    let path = vault_relative(&first("path").unwrap_or_default())?;
    let (from, to) = (first("from"), first("to"));
    let vault = served_vault(&state, &principal, &id)?;
    let value = tokio::task::spawn_blocking(move || {
        let guard = vault.rest_read_guard()?;
        let (from, to, zone) = calendar_window(&vault.paths, from, to, 30)?;
        let config = vulcan_core::load_vault_config(&vault.paths).config;
        let panel = vulcan_app::pim::person::person_panel(
            &vault.paths,
            &config,
            &guard,
            &path,
            from,
            to,
            &zone,
        )
        .map_err(|error| RestError::from_message(error.to_string()))?;
        serde_json::to_value(panel).map_err(|error| RestError::from_message(error.to_string()))
    })
    .await
    .map_err(|error| RestError::new(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))??;
    Ok(Json(value))
}

/// Vault-relative paths only: no absolute paths or parent components.
pub(crate) fn vault_relative(path: &str) -> Result<String, RestError> {
    let candidate = std::path::Path::new(path);
    if path.is_empty()
        || candidate.is_absolute()
        || path.starts_with('/')
        || path.contains('\\')
        || candidate
            .components()
            .any(|part| !matches!(part, std::path::Component::Normal(_)))
    {
        return Err(RestError::new(
            StatusCode::BAD_REQUEST,
            format!("`{path}` is not a vault-relative path"),
        ));
    }
    Ok(path.to_string())
}

fn query_pairs(uri: &Uri) -> HashMap<String, Vec<String>> {
    let mut pairs = HashMap::<String, Vec<String>>::new();
    if let Some(query) = uri.query() {
        for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
            pairs
                .entry(key.into_owned())
                .or_default()
                .push(value.into_owned());
        }
    }
    pairs
}

/// The routes `vulcan serve` already answers, mounted per vault: the path
/// after `/{id}` is the serve route, and its `result` is the response.
async fn serve_route(
    State(state): State<CompanionHttpState>,
    Extension(principal): Extension<Principal>,
    Path(params): Path<HashMap<String, String>>,
    uri: Uri,
) -> Result<Json<Value>, RestError> {
    let id = params.get("id").cloned().unwrap_or_default();
    let path = uri
        .path()
        .strip_prefix(&format!("/{id}"))
        .unwrap_or_default()
        .to_string();
    let query = query_pairs(&uri);
    read_vault(&state, &principal, &id, move |vault, _guard| {
        let options = ServeRouteOptions {
            permissions: Some(
                vault
                    .permissions_profile
                    .clone()
                    .unwrap_or_else(|| "unrestricted".to_string()),
            ),
            watch_enabled: false,
        };
        let response = route_request_with_sessions(
            &vault.paths,
            &options,
            &ServeHealthState::default(),
            &ServeRequest {
                method: "GET".to_string(),
                path,
                query,
            },
            ServeSessions {
                mdbase: None,
                mdbase_changes: None,
                notes: Some(vault.session()),
            },
        );
        if response.status < 400 {
            return Ok(response
                .body
                .get("result")
                .cloned()
                .unwrap_or(response.body));
        }
        let message = response
            .body
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("request failed")
            .to_string();
        Err(RestError::new(
            StatusCode::from_u16(response.status).unwrap_or(StatusCode::BAD_REQUEST),
            message,
        ))
    })
    .await
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct NoteGetQuery {
    mode: Option<String>,
    section_id: Option<String>,
    heading: Option<String>,
    block_ref: Option<String>,
    lines: Option<String>,
    #[serde(rename = "match")]
    match_pattern: Option<String>,
    #[serde(default)]
    context: usize,
    #[serde(default)]
    no_frontmatter: bool,
    #[serde(default)]
    raw: bool,
    #[serde(default)]
    evaluate: bool,
    dataview_js: Option<String>,
}

/// `GET /{id}/notes/{path}`: one note, as `vulcan note get` reads it.
async fn note_get(
    State(state): State<CompanionHttpState>,
    Extension(principal): Extension<Principal>,
    Path((id, path)): Path<(String, String)>,
    query: Result<Query<NoteGetQuery>, axum::extract::rejection::QueryRejection>,
) -> Result<Json<Value>, RestError> {
    let Query(query) =
        query.map_err(|error| RestError::new(StatusCode::BAD_REQUEST, error.body_text()))?;
    let note = vault_relative(&path)?;
    read_vault(&state, &principal, &id, move |vault, guard| {
        vulcan_app::mcp_read_tools::note_get_cached(
            &vault.paths,
            guard,
            &vulcan_app::mcp_protocol::McpNoteGetArgs {
                note,
                mode: query.mode,
                section_id: query.section_id,
                heading: query.heading,
                block_ref: query.block_ref,
                lines: query.lines,
                match_pattern: query.match_pattern,
                context: query.context,
                no_frontmatter: query.no_frontmatter,
                raw: query.raw,
                evaluate: query.evaluate,
                dataview_js: query.dataview_js,
            },
            vault.js_universe(guard),
            Some(vault.render_cache()),
        )
        .map_err(mcp_error)
    })
    .await
}

/// `GET /{id}/info/{path}`: a note's metadata, as `vulcan note info` reports.
async fn note_info(
    State(state): State<CompanionHttpState>,
    Extension(principal): Extension<Principal>,
    Path((id, path)): Path<(String, String)>,
) -> Result<Json<Value>, RestError> {
    let note = vault_relative(&path)?;
    read_vault(&state, &principal, &id, move |vault, guard| {
        vulcan_app::mcp_read_tools::note_info(
            &vault.paths,
            guard,
            &vulcan_app::mcp_protocol::McpNoteInfoArgs { note },
        )
        .map_err(mcp_error)
    })
    .await
}

/// A shared workflow's failure: invalid parameters are 400, anything else is
/// classified by its message.
fn mcp_error(error: vulcan_app::mcp_protocol::McpMethodError) -> RestError {
    use vulcan_app::mcp_protocol::McpMethodError;
    match error {
        McpMethodError::JsonRpc {
            code: -32602,
            message,
            ..
        } => RestError::new(StatusCode::BAD_REQUEST, message),
        McpMethodError::JsonRpc { message, .. } | McpMethodError::Tool { message, .. } => {
            RestError::from_message(message)
        }
    }
}

/// The read filter `guard` imposes, if it restricts anything.
fn restricting_filter(guard: &ProfilePermissionGuard) -> Option<vulcan_core::PermissionFilter> {
    let filter = guard.read_filter();
    (!filter.path_permission().is_unrestricted()).then_some(filter)
}

/// `GET /{id}/links/{path}`: outgoing links, as `vulcan links` reports.
async fn links(
    State(state): State<CompanionHttpState>,
    Extension(principal): Extension<Principal>,
    Path((id, path)): Path<(String, String)>,
) -> Result<Json<Value>, RestError> {
    let note = vault_relative(&path)?;
    read_vault(&state, &principal, &id, move |vault, guard| {
        vulcan_core::query_links_with_filter(
            &vault.paths,
            &note,
            restricting_filter(guard).as_ref(),
        )
        .map_err(|error| RestError::from_message(error.to_string()))
    })
    .await
}

/// `GET /{id}/backlinks/{path}`: incoming links, as `vulcan backlinks` reports.
async fn backlinks(
    State(state): State<CompanionHttpState>,
    Extension(principal): Extension<Principal>,
    Path((id, path)): Path<(String, String)>,
) -> Result<Json<Value>, RestError> {
    let note = vault_relative(&path)?;
    read_vault(&state, &principal, &id, move |vault, guard| {
        vulcan_core::query_backlinks_with_filter(
            &vault.paths,
            &note,
            restricting_filter(guard).as_ref(),
        )
        .map_err(|error| RestError::from_message(error.to_string()))
    })
    .await
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct GraphPathQuery {
    from: Option<String>,
    to: Option<String>,
    // `graph/bindings` filters.
    route: Option<String>,
    note: Option<String>,
    edge: Option<String>,
    origin: Option<String>,
    issue: Option<String>,
    #[serde(default)]
    issues: bool,
    // `graph/relationships` filters, besides `note` and `origin`.
    #[serde(rename = "type")]
    relationship: Option<String>,
    target: Option<String>,
    group_by: Option<String>,
}

const RELATIONSHIP_GRAPH_ABOUT: &str =
    "Typed relationships between notes (the `[relationships]` registry)";

/// The query parameters `graph/relationships` takes, for the API document.
fn relationship_graph_parameters() -> Vec<Value> {
    vec![
        json!({"name": "type", "in": "query", "required": false, "schema": {"type": "string"}}),
        json!({"name": "note", "in": "query", "required": false, "schema": {"type": "string"}}),
        json!({"name": "target", "in": "query", "required": false, "schema": {"type": "string"}}),
        json!({"name": "origin", "in": "query", "required": false, "schema": {"type": "string", "enum": ["alias", "frontmatter"]}}),
        json!({"name": "group_by", "in": "query", "required": false, "schema": {"type": "string", "enum": ["type", "source", "target"]}}),
    ]
}

/// The `graph/relationships` query, or why it is not one.
fn relationship_graph_query(
    query: GraphPathQuery,
) -> Result<vulcan_app::relationships::RelationshipGraphQuery, RestError> {
    use vulcan_app::relationships::RelationshipGroupBy;
    use vulcan_core::relationships::RelationshipOrigin;
    let bad = |what: &str, value: &str| {
        RestError::new(StatusCode::BAD_REQUEST, format!("unknown {what} `{value}`"))
    };
    Ok(vulcan_app::relationships::RelationshipGraphQuery {
        relationship: query.relationship,
        note: query.note.as_deref().map(vault_relative).transpose()?,
        target: query.target.as_deref().map(vault_relative).transpose()?,
        origin: query
            .origin
            .map(|value| RelationshipOrigin::parse(&value).ok_or_else(|| bad("origin", &value)))
            .transpose()?,
        group_by: query
            .group_by
            .map(|value| RelationshipGroupBy::parse(&value).ok_or_else(|| bad("grouping", &value)))
            .transpose()?,
    })
}

const BINDING_GRAPH_ABOUT: &str =
    "Typed edges between notes and remote objects (bindings and route state)";

/// The query parameters `graph/bindings` takes, for the API document.
fn binding_graph_parameters() -> Vec<Value> {
    vec![
        json!({"name": "route", "in": "query", "required": false, "schema": {"type": "string"}}),
        json!({"name": "note", "in": "query", "required": false, "schema": {"type": "string"}}),
        json!({"name": "edge", "in": "query", "required": false, "schema": {"type": "string", "enum": ["published_to", "imported_from", "mirrors", "references", "proxies"]}}),
        json!({"name": "origin", "in": "query", "required": false, "schema": {"type": "string", "enum": ["frontmatter", "property", "route_state"]}}),
        json!({"name": "issue", "in": "query", "required": false, "schema": {"type": "string"}}),
        json!({"name": "issues", "in": "query", "required": false, "schema": {"type": "boolean"}}),
    ]
}

/// The `graph/bindings` query, or why it is not one.
fn binding_graph_query(
    query: GraphPathQuery,
) -> Result<vulcan_app::binding_graph::BindingGraphQuery, RestError> {
    use vulcan_core::binding_graph::{BindingEdgeKind, BindingOrigin};
    use vulcan_core::bindings::BindingIssue;
    let bad = |what: &str, value: &str| {
        RestError::new(StatusCode::BAD_REQUEST, format!("unknown {what} `{value}`"))
    };
    Ok(vulcan_app::binding_graph::BindingGraphQuery {
        note: query.note,
        route: query.route,
        edge: query
            .edge
            .map(|value| BindingEdgeKind::parse(&value).ok_or_else(|| bad("edge", &value)))
            .transpose()?,
        origin: query
            .origin
            .map(|value| {
                [
                    BindingOrigin::Frontmatter,
                    BindingOrigin::Property,
                    BindingOrigin::RouteState,
                ]
                .into_iter()
                .find(|origin| origin.as_str() == value)
                .ok_or_else(|| bad("origin", &value))
            })
            .transpose()?,
        issue: query
            .issue
            .map(|value| BindingIssue::parse(&value).ok_or_else(|| bad("issue", &value)))
            .transpose()?,
        issues_only: query.issues,
    })
}

/// `GET /{id}/graph/{stats|hubs|path}` from the vault's retained graph;
/// `dead-ends`, `components` and `bindings` from the cache and, for
/// bindings, the routes' state (built for the request, never stored).
async fn graph(
    State(state): State<CompanionHttpState>,
    Extension(principal): Extension<Principal>,
    Path((id, report)): Path<(String, String)>,
    query: Result<Query<GraphPathQuery>, axum::extract::rejection::QueryRejection>,
) -> Result<Json<Value>, RestError> {
    let Query(query) =
        query.map_err(|error| RestError::new(StatusCode::BAD_REQUEST, error.body_text()))?;
    let request = match report.as_str() {
        "stats" => GraphRequest::Stats,
        "hubs" => GraphRequest::Hubs,
        "path" => match (query.from, query.to) {
            (Some(from), Some(to)) => GraphRequest::Path { from, to },
            _ => {
                return Err(RestError::new(
                    StatusCode::BAD_REQUEST,
                    "graph path needs `from` and `to`",
                ))
            }
        },
        "bindings" => {
            let query = binding_graph_query(query)?;
            return read_vault(&state, &principal, &id, move |vault, guard| {
                let config = vulcan_core::load_vault_config(&vault.paths).config;
                let projection =
                    vulcan_app::binding_graph::build_binding_projection(&vault.paths, &config)
                        .map_err(|error| RestError::from_message(error.to_string()))?;
                Ok(json!(vulcan_app::binding_graph::select_binding_edges(
                    projection,
                    restricting_filter(guard).as_ref(),
                    &query,
                )))
            })
            .await;
        }
        "relationships" => {
            let query = relationship_graph_query(query)?;
            return read_vault(&state, &principal, &id, move |vault, guard| {
                let config = vulcan_core::load_vault_config(&vault.paths).config;
                vulcan_app::relationships::relationship_graph_report(
                    &vault.paths,
                    &config,
                    restricting_filter(guard).as_ref(),
                    &query,
                )
                .map_err(|error| RestError::from_message(error.to_string()))
            })
            .await;
        }
        "dead-ends" | "components" => {
            let dead_ends = report == "dead-ends";
            return read_vault(&state, &principal, &id, move |vault, guard| {
                let filter = restricting_filter(guard);
                if dead_ends {
                    vulcan_core::query_graph_dead_ends_with_filter(&vault.paths, filter.as_ref())
                        .map(|report| json!(report))
                } else {
                    vulcan_core::query_graph_components_with_filter(&vault.paths, filter.as_ref())
                        .map(|report| json!(report))
                }
                .map_err(|error| RestError::from_message(error.to_string()))
            })
            .await;
        }
        other => {
            return Err(RestError::new(
                StatusCode::NOT_FOUND,
                format!("unknown graph report `{other}`"),
            ))
        }
    };
    read_vault(&state, &principal, &id, move |vault, guard| {
        let answer = vault
            .graph()
            .run(
                vault.session(),
                &vault.paths,
                &request,
                restricting_filter(guard).as_ref(),
            )
            .map_err(|error| RestError::from_message(error.to_string()))?;
        Ok(match answer {
            GraphAnswer::Stats(report) => json!(report),
            GraphAnswer::Hubs(report) => json!(report),
            GraphAnswer::Path(report) => json!(report),
        })
    })
    .await
}

/// History and diffs work on any registered vault with Git, indexed or not:
/// they read Git, not the cache.
const MAX_HISTORY_LIMIT: usize = 500;

/// Runs `read` on a blocking thread for a registered vault under its
/// registration's profile, after checking that the profile allows Git.
async fn read_git<F>(
    state: &CompanionHttpState,
    principal: &Principal,
    id: &str,
    read: F,
) -> Result<Json<Value>, RestError>
where
    F: FnOnce(&vulcan_core::VaultPaths, &ProfilePermissionGuard) -> Result<Value, RestError>
        + Send
        + 'static,
{
    if !principal.sees_wiki(id) {
        return Err(RestError::new(
            StatusCode::NOT_FOUND,
            format!("unknown vault `{id}`"),
        ));
    }
    let registry = Arc::clone(&state.registry);
    let id = id.to_string();
    tokio::task::spawn_blocking(move || {
        let config = registry.poll().map_err(|error| {
            RestError::new(StatusCode::INTERNAL_SERVER_ERROR, error.to_string())
        })?;
        let wiki = config
            .vaults
            .into_iter()
            .find(|wiki| wiki.id.as_str() == id)
            .ok_or_else(|| {
                RestError::new(StatusCode::NOT_FOUND, format!("unknown vault `{id}`"))
            })?;
        let paths = vulcan_core::VaultPaths::new(&wiki.path);
        let profile = vulcan_core::resolve_device_permission_profile(
            &paths,
            Some(
                wiki.permissions_profile
                    .as_deref()
                    .unwrap_or("unrestricted"),
            ),
        )
        .map_err(|error| RestError::from_message(error.to_string()))?;
        let guard = ProfilePermissionGuard::new(&paths, profile);
        guard
            .check_git()
            .map_err(|error| RestError::new(StatusCode::FORBIDDEN, error.to_string()))?;
        read(&paths, &guard).map(Json)
    })
    .await
    .map_err(|error| RestError::new(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))?
}

/// Whole-vault history and diffs name every changed file, so they need a
/// profile that reads every note.
fn require_unrestricted_read(guard: &ProfilePermissionGuard) -> Result<(), RestError> {
    if guard.read_filter().path_permission().is_unrestricted() {
        Ok(())
    } else {
        Err(RestError::new(
            StatusCode::FORBIDDEN,
            "whole-vault history and diffs need a permission profile that reads every note; ask for one file instead",
        ))
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DoctorQuery {
    group_by: Option<vulcan_core::DoctorLinkGroupBy>,
    /// Comma-separated link codes, as repeated `--code` flags.
    code: Option<String>,
    path: Option<String>,
    target: Option<String>,
}

/// `GET /{id}/doctor`: the vault's diagnostics, as `vulcan doctor` reports
/// them; it never repairs anything. `group_by`, `code`, `path`, and
/// `target` filter and group link issues as the CLI flags do. The report
/// names every note it flags, so it needs a profile that reads every note
/// without a policy hook.
async fn doctor(
    State(state): State<CompanionHttpState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
    query: Result<Query<DoctorQuery>, axum::extract::rejection::QueryRejection>,
) -> Result<Json<Value>, RestError> {
    let Query(query) =
        query.map_err(|error| RestError::new(StatusCode::BAD_REQUEST, error.body_text()))?;
    let filter = vulcan_core::DoctorFilter {
        codes: query
            .code
            .iter()
            .flat_map(|codes| codes.split(','))
            .map(str::trim)
            .filter(|code| !code.is_empty())
            .map(str::to_string)
            .collect(),
        path: query.path,
        target: query.target,
    };
    let unknown = filter.unknown_codes();
    if !unknown.is_empty() {
        return Err(RestError::new(
            StatusCode::BAD_REQUEST,
            format!(
                "unknown link code {}; known codes: {}",
                unknown.join(", "),
                vulcan_core::DOCTOR_LINK_CODES.join(", ")
            ),
        ));
    }
    let group_by = query.group_by;
    read_vault(&state, &principal, &id, move |vault, guard| {
        if !guard.read_filter().path_permission().is_unrestricted() || guard.has_policy_hook() {
            return Err(RestError::new(
                StatusCode::FORBIDDEN,
                "the vault's diagnostics name every note they flag, so they need a permission profile that reads every note",
            ));
        }
        let sources = vulcan_app::pim::doctor::vault_source_doctor_issues(&vault.paths, guard)
            .map_err(|error| RestError::from_message(error.to_string()))?;
        let collab = vulcan_app::collab::doctor::collab_doctor_issues(&vault.paths)
            .map_err(|error| RestError::from_message(error.to_string()))?;
        let report = vulcan_app::browse::doctor_vault(&vault.paths)
            .map_err(|error| RestError::from_message(error.to_string()))?
            .with_source_issues(sources)
            .with_collab_issues(collab)
            .filtered(&filter);
        Ok(match group_by {
            Some(group_by) => report.with_link_groups(group_by),
            None => report,
        })
    })
    .await
}

/// `GET /{id}/vectors/models`: the embedding models the vault's vector
/// index holds, as `vulcan vectors models` lists them.
async fn vector_models(
    State(state): State<CompanionHttpState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
) -> Result<Json<Value>, RestError> {
    #[cfg(feature = "vectors")]
    {
        read_vault(&state, &principal, &id, move |vault, _guard| {
            vulcan_core::list_vector_models(&vault.paths)
                .map_err(|error| RestError::from_message(error.to_string()))
        })
        .await
    }
    #[cfg(not(feature = "vectors"))]
    {
        let _ = (state, principal, id);
        Err(vectors_unavailable())
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(not(feature = "vectors"), allow(dead_code))]
struct VectorNeighborsParameters {
    q: Option<String>,
    note: Option<String>,
    limit: Option<usize>,
    provider: Option<String>,
}

/// The most neighbors one request returns.
const MAX_VECTOR_NEIGHBORS: usize = 200;

/// `GET /{id}/vectors/neighbors?q=...` or `?note=...`: the nearest chunks,
/// as `vulcan vectors neighbors` finds them. Either form embeds text with
/// the vault's embedding provider, a network call made from the daemon with
/// this device's provider configuration and credentials, so the profile must
/// allow the provider's endpoint; results are filtered by the profile.
async fn vector_neighbors(
    State(state): State<CompanionHttpState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
    query: Result<Query<VectorNeighborsParameters>, axum::extract::rejection::QueryRejection>,
) -> Result<Json<Value>, RestError> {
    let Query(parameters) =
        query.map_err(|error| RestError::new(StatusCode::BAD_REQUEST, error.body_text()))?;
    if parameters.q.is_some() == parameters.note.is_some() {
        return Err(RestError::new(
            StatusCode::BAD_REQUEST,
            "give exactly one of `q` (text) or `note`",
        ));
    }
    #[cfg(feature = "vectors")]
    {
        read_vault(&state, &principal, &id, move |vault, guard| {
            let endpoint =
                vulcan_core::embedding_endpoint(&vault.paths, parameters.provider.as_deref())
                    .map_err(|error| RestError::from_message(error.to_string()))?;
            guard
                .check_network(&endpoint)
                .map_err(|error| RestError::new(StatusCode::FORBIDDEN, error.to_string()))?;
            let filter = restricting_filter(guard);
            vulcan_core::query_vector_neighbors_with_filter(
                &vault.paths,
                &vulcan_core::VectorNeighborsQuery {
                    provider: parameters.provider,
                    text: parameters.q,
                    note: parameters.note,
                    limit: parameters
                        .limit
                        .unwrap_or(10)
                        .clamp(1, MAX_VECTOR_NEIGHBORS),
                },
                filter.as_ref(),
            )
            .map_err(|error| RestError::from_message(error.to_string()))
        })
        .await
    }
    #[cfg(not(feature = "vectors"))]
    {
        let _ = (state, principal, id);
        Err(vectors_unavailable())
    }
}

#[cfg(not(feature = "vectors"))]
pub(crate) fn vectors_unavailable() -> RestError {
    RestError::new(
        StatusCode::NOT_IMPLEMENTED,
        "this daemon was built without the `vectors` feature",
    )
}

fn require_readable(guard: &ProfilePermissionGuard, path: &str) -> Result<(), RestError> {
    guard
        .check_read_path(path)
        .map_err(|error| RestError::new(StatusCode::FORBIDDEN, error.to_string()))
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct HistoryQuery {
    limit: Option<usize>,
    /// For one file: return its content at this commit instead of its log.
    at: Option<String>,
}

fn history_limit(limit: Option<usize>) -> usize {
    limit.unwrap_or(20).clamp(1, MAX_HISTORY_LIMIT)
}

/// `GET /{id}/history`: recent commits, as `vulcan git log` lists them.
async fn history(
    State(state): State<CompanionHttpState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
    query: Result<Query<HistoryQuery>, axum::extract::rejection::QueryRejection>,
) -> Result<Json<Value>, RestError> {
    let Query(query) =
        query.map_err(|error| RestError::new(StatusCode::BAD_REQUEST, error.body_text()))?;
    if query.at.is_some() {
        return Err(RestError::new(
            StatusCode::BAD_REQUEST,
            "`at` names a commit of one file: use /{id}/history/{path}?at=<commit>",
        ));
    }
    let limit = history_limit(query.limit);
    read_git(&state, &principal, &id, move |paths, guard| {
        require_unrestricted_read(guard)?;
        let entries = vulcan_core::git_recent_log(paths.vault_root(), limit)
            .map_err(|error| RestError::from_message(error.to_string()))?;
        Ok(json!({ "limit": limit, "entries": entries }))
    })
    .await
}

/// `GET /{id}/history/{path}`: one file's commits, or with `at`, its content
/// at that commit.
async fn file_history(
    State(state): State<CompanionHttpState>,
    Extension(principal): Extension<Principal>,
    Path((id, path)): Path<(String, String)>,
    query: Result<Query<HistoryQuery>, axum::extract::rejection::QueryRejection>,
) -> Result<Json<Value>, RestError> {
    let Query(query) =
        query.map_err(|error| RestError::new(StatusCode::BAD_REQUEST, error.body_text()))?;
    let path = vault_relative(&path)?;
    let limit = history_limit(query.limit);
    read_git(&state, &principal, &id, move |paths, guard| {
        require_readable(guard, &path)?;
        if let Some(revision) = query.at {
            let content = vulcan_core::git_show_file_at(paths.vault_root(), &path, &revision)
                .map_err(|error| RestError::from_message(error.to_string()))?;
            return Ok(json!({ "path": path, "revision": revision, "content": content }));
        }
        let entries = vulcan_core::git_log(paths.vault_root(), &path, limit)
            .map_err(|error| RestError::from_message(error.to_string()))?;
        Ok(json!({ "path": path, "limit": limit, "entries": entries }))
    })
    .await
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct DiffQuery {
    path: Option<String>,
}

/// `GET /{id}/diff`: uncommitted changes, as `vulcan git diff` shows them.
async fn diff(
    State(state): State<CompanionHttpState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
    query: Result<Query<DiffQuery>, axum::extract::rejection::QueryRejection>,
) -> Result<Json<Value>, RestError> {
    let Query(query) =
        query.map_err(|error| RestError::new(StatusCode::BAD_REQUEST, error.body_text()))?;
    let path = query.path.as_deref().map(vault_relative).transpose()?;
    read_git(&state, &principal, &id, move |paths, guard| {
        match &path {
            Some(path) => require_readable(guard, path)?,
            None => require_unrestricted_read(guard)?,
        }
        let diff = vulcan_core::git_diff(paths.vault_root(), path.as_deref())
            .map_err(|error| RestError::from_message(error.to_string()))?;
        Ok(json!({ "path": path, "diff": diff }))
    })
    .await
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RevisionRangeQuery {
    from: Option<String>,
    to: Option<String>,
}

/// `GET /{id}/diff/{path}?from=<commit>&to=<commit>`: one file between two
/// commits, or from `from` to the working tree when `to` is absent.
async fn file_diff(
    State(state): State<CompanionHttpState>,
    Extension(principal): Extension<Principal>,
    Path((id, path)): Path<(String, String)>,
    query: Result<Query<RevisionRangeQuery>, axum::extract::rejection::QueryRejection>,
) -> Result<Json<Value>, RestError> {
    let Query(query) =
        query.map_err(|error| RestError::new(StatusCode::BAD_REQUEST, error.body_text()))?;
    let path = vault_relative(&path)?;
    let Some(from) = query.from else {
        return Err(RestError::new(
            StatusCode::BAD_REQUEST,
            "a file diff needs `from` (and optionally `to`) commits; use /{id}/diff?path= for uncommitted changes",
        ));
    };
    let to = query.to;
    read_git(&state, &principal, &id, move |paths, guard| {
        require_readable(guard, &path)?;
        let diff = vulcan_core::git_diff_revisions(paths.vault_root(), &path, &from, to.as_deref())
            .map_err(|error| RestError::from_message(error.to_string()))?;
        Ok(json!({ "path": path, "from": from, "to": to, "diff": diff }))
    })
    .await
}

/// `GET /health`: whether the daemon serves each vault the principal sees,
/// and this device's notification outbox (`notify`): only the device's own
/// credential sees channel failure messages.
async fn health(
    State(state): State<CompanionHttpState>,
    Extension(principal): Extension<Principal>,
) -> Result<Json<Value>, RestError> {
    let report = daemon_health(&state, &principal).await?;
    let healthy = report
        .vaults
        .iter()
        .all(|vault| vault["healthy"].as_bool().unwrap_or(false));
    let notify = report.notify.map(|notify| {
        if principal == Principal::Device {
            notify
        } else {
            notify.without_messages()
        }
    });
    Ok(Json(json!({
        "ok": true,
        "healthy": healthy,
        "protocol_version": crate::companion::COMPANION_PROTOCOL_VERSION,
        "vaults": report.vaults,
        "notify": notify,
    })))
}

/// What `/health` and `/metrics` report.
struct DaemonHealth {
    vaults: Vec<Value>,
    notify: Option<vulcan_app::notify::health::OutboxHealth>,
}

async fn daemon_health(
    state: &CompanionHttpState,
    principal: &Principal,
) -> Result<DaemonHealth, RestError> {
    let registry = Arc::clone(&state.registry);
    let routed = state.routed_reads.clone();
    let watcher_health = state.watcher_health.clone();
    let notify_root = state.notify_state_root.clone();
    let principal = principal.clone();
    tokio::task::spawn_blocking(move || {
        let vaults = registry.poll().map(|config| {
            config
                .vaults
                .into_iter()
                .filter(|wiki| principal.sees_wiki(wiki.id.as_str()))
                .map(|wiki| {
                    vault_health_report(wiki.id.as_str(), routed.as_ref(), watcher_health.as_ref())
                })
                .collect::<Vec<_>>()
        });
        let notify = notify_root
            .map(|root| {
                vulcan_app::notify::health::outbox_health(
                    &root,
                    vulcan_core::current_utc_timestamp_ms(),
                )
            })
            .transpose();
        vaults
            .map_err(|error| error.to_string())
            .and_then(|vaults| {
                notify
                    .map(|notify| DaemonHealth { vaults, notify })
                    .map_err(|error| error.to_string())
            })
    })
    .await
    .map_err(|error| RestError::new(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))?
    .map_err(|error| RestError::new(StatusCode::INTERNAL_SERVER_ERROR, error))
}

/// `GET /metrics`: `/health` as Prometheus text-format gauges, for a
/// scraper on this device (the REST listener is loopback only).
async fn metrics(
    State(state): State<CompanionHttpState>,
    Extension(principal): Extension<Principal>,
) -> Result<axum::response::Response, RestError> {
    use vulcan_app::notify::health::{gauge, label_value};
    let report = daemon_health(&state, &principal).await?;
    let mut text = String::new();
    gauge(
        &mut text,
        "vulcan_daemon_up",
        "The daemon answers; absent or unscrapable when it is down.",
        &[(String::new(), "1".to_string())],
    );
    gauge(
        &mut text,
        "vulcan_daemon_vault_healthy",
        "Whether the daemon serves the vault with a healthy cache and watcher.",
        &report
            .vaults
            .iter()
            .map(|vault| {
                (
                    format!(
                        "{{vault=\"{}\"}}",
                        label_value(vault["id"].as_str().unwrap_or_default())
                    ),
                    u8::from(vault["healthy"].as_bool().unwrap_or(false)).to_string(),
                )
            })
            .collect::<Vec<_>>(),
    );
    if let Some(notify) = &report.notify {
        notify.write_metrics(&mut text);
    }
    Ok((
        [(
            axum::http::header::CONTENT_TYPE,
            "text/plain; version=0.0.4; charset=utf-8",
        )],
        text,
    )
        .into_response())
}

/// One vault's health: whether the daemon serves it, its cache state and
/// last scan error, and each observer and consumer with its last exit.
fn vault_health_report(
    id: &str,
    routed: Option<&crate::routed_reads::RoutedReadRegistry>,
    watcher_health: Option<&crate::watcher_health::WatcherHealthRegistry>,
) -> Value {
    let served = routed.and_then(|routed| routed.get(id));
    let watcher = watcher_health.and_then(|health| health.get(id));
    let cache = served.as_ref().map(|vault| vault.tracker.status());
    let cache_ok = cache.as_ref().is_none_or(|cache| {
        cache.error.is_none()
            && !matches!(cache.state, crate::scan_runtime::CacheFreshnessState::Error)
    });
    json!({
        "id": id,
        "served": served.is_some(),
        "healthy": cache_ok && watcher.as_ref().is_some_and(crate::watcher_health::VaultWatcherHealth::healthy),
        "cache": cache,
        "watcher": watcher,
    })
}

/// `GET /{id}/health`: one vault's watcher and cache health.
async fn vault_health(
    State(state): State<CompanionHttpState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
) -> Result<Json<Value>, RestError> {
    if !principal.sees_wiki(&id) {
        return Err(RestError::new(
            StatusCode::NOT_FOUND,
            format!("unknown vault `{id}`"),
        ));
    }
    let registered = state
        .registry
        .poll()
        .map(|config| config.vaults.iter().any(|wiki| wiki.id.as_str() == id))
        .map_err(|error| RestError::new(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))?;
    if !registered {
        return Err(RestError::new(
            StatusCode::NOT_FOUND,
            format!("unknown vault `{id}`"),
        ));
    }
    Ok(Json(vault_health_report(
        &id,
        state.routed_reads.as_ref(),
        state.watcher_health.as_ref(),
    )))
}

/// The mounted `vulcan serve` routes, documented from their own query
/// schemas.
fn serve_route_documents(id_parameter: &Value) -> serde_json::Map<String, Value> {
    let mut paths = serde_json::Map::new();
    for capability in vulcan_app::serve::serve_route_capabilities() {
        if matches!(capability.path, "/" | "/health" | "/graph/stats") {
            continue;
        }
        let mut parameters = vec![id_parameter.clone()];
        let required = capability.query_schema["required"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        if let Some(properties) = capability.query_schema["properties"].as_object() {
            for (name, schema) in properties {
                parameters.push(json!({
                    "name": name, "in": "query",
                    "required": required.iter().any(|value| value == name),
                    "schema": schema,
                }));
            }
        }
        let mut ok = json!({ "description": "The CLI's JSON report" });
        if capability.path == "/search" {
            ok["content"] = json!({ "application/json": { "schema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string" },
                    "hits": {
                        "type": "array",
                        "items": vulcan_app::mcp_schemas::search_hit_output_schema(),
                    },
                },
            } } });
        }
        paths.insert(
            format!("/{{id}}{}", capability.path),
            json!({ "get": {
                "parameters": parameters,
                "responses": { "200": ok }
            }}),
        );
    }
    paths
}

/// The routes this module adds beside the mounted serve routes, with their
/// summaries and parameters other than `id`.
fn native_route_documents(path_parameter: &Value) -> Vec<(&'static str, &'static str, Vec<Value>)> {
    vec![
        (
            "/{id}/lint/language",
            "Language diagnostics for the selected notes from the vault's checker, as `vulcan lint language` reports them; sends note text to `language_check.endpoint`, so the profile must allow it",
            crate::rest_lint::lint_language_parameters(),
        ),
        (
            "/{id}/notes/{path}",
            "One note, as `vulcan note get` reads it",
            vec![path_parameter.clone()],
        ),
        (
            "/{id}/info/{path}",
            "A note's metadata, as `vulcan note info` reports it",
            vec![path_parameter.clone()],
        ),
        (
            "/{id}/metabind/fields/{path}",
            "A note's Meta Bind fields with their bound values and allowed values, as `vulcan metabind list` reports them",
            vec![path_parameter.clone()],
        ),
        (
            "/{id}/links/{path}",
            "Outgoing links of a note",
            vec![path_parameter.clone()],
        ),
        (
            "/{id}/backlinks/{path}",
            "Incoming links of a note",
            vec![path_parameter.clone()],
        ),
        (
            "/{id}/vectors/models",
            "Embedding models in the vector index, as `vulcan vectors models` lists them",
            vec![],
        ),
        (
            "/{id}/vectors/neighbors",
            "Nearest chunks to a text or a note, as `vulcan vectors neighbors` finds them; embeds with the vault's provider, so the profile must allow its endpoint",
            vec![
                json!({"name": "q", "in": "query", "required": false, "schema": {"type": "string"}}),
                json!({"name": "note", "in": "query", "required": false, "schema": {"type": "string"}}),
                json!({"name": "limit", "in": "query", "required": false, "schema": {"type": "integer", "minimum": 1, "maximum": MAX_VECTOR_NEIGHBORS}}),
                json!({"name": "provider", "in": "query", "required": false, "schema": {"type": "string"}}),
            ],
        ),
        (
            "/{id}/doctor",
            "Vault diagnostics, as `vulcan doctor` reports them (needs a profile that reads every note); `code` takes comma-separated link codes",
            vec![
                json!({"name": "group_by", "in": "query", "required": false, "schema": {"type": "string", "enum": ["folder", "file", "target"]}}),
                json!({"name": "code", "in": "query", "required": false, "schema": {"type": "string"}}),
                json!({"name": "path", "in": "query", "required": false, "schema": {"type": "string"}}),
                json!({"name": "target", "in": "query", "required": false, "schema": {"type": "string"}}),
            ],
        ),
        (
            "/{id}/history",
            "Recent commits, as `vulcan git log` lists them (needs a profile that reads every note)",
            vec![json!({"name": "limit", "in": "query", "required": false, "schema": {"type": "integer", "minimum": 1, "maximum": MAX_HISTORY_LIMIT}})],
        ),
        (
            "/{id}/history/{path}",
            "One file's commits, or with `at`, its content at that commit",
            vec![
                json!({"name": "path", "in": "path", "required": true, "schema": {"type": "string"}}),
                json!({"name": "limit", "in": "query", "required": false, "schema": {"type": "integer", "minimum": 1, "maximum": MAX_HISTORY_LIMIT}}),
                json!({"name": "at", "in": "query", "required": false, "schema": {"type": "string", "pattern": "^[0-9a-fA-F]{4,64}$"}}),
            ],
        ),
        (
            "/{id}/diff",
            "Uncommitted changes, for one file or (with a profile that reads every note) the vault",
            vec![json!({"name": "path", "in": "query", "required": false, "schema": {"type": "string"}})],
        ),
        (
            "/{id}/diff/{path}",
            "One file's diff between two commits, or from a commit to the working tree",
            vec![
                json!({"name": "path", "in": "path", "required": true, "schema": {"type": "string"}}),
                json!({"name": "from", "in": "query", "required": true, "schema": {"type": "string", "pattern": "^[0-9a-fA-F]{4,64}$"}}),
                json!({"name": "to", "in": "query", "required": false, "schema": {"type": "string", "pattern": "^[0-9a-fA-F]{4,64}$"}}),
            ],
        ),
    ]
    .into_iter()
    .chain(graph_route_documents())
    .collect()
}

/// The `graph/*` reports among [`native_route_documents`].
fn graph_route_documents() -> Vec<(&'static str, &'static str, Vec<Value>)> {
    vec![
        ("/{id}/graph/stats", "Graph analytics", vec![]),
        ("/{id}/graph/hubs", "The most connected notes", vec![]),
        (
            "/{id}/graph/dead-ends",
            "Notes without outgoing links",
            vec![],
        ),
        (
            "/{id}/graph/bindings",
            BINDING_GRAPH_ABOUT,
            binding_graph_parameters(),
        ),
        (
            "/{id}/graph/relationships",
            RELATIONSHIP_GRAPH_ABOUT,
            relationship_graph_parameters(),
        ),
        (
            "/{id}/graph/components",
            "Connected components of the link graph",
            vec![],
        ),
        (
            "/{id}/graph/path",
            "Shortest link path between two notes",
            vec![
                json!({"name": "from", "in": "query", "required": true, "schema": {"type": "string"}}),
                json!({"name": "to", "in": "query", "required": true, "schema": {"type": "string"}}),
            ],
        ),
    ]
}

/// The write routes: route, method, summary, and whether it takes a path.
const WRITE_ROUTES: &[(&str, &str, &str, bool)] = &[
    (
        "/{id}/notes",
        "post",
        "Create a note (`vulcan note create`): `path`, `body`, `template`, `frontmatter`",
        false,
    ),
    (
        "/{id}/notes/{path}",
        "put",
        "Replace a note's content (`vulcan note set`): `content`, `preserve_frontmatter`",
        true,
    ),
    (
        "/{id}/notes/{path}",
        "patch",
        "Find and replace in a note (`vulcan note patch`): `find`, `replace`, `all`, selectors",
        true,
    ),
    (
        "/{id}/notes/{path}",
        "delete",
        "Delete a note (`vulcan note delete`); `dry_run` previews",
        true,
    ),
    (
        "/{id}/append/{path}",
        "post",
        "Append to a note (`vulcan note append`): `text`, `mode`, `heading`",
        true,
    ),
    (
        "/{id}/inbox",
        "post",
        "Quick capture (`vulcan inbox`): `text`",
        false,
    ),
    (
        "/{id}/update",
        "post",
        "Set or remove properties on matching notes: `where`, `set`, `unset`, `dry_run`",
        false,
    ),
    (
        "/{id}/move",
        "post",
        "Move a note and rewrite its links: `source`, `destination`, `dry_run`",
        false,
    ),
    ("/{id}/scan", "post", "Rescan the vault: `full`", false),
    (
        "/{id}/lint/apply",
        "post",
        "Apply accepted suggestions from a `lint/language` report (`vulcan lint apply`): `report`, `accept` (`[{id, replacement}]`), `all`, `dry_run` (default true)",
        false,
    ),
    (
        "/{id}/refactor/link-titles",
        "post",
        "Give untitled web links their page titles (`vulcan refactor link-titles`), fetched under the profile's network rules: `query`, `overwrite`, `bare_urls`, `autolinks`, `urls`, `dry_run` (default true)",
        false,
    ),
    (
        "/{id}/refactor/relationships/reconcile",
        "post",
        "Complete typed relationships across alias and frontmatter forms (`vulcan refactor relationships reconcile`): `query`, `direction`, `format`, `dry_run` (default true)",
        false,
    ),
    (
        "/{id}/git/snapshot",
        "post",
        "Tag or branch the current commit as a named snapshot (`vulcan git snapshot`), with the profile's Git permission: `name`, `kind` (`tag` or `branch`), `message`, `replace`, `dry_run`. Takes the `git.branch` tip when set, otherwise HEAD; snapshots stay local. 409 when the name already names another commit",
        false,
    ),
    (
        "/{id}/metabind/set/{path}",
        "post",
        "Write a value to a Meta Bind target, validated by the inputs bound to it (`vulcan metabind set`): `target`, `value`, `dry_run`",
        true,
    ),
    (
        "/{id}/metabind/apply/{path}",
        "post",
        "Write the results of Meta Bind views with write-back targets (`vulcan metabind apply`): `dry_run`",
        true,
    ),
    (
        "/{id}/metabind/press/{path}",
        "post",
        "Press a Meta Bind button (`vulcan metabind press`): `button` (an id) or `line`, `dry_run`",
        true,
    ),
];

/// The write operations, each requiring an `Idempotency-Key`.
fn add_write_documents(paths: &mut serde_json::Map<String, Value>, id_parameter: &Value) {
    let key = json!({
        "name": "Idempotency-Key", "in": "header", "required": true,
        "schema": { "type": "string", "minLength": 1, "maxLength": 128 },
        "description": "Retrying with the same key and request returns the original response; reusing it for another request is refused"
    });
    let path_parameter = json!({
        "name": "path", "in": "path", "required": true, "schema": { "type": "string" }
    });
    for &(route, method, summary, with_path) in WRITE_ROUTES {
        let mut parameters = vec![id_parameter.clone(), key.clone()];
        if with_path {
            parameters.push(path_parameter.clone());
        }
        let operation = json!({
            "summary": summary,
            "parameters": parameters,
            "requestBody": { "content": { "application/json": { "schema": { "type": "object" } } } },
            "responses": {
                "200": { "description": "The CLI's JSON report" },
                "409": { "description": "The key was used for another request, or an earlier outcome is unknown" }
            }
        });
        let entry = paths.entry(route.to_string()).or_insert_with(|| json!({}));
        entry[method] = operation;
    }
}

/// `GET /openapi.json`: the REST routes as an `OpenAPI` 3.1 document.
async fn openapi() -> Json<Value> {
    Json(openapi_document())
}

/// The `OpenAPI` document: the per-vault serve routes with their query
/// schemas, plus the routes this module adds.
#[must_use]
pub fn openapi_document() -> Value {
    let id_parameter = json!({
        "name": "id", "in": "path", "required": true,
        "schema": { "type": "string" }, "description": "Registered wiki ID"
    });
    let path_parameter = json!({
        "name": "path", "in": "path", "required": true,
        "schema": { "type": "string" }, "description": "Vault-relative note path; may contain `/`"
    });
    let mut paths = serve_route_documents(&id_parameter);
    let native = native_route_documents(&path_parameter);
    for (route, summary, extra) in native {
        let mut parameters = vec![id_parameter.clone()];
        parameters.extend(extra);
        paths.insert(
            route.to_string(),
            json!({ "get": {
                "summary": summary,
                "parameters": parameters,
                "responses": { "200": { "description": "The CLI's JSON report" } }
            }}),
        );
    }
    add_write_documents(&mut paths, &id_parameter);
    add_integration_documents(&mut paths, &id_parameter);
    add_canvas_documents(&mut paths, &id_parameter, &path_parameter);
    paths.insert(
        "/{id}/tasks.ics".to_string(),
        json!({ "get": {
            "summary": "Open TaskNotes tasks as an iCalendar feed, as `vulcan tasks export-ics` writes it. Calendar clients may authenticate with a feed token (`vulcan vault token create <id> --feed`) in `?token=` or as the Basic-auth password, and need no protocol header.",
            "parameters": [
                id_parameter.clone(),
                json!({"name": "from", "in": "query", "required": false, "schema": {"type": "string"}, "description": "First day (`YYYY-MM-DD`, `today`, `-1w`); today by default"}),
                json!({"name": "to", "in": "query", "required": false, "schema": {"type": "string"}, "description": "Last day; 60 days after `from` by default"}),
                json!({"name": "name", "in": "query", "required": false, "schema": {"type": "string"}, "description": "Calendar display name"}),
                json!({"name": "token", "in": "query", "required": false, "schema": {"type": "string"}, "description": "A feed token"}),
            ],
            "responses": { "200": {
                "description": "An iCalendar document",
                "content": { "text/calendar": { "schema": { "type": "string" } } }
            } }
        }}),
    );
    for (route, summary) in [
        (
            "/health",
            "Daemon health, the vaults it serves, and the notification outbox",
        ),
        ("/vaults", "Registered vaults visible to the caller"),
        ("/capabilities", "Protocol version and features"),
    ] {
        paths.insert(
            route.to_string(),
            json!({ "get": {
                "summary": summary,
                "responses": { "200": { "description": "JSON report" } }
            }}),
        );
    }
    paths.insert(
        "/metrics".to_string(),
        json!({ "get": {
            "summary": "Daemon and notification outbox health as Prometheus gauges; needs no protocol header",
            "responses": { "200": {
                "description": "Prometheus text format",
                "content": { "text/plain": { "schema": { "type": "string" } } }
            } }
        }}),
    );
    json!({
        "openapi": "3.1.0",
        "info": {
            "title": "Vulcan daemon REST API",
            "version": crate::companion::COMPANION_PROTOCOL_VERSION.to_string(),
            "description": "Every request carries `Vulcan-Protocol-Version: 1` and a bearer credential: the companion credential, or an API token from `vulcan vault token create`. Each request runs under the registration's permission profile, which filters what reads return and denies operations it does not allow."
        },
        "servers": [{ "url": "http://127.0.0.1:3210" }],
        "components": { "securitySchemes": { "bearer": { "type": "http", "scheme": "bearer" } } },
        "security": [{ "bearer": [] }],
        "paths": paths,
    })
}

/// The canvas endpoints of [`crate::rest_canvas`].
fn add_canvas_documents(
    paths: &mut serde_json::Map<String, Value>,
    id_parameter: &Value,
    path_parameter: &Value,
) {
    paths.insert(
        "/{id}/canvas".to_string(),
        json!({ "get": {
            "summary": "The canvases and Excalidraw drawings the registration's profile can read, as `vulcan canvas list --output json` reports them (an array of its lines)",
            "parameters": [id_parameter],
            "responses": { "200": { "description": "The CLI's JSON report" } }
        }}),
    );
    paths.insert(
        "/{id}/canvas/{path}".to_string(),
        json!({ "get": {
            "summary": "One canvas or drawing, as `vulcan canvas <view> <path> --output json` reports it; `path` may also be the path without its extension or a unique name. A canvas the profile hides is the same 404 as a missing one, and a file it names that the profile hides reads as `missing`.",
            "parameters": [
                id_parameter,
                path_parameter,
                {"name": "view", "in": "query", "required": false, "schema": {"type": "string", "enum": ["summary", "nodes", "edges", "refs", "validate"], "default": "summary"}},
            ],
            "responses": {
                "200": { "description": "The CLI's JSON report" },
                "404": { "description": "No canvas or drawing the profile can read matches `path`" }
            }
        }}),
    );
}

/// The integration route endpoints of [`crate::rest_integrations`].
fn add_integration_documents(paths: &mut serde_json::Map<String, Value>, id_parameter: &Value) {
    let name_parameter = json!({
        "name": "name", "in": "path", "required": true,
        "schema": { "type": "string" }, "description": "Configured integration route"
    });
    let both = json!([id_parameter, name_parameter]);
    paths.insert(
        "/{id}/integrations/routes".to_string(),
        json!({ "get": {
            "summary": "Configured integration routes, as `vulcan integration list --output json` reports them. Needs a registration profile that reads every note.",
            "parameters": [id_parameter],
            "responses": { "200": { "description": "The CLI's JSON report" } }
        }}),
    );
    paths.insert(
        "/{id}/integrations/routes/{name}".to_string(),
        json!({ "get": {
            "summary": "One route's status, run history (outcomes and counts, sanitized), bindings, and pull conflicts, as `vulcan integration status --output json` reports them",
            "parameters": both,
            "responses": { "200": { "description": "The CLI's JSON report" } }
        }}),
    );
    paths.insert(
        "/{id}/integrations/routes/{name}/conflicts".to_string(),
        json!({ "get": {
            "summary": "The conflicts a pull or mirror route marked for review, as `vulcan integration conflicts <name> --output json` reports them",
            "parameters": both,
            "responses": { "200": { "description": "The CLI's JSON report" } }
        }}),
    );
    let operation_parameter = json!({
        "name": "operation", "in": "path", "required": true,
        "schema": { "type": "string", "enum": ["continue", "abort"] },
        "description": "`continue` accepts resolved files; `abort` restores their local side"
    });
    let dry_run_parameter = json!({
        "name": "dry_run", "in": "query", "required": false,
        "schema": { "type": "boolean" }, "description": "Report without changing files or route state"
    });
    paths.insert(
        "/{id}/integrations/routes/{name}/conflicts/{operation}".to_string(),
        json!({ "post": {
            "summary": "Continue or abort the route's conflicts under the registration's profile and the vault's mutation permit, without contacting the remote or auto-committing",
            "parameters": [id_parameter, name_parameter, operation_parameter, dry_run_parameter],
            "responses": {
                "200": { "description": "The CLI's JSON report" },
                "409": { "description": "Markers remain (`continue`) or are malformed" }
            }
        }}),
    );
    paths.insert(
        "/{id}/integrations/routes/{name}/plan".to_string(),
        json!({ "post": {
            "summary": "Plan the route without changing the vault, the remote, or route state, as `vulcan integration plan` does",
            "parameters": both,
            "responses": { "200": { "description": "The route run report of a dry run" } }
        }}),
    );
    paths.insert(
        "/{id}/integrations/routes/{name}/run".to_string(),
        json!({
            "post": {
                "summary": "Start a live run in the background under the registration's profile and the vault's mutation permit. A route this daemon is already running runs once more afterwards. Follow it with the route's status.",
                "parameters": both,
                "responses": { "202": { "description": "`{route, run}`, where `run` is `started` or `queued`" } }
            },
            "delete": {
                "summary": "Cancel the run this daemon started; it stops before its next change",
                "parameters": both,
                "responses": { "200": { "description": "`{route, cancelled}`" } }
            }
        }),
    );
    paths.insert(
        "/{id}/integrations/routes/{name}/webhook".to_string(),
        json!({ "post": {
            "summary": "Start the route like `run` when the request is signed with the secret in the route's `webhook_secret_env`: an `Outline-Signature` or `Vulcan-Signature` header of `t=<unix seconds or milliseconds>,s=<hex HMAC-SHA256 of \"<t>.<body>\">`, within five minutes of the daemon's clock. Needs no bearer credential or protocol header; every refusal is the same 401.",
            "security": [],
            "parameters": both,
            "responses": {
                "202": { "description": "`{route, run}`" },
                "401": { "description": "Missing, stale, or wrong signature, or no such webhook" }
            }
        }}),
    );
}

/// Whether a vault principal for `wiki_id` may call `method path`. Sync
/// administration, routed `ops`, jobs, events, and shutdown stay device-only,
/// and another vault's routes are out of reach.
#[must_use]
pub fn vault_principal_reaches(method: &Method, path: &str, wiki_id: &str) -> bool {
    if VAULT_PRINCIPAL_DAEMON_ROUTES.contains(&path) {
        return method == Method::GET;
    }
    let Some(rest) = path.strip_prefix('/') else {
        return false;
    };
    let Some((id, route)) = rest.split_once('/') else {
        return false;
    };
    let segment = route.split('/').next().unwrap_or_default();
    id == wiki_id && REST_VAULT_SEGMENTS.contains(&segment)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::registry::{AddWikiRequest, WikiId, WikiRegistry};
    use axum::body::Body;
    use axum::http::header::AUTHORIZATION;
    use axum::http::Request as HttpRequest;
    use tower::ServiceExt;

    struct Served {
        temporary: tempfile::TempDir,
        state: CompanionHttpState,
        _watchers: Vec<crate::runtime::TestWatcher>,
        token: String,
    }

    /// Two vaults served by real watchers: `notes` unrestricted and
    /// `projects` registered under a profile that reads only `Projects/`.
    fn served() -> Served {
        let temporary = tempfile::tempdir().unwrap();
        let registry = WikiRegistry::at(temporary.path().join("daemon.toml"));
        let routed = crate::routed_reads::RoutedReadRegistry::default();
        let health = crate::watcher_health::WatcherHealthRegistry::default();
        let mut watchers = Vec::new();
        for (id, profile) in [("notes", None), ("projects", Some("projects_only"))] {
            let vault = temporary.path().join(id);
            std::fs::create_dir_all(vault.join("Projects")).unwrap();
            std::fs::create_dir_all(vault.join("Private")).unwrap();
            std::fs::create_dir_all(vault.join(".vulcan")).unwrap();
            std::fs::write(
                vault.join(".vulcan/config.local.toml"),
                "[permissions.profiles.projects_only]\nread = { allow = [\"folder:Projects/**\"] }\ngit = \"allow\"\n\n[permissions.profiles.no_git]\nread = \"all\"\n",
            )
            .unwrap();
            std::fs::write(
                vault.join("Projects/Plan.md"),
                "# Plan\n\nThe dashboard links [[Projects/Goals]].\n",
            )
            .unwrap();
            std::fs::write(
                vault.join("Projects/Goals.md"),
                "# Goals\n\nA dashboard goal.\n",
            )
            .unwrap();
            std::fs::write(
                vault.join("Private/Diary.md"),
                "# Diary\n\nA private dashboard, see [[Projects/Plan]].\n",
            )
            .unwrap();
            let registration = registry
                .add(
                    &AddWikiRequest {
                        source: None,
                        profile: None,
                        id: WikiId::parse(id).unwrap(),
                        path: vault,
                        groups: vec![],
                        git_dir: None,
                        permissions_profile: profile.map(str::to_string),
                        sync_backend: Some("none".to_string()),
                        platform_profile: None,
                    },
                    false,
                )
                .unwrap();
            watchers.push(crate::runtime::watch_for_tests(
                registration,
                &temporary.path().join(format!("state-{id}")),
                &routed,
                &health,
            ));
        }
        // Requests start once each vault's first scan is done, as they would
        // against a daemon that has finished starting; slow runners take a
        // while to get there.
        for id in ["notes", "projects"] {
            routed
                .get(id)
                .expect("served vault")
                .tracker
                .wait_for_generation(1, std::time::Duration::from_secs(60))
                .expect("first scan");
        }
        let api_tokens = Arc::new(crate::api_tokens::ApiTokenStore::at(
            temporary.path().join("api-state"),
        ));
        let projects = registry.show(&WikiId::parse("projects").unwrap()).unwrap();
        let token = api_tokens
            .create(
                projects.registration.registration_id,
                "projects",
                None,
                crate::api_tokens::ApiTokenScope::Vault,
                false,
            )
            .unwrap()
            .token
            .unwrap();
        let state = CompanionHttpState {
            registry: Arc::new(registry),
            supervisor: Arc::new(
                crate::supervisor::SyncSupervisor::at(temporary.path().join("jobs.json")).unwrap(),
            ),
            state_store: Arc::new(vulcan_app::sync_state::SyncStateStore::at(
                temporary.path().join("sync-state"),
            )),
            credential: Arc::new(
                crate::credentials::CompanionCredential::generate(vec![]).unwrap(),
            ),
            shutdown: None,
            ingress_shutdown: None,
            routed_reads: Some(routed),
            watcher_health: Some(health),
            api_tokens: Some(api_tokens),
            write_gate: None,
            idempotency: Some(Arc::new(crate::rest_idempotency::IdempotencyStore::at(
                temporary.path().join("rest-state"),
            ))),
            route_triggers: Arc::default(),
            source_triggers: Arc::default(),
            live_sessions: Arc::default(),
            notify_state_root: Some(temporary.path().join("notify-state")),
        };
        Served {
            temporary,
            state,
            _watchers: watchers,
            token,
        }
    }

    async fn get(served: &Served, bearer: &str, uri: &str) -> (StatusCode, Value) {
        let response = crate::http::companion_router(served.state.clone())
            .oneshot(
                HttpRequest::builder()
                    .uri(uri)
                    .header(AUTHORIZATION, format!("Bearer {bearer}"))
                    .header(crate::http::PROTOCOL_VERSION_HEADER, "1")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024)
            .await
            .unwrap();
        (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
    }

    fn device(served: &Served) -> String {
        served.state.credential.token.clone()
    }

    fn hit_paths(report: &Value) -> Vec<String> {
        let mut paths = report["hits"]
            .as_array()
            .expect("search hits")
            .iter()
            .map(|hit| hit["document_path"].as_str().unwrap().to_string())
            .collect::<Vec<_>>();
        paths.sort();
        paths.dedup();
        paths
    }

    /// The listing at `uri` once it has `rows` rows.
    async fn listing(served: &Served, bearer: &str, uri: &str, rows: usize) -> Value {
        for _ in 0..300 {
            let (status, value) = get(served, bearer, uri).await;
            if status == StatusCode::OK && value.as_array().is_some_and(|all| all.len() >= rows) {
                return value;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        panic!("{uri} never listed {rows} rows");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn canvas_routes_answer_like_the_cli_and_hide_what_the_profile_hides() {
        let served = served();
        let device = device(&served);
        for id in ["notes", "projects"] {
            let vault = served.temporary.path().join(id);
            std::fs::write(
                vault.join("Projects/Board.canvas"),
                r#"{"nodes":[
                    {"id":"plan","type":"file","file":"Projects/Plan.md","x":0,"y":0,"width":100,"height":100},
                    {"id":"diary","type":"file","file":"Private/Diary.md","x":200,"y":0,"width":100,"height":100},
                    {"id":"gone","type":"file","file":"Projects/Gone.md","x":400,"y":0,"width":100,"height":100}
                ],"edges":[{"id":"e","fromNode":"plan","toNode":"diary"}]}"#,
            )
            .unwrap();
            std::fs::write(vault.join("Private/Secret.canvas"), r#"{"nodes":[]}"#).unwrap();
        }
        // The watchers index the new files shortly.
        let listed = listing(&served, &device, "/notes/canvas", 2).await;
        assert_eq!(listed[0]["path"], "Private/Secret.canvas", "{listed}");
        assert_eq!(listed[1]["broken_refs"], 1, "{listed}");
        let restricted = listing(&served, &served.token, "/projects/canvas", 1).await;
        // The token sees the board only, and the hidden diary as broken.
        assert_eq!(restricted.as_array().unwrap().len(), 1, "{restricted}");
        assert_eq!(restricted[0]["path"], "Projects/Board.canvas");
        assert_eq!(restricted[0]["broken_refs"], 2);

        let (status, summary) = get(&served, &device, "/notes/canvas/Projects/Board.canvas").await;
        assert_eq!(status, StatusCode::OK, "{summary}");
        assert_eq!(
            (
                summary["refs_found"].clone(),
                summary["refs_missing"].clone()
            ),
            (json!(2), json!(1))
        );
        let (status, summary) = get(&served, &served.token, "/projects/canvas/Board").await;
        assert_eq!(status, StatusCode::OK, "{summary}");
        assert_eq!(
            (
                summary["refs_found"].clone(),
                summary["refs_missing"].clone()
            ),
            (json!(1), json!(2))
        );
        let diary = &summary["refs"][1];
        assert_eq!(diary["target"], "Private/Diary.md");
        assert_eq!(diary["status"], "missing");
        assert!(diary.get("resolved_path").is_none(), "{diary}");

        let (status, edges) = get(
            &served,
            &served.token,
            "/projects/canvas/Projects/Board.canvas?view=edges",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{edges}");
        assert_eq!(edges["edges"][0]["to_node"], "diary");
        let (status, report) = get(
            &served,
            &served.token,
            "/projects/canvas/Projects/Board.canvas?view=validate",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{report}");
        assert_eq!(report["warnings"].as_array().unwrap().len(), 2, "{report}");

        // A hidden canvas is the same 404 as a missing one.
        let (hidden_status, hidden) = get(
            &served,
            &served.token,
            "/projects/canvas/Private/Secret.canvas",
        )
        .await;
        let (missing_status, missing) = get(
            &served,
            &served.token,
            "/projects/canvas/Private/Nowhere.canvas",
        )
        .await;
        assert_eq!(hidden_status, StatusCode::NOT_FOUND, "{hidden}");
        assert_eq!(missing_status, StatusCode::NOT_FOUND, "{missing}");
        assert_eq!(
            hidden["detail"].as_str().unwrap().replace("Secret", "X"),
            missing["detail"].as_str().unwrap().replace("Nowhere", "X")
        );
        let (status, _) = get(
            &served,
            &served.token,
            "/projects/canvas/Private/Secret.canvas?view=validate",
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _) = get(&served, &device, "/notes/canvas/Board?view=bogus").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn search_hits_and_openapi_name_the_document_type() {
        let served = served();
        let device = device(&served);
        std::fs::write(
            served.temporary.path().join("notes/Projects/Board.canvas"),
            r#"{"nodes":[{"id":"t","type":"text","text":"A canvas dashboard","x":0,"y":0,"width":100,"height":100}]}"#,
        )
        .unwrap();
        let mut types = Vec::new();
        for _ in 0..300 {
            let (status, report) = get(&served, &device, "/notes/search?q=dashboard").await;
            assert_eq!(status, StatusCode::OK, "{report}");
            types = report["hits"]
                .as_array()
                .unwrap()
                .iter()
                .map(|hit| {
                    format!(
                        "{}:{}",
                        hit["document_path"].as_str().unwrap(),
                        hit["document_type"].as_str().unwrap()
                    )
                })
                .collect::<Vec<_>>();
            if types.iter().any(|hit| hit.ends_with(".canvas:canvas")) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        assert!(
            types.contains(&"Projects/Board.canvas:canvas".to_string()),
            "{types:?}"
        );
        assert!(
            types.contains(&"Projects/Plan.md:note".to_string()),
            "{types:?}"
        );

        let (_, capabilities) = get(&served, &device, "/capabilities").await;
        assert!(capabilities["rest"]["vault_route_groups"]
            .as_array()
            .unwrap()
            .contains(&json!("canvas")));
        let (_, openapi) = get(&served, &device, "/openapi.json").await;
        let hit = &openapi["paths"]["/{id}/search"]["get"]["responses"]["200"]["content"]
            ["application/json"]["schema"]["properties"]["hits"]["items"];
        assert_eq!(
            hit["properties"]["document_type"]["enum"],
            json!(["note", "canvas", "excalidraw"])
        );
        assert!(openapi["paths"]["/{id}/canvas"]["get"].is_object());
        assert_eq!(
            openapi["paths"]["/{id}/canvas/{path}"]["get"]["parameters"][2]["name"],
            "view"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn rest_reads_answer_like_the_cli_and_apply_the_registration_profile() {
        let served = served();
        let device = device(&served);

        let (status, all) = get(&served, &device, "/notes/search?q=dashboard").await;
        assert_eq!(status, StatusCode::OK, "{all}");
        assert_eq!(
            hit_paths(&all),
            ["Private/Diary.md", "Projects/Goals.md", "Projects/Plan.md"]
        );
        // The same search through the restricted registration sees only
        // `Projects/`, for the token and for the device alike.
        for bearer in [&served.token, &device] {
            let (status, restricted) = get(&served, bearer, "/projects/search?q=dashboard").await;
            assert_eq!(status, StatusCode::OK, "{restricted}");
            assert_eq!(
                hit_paths(&restricted),
                ["Projects/Goals.md", "Projects/Plan.md"]
            );
        }

        let (status, note) = get(&served, &device, "/notes/notes/Projects/Plan.md").await;
        assert_eq!(status, StatusCode::OK, "{note}");
        assert_eq!(note["path"], "Projects/Plan.md");
        assert!(note["content"].as_str().unwrap().contains("dashboard"));
        let (status, denied) =
            get(&served, &served.token, "/projects/notes/Private/Diary.md").await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
        let (status, _) = get(&served, &device, "/notes/notes/../outside.md").await;
        assert!(status == StatusCode::BAD_REQUEST || status == StatusCode::NOT_FOUND);

        let (status, backlinks) = get(&served, &device, "/notes/backlinks/Projects/Plan.md").await;
        assert_eq!(status, StatusCode::OK, "{backlinks}");
        assert_eq!(backlinks["backlinks"].as_array().unwrap().len(), 1);
        let (status, filtered) = get(
            &served,
            &served.token,
            "/projects/backlinks/Projects/Plan.md",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{filtered}");
        assert!(filtered["backlinks"].as_array().unwrap().is_empty());
        let (status, links) = get(&served, &device, "/notes/links/Projects/Plan.md").await;
        assert_eq!(status, StatusCode::OK, "{links}");
        assert_eq!(links["links"].as_array().unwrap().len(), 1);

        let (status, graph_stats) = get(&served, &device, "/notes/graph/stats").await;
        assert_eq!(status, StatusCode::OK, "{graph_stats}");
        assert_eq!(graph_stats["note_count"], 3);
        let (status, path) = get(
            &served,
            &device,
            "/notes/graph/path?from=Private/Diary.md&to=Projects/Goals.md",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{path}");
        let (status, _) = get(&served, &device, "/notes/graph/path?from=A").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        let (status, query) = get(&served, &device, "/notes/notes?limit=10").await;
        assert_eq!(status, StatusCode::OK, "{query}");
        let (status, missing) = get(&served, &device, "/missing/search?q=x").await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{missing}");
    }

    fn git(root: &std::path::Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(root)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?} failed");
        String::from_utf8(output.stdout).unwrap()
    }

    fn commit_vault(root: &std::path::Path) -> String {
        git(root, &["-c", "init.defaultBranch=main", "init", "-q"]);
        git(root, &["config", "user.name", "Vulcan Test"]);
        git(root, &["config", "user.email", "vulcan@example.com"]);
        std::fs::write(root.join(".gitignore"), ".vulcan/\n").unwrap();
        git(root, &["add", "."]);
        git(root, &["commit", "-q", "-m", "Initial notes"]);
        git(root, &["rev-parse", "HEAD"]).trim().to_string()
    }

    /// A stand-in OpenAI-compatible embedding endpoint: every input embeds
    /// to a two-dimensional vector, and requests are counted.
    #[cfg(feature = "vectors")]
    async fn embedding_server() -> (String, Arc<std::sync::atomic::AtomicUsize>) {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let requests = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&requests);
        let app = Router::new().route(
            "/v1/embeddings",
            axum::routing::post(move |Json(body): Json<Value>| {
                let counted = Arc::clone(&counted);
                async move {
                    counted.fetch_add(1, Ordering::SeqCst);
                    let inputs = body["input"].as_array().cloned().unwrap_or_default();
                    Json(json!({
                        "data": inputs.iter().enumerate().map(|(index, input)| {
                            let text = input.as_str().unwrap_or_default();
                            let first = if text.contains("Plan") { 1.0 } else { 0.25 };
                            json!({ "index": index, "embedding": [first, 1.0 - first] })
                        }).collect::<Vec<_>>(),
                    }))
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (format!("http://{address}/v1"), requests)
    }

    /// The vector routes run the CLI's workflows with the vault's own
    /// provider configuration: models and neighbors read, index writes, and
    /// a profile without network access to the provider is refused before
    /// any request leaves the daemon.
    #[cfg(feature = "vectors")]
    #[tokio::test(flavor = "multi_thread")]
    async fn vector_routes_embed_through_the_vaults_provider_within_the_profile() {
        use std::fmt::Write as _;
        use std::sync::atomic::Ordering;
        let served = served();
        let device = device(&served);
        let root = served.temporary.path();
        let (base_url, requests) = embedding_server().await;
        // The provider's key comes from the daemon's environment, as the
        // vault's local configuration names it.
        std::env::set_var("VULCAN_REST_TEST_EMBEDDING_KEY", "fixture-key");
        for id in ["notes", "projects"] {
            let local = root.join(id).join(".vulcan/config.local.toml");
            let mut text = std::fs::read_to_string(&local).unwrap_or_default();
            let _ = write!(
                text,
                "\n[embedding]\nprovider = \"openai-compatible\"\nbase_url = \"{base_url}\"\nmodel = \"fixture\"\napi_key_env = \"VULCAN_REST_TEST_EMBEDDING_KEY\"\nmax_batch_size = 8\nmax_concurrency = 1\n"
            );
            std::fs::write(&local, text).unwrap();
        }

        let (status, index) = send(
            &served,
            &device,
            Method::POST,
            "/notes/vectors/index",
            Some("vectors-1"),
            json!({}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{index}");
        assert!(index["indexed"].as_u64().unwrap() > 0, "{index}");
        let (status, models) = get(&served, &device, "/notes/vectors/models").await;
        assert_eq!(status, StatusCode::OK, "{models}");
        assert_eq!(models[0]["model_name"], "fixture", "{models}");
        let (status, neighbors) =
            get(&served, &device, "/notes/vectors/neighbors?q=Plan&limit=2").await;
        assert_eq!(status, StatusCode::OK, "{neighbors}");
        let hits = neighbors["hits"].as_array().expect("hits");
        assert!(!hits.is_empty() && hits.len() <= 2, "{neighbors}");
        for uri in [
            "/notes/vectors/neighbors",
            "/notes/vectors/neighbors?q=Plan&note=Home",
        ] {
            let (status, error) = get(&served, &device, uri).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}: {error}");
        }

        // `projects` has no network grant: neither search nor indexing
        // reaches the provider.
        let before = requests.load(Ordering::SeqCst);
        let (status, denied) = get(&served, &device, "/projects/vectors/neighbors?q=Plan").await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
        let (status, denied) = send(
            &served,
            &device,
            Method::POST,
            "/projects/vectors/index",
            Some("vectors-2"),
            json!({}),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
        assert_eq!(requests.load(Ordering::SeqCst), before, "no provider call");
    }

    #[cfg(not(feature = "vectors"))]
    #[tokio::test(flavor = "multi_thread")]
    async fn vector_routes_say_when_the_daemon_was_built_without_vectors() {
        let served = served();
        let device = device(&served);
        let (status, error) = get(&served, &device, "/notes/vectors/models").await;
        assert_eq!(status, StatusCode::NOT_IMPLEMENTED, "{error}");
    }

    /// `doctor` answers as `vulcan doctor` does for a profile that reads
    /// every note, refuses a narrower one, and is part of a vault token's
    /// reach; capabilities list it.
    #[tokio::test(flavor = "multi_thread")]
    async fn doctor_reports_diagnostics_only_to_a_profile_that_reads_everything() {
        let served = served();
        let device = device(&served);
        let root = served.temporary.path();
        std::fs::write(root.join("notes/Broken.md"), "[[Nowhere]]\n").unwrap();

        let (status, report) = get(&served, &device, "/notes/doctor").await;
        assert_eq!(status, StatusCode::OK, "{report}");
        let direct =
            vulcan_app::browse::doctor_vault(&vulcan_core::VaultPaths::new(root.join("notes")))
                .unwrap();
        assert_eq!(report, json!(direct));
        assert!(
            report["unresolved_links"]
                .as_array()
                .is_some_and(|links| !links.is_empty()),
            "{report}"
        );

        // `projects` reads only `Projects/`: the device and its own token
        // are both refused, since the report would name every note.
        for bearer in [device.as_str(), served.token.as_str()] {
            let (status, denied) = get(&served, bearer, "/projects/doctor").await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
            assert!(denied["detail"]
                .as_str()
                .unwrap()
                .contains("reads every note"));
        }

        let (status, capabilities) = get(&served, &device, "/capabilities").await;
        assert_eq!(status, StatusCode::OK);
        let groups = capabilities["rest"]["vault_route_groups"]
            .as_array()
            .expect("REST route groups");
        assert!(groups.contains(&json!("doctor")) && groups.contains(&json!("notes")));
        assert_eq!(capabilities["rest"]["openapi"], "/openapi.json");
        let (_, openapi) = get(&served, &device, "/openapi.json").await;
        assert!(openapi["paths"]["/{id}/doctor"]["get"].is_object());

        // Filters and grouping follow `vulcan doctor --code --group-by`.
        let (status, grouped) = get(
            &served,
            &device,
            "/notes/doctor?code=unresolved-link,missing-heading&group_by=target",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{grouped}");
        assert_eq!(grouped["link_groups"]["group_by"], "target");
        assert!(grouped["link_groups"]["groups"]
            .as_array()
            .unwrap()
            .iter()
            .any(|group| group["key"] == "Nowhere"
                && group["issues"][0]["section"] == "unresolved_links"));
        assert_eq!(grouped["summary"]["orphan_notes"], 0, "{grouped}");
        let (status, refused) = get(&served, &device, "/notes/doctor?code=nope").await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn history_routes_read_git_under_the_registration_profile() {
        let served = served();
        let device = device(&served);
        let root = served.temporary.path();
        let notes_head = commit_vault(&root.join("notes"));
        let projects_head = commit_vault(&root.join("projects"));
        std::fs::write(
            root.join("projects/Projects/Plan.md"),
            "# Plan\n\nRevised.\n",
        )
        .unwrap();

        let (status, log) = get(&served, &device, "/notes/history?limit=5").await;
        assert_eq!(status, StatusCode::OK, "{log}");
        assert_eq!(log["entries"][0]["summary"], "Initial notes");
        assert_eq!(log["entries"][0]["commit"], notes_head.as_str());

        // The restricted registration cannot list the whole vault's history
        // or its uncommitted changes, but can read a file it may read.
        for uri in ["/projects/history", "/projects/diff"] {
            let (status, denied) = get(&served, &served.token, uri).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{uri}: {denied}");
            assert!(denied["detail"]
                .as_str()
                .unwrap()
                .contains("reads every note"));
        }
        let (status, file_log) =
            get(&served, &served.token, "/projects/history/Projects/Plan.md").await;
        assert_eq!(status, StatusCode::OK, "{file_log}");
        assert_eq!(file_log["entries"].as_array().unwrap().len(), 1);
        let (status, at) = get(
            &served,
            &served.token,
            &format!("/projects/history/Projects/Plan.md?at={projects_head}"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{at}");
        assert!(at["content"]
            .as_str()
            .unwrap()
            .contains("The dashboard links"));
        let (status, _) = get(&served, &served.token, "/projects/history/Private/Diary.md").await;
        assert_eq!(status, StatusCode::FORBIDDEN);

        let (status, uncommitted) = get(
            &served,
            &served.token,
            "/projects/diff?path=Projects/Plan.md",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{uncommitted}");
        assert!(uncommitted["diff"].as_str().unwrap().contains("+Revised."));
        let (status, range) = get(
            &served,
            &served.token,
            &format!("/projects/diff/Projects/Plan.md?from={projects_head}"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{range}");
        assert!(range["diff"].as_str().unwrap().contains("+Revised."));

        // A profile without Git access gets no history at all.
        served
            .state
            .registry
            .update(
                &WikiId::parse("notes").unwrap(),
                &crate::registry::UpdateWikiRequest {
                    sync_backend: None,
                    profile: None,
                    groups_to_add: vec![],
                    groups_to_remove: vec![],
                    permissions_profile: Some(Some("no_git".to_string())),
                    sync_paused: None,
                    execution_trust: None,
                    mcp_remote: None,
                },
                false,
            )
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(600)).await;
        let (status, denied) = get(&served, &device, "/notes/history").await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
        assert!(denied["detail"].as_str().unwrap().contains("git"));

        for uri in [
            "/projects/history/Projects/Plan.md?at=HEAD",
            "/projects/diff/Projects/Plan.md",
            "/projects/diff/Projects/Plan.md?from=--output=x",
            "/notes/history?at=abcd",
        ] {
            let (status, invalid) = get(&served, &served.token, uri).await;
            assert!(
                status == StatusCode::BAD_REQUEST || status == StatusCode::NOT_FOUND,
                "{uri}: {status} {invalid}"
            );
        }
    }

    async fn post_snapshot(
        served: &Served,
        bearer: &str,
        key: Option<&str>,
        body: Value,
    ) -> (StatusCode, Value) {
        send(
            served,
            bearer,
            Method::POST,
            "/notes/git/snapshot",
            key,
            body,
        )
        .await
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn git_snapshots_tag_the_current_commit_under_the_git_permission() {
        let served = served();
        let device = device(&served);
        let root = served.temporary.path().join("notes");
        let head = commit_vault(&root);
        let git = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .arg("-C")
                .arg(&root)
                .args(args)
                .output()
                .unwrap();
            String::from_utf8(output.stdout).unwrap().trim().to_string()
        };

        let (status, missing_key) =
            post_snapshot(&served, &device, None, json!({ "name": "weekly" })).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{missing_key}");

        let (status, snapshot) = post_snapshot(
            &served,
            &device,
            Some("snapshot-1"),
            json!({ "name": "weekly", "message": "Before the refactor" }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{snapshot}");
        assert_eq!(snapshot["reference"], "refs/tags/weekly");
        assert_eq!(snapshot["commit"], head.as_str());
        assert_eq!(snapshot["created"], true);
        assert_eq!(git(&["rev-parse", "weekly^{commit}"]), head);
        assert_eq!(
            git(&["tag", "--list", "--format=%(contents:subject)", "weekly"]),
            "Before the refactor"
        );

        std::fs::write(root.join("Later.md"), "later\n").unwrap();
        git(&["add", "Later.md"]);
        git(&[
            "-c",
            "user.name=T",
            "-c",
            "user.email=t@example.com",
            "commit",
            "-qm",
            "later",
        ]);
        let (status, conflict) = post_snapshot(
            &served,
            &device,
            Some("snapshot-2"),
            json!({ "name": "weekly" }),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{conflict}");
        let (status, branch) = post_snapshot(
            &served,
            &device,
            Some("snapshot-3"),
            json!({ "name": "snapshots/later", "kind": "branch" }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{branch}");
        assert_eq!(branch["reference"], "refs/heads/snapshots/later");
        let (status, invalid) = post_snapshot(
            &served,
            &device,
            Some("snapshot-4"),
            json!({ "name": "bad..name" }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{invalid}");

        served
            .state
            .registry
            .update(
                &WikiId::parse("notes").unwrap(),
                &crate::registry::UpdateWikiRequest {
                    sync_backend: None,
                    profile: None,
                    groups_to_add: vec![],
                    groups_to_remove: vec![],
                    permissions_profile: Some(Some("no_git".to_string())),
                    sync_paused: None,
                    execution_trust: None,
                    mcp_remote: None,
                },
                false,
            )
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(600)).await;
        let (status, denied) = post_snapshot(
            &served,
            &device,
            Some("snapshot-5"),
            json!({ "name": "denied" }),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
        assert_eq!(git(&["tag", "--list", "denied"]), "");
    }

    async fn send(
        served: &Served,
        bearer: &str,
        method: Method,
        uri: &str,
        key: Option<&str>,
        body: Value,
    ) -> (StatusCode, Value) {
        let mut request = HttpRequest::builder()
            .method(method)
            .uri(uri)
            .header(AUTHORIZATION, format!("Bearer {bearer}"))
            .header(crate::http::PROTOCOL_VERSION_HEADER, "1")
            .header(axum::http::header::CONTENT_TYPE, "application/json");
        if let Some(key) = key {
            request = request.header(crate::http::IDEMPOTENCY_KEY_HEADER, key);
        }
        let response = crate::http::companion_router(served.state.clone())
            .oneshot(request.body(Body::from(body.to_string())).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024)
            .await
            .unwrap();
        (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn rest_writes_need_a_key_and_replay_it_without_writing_twice() {
        let served = served();
        let device = device(&served);
        let root = served.temporary.path().join("notes");
        let create = json!({ "path": "Inbox/Idea", "body": "A fresh idea.\n" });

        let (status, missing_key) = send(
            &served,
            &device,
            Method::POST,
            "/notes/notes",
            None,
            create.clone(),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{missing_key}");
        let (status, created) = send(
            &served,
            &device,
            Method::POST,
            "/notes/notes",
            Some("create-1"),
            create.clone(),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{created}");
        assert_eq!(created["path"], "Inbox/Idea.md");
        assert!(std::fs::read_to_string(root.join("Inbox/Idea.md"))
            .unwrap()
            .contains("A fresh idea."));
        // A retry with the same key replays the answer without creating twice;
        // the same key for a different request is refused.
        let (status, replayed) = send(
            &served,
            &device,
            Method::POST,
            "/notes/notes",
            Some("create-1"),
            create.clone(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(replayed, created);
        let (status, reused) = send(
            &served,
            &device,
            Method::POST,
            "/notes/notes",
            Some("create-1"),
            json!({ "path": "Inbox/Other" }),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{reused}");
        assert!(!root.join("Inbox/Other.md").exists());

        // The restricted registration may not write.
        let (status, denied) = send(
            &served,
            &served.token,
            Method::POST,
            "/projects/notes",
            Some("create-2"),
            json!({ "path": "Projects/New" }),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
        assert!(!served
            .temporary
            .path()
            .join("projects/Projects/New.md")
            .exists());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn relationship_reconciliation_previews_by_default_and_needs_refactor_access() {
        let served = served();
        let device = device(&served);
        for id in ["notes", "projects"] {
            let vault = served.temporary.path().join(id);
            std::fs::write(
                vault.join(".vulcan/config.toml"),
                "[[relationships.types]]\nkey = \"depends_on\"\n",
            )
            .unwrap();
            std::fs::write(
                vault.join("Projects/Roadmap.md"),
                "# Roadmap\n\n[[Projects/Plan|@depends_on]].\n",
            )
            .unwrap();
        }
        // A read waits for the index to take in the new note.
        for (bearer, id) in [(&device, "notes"), (&served.token, "projects")] {
            let (status, read) = get(&served, bearer, &format!("/{id}/graph/relationships")).await;
            assert_eq!(
                read["edges"].as_array().unwrap().len(),
                1,
                "{status} {read}"
            );
        }
        let route = "/notes/refactor/relationships/reconcile";
        let body = json!({ "direction": "alias-to-frontmatter" });
        let (status, preview) =
            send(&served, &device, Method::POST, route, Some("rel-1"), body).await;
        assert_eq!(status, StatusCode::OK, "{preview}");
        assert_eq!(preview["dry_run"], true, "{preview}");
        assert_eq!(preview["updated"], json!(["Projects/Roadmap.md"]));
        let roadmap = served.temporary.path().join("notes/Projects/Roadmap.md");
        assert!(!std::fs::read_to_string(&roadmap)
            .unwrap()
            .contains("depends_on:"));
        let (status, written) = send(
            &served,
            &device,
            Method::POST,
            route,
            Some("rel-2"),
            json!({ "direction": "alias-to-frontmatter", "dry_run": false, "no_commit": true }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{written}");
        assert_eq!(written["dry_run"], false);
        assert!(std::fs::read_to_string(&roadmap)
            .unwrap()
            .contains("depends_on:"));
        let (status, bad) = send(
            &served,
            &device,
            Method::POST,
            route,
            Some("rel-3"),
            json!({ "direction": "sideways" }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
        // The restricted registration has no refactor access, not even to preview.
        let (status, denied) = send(
            &served,
            &served.token,
            Method::POST,
            "/projects/refactor/relationships/reconcile",
            Some("rel-4"),
            json!({ "direction": "alias-to-frontmatter" }),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
    }

    /// A LanguageTool stand-in that finds nothing.
    fn quiet_language_tool() -> String {
        stub_server(
            "application/json",
            r#"{"language":{"code":"en-US"},"matches":[]}"#,
        )
    }

    /// A local HTTP server answering every request with `body`.
    fn stub_server(content_type: &'static str, body: &'static str) -> String {
        use std::io::{BufRead, BufReader, Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut reader = BufReader::new(stream);
                let mut length = 0;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                        break;
                    }
                    if let Some((name, value)) = line.split_once(':') {
                        if name.eq_ignore_ascii_case("content-length") {
                            length = value.trim().parse().unwrap_or(0);
                        }
                    }
                }
                let _ = reader.read_exact(&mut vec![0; length]);
                let _ = write!(
                    reader.into_inner(),
                    "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        base
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn language_checks_need_a_checker_and_network_access_and_apply_previews_by_default() {
        let served = served();
        let device = device(&served);
        let base = quiet_language_tool();
        if vulcan_app::WEB_ENABLED {
            let (status, unconfigured) = get(&served, &device, "/notes/lint/language").await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{unconfigured}");
            assert!(
                unconfigured.to_string().contains("language_check.endpoint"),
                "{unconfigured}"
            );

            for id in ["notes", "projects"] {
                std::fs::write(
                    served.temporary.path().join(id).join(".vulcan/config.toml"),
                    format!("[language_check]\nendpoint = \"{base}\"\nretries = 0\n"),
                )
                .unwrap();
            }
            let (status, report) = get(
                &served,
                &device,
                "/notes/lint/language?disabled_rules=A,B&picky=true",
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{report}");
            assert_eq!(report["endpoint"], base, "{report}");
            assert_eq!(report["summary"]["checked"], 3, "{report}");
            // The restricted registration's profile has no network access.
            let (status, denied) = get(&served, &served.token, "/projects/lint/language").await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
        } else {
            let (status, refused) = get(&served, &device, "/notes/lint/language").await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
            assert!(refused.to_string().contains("`web` feature"), "{refused}");
        }

        // Applying a report needs no checker; it previews by default.
        let goals = served.temporary.path().join("notes/Projects/Goals.md");
        let text = std::fs::read_to_string(&goals).unwrap();
        let start = text.find("goal").unwrap();
        let report = json!({
            "endpoint": base,
            "summary": {"notes": 1, "checked": 1, "requests": 1, "diagnostics": 1,
                "fixable": 1, "failed": 0, "skipped": 0},
            "files": [{
                "path": "Projects/Goals.md",
                "content_hash": vulcan_core::language_check::content_hash(&text),
                "languages": ["en-US"],
                "diagnostics": [{
                    "id": "d1", "line": 3, "column": 13, "start": start, "end": start + 4,
                    "text": "goal", "message": "Say aim.", "rule_id": "AIM",
                    "category_id": "STYLE", "class": "style", "replacements": ["aim"],
                    "fixable": true
                }]
            }],
            "failures": [],
            "skipped": []
        });
        let (status, preview) = send(
            &served,
            &device,
            Method::POST,
            "/notes/lint/apply",
            Some("lint-1"),
            json!({ "report": report, "accept": [{ "id": "d1" }] }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{preview}");
        assert_eq!(preview["dry_run"], true, "{preview}");
        assert_eq!(preview["applied"], 1, "{preview}");
        assert_eq!(std::fs::read_to_string(&goals).unwrap(), text);
        let (status, applied) = send(
            &served,
            &device,
            Method::POST,
            "/notes/lint/apply",
            Some("lint-2"),
            json!({ "report": report, "all": true, "dry_run": false, "no_commit": true }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{applied}");
        assert!(std::fs::read_to_string(&goals)
            .unwrap()
            .contains("A dashboard aim."));
        // The restricted registration may not write.
        let (status, denied) = send(
            &served,
            &served.token,
            Method::POST,
            "/projects/lint/apply",
            Some("lint-3"),
            json!({ "report": report, "all": true, "dry_run": false }),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn link_titles_previews_by_default_and_follows_the_profile() {
        let served = served();
        let device = device(&served);
        let base = stub_server(
            "text/html",
            "<html><head><title>Example Page</title></head></html>",
        );
        for id in ["notes", "projects"] {
            std::fs::write(
                served.temporary.path().join(id).join("Projects/Links.md"),
                format!("# Links\n\nSee {base}/page for more.\n"),
            )
            .unwrap();
        }
        // A read waits for the index to take in the new note.
        for (bearer, id) in [(&device, "notes"), (&served.token, "projects")] {
            let (status, _) = get(&served, bearer, &format!("/{id}/notes/Projects/Links.md")).await;
            assert_eq!(status, StatusCode::OK);
        }
        let links = served.temporary.path().join("notes/Projects/Links.md");
        let route = "/notes/refactor/link-titles";
        if vulcan_app::WEB_ENABLED {
            let (status, preview) = send(
                &served,
                &device,
                Method::POST,
                route,
                Some("lt-1"),
                json!({}),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{preview}");
            assert_eq!(preview["dry_run"], true, "{preview}");
            assert_eq!(preview["summary"]["titled"], 1, "{preview}");
            assert!(!std::fs::read_to_string(&links)
                .unwrap()
                .contains("[Example Page]"));
            let (status, written) = send(
                &served,
                &device,
                Method::POST,
                route,
                Some("lt-2"),
                json!({ "dry_run": false, "no_commit": true }),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{written}");
            assert!(std::fs::read_to_string(&links)
                .unwrap()
                .contains("[Example Page]"));
            // The restricted registration may not write the note.
            let (status, denied) = send(
                &served,
                &served.token,
                Method::POST,
                "/projects/refactor/link-titles",
                Some("lt-3"),
                json!({}),
            )
            .await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
        } else {
            let (status, refused) = send(
                &served,
                &device,
                Method::POST,
                route,
                Some("lt-1"),
                json!({}),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn rest_writes_run_the_cli_workflows_and_reads_see_them() {
        let served = served();
        let device = device(&served);
        let root = served.temporary.path().join("notes");
        let (status, created) = send(
            &served,
            &device,
            Method::POST,
            "/notes/notes",
            Some("create-1"),
            json!({ "path": "Inbox/Idea", "body": "A fresh idea.\n" }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{created}");
        let (status, set) = send(
            &served,
            &device,
            Method::PUT,
            "/notes/notes/Inbox/Idea.md",
            Some("set-1"),
            json!({ "content": "# Idea\n\nRevised idea.\n" }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{set}");
        let (status, patched) = send(
            &served,
            &device,
            Method::PATCH,
            "/notes/notes/Inbox/Idea.md",
            Some("patch-1"),
            json!({ "find": "Revised", "replace": "Patched" }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{patched}");
        let (status, appended) = send(
            &served,
            &device,
            Method::POST,
            "/notes/append/Inbox/Idea.md",
            Some("append-1"),
            json!({ "text": "One more line." }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{appended}");
        let idea = std::fs::read_to_string(root.join("Inbox/Idea.md")).unwrap();
        assert!(
            idea.contains("Patched idea.") && idea.contains("One more line."),
            "{idea}"
        );
        let (status, route_note) = send(
            &served,
            &device,
            Method::PATCH,
            "/notes/notes/Inbox/Idea.md",
            Some("patch-2"),
            json!({ "note": "Projects/Plan.md", "find": "a", "replace": "b" }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{route_note}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn rest_moves_captures_deletes_and_scans_reach_the_index() {
        let served = served();
        let device = device(&served);
        let root = served.temporary.path().join("notes");
        // A move rewrites the links to the note.
        let (status, moved) = send(
            &served,
            &device,
            Method::POST,
            "/notes/move",
            Some("move-1"),
            json!({ "source": "Projects/Goals.md", "destination": "Projects/Archive/Goals.md" }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{moved}");
        assert!(root.join("Projects/Archive/Goals.md").exists());
        let plan = std::fs::read_to_string(root.join("Projects/Plan.md")).unwrap();
        // The link is rewritten in the vault's link style: the shortest
        // unique form of the new location.
        assert!(
            !plan.contains("[[Projects/Goals]]") && plan.contains("[[Goals]]"),
            "{plan}"
        );
        assert_eq!(moved["rewritten_files"][0]["path"], "Projects/Plan.md");

        let (status, captured) = send(
            &served,
            &device,
            Method::POST,
            "/notes/inbox",
            Some("inbox-1"),
            json!({ "text": "Call the plumber" }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{captured}");
        let inbox = captured["path"].as_str().unwrap();
        assert!(std::fs::read_to_string(root.join(inbox))
            .unwrap()
            .contains("Call the plumber"));

        let (status, deleted) = send(
            &served,
            &device,
            Method::DELETE,
            "/notes/notes/Projects/Archive/Goals.md",
            Some("delete-1"),
            json!({}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{deleted}");
        assert!(!root.join("Projects/Archive/Goals.md").exists());

        let (status, scanned) = send(
            &served,
            &device,
            Method::POST,
            "/notes/scan",
            Some("scan-1"),
            json!({}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{scanned}");
        // Reads see the writes.
        let (status, found) = get(&served, &device, "/notes/search?q=plumber").await;
        assert_eq!(status, StatusCode::OK, "{found}");
        assert_eq!(hit_paths(&found), [inbox.to_string()]);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn metabind_routes_list_set_apply_and_press() {
        let served = served();
        let device = device(&served);
        let root = served.temporary.path().join("notes");
        std::fs::write(
            root.join("Hero.md"),
            concat!(
                "---\nlevel: 2\n---\n",
                "`INPUT[slider(minValue(1), maxValue(5)):level]` `VIEW[Level {level}][text:label]`\n\n",
                "```meta-bind-button\nlabel: Max\nid: max\naction:\n",
                "  type: updateMetadata\n  bindTarget: level\n  value: 5\n```\n",
            ),
        )
        .unwrap();
        let (status, scanned) = send(
            &served,
            &device,
            Method::POST,
            "/notes/scan",
            Some("mb-scan"),
            json!({}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{scanned}");

        let (status, fields) = get(&served, &device, "/notes/metabind/fields/Hero.md").await;
        assert_eq!(status, StatusCode::OK, "{fields}");
        assert_eq!(fields["fields"][0]["outcome"]["display"], json!("2 / 5"));

        let (status, refused) = send(
            &served,
            &device,
            Method::POST,
            "/notes/metabind/set/Hero.md",
            Some("mb-set-0"),
            json!({ "target": "level", "value": "9" }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
        let (status, set) = send(
            &served,
            &device,
            Method::POST,
            "/notes/metabind/set/Hero.md",
            Some("mb-set-1"),
            json!({ "target": "level", "value": "3", "no_commit": true }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{set}");
        assert_eq!(set["changes"][0]["after"], json!(3));
        assert!(std::fs::read_to_string(root.join("Hero.md"))
            .unwrap()
            .contains("level: 3"));

        let (status, pressed) = send(
            &served,
            &device,
            Method::POST,
            "/notes/metabind/press/Hero.md",
            Some("mb-press"),
            json!({ "button": "max", "no_commit": true }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{pressed}");
        assert_eq!(pressed["written"], json!(["Hero.md"]));
        let (status, applied) = send(
            &served,
            &device,
            Method::POST,
            "/notes/metabind/apply/Hero.md",
            Some("mb-apply"),
            json!({ "no_commit": true }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{applied}");
        let hero = std::fs::read_to_string(root.join("Hero.md")).unwrap();
        assert!(
            hero.contains("level: 5") && hero.contains("label: Level 5"),
            "{hero}"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn graph_bindings_reports_the_projection_with_filters() {
        let served = served();
        let device = device(&served);
        for (path, remote) in [("Projects/Published", "doc-1"), ("Private/Copy", "doc-1")] {
            let (status_code, created) = send(
                &served,
                &device,
                Method::POST,
                "/notes/notes",
                Some(&format!("create-{path}")),
                json!({ "path": path, "frontmatter": { "vulcan": { "bindings": [
                    { "route": "nowhere", "remote_id": remote, "relation": "publication" }
                ] } } }),
            )
            .await;
            assert_eq!(status_code, StatusCode::OK, "{created}");
        }
        let (status, bindings) = get(&served, &device, "/notes/graph/bindings").await;
        assert_eq!(status, StatusCode::OK, "{bindings}");
        assert_eq!(bindings["summary"]["edges"], 2, "{bindings}");
        assert_eq!(bindings["edges"][0]["edge"], "published_to");
        assert_eq!(bindings["edges"][0]["issues"], json!(["unknown-route"]));
        let (status, scoped) = get(
            &served,
            &device,
            "/notes/graph/bindings?note=Projects/Published.md&issue=unknown-route",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{scoped}");
        assert_eq!(scoped["summary"]["edges"], 1, "{scoped}");
        let (status, _) = get(&served, &device, "/notes/graph/bindings?edge=sideways").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn graph_relationships_filters_and_applies_the_registration_profile() {
        let served = served();
        let device = device(&served);
        for id in ["notes", "projects"] {
            let vault = served.temporary.path().join(id);
            std::fs::write(
                vault.join(".vulcan/config.toml"),
                "[[relationships.types]]\nkey = \"depends_on\"\n",
            )
            .unwrap();
            std::fs::write(
                vault.join("Projects/Roadmap.md"),
                "# Roadmap\n\n[[Projects/Plan|@depends_on]] and [[Private/Diary|@depends_on]].\n",
            )
            .unwrap();
        }
        let (status, all) = get(&served, &device, "/notes/graph/relationships").await;
        assert_eq!(status, StatusCode::OK, "{all}");
        assert_eq!(all["edges"].as_array().unwrap().len(), 2, "{all}");
        assert_eq!(all["types"][0]["count"], 2, "{all}");
        let (status, grouped) = get(
            &served,
            &device,
            "/notes/graph/relationships?type=depends_on&target=Projects/Plan.md&group_by=target",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{grouped}");
        assert_eq!(grouped["groups"][0]["key"], "Projects/Plan.md", "{grouped}");
        assert_eq!(grouped["groups"][0]["count"], 1, "{grouped}");
        // The restricted registration leaves out the edge to `Private/`.
        let (status, restricted) =
            get(&served, &served.token, "/projects/graph/relationships").await;
        assert_eq!(status, StatusCode::OK, "{restricted}");
        assert_eq!(
            restricted["edges"].as_array().unwrap().len(),
            1,
            "{restricted}"
        );
        assert_eq!(restricted["edges"][0]["target_path"], "Projects/Plan.md");
        for bad in ["?origin=sideways", "?group_by=colour", "?type=parent"] {
            let (status, _) = get(
                &served,
                &device,
                &format!("/notes/graph/relationships{bad}"),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn bulk_updates_and_graph_reports_answer_like_the_cli() {
        let served = served();
        let device = device(&served);
        let root = served.temporary.path().join("notes");
        for (path, status) in [
            ("Tasks/One", "draft"),
            ("Tasks/Two", "draft"),
            ("Tasks/Three", "done"),
        ] {
            let (status_code, created) = send(
                &served,
                &device,
                Method::POST,
                "/notes/notes",
                Some(&format!("create-{path}")),
                json!({ "path": path, "frontmatter": { "status": status, "priority": "high" } }),
            )
            .await;
            assert_eq!(status_code, StatusCode::OK, "{created}");
        }
        let (status, missing_filter) = send(
            &served,
            &device,
            Method::POST,
            "/notes/update",
            Some("update-0"),
            json!({ "where": [], "set": { "status": "done" } }),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{missing_filter}");
        let (status, updated) = send(
            &served,
            &device,
            Method::POST,
            "/notes/update",
            Some("update-1"),
            json!({ "where": ["status = draft"], "set": { "status": "done" }, "unset": ["priority"] }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{updated}");
        assert_eq!(updated["changes"][0]["files"].as_array().unwrap().len(), 2);
        let one = std::fs::read_to_string(root.join("Tasks/One.md")).unwrap();
        assert!(
            one.contains("status: done") && !one.contains("priority"),
            "{one}"
        );
        let three = std::fs::read_to_string(root.join("Tasks/Three.md")).unwrap();
        assert!(
            three.contains("priority"),
            "the unmatched note keeps its properties"
        );
        let (status, denied) = send(
            &served,
            &served.token,
            Method::POST,
            "/projects/update",
            Some("update-2"),
            json!({ "where": ["file.name = Plan"], "set": { "status": "done" } }),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");

        let (status, dead_ends) = get(&served, &device, "/notes/graph/dead-ends").await;
        assert_eq!(status, StatusCode::OK, "{dead_ends}");
        let direct = vulcan_core::query_graph_dead_ends_with_filter(
            &vulcan_core::VaultPaths::new(&root),
            None,
        )
        .unwrap();
        assert_eq!(dead_ends, json!(direct));
        let (status, components) = get(&served, &device, "/notes/graph/components").await;
        assert_eq!(status, StatusCode::OK, "{components}");
        let (status, _) = get(&served, &device, "/notes/graph/unknown").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn health_and_metrics_report_the_notification_outbox() {
        use vulcan_app::notify::outbox::Outbox;
        use vulcan_app::notify::{
            DeliveryError, Notification, NotificationDetail, NotificationKind, NotificationLevel,
            PlannedDelivery,
        };
        let served = served();
        let (status, health) = get(&served, &served.token, "/health").await;
        assert_eq!(status, StatusCode::OK, "{health}");
        assert_eq!(health["notify"]["present"], false, "{health}");
        assert_eq!(health["notify"]["pending"], 0);

        let root = served.temporary.path().join("notify-state");
        let mut outbox = Outbox::open(&root).unwrap();
        let mut record = Notification::new(
            NotificationKind::External,
            NotificationLevel::Notify,
            "eric",
            "projects",
            "ingress:1",
            "Disk full",
            "Body",
        );
        record.created_ms -= 120_000;
        outbox
            .enqueue(
                &record,
                &[PlannedDelivery {
                    channel: "email".to_string(),
                    detail: NotificationDetail::Full,
                    quiet: false,
                }],
                record.created_ms,
            )
            .unwrap();
        outbox
            .record_channel_failure(
                "email",
                &DeliveryError::Retryable("smtp.example.org refused".to_string()),
                record.created_ms,
            )
            .unwrap();

        let (_, health) = get(&served, &served.token, "/health").await;
        let notify = &health["notify"];
        assert_eq!(notify["present"], true, "{health}");
        assert_eq!(notify["pending"], 1);
        assert_eq!(notify["failed"], 0);
        assert!(notify["oldest_pending_age_seconds"].as_u64().unwrap() >= 120);
        assert_eq!(notify["channels"][0]["channel"], "email");
        assert_eq!(notify["channels"][0]["failing"], true);
        // Only the device's own credential sees failure messages.
        assert!(notify["channels"][0].get("last_error").is_none());
        let (_, health) = get(&served, &device(&served), "/health").await;
        assert!(health["notify"]["channels"][0]["last_error"]
            .as_str()
            .unwrap()
            .contains("refused"));

        // A scraper sends its bearer token without the protocol header.
        let scrape = |bearer: Option<String>| {
            let mut request = HttpRequest::builder().uri("/metrics");
            if let Some(bearer) = bearer {
                request = request.header(AUTHORIZATION, format!("Bearer {bearer}"));
            }
            crate::http::companion_router(served.state.clone())
                .oneshot(request.body(Body::empty()).unwrap())
        };
        let response = scrape(Some(served.token.clone())).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(response.headers()[axum::http::header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("text/plain; version=0.0.4"));
        let text = String::from_utf8(
            axum::body::to_bytes(response.into_body(), 1024 * 1024)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap();
        for line in [
            "vulcan_daemon_up 1",
            "vulcan_notify_outbox_present 1",
            "vulcan_notify_outbox_pending 1",
            "vulcan_notify_outbox_failed 0",
            "vulcan_notify_channel_failing{channel=\"email\"} 1",
        ] {
            assert!(
                text.lines().any(|candidate| candidate == line),
                "{line}\n{text}"
            );
        }
        assert!(text.contains("vulcan_daemon_vault_healthy{vault=\"projects\"}"));
        assert!(
            !text.contains("vault=\"notes\""),
            "a token sees its vault only"
        );
        assert!(text.contains("vulcan_notify_outbox_oldest_pending_age_seconds "));
        assert!(!text.contains("refused"));
        let response = scrape(None).await.unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn health_and_openapi_describe_the_rest_surface() {
        let served = served();
        let (status, health) = get(&served, &served.token, "/health").await;
        assert_eq!(status, StatusCode::OK, "{health}");
        let ids = health["vaults"]
            .as_array()
            .unwrap()
            .iter()
            .map(|vault| vault["id"].as_str().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(ids, ["projects"]);
        assert_eq!(health["vaults"][0]["served"], true);
        let components = &health["vaults"][0]["watcher"]["components"];
        for component in ["observer", "index", "auto-commit"] {
            assert_eq!(
                components[component]["running"], true,
                "{component}: {health}"
            );
        }
        assert_eq!(health["vaults"][0]["healthy"], true, "{health}");
        assert_eq!(health["healthy"], true);
        // `/health` reports the cache as it is, without an index barrier, so a
        // watcher event that lands after the first scan shows as `dirty`.
        let cache_state = health["vaults"][0]["cache"]["state"].as_str().unwrap();
        assert!(matches!(cache_state, "fresh" | "dirty"), "{health}");

        let (status, one) = get(&served, &served.token, "/projects/health").await;
        assert_eq!(status, StatusCode::OK, "{one}");
        assert_eq!(one["id"], "projects");
        assert_eq!(one["watcher"]["components"]["index"]["running"], true);
        let (status, _) = get(&served, &served.token, "/notes/health").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _) = get(&served, &device(&served), "/missing/health").await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        let (status, document) = get(&served, &served.token, "/openapi.json").await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(document["openapi"], "3.1.0");
        for route in [
            "/{id}/search",
            "/{id}/notes",
            "/{id}/notes/{path}",
            "/{id}/backlinks/{path}",
            "/{id}/graph/path",
            "/health",
        ] {
            assert!(document["paths"].get(route).is_some(), "{route}");
        }
        assert_eq!(
            document["components"]["securitySchemes"]["bearer"]["scheme"],
            "bearer"
        );
        for (route, method) in [
            ("/{id}/notes", "post"),
            ("/{id}/notes/{path}", "put"),
            ("/{id}/notes/{path}", "patch"),
            ("/{id}/notes/{path}", "delete"),
            ("/{id}/notes/{path}", "get"),
            ("/{id}/move", "post"),
        ] {
            assert!(
                document["paths"][route].get(method).is_some(),
                "{method} {route}"
            );
        }
        // Every documented per-vault route is one a vault token can reach.
        for route in document["paths"].as_object().unwrap().keys() {
            let concrete = route.replace("{id}", "projects").replace("{path}", "A.md");
            assert!(
                vault_principal_reaches(&Method::GET, &concrete, "projects"),
                "{route}"
            );
        }
    }

    /// A request with only the given headers, for clients that cannot send
    /// the protocol header; returns the status, headers, and body text.
    async fn raw_get(
        served: &Served,
        uri: &str,
        headers: &[(axum::http::HeaderName, String)],
    ) -> (StatusCode, axum::http::HeaderMap, String) {
        let mut builder = HttpRequest::builder().uri(uri);
        for (name, value) in headers {
            builder = builder.header(name, value);
        }
        let response = crate::http::companion_router(served.state.clone())
            .oneshot(builder.body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let body = axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024)
            .await
            .unwrap();
        (status, headers, String::from_utf8(body.to_vec()).unwrap())
    }

    #[tokio::test(flavor = "multi_thread")]
    #[allow(clippy::too_many_lines)] // One token walked through every feed and refusal.
    async fn feed_tokens_read_only_the_task_calendar_under_the_profile() {
        use base64::Engine as _;
        let served = served();
        let vault_root = served.temporary.path().join("projects");
        for (path, title) in [
            ("Projects/Renew.md", "Renew passport"),
            ("Private/Secret.md", "Secret errand"),
        ] {
            std::fs::write(
                vault_root.join(path),
                format!("---\ntitle: {title}\nstatus: open\ndue: 2026-04-10\ntags: [task]\n---\n"),
            )
            .unwrap();
        }
        let projects = served
            .state
            .registry
            .show(&WikiId::parse("projects").unwrap())
            .unwrap();
        let feed = served
            .state
            .api_tokens
            .as_ref()
            .unwrap()
            .create(
                projects.registration.registration_id,
                "projects",
                None,
                crate::api_tokens::ApiTokenScope::Feed,
                false,
            )
            .unwrap()
            .token
            .unwrap();
        let window = "from=2026-04-01&to=2026-04-30";

        // In the URL, with no protocol header, as a calendar app subscribes.
        let (status, headers, body) = raw_get(
            &served,
            &format!("/projects/tasks.ics?{window}&token={feed}"),
            &[],
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            headers[axum::http::header::CONTENT_TYPE],
            "text/calendar; charset=utf-8"
        );
        assert!(body.starts_with("BEGIN:VCALENDAR\r\n"), "{body}");
        assert!(body.contains("SUMMARY:Renew passport\r\n"), "{body}");
        assert!(body.contains("X-WR-CALNAME:projects tasks\r\n"), "{body}");
        // The registration's profile reads only `Projects/`.
        assert!(!body.contains("Secret errand"), "{body}");

        // As the Basic-auth password; the user name is ignored.
        let credentials =
            base64::engine::general_purpose::STANDARD.encode(format!("calendar:{feed}"));
        let (status, _, body) = raw_get(
            &served,
            &format!("/projects/tasks.ics?{window}&name=Errands"),
            &[(AUTHORIZATION, format!("Basic {credentials}"))],
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(body.contains("X-WR-CALNAME:Errands\r\n"), "{body}");

        // The agenda feed takes the same feed token and carries the tasks.
        let (status, headers, body) = raw_get(
            &served,
            &format!("/projects/agenda.ics?{window}&token={feed}"),
            &[],
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(
            headers[axum::http::header::CONTENT_TYPE],
            "text/calendar; charset=utf-8"
        );
        assert!(body.contains("SUMMARY:Renew passport\r\n"), "{body}");
        assert!(body.contains("X-WR-CALNAME:projects agenda\r\n"), "{body}");
        assert!(!body.contains("Secret errand"), "{body}");

        // A vault token or the bearer header reaches the feed as usual.
        let (status, _, _) = raw_get(
            &served,
            &format!("/projects/tasks.ics?{window}"),
            &[(AUTHORIZATION, format!("Bearer {}", served.token))],
        )
        .await;
        assert_eq!(status, StatusCode::OK);

        // A feed token reaches nothing else, not even as a bearer token.
        let (status, _) = get(&served, &feed, "/projects/search?q=plan").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _, _) = raw_get(&served, &format!("/notes/tasks.ics?token={feed}"), &[]).await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        // Only a feed token may ride in the URL or a password.
        for credential in [served.token.clone(), device(&served)] {
            let (status, headers, _) = raw_get(
                &served,
                &format!("/projects/tasks.ics?token={credential}"),
                &[],
            )
            .await;
            assert_eq!(status, StatusCode::UNAUTHORIZED);
            assert!(headers
                .get(axum::http::header::WWW_AUTHENTICATE)
                .is_some_and(|value| value.to_str().unwrap().starts_with("Basic ")));
        }
        let (status, _, _) = raw_get(&served, "/projects/tasks.ics", &[]).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        // Other routes still need the protocol header, whatever the token.
        let (status, _, _) = raw_get(
            &served,
            &format!("/projects/search?q=plan&token={feed}"),
            &[],
        )
        .await;
        assert_eq!(status, StatusCode::UPGRADE_REQUIRED);
    }

    /// A webcal source `team` with a design review on 2026-12-03 attended by
    /// Kim, and a `carddav` source `people` with Kim's card, in both vaults.
    fn write_calendar_sources(served: &Served) {
        use vulcan_app::pim::replica::{replica_path, Replica, Resource};
        for id in ["notes", "projects"] {
            let root = served.temporary.path().join(id);
            std::fs::write(
                root.join(".vulcan/config.toml"),
                "[integrations.routes.team]\nconnector = \"webcal\"\nprofile = \"team\"\ndirection = \"pull\"\nauthority = \"remote\"\n\
                 [integrations.routes.people]\nconnector = \"carddav\"\nprofile = \"people\"\ndirection = \"pull\"\nauthority = \"remote\"\n",
            )
            .unwrap();
            std::fs::write(
                root.join("Projects/Kim.md"),
                "---\nemail: kim@example.invalid\n---\n",
            )
            .unwrap();
            let paths = vulcan_core::VaultPaths::new(&root);
            for (name, body) in [
                ("team", "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:review\r\nDTSTART:20261203T120000Z\r\nSUMMARY:Design review\r\nATTENDEE:mailto:kim@example.invalid\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"),
                ("people", "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:kim\r\nFN:Kim\r\nEMAIL:kim@example.invalid\r\nEND:VCARD\r\n"),
            ] {
                Replica::open(&replica_path(&paths, name))
                    .unwrap()
                    .replace_all(
                        &[Resource {
                            href: "item".into(),
                            etag: None,
                            body: body.as_bytes().to_vec(),
                        }],
                        &[],
                    )
                    .unwrap();
            }
            vulcan_core::scan_vault(&paths, vulcan_core::ScanMode::Full).unwrap();
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn calendar_routes_serve_sources_under_the_profile() {
        let served = served();
        write_calendar_sources(&served);
        let token = device(&served);

        let (status, agenda) = get(
            &served,
            &token,
            "/notes/calendar/agenda?from=2026-12-01&to=2026-12-31",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{agenda}");
        assert_eq!(agenda["occurrences"][0]["summary"], "Design review");
        assert_eq!(agenda["reproducible"], false);
        let (status, generations) = get(&served, &token, "/notes/calendar/generations").await;
        assert_eq!(status, StatusCode::OK, "{generations}");
        assert_eq!(
            generations["sources"],
            serde_json::json!([
                { "source": "people", "refreshed_unix_seconds": null, "generation": 0 },
                { "source": "team", "refreshed_unix_seconds": null, "generation": 0 },
            ])
        );
        let (status, person) = get(
            &served,
            &token,
            "/notes/contacts/person?path=Projects/Kim.md&from=2026-12-01&to=2026-12-31",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{person}");
        assert_eq!(person["contacts"][0]["uid"], "kim");
        assert_eq!(person["events"][0]["summary"], "Design review");

        // `projects` reads only `Projects/` and names no sources.
        let (status, hidden) = get(
            &served,
            &token,
            "/projects/calendar/agenda?from=2026-12-01&to=2026-12-31",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{hidden}");
        assert_eq!(hidden["occurrences"], serde_json::json!([]));
        let (status, hidden) = get(&served, &token, "/projects/calendar/generations").await;
        assert_eq!(status, StatusCode::OK, "{hidden}");
        assert_eq!(hidden["sources"], serde_json::json!([]));
        let (status, _) = get(
            &served,
            &token,
            "/notes/calendar/agenda?from=2026-12-31&to=2026-12-01",
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, _) = get(&served, &token, "/notes/contacts/person?path=../x.md").await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    /// The documented proxy for the companion's remote views.
    const REMOTE_VIEWS_CADDYFILE: &str =
        include_str!("../../integrations/obsidian-vulcan/proxy/Caddyfile");

    /// Whether the documented proxy forwards `method path`: its `@views`
    /// matcher names the methods and exact paths it lets through.
    fn proxy_forwards(method: &Method, path_and_query: &str) -> bool {
        let block = REMOTE_VIEWS_CADDYFILE
            .split("@views {")
            .nth(1)
            .and_then(|rest| rest.split('}').next())
            .expect("the Caddyfile has an @views matcher");
        let words = |directive: &str| -> Vec<String> {
            block
                .lines()
                .map(str::trim)
                .filter_map(|line| line.strip_prefix(directive))
                .flat_map(str::split_whitespace)
                .map(str::to_string)
                .collect()
        };
        let path = path_and_query.split('?').next().unwrap_or_default();
        words("method ")
            .iter()
            .any(|allowed| allowed == method.as_str())
            && words("path ").iter().any(|allowed| allowed == path)
    }

    /// A request through the documented proxy: what it does not forward
    /// answers 404 without reaching the daemon.
    async fn through_proxy(
        served: &Served,
        method: Method,
        bearer: &str,
        uri: &str,
    ) -> (StatusCode, Value) {
        if !proxy_forwards(&method, uri) {
            return (StatusCode::NOT_FOUND, Value::Null);
        }
        call(served, method, bearer, uri).await
    }

    /// `method uri` with a write body and a fresh idempotency key.
    async fn call(served: &Served, method: Method, bearer: &str, uri: &str) -> (StatusCode, Value) {
        let key = Ulid::new().to_string();
        let body = serde_json::json!({ "path": "Inbox/Remote", "body": "x", "text": "x" });
        send(served, bearer, method, uri, Some(&key), body).await
    }

    #[test]
    fn the_documented_proxy_forwards_only_the_view_reads() {
        for path in [
            "/capabilities",
            "/notes/calendar/agenda?from=2026-12-01&to=2026-12-08",
            "/notes/calendar/generations",
            "/notes/contacts/person?path=People/Kim.md",
        ] {
            assert!(proxy_forwards(&Method::GET, path), "{path}");
            assert!(!proxy_forwards(&Method::POST, path), "{path}");
        }
        for path in [
            "/events",
            "/vaults",
            "/jobs",
            "/notes/sync",
            "/notes/sync/status",
            "/notes/notes",
            "/notes/notes/Secret.md",
            "/notes/search?q=x",
            "/notes/agenda.ics",
            "/notes/calendar/agenda/extra",
            "/projects/calendar/agenda",
        ] {
            assert!(!proxy_forwards(&Method::GET, path), "{path}");
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    #[allow(clippy::too_many_lines)] // One token walked through the proxy and every refusal.
    async fn read_tokens_serve_the_remote_views_through_the_documented_proxy() {
        let served = served();
        write_calendar_sources(&served);
        let notes = served
            .state
            .registry
            .show(&WikiId::parse("notes").unwrap())
            .unwrap();
        let read = served
            .state
            .api_tokens
            .as_ref()
            .unwrap()
            .create(
                notes.registration.registration_id,
                "notes",
                Some("remote agenda"),
                crate::api_tokens::ApiTokenScope::Read,
                false,
            )
            .unwrap()
            .token
            .unwrap();

        // The companion first asks what its credential is.
        let (status, capabilities) =
            through_proxy(&served, Method::GET, &read, "/capabilities").await;
        assert_eq!(status, StatusCode::OK, "{capabilities}");
        assert_eq!(
            capabilities["credential"],
            serde_json::json!({ "scope": "read", "wiki_id": "notes" })
        );
        let (_, capabilities) = call(&served, Method::GET, &served.token, "/capabilities").await;
        assert_eq!(
            capabilities["credential"],
            serde_json::json!({ "scope": "vault", "wiki_id": "projects" })
        );
        let (_, capabilities) = call(&served, Method::GET, &device(&served), "/capabilities").await;
        assert_eq!(
            capabilities["credential"],
            serde_json::json!({ "scope": "device" })
        );

        // The views' reads pass the proxy and answer as on loopback.
        let (status, agenda) = through_proxy(
            &served,
            Method::GET,
            &read,
            "/notes/calendar/agenda?from=2026-12-01&to=2026-12-31",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{agenda}");
        assert_eq!(agenda["occurrences"][0]["summary"], "Design review");
        let (status, generations) =
            through_proxy(&served, Method::GET, &read, "/notes/calendar/generations").await;
        assert_eq!(status, StatusCode::OK, "{generations}");
        assert_eq!(generations["sources"].as_array().unwrap().len(), 2);
        let (status, person) = through_proxy(
            &served,
            Method::GET,
            &read,
            "/notes/contacts/person?path=Projects/Kim.md&from=2026-12-01&to=2026-12-31",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{person}");
        assert_eq!(person["contacts"][0]["uid"], "kim");
        assert_eq!(person["events"][0]["summary"], "Design review");

        // Nothing else passes the proxy, whatever the credential.
        for (method, uri) in [
            (Method::POST, "/notes/notes"),
            (Method::POST, "/notes/sync"),
            (Method::GET, "/notes/sync/status"),
            (Method::GET, "/notes/search?q=Kim"),
            (Method::GET, "/vaults"),
        ] {
            for credential in [read.clone(), device(&served)] {
                let (status, _) = through_proxy(&served, method.clone(), &credential, uri).await;
                assert_eq!(status, StatusCode::NOT_FOUND, "{method} {uri}");
            }
        }

        // Behind the proxy, the token itself refuses every write, even under
        // a profile that allows them.
        for (method, uri) in [
            (Method::POST, "/notes/notes"),
            (Method::POST, "/notes/inbox"),
            (Method::POST, "/notes/scan"),
            (Method::PUT, "/notes/notes/Projects/Kim.md"),
            (Method::PATCH, "/notes/notes/Projects/Kim.md"),
            (Method::DELETE, "/notes/notes/Projects/Kim.md"),
        ] {
            let (status, error) = call(&served, method.clone(), &read, uri).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{method} {uri}: {error}");
            assert_eq!(
                error["detail"], "this API token is read-only",
                "{method} {uri}"
            );
        }
        assert!(!served
            .temporary
            .path()
            .join("notes/Inbox/Remote.md")
            .exists());
        // Its reads reach the rest of its vault's REST routes, and nothing of
        // other vaults or the device's sync administration.
        let (status, _) = call(&served, Method::GET, &read, "/notes/search?q=Kim").await;
        assert_eq!(status, StatusCode::OK);
        let (status, _) = call(
            &served,
            Method::GET,
            &read,
            "/projects/calendar/generations",
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, _) = call(&served, Method::GET, &read, "/notes/sync/status").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[test]
    fn task_feed_requests_are_recognised_by_method_and_path() {
        assert_eq!(
            task_feed_wiki(&Method::GET, "/notes/tasks.ics"),
            Some("notes")
        );
        assert_eq!(task_feed_wiki(&Method::POST, "/notes/tasks.ics"), None);
        assert_eq!(
            task_feed_wiki(&Method::GET, "/notes/agenda.ics"),
            Some("notes")
        );
        for path in [
            "/tasks.ics",
            "//tasks.ics",
            "/notes/tasks.ics/x",
            "/notes/tasks",
        ] {
            assert_eq!(task_feed_wiki(&Method::GET, path), None, "{path}");
        }
    }

    #[test]
    fn a_vault_principal_reaches_only_its_own_rest_routes() {
        let get = Method::GET;
        for path in ["/capabilities", "/health", "/vaults", "/openapi.json"] {
            assert!(vault_principal_reaches(&get, path, "notes"), "{path}");
        }
        assert!(!vault_principal_reaches(&Method::POST, "/vaults", "notes"));
        for path in [
            "/notes/search",
            "/notes/notes/Projects/Plan.md",
            "/notes/graph/stats",
            "/notes/history/Home.md",
        ] {
            assert!(vault_principal_reaches(&get, path, "notes"), "{path}");
        }
        for path in [
            "/other/search",
            "/notes/sync/status",
            "/notes/sync/pause",
            "/notes/ops/query",
            "/jobs/1",
            "/events",
            "/shutdown",
            "/sync",
            "/notes",
        ] {
            assert!(!vault_principal_reaches(&get, path, "notes"), "{path}");
        }
    }

    #[test]
    fn principals_see_their_wikis_and_scope_idempotency_keys() {
        let vault = Principal::Vault {
            wiki_id: "notes".to_string(),
            registration_id: Ulid::new(),
            token_id: Ulid::new(),
            read_only: false,
        };
        assert!(vault.sees_wiki("notes"));
        assert!(!vault.sees_wiki("other"));
        assert!(Principal::Device.sees_wiki("other"));
        assert_ne!(
            vault.idempotency_scope("companion"),
            Principal::Device.idempotency_scope("companion")
        );
    }

    /// Signs `body` as a webhook sender would, for `now`.
    #[cfg(feature = "web")]
    fn webhook_signature(secret: &[u8], body: &[u8]) -> String {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let mut message = now.to_string().into_bytes();
        message.push(b'.');
        message.extend_from_slice(body);
        let signature = crate::rest_integrations::hex_encode(
            &crate::rest_integrations::hmac_sha256(secret, &message),
        );
        format!("t={now},s={signature}")
    }

    #[cfg(feature = "web")]
    #[tokio::test(flavor = "multi_thread")]
    #[allow(clippy::too_many_lines)]
    async fn the_daemon_holds_live_hedgedoc_sessions_until_stopped_or_shut_down() {
        let hedgedoc = hedgesync_testserver::TestServer::start();
        hedgedoc.add_note("plan", "one\n");
        hedgedoc.add_note("goals", "goals\n");
        let url = hedgedoc.url().trim_end_matches('/').to_string();
        let served = served();
        let device = device(&served);
        let vault = served.temporary.path().join("notes");
        std::fs::write(
            vault.join(".vulcan/config.toml"),
            format!(
                "[integrations.hedgedoc.profiles.pad]\nserver_url = '{url}'\ncookie_store = false\n"
            ),
        )
        .unwrap();
        std::fs::write(vault.join("Projects/Plan.md"), "---\nhedgedoc: plan\n---\n").unwrap();
        std::fs::write(
            vault.join("Projects/Goals.md"),
            "---\nhedgedoc: goals\n---\n",
        )
        .unwrap();
        let body_of = |name: &str| std::fs::read_to_string(vault.join(name)).unwrap();

        let (status, started) = send(
            &served,
            &device,
            Method::POST,
            "/notes/integrations/hedgedoc/sessions",
            None,
            json!({ "note": "Projects/Plan.md" }),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{started}");
        assert_eq!(started["path"], "Projects/Plan.md");
        assert_eq!(
            body_of("Projects/Plan.md"),
            "---\nhedgedoc: plan\n---\none\n"
        );
        // A second session on the same note is refused.
        let (status, again) = send(
            &served,
            &device,
            Method::POST,
            "/notes/integrations/hedgedoc/sessions",
            None,
            json!({ "note": "Projects/Plan.md" }),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{again}");

        let (status, sessions) =
            get(&served, &device, "/notes/integrations/hedgedoc/sessions").await;
        assert_eq!(status, StatusCode::OK, "{sessions}");
        assert_eq!(sessions[0]["holder"], "daemon", "{sessions}");

        hedgedoc.edit("plan", "one\ntwo\n");
        let deadline = std::time::Instant::now()
            + vulcan_test_support::patient(std::time::Duration::from_secs(10));
        while !body_of("Projects/Plan.md").ends_with("one\ntwo\n") {
            assert!(
                std::time::Instant::now() < deadline,
                "the remote edit never arrived"
            );
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }

        let (status, stopped) = send(
            &served,
            &device,
            Method::POST,
            "/notes/integrations/hedgedoc/sessions/stop",
            None,
            json!({ "note": "Projects/Plan.md" }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{stopped}");
        assert_eq!(stopped["stopped"], true);
        let (status, _) = send(
            &served,
            &device,
            Method::POST,
            "/notes/integrations/hedgedoc/sessions/stop",
            None,
            json!({ "note": "Projects/Plan.md" }),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        // Shutdown ends the sessions still running.
        let (status, started) = send(
            &served,
            &device,
            Method::POST,
            "/notes/integrations/hedgedoc/sessions",
            None,
            json!({ "note": "Projects/Goals.md" }),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{started}");
        assert_eq!(served.state.live_sessions.len(), 1);
        let sessions = std::sync::Arc::clone(&served.state.live_sessions);
        tokio::task::spawn_blocking(move || sessions.stop_all())
            .await
            .unwrap();
        assert!(served.state.live_sessions.is_empty());
        let (_, sessions) = get(&served, &device, "/notes/integrations/hedgedoc/sessions").await;
        assert_eq!(sessions, json!([]));

        // Notes outside the registration's profile cannot be shared.
        let projects = served.temporary.path().join("projects");
        std::fs::write(
            projects.join(".vulcan/config.toml"),
            format!(
                "[integrations.hedgedoc.profiles.pad]\nserver_url = '{url}'\ncookie_store = false\n"
            ),
        )
        .unwrap();
        std::fs::write(
            projects.join("Private/Diary.md"),
            "---\nhedgedoc: plan\n---\n",
        )
        .unwrap();
        let (status, refused) = send(
            &served,
            &device,
            Method::POST,
            "/projects/integrations/hedgedoc/sessions",
            None,
            json!({ "note": "Private/Diary.md" }),
        )
        .await;
        assert!(status.is_client_error(), "{status} {refused}");
        assert!(!refused.to_string().contains("profile `"), "{refused}");
        assert_eq!(
            std::fs::read_to_string(projects.join("Private/Diary.md")).unwrap(),
            "---\nhedgedoc: plan\n---\n"
        );
    }

    #[cfg(feature = "web")]
    #[tokio::test(flavor = "multi_thread")]
    async fn signed_webhooks_trigger_the_source_watcher_for_calendar_sources() {
        let served = served();
        let secret_variable = "VULCAN_TEST_SOURCE_WEBHOOK_SECRET";
        std::env::set_var(secret_variable, "source-secret");
        std::fs::write(
            served
                .temporary
                .path()
                .join("notes")
                .join(".vulcan/config.toml"),
            format!(
                r#"
[integrations.profiles.team]
connector = "caldav"
url = "https://dav.invalid/"

[integrations.routes.team]
connector = "caldav"
profile = "team"
direction = "pull"
authority = "remote"
webhook_secret_env = "{secret_variable}"
"#
            ),
        )
        .unwrap();
        let body: &'static [u8] = br#"{"event":"changed"}"#;
        let post = |signature: Option<String>, route: &str| {
            let mut request = HttpRequest::builder()
                .method(Method::POST)
                .uri(format!("/notes/integrations/routes/{route}/webhook"));
            if let Some(signature) = signature {
                request = request.header("Outline-Signature", signature);
            }
            crate::http::companion_router(served.state.clone())
                .oneshot(request.body(Body::from(body)).unwrap())
        };

        // An unsigned or wrongly signed request starts nothing.
        for signature in [None, Some(webhook_signature(b"wrong", body))] {
            let response = post(signature, "team").await.unwrap();
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        }
        assert!(served.state.source_triggers.drain().is_empty());

        // A signed one asks the watcher to refresh the source; no route run
        // is started.
        let response = post(Some(webhook_signature(b"source-secret", body)), "team")
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::ACCEPTED);
        assert_eq!(
            served.state.source_triggers.drain(),
            std::collections::BTreeSet::from(["notes/team".to_string()])
        );
        assert!(!served.state.route_triggers.is_running("notes", "team"));
    }

    /// Route status and plans answer what the shared services return, which
    /// `vulcan integration status|plan --output json` prints (tested in
    /// `vulcan-cli/tests/connector_integration.rs`), reference sources
    /// included.
    #[cfg(feature = "web")]
    #[tokio::test(flavor = "multi_thread")]
    async fn integration_route_status_and_plans_match_the_cli_documents() {
        let served = served();
        let device = device(&served);
        let vault = served.temporary.path().join("notes");
        std::fs::write(
            vault.join(".vulcan/config.toml"),
            r#"
[publish.outline.profiles.wiki]
base_url = "https://outline.invalid"
collection_id = "collection"
token_env = "VULCAN_TEST_UNSET_REST_ROUTE_TOKEN"
query = 'from notes where file.path starts_with "Projects/"'

[integrations.routes.wiki]
profile = "wiki"
direction = "push"
authority = "local"

[integrations.profiles.team]
connector = "webcal"
url_env = "VULCAN_TEST_UNSET_REST_FEED_URL"

[integrations.routes.team]
connector = "webcal"
profile = "team"
direction = "pull"
authority = "remote"
"#,
        )
        .unwrap();
        let paths = vulcan_core::VaultPaths::new(&vault);
        let config = vulcan_core::load_vault_config(&paths).config;
        let guard = vulcan_core::ProfilePermissionGuard::new(
            &paths,
            vulcan_core::resolve_selected_permission_profile(&paths, None).unwrap(),
        );
        for name in ["wiki", "team"] {
            let (status, report) = get(
                &served,
                &device,
                &format!("/notes/integrations/routes/{name}"),
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{report}");
            let expected =
                vulcan_app::integrations::route_status_view(&paths, &config, name, &guard).unwrap();
            assert_eq!(report, serde_json::to_value(expected).unwrap());
        }
        let (status, plan) = send(
            &served,
            &device,
            Method::POST,
            "/notes/integrations/routes/team/plan",
            None,
            json!({}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{plan}");
        let expected = vulcan_app::integrations::reference_route_plan(&config, "team").unwrap();
        assert_eq!(plan, serde_json::to_value(expected).unwrap());
    }

    /// The conflicts a SilverBullet pull marked for review: reported as
    /// `vulcan integration conflicts` reports them, continued or aborted
    /// under the vault's mutation permit, refused while markers remain.
    #[allow(clippy::too_many_lines)]
    #[tokio::test(flavor = "multi_thread")]
    async fn route_conflicts_are_reported_and_resolved_over_rest() {
        use vulcan_app::silverbullet::{
            pull_space, MemorySpace, SpaceConflictOperation, SpaceMissingPolicy,
            SpacePullAuthority, SpacePullRequest,
        };
        let served = served();
        let device = device(&served);
        let vault = served.temporary.path().join("notes");
        std::fs::write(
            vault.join(".vulcan/config.toml"),
            r#"
[integrations.silverbullet.profiles.garden]
space_url = "https://sb.invalid/notes"
token_env = "VULCAN_TEST_UNSET_REST_SB_TOKEN"
remote_root = "Garden"

[integrations.routes.garden]
connector = "silverbullet"
profile = "garden"
direction = "pull"
authority = "review"
local_root = "Garden"
"#,
        )
        .unwrap();
        let paths = vulcan_core::VaultPaths::new(&vault);
        let space = MemorySpace::default();
        space.put("Garden/A.md", "one\ntwo\nthree\n");
        let pull = |conflict_markers: bool| {
            pull_space(
                &paths,
                &space,
                &SpacePullRequest {
                    route: "garden",
                    space_url: "https://sb.invalid/notes/",
                    remote_root: Some("Garden"),
                    local_root: "Garden",
                    excluded: &[],
                    authority: SpacePullAuthority::Review,
                    missing: SpaceMissingPolicy::Retain,
                    apply_remote_moves: false,
                    conflict_markers,
                    link_transforms: false,
                    max_files: 10,
                    max_content_bytes: 10_000,
                    dry_run: false,
                },
                &|_| Ok(()),
            )
            .unwrap()
        };
        pull(false);
        space.put("Garden/A.md", "one\ntwo\nremote\n");
        std::fs::write(vault.join("Garden/A.md"), "one\ntwo\nlocal\n").unwrap();
        assert_eq!(pull(true).conflict_markers, 1);

        let (status, report) = get(
            &served,
            &device,
            "/notes/integrations/routes/garden/conflicts",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{report}");
        let config = vulcan_core::load_vault_config(&paths).config;
        let expected = vulcan_app::integrations::route_conflicts(
            &paths,
            &config,
            "garden",
            SpaceConflictOperation::Status,
            false,
            &|_| Ok(()),
        )
        .unwrap();
        assert_eq!(report, serde_json::to_value(expected).unwrap());
        assert_eq!(report["pending"], 1);

        let post = |uri: &'static str| send(&served, &device, Method::POST, uri, None, json!({}));
        let (status, refused) = post("/notes/integrations/routes/garden/conflicts/continue").await;
        assert_eq!(status, StatusCode::CONFLICT, "{refused}");
        let (status, _) = post("/notes/integrations/routes/garden/conflicts/merge").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (status, preview) =
            post("/notes/integrations/routes/garden/conflicts/abort?dry_run=true").await;
        assert_eq!(status, StatusCode::OK, "{preview}");
        assert_eq!(
            (preview["restored"].as_u64(), preview["applied"].as_bool()),
            (Some(1), Some(false))
        );
        assert!(std::fs::read_to_string(vault.join("Garden/A.md"))
            .unwrap()
            .contains("<<<<<<< LOCAL"));
        let (status, aborted) = post("/notes/integrations/routes/garden/conflicts/abort").await;
        assert_eq!(status, StatusCode::OK, "{aborted}");
        assert_eq!(aborted["applied"], true);
        assert_eq!(
            std::fs::read_to_string(vault.join("Garden/A.md")).unwrap(),
            "one\ntwo\nlocal\n"
        );
        // A registration that reads only part of the vault gets nothing.
        let (status, _) = get(
            &served,
            &served.token,
            "/projects/integrations/routes/garden/conflicts",
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }

    #[cfg(feature = "web")]
    #[tokio::test(flavor = "multi_thread")]
    #[allow(clippy::too_many_lines)]
    async fn integration_routes_answer_over_rest_and_signed_webhooks_start_them() {
        let served = served();
        let device = device(&served);
        let secret_variable = "VULCAN_TEST_REST_WEBHOOK_SECRET";
        std::env::set_var(secret_variable, "hook-secret");
        for id in ["notes", "projects"] {
            std::fs::write(
                served.temporary.path().join(id).join(".vulcan/config.toml"),
                format!(
                    r#"
[publish.outline.profiles.wiki]
base_url = "https://outline.invalid"
collection_id = "collection"
token_env = "VULCAN_TEST_UNSET_REST_ROUTE_TOKEN"
query = 'from notes where file.path starts_with "Projects/"'

[integrations.routes.wiki]
profile = "wiki"
direction = "push"
authority = "local"
webhook_secret_env = "{secret_variable}"
webhook_debounce_seconds = 1
"#
                ),
            )
            .unwrap();
        }

        let (status, routes) = get(&served, &device, "/notes/integrations/routes").await;
        assert_eq!(status, StatusCode::OK, "{routes}");
        assert_eq!(routes[0]["name"], "wiki");
        let (status, route) = get(&served, &device, "/notes/integrations/routes/wiki").await;
        assert_eq!(status, StatusCode::OK, "{route}");
        assert_eq!(route["route"], "wiki");
        assert_eq!(route["binding_count"], 0);
        let (status, _) = get(&served, &device, "/notes/integrations/routes/missing").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        // A registration whose profile reads only part of the vault cannot
        // list routes that name notes it cannot see.
        let (status, refused) = get(&served, &served.token, "/projects/integrations/routes").await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{refused}");
        // Nor can its token reach another vault's routes.
        let (status, _) = get(&served, &served.token, "/notes/integrations/routes").await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        let body = br#"{"event":"documents.update"}"#;
        let webhook_with = |signature: Option<String>, id: &str, body: &'static [u8]| {
            let mut request = HttpRequest::builder()
                .method(Method::POST)
                .uri(format!("/{id}/integrations/routes/wiki/webhook"));
            if let Some(signature) = signature {
                request = request.header("Outline-Signature", signature);
            }
            crate::http::companion_router(served.state.clone())
                .oneshot(request.body(Body::from(body)).unwrap())
        };
        let webhook = |signature: Option<String>, id: &str| webhook_with(signature, id, body);
        // Without a signature, with the wrong secret, or for a vault that
        // does not exist, the refusal is the same.
        for (signature, id) in [
            (None, "notes"),
            (Some(webhook_signature(b"wrong", body)), "notes"),
            (Some(webhook_signature(b"hook-secret", body)), "nowhere"),
        ] {
            let response = webhook(signature, id).await.unwrap();
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        }
        assert!(!served.state.route_triggers.is_running("notes", "wiki"));

        // Loop prevention: an Outline event that cannot need a run, here
        // one for another collection, is accepted and starts nothing.
        let elsewhere: &'static [u8] = br#"{"event":"documents.update","payload":{"id":"d","model":{"id":"d","collectionId":"other","text":"x"}}}"#;
        let response = webhook_with(
            Some(webhook_signature(b"hook-secret", elsewhere)),
            "notes",
            elsewhere,
        )
        .await
        .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let ignored: Value = serde_json::from_slice(
            &axum::body::to_bytes(response.into_body(), 1024)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(ignored["run"], "ignored", "{ignored}");
        assert!(!served.state.route_triggers.is_running("notes", "wiki"));

        // A signed webhook needs no bearer token or protocol header.
        let response = webhook(Some(webhook_signature(b"hook-secret", body)), "notes")
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::ACCEPTED);
        let accepted: Value = serde_json::from_slice(
            &axum::body::to_bytes(response.into_body(), 1024)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(accepted["route"], "wiki");
        // A second webhook during the one-second quiet period joins the
        // same run instead of queueing another.
        let response = webhook(Some(webhook_signature(b"hook-secret", body)), "notes")
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::ACCEPTED);
        // The run fails at once (the profile's token is unset) and its
        // outcome lands in the route's history.
        let mut last_run = Value::Null;
        let deadline = std::time::Instant::now()
            + vulcan_test_support::patient(std::time::Duration::from_secs(10));
        while std::time::Instant::now() < deadline {
            let (_, route) = get(&served, &device, "/notes/integrations/routes/wiki").await;
            last_run = route["runtime"]["last_run"].clone();
            // The trigger can stop before the history records the
            // outcome, which reads "running" until then.
            if !served.state.route_triggers.is_running("notes", "wiki")
                && last_run["outcome"].is_string()
                && last_run["outcome"] != "running"
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert_eq!(last_run["outcome"], "failed", "{last_run}");
        assert_eq!(last_run["origin"], "webhook", "{last_run}");
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        let (_, route) = get(&served, &device, "/notes/integrations/routes/wiki").await;
        let webhook_runs = route["runtime"]["history"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|run| run["origin"] == "webhook")
            .count();
        assert_eq!(webhook_runs, 1, "{route}");
        assert!(
            last_run["message"]
                .as_str()
                .is_some_and(|message| message.contains("VULCAN_TEST_UNSET_REST_ROUTE_TOKEN")),
            "{last_run}"
        );

        // The authenticated run endpoint starts the same workflow, and
        // cancelling with nothing running cancels nothing.
        let (status, started) = send(
            &served,
            &device,
            Method::POST,
            "/notes/integrations/routes/wiki/run",
            None,
            json!({}),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{started}");
        for _ in 0..200 {
            if !served.state.route_triggers.is_running("notes", "wiki") {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        let (status, cancelled) = send(
            &served,
            &device,
            Method::DELETE,
            "/notes/integrations/routes/wiki/run",
            None,
            json!({}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{cancelled}");
        assert_eq!(cancelled["cancelled"], false);

        // A plan is a dry run that reports, here, why it cannot start.
        let (status, plan) = send(
            &served,
            &device,
            Method::POST,
            "/notes/integrations/routes/wiki/plan",
            None,
            json!({}),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{plan}");
        std::env::remove_var(secret_variable);
    }
}
