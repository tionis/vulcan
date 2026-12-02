//! Live HedgeDoc sessions held by the daemon (Roadmap 15.8): start one on a
//! bound note of a registered vault, list the sessions on the vault, and
//! stop one. A daemon session is the `vulcan hedgedoc share` workflow on a
//! daemon thread, under the registration's permission profile; it ends when
//! stopped, when its duration runs out, when it fails, or when the daemon
//! shuts down (after sending its last edits). Listing and stopping go
//! through the device's session registry, so they reach sessions held by a
//! terminal too. See `docs/specs/daemon-rest-api.md`.

use crate::http::CompanionHttpState;
use crate::rest::{Principal, RestError};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::{Mutex, PoisonError};
use vulcan_core::VaultPaths;

/// The session endpoints, merged into the REST router.
pub(crate) fn routes() -> axum::Router<CompanionHttpState> {
    axum::Router::new()
        .route(
            "/{id}/integrations/hedgedoc/sessions",
            axum::routing::get(list).post(start),
        )
        .route(
            "/{id}/integrations/hedgedoc/sessions/stop",
            axum::routing::post(stop),
        )
}

/// The live sessions this daemon holds, so shutdown can end them cleanly.
#[derive(Default)]
pub struct LiveSessions {
    #[cfg_attr(not(feature = "web"), allow(dead_code))]
    held: Mutex<Vec<Held>>,
}

#[cfg_attr(not(feature = "web"), allow(dead_code))]
struct Held {
    #[cfg(feature = "web")]
    stop: vulcan_app::hedgedoc::live::ShareStop,
    thread: std::thread::JoinHandle<()>,
}

impl LiveSessions {
    /// Asks every session to stop and waits for each to send its last edits
    /// and let go of its note.
    pub fn stop_all(&self) {
        let held = std::mem::take(&mut *self.held.lock().unwrap_or_else(PoisonError::into_inner));
        #[cfg(feature = "web")]
        for session in &held {
            session.stop.stop();
        }
        for session in held {
            let _ = session.thread.join();
        }
    }

    /// How many sessions this daemon is holding.
    #[must_use]
    pub fn len(&self) -> usize {
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        held.retain(|session| !session.thread.is_finished());
        held.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(not(feature = "web"), allow(dead_code))]
pub(crate) struct StartRequest {
    note: String,
    #[serde(default)]
    route: Option<String>,
    #[serde(default)]
    profile: Option<String>,
    /// End the session after this many seconds.
    #[serde(default)]
    duration_seconds: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(not(feature = "web"), allow(dead_code))]
pub(crate) struct StopRequest {
    note: String,
    #[serde(default)]
    wait_seconds: Option<u64>,
}

fn vault(
    state: &CompanionHttpState,
    principal: &Principal,
    id: &str,
) -> Result<(VaultPaths, String), RestError> {
    let wiki = crate::rest_integrations::registration(state, Some(principal), id)?;
    let profile = crate::rest_integrations::profile(&wiki);
    Ok((VaultPaths::new(&wiki.path), profile))
}

/// The HTTP status for an application error's code.
#[cfg_attr(not(feature = "web"), allow(dead_code))]
fn app_error(error: &vulcan_app::AppError) -> RestError {
    let status = match error.code() {
        Some("conflict" | "state_locked" | "already_bound") => StatusCode::CONFLICT,
        Some("not_shared" | "remote_not_found") => StatusCode::NOT_FOUND,
        Some("remote_forbidden" | "remote_unauthorized") => StatusCode::FORBIDDEN,
        Some(code) if code.starts_with("remote_") => StatusCode::BAD_GATEWAY,
        _ => StatusCode::UNPROCESSABLE_ENTITY,
    };
    RestError::new(status, error.message().to_string())
}

async fn blocking<F>(work: F) -> Result<(StatusCode, Json<Value>), RestError>
where
    F: FnOnce() -> Result<(StatusCode, Value), RestError> + Send + 'static,
{
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|error| RestError::new(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()))?
        .map(|(status, value)| (status, Json(value)))
}

/// `GET /{id}/integrations/hedgedoc/sessions`: the live sessions on the
/// vault's notes, whoever holds them, among the notes the registration's
/// profile reads.
pub(crate) async fn list(
    State(state): State<CompanionHttpState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
) -> Result<(StatusCode, Json<Value>), RestError> {
    let (paths, profile) = vault(&state, &principal, &id)?;
    blocking(move || {
        use vulcan_core::PermissionGuard as _;
        let selection = vulcan_core::resolve_device_permission_profile(&paths, Some(&profile))
            .map_err(|error| RestError::from_message(error.to_string()))?;
        let guard = vulcan_core::ProfilePermissionGuard::new(&paths, selection);
        let sessions = vulcan_app::integrations::sessions::active_sessions(&paths)
            .map_err(|error| app_error(&error))?
            .into_iter()
            .filter(|session| session.connector == "hedgedoc")
            .filter(|session| guard.check_read_path(&session.path).is_ok())
            .collect::<Vec<_>>();
        Ok((StatusCode::OK, json!(sessions)))
    })
    .await
}

/// `POST /{id}/integrations/hedgedoc/sessions/stop`: ask the session on a
/// note to stop, waiting up to `wait_seconds` (default 10) for it to let go.
pub(crate) async fn stop(
    State(state): State<CompanionHttpState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
    Json(request): Json<StopRequest>,
) -> Result<(StatusCode, Json<Value>), RestError> {
    let (paths, profile) = vault(&state, &principal, &id)?;
    stop_blocking(paths, profile, request).await
}

