//! Integration routes over REST (Roadmap 15.7): list, status and history,
//! plan, run, and cancel for the routes of a registered vault, plus signed
//! webhooks that start a named route. Runs are the `vulcan integration run`
//! workflow under the registration's permission profile and the vault's
//! mutation permit. See `docs/specs/daemon-rest-api.md`.

use crate::http::CompanionHttpState;
use crate::registry::WikiRegistration;
use crate::rest::{Principal, RestError};
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};
use subtle::ConstantTimeEq;
use vulcan_core::VaultPaths;

/// How far a webhook's signed timestamp may be from the daemon's clock.
pub const WEBHOOK_TOLERANCE_SECONDS: u64 = 300;

/// The headers a webhook signature may arrive in: Outline's own, and a
/// generic one for other senders. Both carry `t=<unix time>,s=<hex>`,
/// where `s` is the HMAC-SHA256 of `"<t>.<body>"` under the route's secret.
pub const WEBHOOK_SIGNATURE_HEADERS: &[&str] = &["outline-signature", "vulcan-signature"];

/// Whether `method path` is a route webhook, which authenticates by its
/// signature instead of a bearer credential and needs no protocol header,
/// since senders such as Outline cannot add either.
#[must_use]
pub fn is_webhook(method: &Method, path: &str) -> bool {
    if method != Method::POST {
        return false;
    }
    let parts = path.trim_start_matches('/').split('/').collect::<Vec<_>>();
    matches!(
        parts.as_slice(),
        [id, "integrations", "routes", name, "webhook"] if !id.is_empty() && !name.is_empty()
    )
}

/// Route runs this daemon started from REST or a webhook, one per route.
/// A trigger while a route runs asks for one follow-up run after it, so a
/// burst of webhooks costs at most two runs.
#[derive(Default)]
pub struct RouteTriggers {
    runs: Mutex<HashMap<(String, String), Arc<TriggeredRun>>>,
}

#[derive(Default)]
struct TriggeredRun {
    cancelled: AtomicBool,
    follow_up: AtomicBool,
    /// What asked for the next run, recorded in route history.
    origin: Mutex<&'static str>,
    wait: Mutex<Debounce>,
}

/// When a debounced run may start: a quiet period after the last trigger,
/// but no later than five quiet periods after the first, so a steady
/// stream of webhooks cannot hold a run off forever.
#[derive(Default)]
struct Debounce {
    until: Option<Instant>,
    cap: Option<Instant>,
}

impl TriggeredRun {
    fn delay(&self, now: Instant, quiet: Duration) {
        let mut wait = self.wait.lock().unwrap_or_else(PoisonError::into_inner);
        let cap = *wait.cap.get_or_insert(now + quiet * 5);
        let wanted = wait
            .until
            .map_or(now + quiet, |until| until.max(now + quiet));
        wait.until = Some(wanted.min(cap));
    }

    /// Waits out the debounce, if any, unless the run is cancelled.
    fn wait_out(&self, shutdown: &dyn Fn() -> bool) {
        loop {
            let until = {
                let mut wait = self.wait.lock().unwrap_or_else(PoisonError::into_inner);
                match wait.until {
                    Some(until) if Instant::now() < until => until,
                    _ => {
                        *wait = Debounce::default();
                        return;
                    }
                }
            };
            if self.cancelled.load(Ordering::SeqCst) || shutdown() {
                return;
            }
            std::thread::sleep(
                until
                    .saturating_duration_since(Instant::now())
                    .min(Duration::from_millis(100)),
            );
        }
    }

    #[cfg_attr(not(feature = "web"), allow(dead_code))]
    fn origin(&self) -> &'static str {
        *self.origin.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// What a trigger did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trigger {
    Started,
    /// The route was already running here; it runs once more after that.
    Queued,
}

impl Trigger {
    fn label(self) -> &'static str {
        match self {
            Self::Started => "started",
            Self::Queued => "queued",
        }
    }
}

impl RouteTriggers {
    fn claim(
        &self,
        key: &(String, String),
        origin: &'static str,
        debounce: Option<Duration>,
    ) -> Option<Arc<TriggeredRun>> {
        let mut runs = self.runs.lock().unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        if let Some(run) = runs.get(key) {
            run.follow_up.store(true, Ordering::SeqCst);
            *run.origin.lock().unwrap_or_else(PoisonError::into_inner) = origin;
            if let Some(quiet) = debounce {
                run.delay(now, quiet);
            }
            return None;
        }
        let run = Arc::new(TriggeredRun {
            origin: Mutex::new(origin),
            ..TriggeredRun::default()
        });
        if let Some(quiet) = debounce {
            run.delay(now, quiet);
        }
        runs.insert(key.clone(), Arc::clone(&run));
        Some(run)
    }

    /// Whether `run` should go again; otherwise it is forgotten.
    fn finish(&self, key: &(String, String), run: &TriggeredRun) -> bool {
        let mut runs = self.runs.lock().unwrap_or_else(PoisonError::into_inner);
        if !run.cancelled.load(Ordering::SeqCst) && run.follow_up.swap(false, Ordering::SeqCst) {
            return true;
        }
        runs.remove(key);
        false
    }

    fn cancel(&self, key: &(String, String)) -> bool {
        let runs = self.runs.lock().unwrap_or_else(PoisonError::into_inner);
        runs.get(key).is_some_and(|run| {
            run.follow_up.store(false, Ordering::SeqCst);
            !run.cancelled.swap(true, Ordering::SeqCst)
        })
    }

    /// Whether this daemon is running route `route` of vault `id`.
    #[must_use]
    pub fn is_running(&self, id: &str, route: &str) -> bool {
        self.runs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains_key(&(id.to_string(), route.to_string()))
    }
}

pub(crate) fn registration(
    state: &CompanionHttpState,
    principal: Option<&Principal>,
    id: &str,
) -> Result<WikiRegistration, RestError> {
    let unknown = || RestError::new(StatusCode::NOT_FOUND, format!("unknown vault `{id}`"));
    if principal.is_some_and(|principal| !principal.sees_wiki(id)) {
        return Err(unknown());
    }
    state
        .registry
        .poll()
        .map_err(|error| RestError::new(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))?
        .vaults
        .into_iter()
        .find(|wiki| wiki.id.as_str() == id)
        .ok_or_else(unknown)
}

/// The registration's permission profile, which every route operation
/// here runs as, like every other REST request.
pub(crate) fn profile(wiki: &WikiRegistration) -> String {
    wiki.permissions_profile
        .clone()
        .unwrap_or_else(|| "unrestricted".to_string())
}

fn load_config(paths: &VaultPaths) -> Result<vulcan_core::VaultConfig, RestError> {
    let loaded = vulcan_core::load_vault_config(paths);
    if let Some(message) = vulcan_app::integrations::config_refusal(&loaded.diagnostics) {
        return Err(RestError::new(StatusCode::CONFLICT, message));
    }
    Ok(loaded.config)
}

fn configured_route<'a>(
    config: &'a vulcan_core::VaultConfig,
    name: &str,
) -> Result<&'a vulcan_core::config::IntegrationRouteConfig, RestError> {
    config.integrations.routes.get(name).ok_or_else(|| {
        RestError::new(
            StatusCode::NOT_FOUND,
            format!("unknown integration route `{name}`"),
        )
    })
}

/// Route reads report every configured route and the notes it maps, so
/// they need a profile that reads every note, like `vulcan doctor`.
fn require_whole_vault_reads(paths: &VaultPaths, profile: &str) -> Result<(), RestError> {
    use vulcan_core::PermissionGuard as _;
    let selection = vulcan_core::resolve_device_permission_profile(paths, Some(profile))
        .map_err(|error| RestError::from_message(error.to_string()))?;
    let guard = vulcan_core::ProfilePermissionGuard::new(paths, selection);
    if guard.read_filter().path_permission().is_unrestricted() && !guard.has_policy_hook() {
        Ok(())
    } else {
        Err(RestError::new(
            StatusCode::FORBIDDEN,
            "integration routes name the notes and documents they map, so their endpoints need a permission profile that reads every note",
        ))
    }
}

async fn blocking<F>(work: F) -> Result<Json<Value>, RestError>
where
    F: FnOnce() -> Result<Value, RestError> + Send + 'static,
{
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|error| RestError::new(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))?
        .map(Json)
}