#[cfg(feature = "web")]
async fn stop_blocking(
    paths: VaultPaths,
    profile: String,
    request: StopRequest,
) -> Result<(StatusCode, Json<Value>), RestError> {
    blocking(move || {
        let wait = std::time::Duration::from_secs(request.wait_seconds.unwrap_or(10).min(60));
        let report =
            vulcan_app::hedgedoc::live::stop_session(&paths, Some(&profile), &request.note, wait)
                .map_err(|error| app_error(&error))?;
        Ok((StatusCode::OK, json!(report)))
    })
    .await
}

#[cfg(not(feature = "web"))]
#[allow(clippy::unused_async)]
async fn stop_blocking(
    _paths: VaultPaths,
    _profile: String,
    _request: StopRequest,
) -> Result<(StatusCode, Json<Value>), RestError> {
    Err(unsupported())
}

#[cfg(not(feature = "web"))]
fn unsupported() -> RestError {
    RestError::new(
        StatusCode::NOT_IMPLEMENTED,
        "HedgeDoc support needs a Vulcan built with the `web` feature",
    )
}

/// `POST /{id}/integrations/hedgedoc/sessions`: start a live session on a
/// bound note, answered once it is connected and reconciled (`201`), or
/// with the reason it could not start.
pub(crate) async fn start(
    State(state): State<CompanionHttpState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
    Json(request): Json<StartRequest>,
) -> Result<(StatusCode, Json<Value>), RestError> {
    let (paths, profile) = vault(&state, &principal, &id)?;
    start_session(&state, paths, profile, request).await
}

#[cfg(not(feature = "web"))]
#[allow(clippy::unused_async)]
async fn start_session(
    _state: &CompanionHttpState,
    _paths: VaultPaths,
    _profile: String,
    _request: StartRequest,
) -> Result<(StatusCode, Json<Value>), RestError> {
    Err(unsupported())
}

#[cfg(feature = "web")]
async fn start_session(
    state: &CompanionHttpState,
    paths: VaultPaths,
    profile: String,
    request: StartRequest,
) -> Result<(StatusCode, Json<Value>), RestError> {
    use vulcan_app::hedgedoc::live::ShareStop;
    use vulcan_app::hedgedoc::notes::resolve_target;

    if state
        .shutdown
        .as_ref()
        .is_some_and(|shutdown| shutdown.is_cancelled())
    {
        return Err(RestError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "the daemon is shutting down",
        ));
    }
    let config = {
        let loaded = vulcan_core::load_vault_config(&paths);
        if let Some(message) = vulcan_app::integrations::config_refusal(&loaded.diagnostics) {
            return Err(RestError::new(StatusCode::CONFLICT, message));
        }
        loaded.config
    };
    // Check the target before starting a thread, so a bad request is
    // answered without one.
    resolve_target(
        &config,
        request.route.as_deref(),
        request.profile.as_deref(),
    )
    .map_err(|error| app_error(&error))?;
    let stop = ShareStop::new();
    let (started, outcome) = tokio::sync::oneshot::channel::<Result<Value, RestError>>();
    let thread = {
        let stop = stop.clone();
        std::thread::spawn(move || {
            hold_session(&paths, &config, &request, &profile, &stop, started);
        })
    };
    state
        .live_sessions
        .held
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .push(Held {
            stop: stop.clone(),
            thread,
        });
    match tokio::time::timeout(std::time::Duration::from_secs(30), outcome).await {
        Ok(Ok(Ok(session))) => Ok((StatusCode::CREATED, Json(session))),
        Ok(Ok(Err(error))) => Err(error),
        Ok(Err(_)) => Err(RestError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "the live session ended without a result",
        )),
        Err(_) => {
            stop.abort();
            Err(RestError::new(
                StatusCode::GATEWAY_TIMEOUT,
                "HedgeDoc did not open the session within 30 seconds",
            ))
        }
    }
}

/// The body of a daemon session's thread: holds the session and reports
/// whether it started through `started`.
#[cfg(feature = "web")]
fn hold_session(
    paths: &VaultPaths,
    config: &vulcan_core::VaultConfig,
    request: &StartRequest,
    profile: &str,
    stop: &vulcan_app::hedgedoc::live::ShareStop,
    started: tokio::sync::oneshot::Sender<Result<Value, RestError>>,
) {
    use vulcan_app::hedgedoc::live::{share_note, ShareEvent, ShareRequest};
    use vulcan_app::hedgedoc::notes::resolve_target;

    let mut started = Some(started);
    let target = match resolve_target(config, request.route.as_deref(), request.profile.as_deref())
    {
        Ok(target) => target,
        Err(error) => {
            if let Some(started) = started.take() {
                let _ = started.send(Err(app_error(&error)));
            }
            return;
        }
    };
    if let Some(seconds) = request.duration_seconds {
        let stop = stop.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(seconds));
            stop.stop();
        });
    }
    let note = request.note.clone();
    let result = share_note(
        paths,
        &target,
        &ShareRequest {
            note: &request.note,
            permissions: Some(profile),
            holder: "daemon",
        },
        stop,
        &mut |event| {
            if let ShareEvent::Started {
                path,
                note_url,
                revision,
            } = event
            {
                if let Some(started) = started.take() {
                    let _ = started.send(Ok(json!({
                        "path": path,
                        "note_url": note_url,
                        "holder": "daemon",
                        "revision": revision,
                    })));
                }
            }
        },
    );
    match result {
        Err(error) => match started.take() {
            Some(started) => {
                let _ = started.send(Err(app_error(&error)));
            }
            None => eprintln!(
                "live HedgeDoc session on `{}` stopped: {}",
                note.escape_debug(),
                error.message()
            ),
        },
        Ok(_) => {
            if let Some(started) = started.take() {
                let _ = started.send(Err(RestError::new(
                    StatusCode::CONFLICT,
                    "the live session stopped before it started",
                )));
            }
        }
    }
}