/// `GET /{id}/integrations/routes`: the configured routes, as
/// `vulcan integration list --output json` reports them.
pub(crate) async fn list(
    State(state): State<CompanionHttpState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
) -> Result<Json<Value>, RestError> {
    let wiki = registration(&state, Some(&principal), &id)?;
    blocking(move || {
        let paths = VaultPaths::new(&wiki.path);
        require_whole_vault_reads(&paths, &profile(&wiki))?;
        let config = load_config(&paths)?;
        serde_json::to_value(vulcan_app::integrations::list_routes(&config))
            .map_err(|error| RestError::from_message(error.to_string()))
    })
    .await
}

/// `GET /{id}/integrations/routes/{name}`: the route's status, run history,
/// bindings, and pull conflicts, as `vulcan integration status --output
/// json` reports them.
pub(crate) async fn status(
    State(state): State<CompanionHttpState>,
    Extension(principal): Extension<Principal>,
    Path((id, name)): Path<(String, String)>,
) -> Result<Json<Value>, RestError> {
    let wiki = registration(&state, Some(&principal), &id)?;
    blocking(move || {
        let paths = VaultPaths::new(&wiki.path);
        require_whole_vault_reads(&paths, &profile(&wiki))?;
        let config = load_config(&paths)?;
        configured_route(&config, &name)?;
        let guard = vulcan_core::resolve_selected_permission_profile(&paths, Some(&profile(&wiki)))
            .map(|selection| vulcan_core::ProfilePermissionGuard::new(&paths, selection))
            .map_err(|error| RestError::from_message(error.to_string()))?;
        let report = vulcan_app::integrations::route_status_view(&paths, &config, &name, &guard)
            .map_err(|error| RestError::from_message(error.message().to_string()))?;
        serde_json::to_value(report).map_err(|error| RestError::from_message(error.to_string()))
    })
    .await
}

/// `GET /{id}/integrations/routes/{name}/conflicts`: the conflicts a pull
/// or mirror route marked for review, as `vulcan integration conflicts
/// <name> --output json` reports them.
pub(crate) async fn conflicts(
    State(state): State<CompanionHttpState>,
    Extension(principal): Extension<Principal>,
    Path((id, name)): Path<(String, String)>,
) -> Result<Json<Value>, RestError> {
    let wiki = registration(&state, Some(&principal), &id)?;
    blocking(move || {
        route_conflicts(
            &wiki,
            &name,
            vulcan_app::silverbullet::SpaceConflictOperation::Status,
            false,
            None,
        )
    })
    .await
}

/// Whether a conflict operation only reports what it would change.
#[derive(Debug, Default, serde::Deserialize)]
pub(crate) struct ConflictQuery {
    #[serde(default)]
    dry_run: bool,
}

/// `POST /{id}/integrations/routes/{name}/conflicts/{operation}`: continue
/// or abort the route's conflicts (`?dry_run=true` to preview), under the
/// registration's profile and the vault's mutation permit, as `vulcan
/// integration conflicts <name> <operation>` does without auto-commit.
pub(crate) async fn resolve_conflicts(
    State(state): State<CompanionHttpState>,
    Extension(principal): Extension<Principal>,
    Path((id, name, operation)): Path<(String, String, String)>,
    query: Result<axum::extract::Query<ConflictQuery>, axum::extract::rejection::QueryRejection>,
) -> Result<Json<Value>, RestError> {
    use vulcan_app::silverbullet::SpaceConflictOperation as Operation;
    let wiki = registration(&state, Some(&principal), &id)?;
    let operation = match operation.as_str() {
        "continue" => Operation::Continue,
        "abort" => Operation::Abort,
        _ => {
            return Err(RestError::new(
                StatusCode::NOT_FOUND,
                "conflict operations are `continue` and `abort`",
            ))
        }
    };
    let axum::extract::Query(query) =
        query.map_err(|error| RestError::new(StatusCode::BAD_REQUEST, error.body_text()))?;
    let gate = state.write_gate.clone();
    blocking(move || {
        let vault_gate = gate.as_deref().map(|gate| gate.for_file_writes(&wiki));
        route_conflicts(
            &wiki,
            &name,
            operation,
            query.dry_run,
            Some(match vault_gate.as_ref() {
                Some(gate) => gate,
                None => &vulcan_app::execution::Ungated,
            }),
        )
    })
    .await
}

fn route_conflicts(
    wiki: &WikiRegistration,
    name: &str,
    operation: vulcan_app::silverbullet::SpaceConflictOperation,
    dry_run: bool,
    gate: Option<&dyn vulcan_app::execution::MutationGate>,
) -> Result<Value, RestError> {
    use vulcan_core::PermissionGuard as _;
    let paths = VaultPaths::new(&wiki.path);
    let profile = profile(wiki);
    require_whole_vault_reads(&paths, &profile)?;
    let config = load_config(&paths)?;
    configured_route(&config, name)?;
    let selection = vulcan_core::resolve_device_permission_profile(&paths, Some(&profile))
        .map_err(|error| RestError::from_message(error.to_string()))?;
    let guard = vulcan_core::ProfilePermissionGuard::new(&paths, selection);
    let run = || {
        vulcan_app::integrations::route_conflicts(
            &paths,
            &config,
            name,
            operation,
            dry_run,
            &|path| {
                guard
                    .check_write_path(path)
                    .map_err(vulcan_app::AppError::operation)
            },
        )
    };
    let report = match gate {
        Some(gate) => gate.enter().and_then(|_permit| run()),
        None => run(),
    }
    .map_err(|error| conflict_error(&error))?;
    serde_json::to_value(report).map_err(|error| RestError::from_message(error.to_string()))
}

/// Unresolved or malformed markers are the caller's to fix (409); denials
/// are 403; anything else is a bad request.
fn conflict_error(error: &vulcan_app::AppError) -> RestError {
    match error.code() {
        Some("conflicts_unresolved" | "conflict_markers_malformed") => {
            RestError::new(StatusCode::CONFLICT, error.message().to_string())
        }
        Some("unsupported_operation") => RestError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            error.message().to_string(),
        ),
        _ => RestError::from_message(error.message().to_string()),
    }
}

/// `POST /{id}/integrations/routes/{name}/plan`: a dry run of the route,
/// as `vulcan integration plan` makes it. It reads the remote side, so it
/// waits for the remote within the request deadline.
pub(crate) async fn plan(
    State(state): State<CompanionHttpState>,
    Extension(principal): Extension<Principal>,
    Path((id, name)): Path<(String, String)>,
) -> Result<Json<Value>, RestError> {
    let wiki = registration(&state, Some(&principal), &id)?;
    blocking(move || plan_route(&wiki, &name)).await
}

#[cfg(feature = "web")]
fn plan_route(wiki: &WikiRegistration, name: &str) -> Result<Value, RestError> {
    use vulcan_app::integrations::run::{
        route_secrets, run_outline_route, sanitize_route_message, RouteRunRequest, UnattendedRun,
    };
    let paths = VaultPaths::new(&wiki.path);
    let profile = profile(wiki);
    require_whole_vault_reads(&paths, &profile)?;
    let config = load_config(&paths)?;
    let route = configured_route(&config, name)?;
    if route.connector.is_reference_source() {
        let plan = vulcan_app::integrations::reference_route_plan(&config, name)
            .map_err(|error| RestError::new(StatusCode::CONFLICT, error.message()))?;
        return serde_json::to_value(plan)
            .map_err(|error| RestError::from_message(error.to_string()));
    }
    let secrets = route_secrets(&config, route);
    let report = run_outline_route(
        &paths,
        &config,
        name,
        RouteRunRequest {
            dry_run: true,
            no_commit: true,
            permissions: Some(&profile),
            verbosity: vulcan_core::Verbosity::Quiet,
            ..RouteRunRequest::default()
        },
        &mut UnattendedRun,
        &|| false,
    )
    .map_err(|error| {
        RestError::new(
            StatusCode::CONFLICT,
            sanitize_route_message(error.message(), &secrets),
        )
    })?;
    serde_json::to_value(report).map_err(|error| RestError::from_message(error.to_string()))
}

#[cfg(not(feature = "web"))]
fn plan_route(_wiki: &WikiRegistration, _name: &str) -> Result<Value, RestError> {
    Err(RestError::new(
        StatusCode::NOT_IMPLEMENTED,
        "integration routes need a Vulcan built with the `web` feature",
    ))
}

/// `POST /{id}/integrations/routes/{name}/run`: start a live run in the
/// background and answer `202 Accepted` at once; follow it with the
/// route's status. A route this daemon is already running runs once more
/// after that run instead of twice at once.
pub(crate) async fn run(
    State(state): State<CompanionHttpState>,
    Extension(principal): Extension<Principal>,
    Path((id, name)): Path<(String, String)>,
) -> Response {
    match registration(&state, Some(&principal), &id) {
        Ok(wiki) => start(&state, wiki, name, "rest", None).await,
        Err(error) => error.into_response(),
    }
}

/// `DELETE /{id}/integrations/routes/{name}/run`: cancel the run this
/// daemon started, which stops before its next change; the changes it
/// finished are recorded and the next run continues from there.
pub(crate) async fn cancel(
    State(state): State<CompanionHttpState>,
    Extension(principal): Extension<Principal>,
    Path((id, name)): Path<(String, String)>,
) -> Result<Json<Value>, RestError> {
    registration(&state, Some(&principal), &id)?;
    let cancelled = state.route_triggers.cancel(&(id, name.clone()));
    Ok(Json(json!({ "route": name, "cancelled": cancelled })))
}

/// `POST /{id}/integrations/routes/{name}/webhook`: start the route like
/// `run` when the request carries a valid signature under the secret the
/// route's `webhook_secret_env` names on this device. Every refusal looks
/// the same, so a caller without the secret learns nothing about which
/// vaults and routes exist.
pub(crate) async fn webhook(
    State(state): State<CompanionHttpState>,
    Path((id, name)): Path<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let refused = || {
        RestError::new(
            StatusCode::UNAUTHORIZED,
            "the webhook signature is missing, stale, or does not match",
        )
        .into_response()
    };
    let Ok(wiki) = registration(&state, None, &id) else {
        return refused();
    };
    let paths = VaultPaths::new(&wiki.path);
    let secret = vulcan_core::load_vault_config(&paths)
        .config
        .integrations
        .routes
        .get(&name)
        .and_then(|route| route.webhook_secret_env.as_deref())
        .and_then(|variable| std::env::var(variable).ok())
        .filter(|secret| !secret.is_empty());
    let Some(secret) = secret else {
        return refused();
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs());
    if verify_webhook_signature(&headers, &body, secret.as_bytes(), now).is_err() {
        return refused();
    }
    // A calendar or contact source is refreshed by the source watcher, which
    // shares one refresh between triggers that arrive together.
    let is_source = vulcan_core::load_vault_config(&paths)
        .config
        .integrations
        .routes
        .get(&name)
        .is_some_and(|route| route.enabled && route.connector.is_reference_source());
    if is_source {
        state.source_triggers.request(wiki.id.as_str(), &name);
        return (
            StatusCode::ACCEPTED,
            Json(json!({ "route": name, "run": "started" })),
        )
            .into_response();
    }
    // Loop prevention: an event that cannot need a run, above all Outline
    // reporting the route's own writes back, starts nothing.
    let classified = {
        let paths = paths.clone();
        let name = name.clone();
        tokio::task::spawn_blocking(move || {
            let config = load_config(&paths)?;
            let debounce = config
                .integrations
                .routes
                .get(&name)
                .and_then(|route| route.webhook_debounce_seconds)
                .unwrap_or(vulcan_app::integrations::webhook::DEFAULT_WEBHOOK_DEBOUNCE_SECONDS);
            let decision = vulcan_app::integrations::webhook::classify_route_webhook(
                &paths, &config, &name, &body,
            )
            .map_err(|error| RestError::from_message(error.message().to_string()))?;
            Ok::<_, RestError>((decision, debounce))
        })
        .await
    };
    match classified {
        Ok(Ok((vulcan_app::integrations::webhook::WebhookDecision::Ignore { reason }, _))) => (
            StatusCode::OK,
            Json(json!({ "route": name, "run": "ignored", "reason": reason })),
        )
            .into_response(),
        Ok(Ok((vulcan_app::integrations::webhook::WebhookDecision::Run, debounce))) => {
            let debounce = (debounce > 0).then(|| Duration::from_secs(debounce));
            start(&state, wiki, name, "webhook", debounce).await
        }
        Ok(Err(error)) => error.into_response(),
        Err(error) => {
            RestError::new(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()).into_response()
        }
    }
}

async fn start(
    state: &CompanionHttpState,
    wiki: WikiRegistration,
    name: String,
    origin: &'static str,
    debounce: Option<Duration>,
) -> Response {
    let paths = VaultPaths::new(&wiki.path);
    let checked = {
        let name = name.clone();
        let wiki = wiki.clone();
        tokio::task::spawn_blocking(move || -> Result<(), RestError> {
            require_whole_vault_reads(&paths, &profile(&wiki))?;
            let config = load_config(&paths)?;
            let route = configured_route(&config, &name)?;
            if !route.enabled {
                return Err(RestError::new(
                    StatusCode::CONFLICT,
                    format!("integration route `{name}` is disabled"),
                ));
            }
            vulcan_app::integrations::ensure_route_owner(&name, route)
                .map_err(|error| RestError::new(StatusCode::CONFLICT, error.to_string()))
        })
        .await
    };
    match checked {
        Ok(Ok(())) => {}
        Ok(Err(error)) => return error.into_response(),
        Err(error) => {
            return RestError::new(StatusCode::INTERNAL_SERVER_ERROR, error.to_string())
                .into_response()
        }
    }
    let key = (wiki.id.as_str().to_string(), name.clone());
    let trigger = match state.route_triggers.claim(&key, origin, debounce) {
        Some(run) => {
            let state = state.clone();
            std::thread::spawn(move || loop {
                let shutdown = state.shutdown.clone();
                run.wait_out(&|| {
                    shutdown
                        .as_ref()
                        .is_some_and(|shutdown| shutdown.is_cancelled())
                });
                // Triggers until now are covered by this run.
                run.follow_up.store(false, Ordering::SeqCst);
                if !run.cancelled.load(Ordering::SeqCst) {
                    run_triggered(&state, &wiki, &key.1, &run);
                }
                if !state.route_triggers.finish(&key, &run) {
                    break;
                }
            });
            Trigger::Started
        }
        None => Trigger::Queued,
    };
    (
        StatusCode::ACCEPTED,
        Json(json!({ "route": name, "run": trigger.label() })),
    )
        .into_response()
}

/// One live run of a triggered route. Its outcome lands in the route's
/// history, where `GET .../routes/{name}` reports it.
#[cfg(feature = "web")]
fn run_triggered(
    state: &CompanionHttpState,
    wiki: &WikiRegistration,
    name: &str,
    run: &TriggeredRun,
) {
    use vulcan_app::execution::{MutationGate, Ungated};
    use vulcan_app::integrations::run::{
        route_secrets, run_outline_route, sanitize_route_message, RouteRunRequest, UnattendedRun,
    };
    let paths = VaultPaths::new(&wiki.path);
    let profile = profile(wiki);
    let config = match load_config(&paths) {
        Ok(config) => config,
        Err(error) => {
            eprintln!(
                "integration route `{}`: {}",
                name.escape_debug(),
                error.error.detail
            );
            return;
        }
    };
    let secrets = config
        .integrations
        .routes
        .get(name)
        .map_or_else(Vec::new, |route| route_secrets(&config, route));
    let vault_gate = state
        .write_gate
        .as_deref()
        .map(|gate| gate.for_file_writes(wiki));
    let gate: &dyn MutationGate = match vault_gate.as_ref() {
        Some(gate) => gate,
        None => &Ungated,
    };
    let shutdown = state.shutdown.clone();
    let is_cancelled = || {
        run.cancelled.load(Ordering::SeqCst)
            || shutdown
                .as_ref()
                .is_some_and(|shutdown| shutdown.is_cancelled())
    };
    let outcome = gate.enter().and_then(|_permit| {
        if is_cancelled() {
            return Err(vulcan_app::AppError::operation(
                "cancelled while waiting for the vault",
            ));
        }
        run_outline_route(
            &paths,
            &config,
            name,
            RouteRunRequest {
                permissions: Some(&profile),
                verbosity: vulcan_core::Verbosity::Quiet,
                origin: Some(run.origin()),
                ..RouteRunRequest::default()
            },
            &mut UnattendedRun,
            &is_cancelled,
        )
    });
    if let Err(error) = outcome {
        eprintln!(
            "integration route `{}`: {}",
            name.escape_debug(),
            sanitize_route_message(error.message(), &secrets).escape_debug()
        );
    }
}

#[cfg(not(feature = "web"))]
fn run_triggered(
    _state: &CompanionHttpState,
    _wiki: &WikiRegistration,
    name: &str,
    _run: &TriggeredRun,
) {
    eprintln!(
        "integration route `{}`: routes need a Vulcan built with the `web` feature",
        name.escape_debug()
    );
}

/// Checks a `t=<unix seconds or milliseconds>,s=<hex HMAC-SHA256 of "<t>.<body>">`
/// signature in one of [`WEBHOOK_SIGNATURE_HEADERS`] against `secret`,
/// refusing a timestamp more than [`WEBHOOK_TOLERANCE_SECONDS`] away from
/// `now`.
pub fn verify_webhook_signature(
    headers: &HeaderMap,
    body: &[u8],
    secret: &[u8],
    now: u64,
) -> Result<(), &'static str> {
    let header = WEBHOOK_SIGNATURE_HEADERS
        .iter()
        .find_map(|name| headers.get(*name))
        .and_then(|value| value.to_str().ok())
        .ok_or("no signature header")?;
    let mut timestamp = None;
    let mut signature = None;
    for part in header.split(',') {
        match part.trim().split_once('=') {
            Some(("t", value)) => {
                timestamp = value.parse::<u64>().ok().map(|parsed| (value, parsed));
            }
            Some(("s", value)) => signature = decode_hex(value),
            _ => {}
        }
    }
    let (timestamp_text, timestamp) = timestamp.ok_or("no timestamp")?;
    let signature = signature.ok_or("no signature")?;
    // Outline signs with milliseconds (`Date.now()`); other senders may use
    // seconds. Either way the signed text is the timestamp as sent.
    let seconds = if timestamp >= 100_000_000_000 {
        timestamp / 1000
    } else {
        timestamp
    };
    if now.abs_diff(seconds) > WEBHOOK_TOLERANCE_SECONDS {
        return Err("stale timestamp");
    }
    let mut message = timestamp_text.as_bytes().to_vec();
    message.push(b'.');
    message.extend_from_slice(body);
    let expected = hmac_sha256(secret, &message);
    if bool::from(expected.as_slice().ct_eq(signature.as_slice())) {
        Ok(())
    } else {
        Err("signature mismatch")
    }
}

/// HMAC-SHA256 (RFC 2104).
#[must_use]
pub fn hmac_sha256(key: &[u8], message: &[u8]) -> [u8; 32] {
    const BLOCK: usize = 64;
    let mut block = [0_u8; BLOCK];
    if key.len() > BLOCK {
        block[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let pad = |byte: u8| block.map(|key_byte| key_byte ^ byte);
    let inner = Sha256::new()
        .chain_update(pad(0x36))
        .chain_update(message)
        .finalize();
    Sha256::new()
        .chain_update(pad(0x5c))
        .chain_update(inner)
        .finalize()
        .into()
}

/// The `t=<timestamp>,s=<hex HMAC-SHA256 of "<timestamp>.<body>">` value
/// [`verify_webhook_signature`] accepts, for deliveries Vulcan sends.
#[must_use]
pub fn sign_webhook(secret: &[u8], body: &[u8], timestamp: u64) -> String {
    let timestamp = timestamp.to_string();
    let mut message = timestamp.as_bytes().to_vec();
    message.push(b'.');
    message.extend_from_slice(body);
    format!(
        "t={timestamp},s={}",
        hex_encode(&hmac_sha256(secret, &message))
    )
}

/// Lowercase hex, as signatures are written.
pub(crate) fn hex_encode(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut text, byte| {
        let _ = write!(text, "{byte:02x}");
        text
    })
}

fn decode_hex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(text.get(index..index + 2)?, 16).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    use super::hex_encode as hex;

    #[test]
    fn hmac_matches_rfc_4231() {
        // Test case 2 of RFC 4231.
        assert_eq!(
            hex(&hmac_sha256(b"Jefe", b"what do ya want for nothing?")),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        // Test case 6: a key longer than the block.
        assert_eq!(
            hex(&hmac_sha256(
                &[0xaa; 131],
                b"Test Using Larger Than Block-Size Key - Hash Key First"
            )),
            "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
        );
    }

    #[test]
    fn signed_deliveries_verify_as_route_webhooks() {
        let body = br#"{"event":"integration_route_completed"}"#;
        let now_ms = 1_800_000_000_123;
        let mut headers = HeaderMap::new();
        headers.insert(
            "Vulcan-Signature",
            sign_webhook(b"shared", body, now_ms).parse().unwrap(),
        );
        assert_eq!(
            verify_webhook_signature(&headers, body, b"shared", now_ms / 1000),
            Ok(())
        );
        assert_eq!(
            verify_webhook_signature(&headers, body, b"other", now_ms / 1000),
            Err("signature mismatch")
        );
    }

    #[test]
    fn webhook_signatures_need_the_secret_and_a_fresh_timestamp() {
        let body = br#"{"event":"documents.update"}"#;
        let signed = |header: &str, timestamp: u64, secret: &[u8]| {
            let mut message = timestamp.to_string().into_bytes();
            message.push(b'.');
            message.extend_from_slice(body);
            let mut headers = HeaderMap::new();
            headers.insert(
                axum::http::HeaderName::from_bytes(header.as_bytes()).unwrap(),
                format!("t={timestamp},s={}", hex(&hmac_sha256(secret, &message)))
                    .parse()
                    .unwrap(),
            );
            headers
        };
        let now = 1_800_000_000;
        assert_eq!(
            verify_webhook_signature(
                &signed("Outline-Signature", now, b"s3cret"),
                body,
                b"s3cret",
                now
            ),
            Ok(())
        );
        assert_eq!(
            verify_webhook_signature(
                &signed("Vulcan-Signature", now - 60, b"s3cret"),
                body,
                b"s3cret",
                now
            ),
            Ok(())
        );
        assert_eq!(
            verify_webhook_signature(
                &signed("Outline-Signature", now, b"other"),
                body,
                b"s3cret",
                now
            ),
            Err("signature mismatch")
        );
        assert_eq!(
            verify_webhook_signature(
                &signed(
                    "Outline-Signature",
                    now - WEBHOOK_TOLERANCE_SECONDS - 1,
                    b"s3cret"
                ),
                body,
                b"s3cret",
                now
            ),
            Err("stale timestamp")
        );
        assert_eq!(
            verify_webhook_signature(
                &signed("Outline-Signature", now, b"s3cret"),
                b"tampered",
                b"s3cret",
                now
            ),
            Err("signature mismatch")
        );
        // Outline's millisecond timestamps.
        assert_eq!(
            verify_webhook_signature(
                &signed("Outline-Signature", now * 1000 + 123, b"s3cret"),
                body,
                b"s3cret",
                now
            ),
            Ok(())
        );
        assert_eq!(
            verify_webhook_signature(
                &signed("Outline-Signature", (now - 3600) * 1000, b"s3cret"),
                body,
                b"s3cret",
                now
            ),
            Err("stale timestamp")
        );
        assert_eq!(
            verify_webhook_signature(&HeaderMap::new(), body, b"s3cret", now),
            Err("no signature header")
        );
    }

    #[test]
    fn webhook_paths_are_recognized_exactly() {
        assert!(is_webhook(
            &Method::POST,
            "/notes/integrations/routes/wiki/webhook"
        ));
        assert!(!is_webhook(
            &Method::GET,
            "/notes/integrations/routes/wiki/webhook"
        ));
        assert!(!is_webhook(
            &Method::POST,
            "/notes/integrations/routes/wiki/run"
        ));
        assert!(!is_webhook(
            &Method::POST,
            "/notes/integrations/routes//webhook"
        ));
        assert!(!is_webhook(
            &Method::POST,
            "/notes/integrations/routes/a/b/webhook"
        ));
    }

    #[test]
    fn triggers_coalesce_into_one_follow_up_and_cancel() {
        let triggers = RouteTriggers::default();
        let key = ("notes".to_string(), "wiki".to_string());
        let run = triggers
            .claim(&key, "rest", None)
            .expect("first trigger starts");
        assert!(triggers.is_running("notes", "wiki"));
        assert!(triggers.claim(&key, "rest", None).is_none());
        assert!(triggers.claim(&key, "rest", None).is_none());
        // Two triggers during the run ask for one more run, not two.
        assert!(triggers.finish(&key, &run));
        assert!(!triggers.finish(&key, &run));
        assert!(!triggers.is_running("notes", "wiki"));

        let run = triggers.claim(&key, "rest", None).expect("starts again");
        assert!(triggers.claim(&key, "rest", None).is_none());
        assert!(triggers.cancel(&key));
        assert!(!triggers.cancel(&key), "already cancelled");
        assert!(
            !triggers.finish(&key, &run),
            "a cancelled run does not follow up"
        );
        assert!(!triggers.cancel(&key), "nothing left to cancel");
    }
}
