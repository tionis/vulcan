//! Configured reference sources: listing and refresh.

use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use vulcan_core::config::{
    IntegrationConnectorConfig, IntegrationProfileConfig, IntegrationRouteConfig, VaultConfig,
};
use vulcan_core::pim::contentline::Document;
use vulcan_core::pim::ical::project;
use vulcan_core::{PermissionGuard, VaultPaths};

use super::delta::{diff, snapshot, SourceDelta};
use super::replica::{meta, replica_path, Replica, Resource};
use crate::integrations::{begin_route_run, validate_routes, RouteDiagnosticSeverity};
use crate::AppError;

/// Default cap on one fetched body (`max_content_bytes`).
pub const DEFAULT_MAX_BODY_BYTES: usize = 20 * 1024 * 1024;
pub const DEFAULT_TIMEOUT_SECONDS: u64 = 30;
pub const DEFAULT_MAX_REDIRECTS: u32 = 5;
pub const DEFAULT_MAX_RETRIES: u32 = 2;

/// What `calendar list` shows for one source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SourceStatus {
    pub name: String,
    pub connector: IntegrationConnectorConfig,
    pub enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub schedule: Option<String>,
    /// Whether a replica exists on this device.
    pub replicated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refreshed_unix_seconds: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attempted_unix_seconds: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    pub resources: usize,
    pub events: usize,
    pub contacts: usize,
    /// Increases with every refresh that changed something.
    pub generation: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RefreshOutcome {
    /// New content replaced the replica.
    Updated,
    /// The server reported no change.
    NotModified,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RefreshReport {
    pub source: String,
    pub connector: IntegrationConnectorConfig,
    pub outcome: RefreshOutcome,
    pub resources: usize,
    pub events: usize,
    pub contacts: usize,
    pub bytes: usize,
    pub refreshed_unix_seconds: u64,
    /// The replica's generation after this refresh.
    pub generation: u64,
    /// The items this refresh added, changed and removed.
    pub delta: SourceDelta,
    /// What the change set off on the route's owner device; absent for an
    /// empty delta and on other devices.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fan_out: Option<super::fanout::SourceFanOut>,
    /// The run of the source's `task_inbox` after the refresh, on its owner
    /// device.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_inbox: Option<super::inbox::TaskInboxRun>,
}

#[cfg_attr(not(feature = "web"), allow(dead_code))]
/// Credentials resolved from the environment. Never serialized or logged.
#[derive(Clone, PartialEq, Eq)]
pub enum Auth {
    None,
    Basic { username: String, password: String },
    Bearer(String),
}

impl std::fmt::Debug for Auth {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::None => "Auth::None",
            Self::Basic { .. } => "Auth::Basic(..)",
            Self::Bearer(_) => "Auth::Bearer(..)",
        })
    }
}

/// Every configured reference source `guard` may read, with its replica's
/// state on this device.
pub fn list_sources(
    paths: &VaultPaths,
    config: &VaultConfig,
    guard: &impl PermissionGuard,
) -> Result<Vec<SourceStatus>, AppError> {
    let mut sources = Vec::new();
    for (name, route) in reference_routes(config) {
        if guard.check_source_read(name).is_err() {
            continue;
        }
        let replica = Replica::open_read_only(&replica_path(paths, name));
        let mut status = SourceStatus {
            name: name.clone(),
            connector: route.connector,
            enabled: route.enabled,
            schedule: route.schedule.clone(),
            replicated: replica.is_some(),
            refreshed_unix_seconds: None,
            attempted_unix_seconds: None,
            last_error: None,
            resources: 0,
            events: 0,
            contacts: 0,
            generation: 0,
        };
        if let Some(replica) = replica {
            status.generation = replica.generation()?;
            status.refreshed_unix_seconds = seconds(replica.meta(meta::REFRESHED)?);
            status.attempted_unix_seconds = seconds(replica.meta(meta::ATTEMPTED)?);
            status.last_error = replica.meta(meta::LAST_ERROR)?;
            let resources = replica.resources()?;
            status.resources = resources.len();
            status.events = resources
                .iter()
                .map(|resource| count_events(&resource.body))
                .sum();
            status.contacts = resources
                .iter()
                .map(|resource| count_contacts(&resource.body))
                .sum();
        }
        sources.push(status);
    }
    Ok(sources)
}

/// The routes that are reference sources, by name.
pub fn reference_routes(
    config: &VaultConfig,
) -> impl Iterator<Item = (&String, &IntegrationRouteConfig)> {
    config
        .integrations
        .routes
        .iter()
        .filter(|(_, route)| route.connector.is_reference_source())
}

/// Refreshes source `name` into its replica. `env` looks up environment
/// variables, so tests need not touch the process environment. On failure the
/// replica keeps its previous content and records a sanitized error.
pub fn refresh_source(
    paths: &VaultPaths,
    config: &VaultConfig,
    name: &str,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<RefreshReport, AppError> {
    let route = config
        .integrations
        .routes
        .get(name)
        .filter(|route| route.connector.is_reference_source())
        .ok_or_else(|| {
            AppError::operation(format!("no calendar or contact source named `{name}`"))
        })?;
    let invalid = validate_routes(config)
        .diagnostics
        .into_iter()
        .find(|diagnostic| {
            diagnostic.route == name && diagnostic.severity == RouteDiagnosticSeverity::Error
        });
    if let Some(diagnostic) = invalid {
        return Err(AppError::operation(format!(
            "source `{name}` is misconfigured ({}: {}); run `vulcan integration validate {name}`",
            diagnostic.field, diagnostic.message
        )));
    }
    let profile = &config.integrations.profiles[&route.profile];
    let path = replica_path(paths, name);
    let mut replica = Replica::open(&path)?;
    let now = unix_seconds();
    replica.set_meta(meta::ATTEMPTED, Some(&now.to_string()))?;
    let first_load = replica.meta(meta::REFRESHED)?.is_none();
    let before = snapshot(&replica.resources()?);
    match refresh_into(&mut replica, route, profile, env, now) {
        Ok(mut report) => {
            replica.set_meta(meta::LAST_ERROR, None)?;
            report.source = name.to_string();
            let after = snapshot(&replica.resources()?);
            report.delta = diff(&before, &after, first_load || replica.is_baseline());
            let mut generation = replica.generation()?;
            if !report.delta.is_empty() {
                generation += 1;
                replica.set_generation(generation)?;
            }
            if report.delta.baseline {
                replica.set_meta(meta::BASELINE, Some(&now.to_string()))?;
            }
            report.generation = generation;
            Ok(report)
        }
        Err(error) => {
            replica.set_meta(meta::LAST_ERROR, Some(&error.to_string()))?;
            Err(error)
        }
    }
}

/// Reads refresh a source older than this, unless its route sets
/// `max_age_seconds`.
pub const DEFAULT_MAX_AGE_SECONDS: u64 = 300;
/// The default for `webcal` feeds, which are public and change slowly.
pub const DEFAULT_WEBCAL_MAX_AGE_SECONDS: u64 = 3600;
/// After a failed refresh on read, further reads answer from the replica for
/// this long instead of waiting on an unreachable server again.
pub const READ_RETRY_BACKOFF_SECONDS: u64 = 60;

/// How old a source's data may be before a read refreshes it first.
#[must_use]
pub fn route_max_age_seconds(route: &IntegrationRouteConfig) -> u64 {
    route
        .max_age_seconds
        .unwrap_or(if route.connector == IntegrationConnectorConfig::Webcal {
            DEFAULT_WEBCAL_MAX_AGE_SECONDS
        } else {
            DEFAULT_MAX_AGE_SECONDS
        })
}

/// Adaptive polling bounds of the daemon's source watcher, in seconds:
/// `(poll_min_seconds, poll_max_seconds)`, 30 and 900 unless the route sets
/// them (900 and 3600 for `webcal`).
#[must_use]
pub fn route_poll_bounds_seconds(route: &IntegrationRouteConfig) -> (u64, u64) {
    let (min, max) = if route.connector == IntegrationConnectorConfig::Webcal {
        (900, 3600)
    } else {
        (30, 900)
    };
    (
        route.poll_min_seconds.unwrap_or(min),
        route.poll_max_seconds.unwrap_or(max),
    )
}

/// A source that could not be refreshed for a read, so the read answers from
/// the replica.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StaleSource {
    pub source: String,
    pub error: String,
    /// Unix seconds of the last successful refresh; `None` if never refreshed.
    pub refreshed_unix_seconds: Option<u64>,
}

/// Which kinds of source a read uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadScope {
    Calendars,
    Contacts,
    All,
}

impl ReadScope {
    fn covers(self, connector: IntegrationConnectorConfig) -> bool {
        match self {
            Self::All => true,
            Self::Contacts => connector == IntegrationConnectorConfig::Carddav,
            Self::Calendars => connector != IntegrationConnectorConfig::Carddav,
        }
    }
}

/// The outcome of [`refresh_for_read`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ReadRefresh {
    pub refreshed: Vec<RefreshReport>,
    pub stale: Vec<StaleSource>,
}

/// Refreshes the sources a read is about to use whose last refresh is older
/// than their `max_age_seconds`. `only` names the sources the read covers
/// (empty means every enabled source `guard` may read); `offline` skips the
/// refresh altogether. A source that cannot be refreshed (the server is
/// unreachable, the route is misconfigured) is reported in `stale` and the
/// read answers from its replica.
///
/// This refreshes this device's own replica, so it does not check the route's
/// `owner_device`: only side effects are owner-only.
pub fn refresh_for_read(
    paths: &VaultPaths,
    config: &VaultConfig,
    guard: &impl PermissionGuard,
    scope: ReadScope,
    only: &[String],
    offline: bool,
    env: &dyn Fn(&str) -> Option<String>,
) -> ReadRefresh {
    let mut outcome = ReadRefresh::default();
    if offline {
        return outcome;
    }
    let now = unix_seconds();
    for (name, route) in reference_routes(config) {
        if !route.enabled
            || !scope.covers(route.connector)
            || (!only.is_empty() && !only.contains(name))
            || guard.check_source_read(name).is_err()
        {
            continue;
        }
        let replica = Replica::open_read_only(&replica_path(paths, name));
        let refreshed = replica
            .as_ref()
            .and_then(|replica| replica.meta(meta::REFRESHED).ok().flatten())
            .and_then(|value| value.parse::<u64>().ok());
        if refreshed.is_some_and(|at| now.saturating_sub(at) < route_max_age_seconds(route)) {
            continue;
        }
        let failure = replica.as_ref().and_then(|replica| {
            let error = replica.meta(meta::LAST_ERROR).ok().flatten()?;
            let attempted = replica
                .meta(meta::ATTEMPTED)
                .ok()
                .flatten()
                .and_then(|value| value.parse::<u64>().ok())?;
            (now.saturating_sub(attempted) < READ_RETRY_BACKOFF_SECONDS).then_some(error)
        });
        if let Some(error) = failure {
            outcome.stale.push(StaleSource {
                source: name.clone(),
                error,
                refreshed_unix_seconds: refreshed,
            });
            continue;
        }
        match refresh_route(paths, config, name, env) {
            Ok(report) => outcome.refreshed.push(report),
            Err(error) => outcome.stale.push(StaleSource {
                source: name.clone(),
                error: error.to_string(),
                refreshed_unix_seconds: refreshed,
            }),
        }
    }
    outcome
}

/// [`refresh_source`] as a route run: under the route's run lock, with the
/// outcome recorded in its run history, which `integration status` and
/// `integration run --scheduled` read. After the replica is committed, a
/// change fans out on the route's owner device
/// ([`super::fanout::fan_out_source_change`]).
///
/// Then, on the owner device of a source with a `task_inbox`, the inbox runs
/// ([`super::inbox::run_task_inbox`]) under the vault's default permission
/// profile; its outcome is in `task_inbox` and never fails the refresh.
pub fn refresh_route(
    paths: &VaultPaths,
    config: &VaultConfig,
    name: &str,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<RefreshReport, AppError> {
    refresh_route_with(paths, config, name, env, true)
}

/// [`refresh_route`], running the source's task inbox afterwards only if
/// `task_inbox` is set; `calendar inbox` runs it itself.
pub fn refresh_route_with(
    paths: &VaultPaths,
    config: &VaultConfig,
    name: &str,
    env: &dyn Fn(&str) -> Option<String>,
    task_inbox: bool,
) -> Result<RefreshReport, AppError> {
    let run = begin_route_run(paths, name, false)?;
    match refresh_source(paths, config, name, env) {
        Ok(mut report) => {
            run.finish("completed", None)?;
            report.fan_out = super::fanout::fan_out_source_change(paths, config, name, &report);
            if task_inbox {
                report.task_inbox = run_route_inbox(paths, config, name, env);
            }
            Ok(report)
        }
        Err(error) => {
            run.finish("failed", Some(error.to_string()))?;
            Err(error)
        }
    }
}

/// The task inbox after a refresh: only for a source that has one, on its
/// owner device (a route without `owner_device` fails validation).
#[cfg_attr(not(feature = "web"), allow(unused_variables))]
fn run_route_inbox(
    paths: &VaultPaths,
    config: &VaultConfig,
    name: &str,
    env: &dyn Fn(&str) -> Option<String>,
) -> Option<super::inbox::TaskInboxRun> {
    let route = config.integrations.routes.get(name)?;
    route.task_inbox.as_ref()?;
    route.owner_device.as_ref()?;
    crate::integrations::ensure_route_owner(name, route).ok()?;
    #[cfg(feature = "web")]
    {
        let run = || -> Result<super::inbox::TaskInboxReport, AppError> {
            let profile = vulcan_core::resolve_selected_permission_profile(paths, None)
                .map_err(AppError::operation)?;
            let guard = vulcan_core::ProfilePermissionGuard::new(paths, profile);
            let server = super::inbox::caldav_task_server(paths, config, name, env)?;
            super::inbox::run_task_inbox(
                paths,
                config,
                name,
                &guard,
                None,
                server.as_ref(),
                super::inbox::InboxOptions::default(),
            )
        };
        Some(run().map_or_else(
            |error| super::inbox::TaskInboxRun::Failed {
                error: error.to_string(),
            },
            super::inbox::TaskInboxRun::Ran,
        ))
    }
    #[cfg(not(feature = "web"))]
    {
        Some(super::inbox::TaskInboxRun::Failed {
            error: "the task inbox writes to CalDAV and requires the `web` feature".to_string(),
        })
    }
}

#[cfg_attr(not(feature = "web"), allow(unused_variables))]
fn refresh_into(
    replica: &mut Replica,
    route: &IntegrationRouteConfig,
    profile: &IntegrationProfileConfig,
    env: &dyn Fn(&str) -> Option<String>,
    now: u64,
) -> Result<RefreshReport, AppError> {
    match route.connector {
        #[cfg(feature = "web")]
        IntegrationConnectorConfig::Webcal => {
            super::webcal::refresh(replica, route, profile, env, now)
        }
        #[cfg(not(feature = "web"))]
        IntegrationConnectorConfig::Webcal => Err(AppError::operation(
            "refreshing webcal sources requires the `web` feature",
        )),
        #[cfg(feature = "web")]
        IntegrationConnectorConfig::Caldav | IntegrationConnectorConfig::Carddav => {
            super::dav::refresh(replica, route, profile, env, now)
        }
        #[cfg(not(feature = "web"))]
        IntegrationConnectorConfig::Caldav | IntegrationConnectorConfig::Carddav => {
            Err(AppError::operation(format!(
                "refreshing `{}` sources requires the `web` feature",
                route.connector.as_str()
            )))
        }
        IntegrationConnectorConfig::Outline
        | IntegrationConnectorConfig::SilverBullet
        | IntegrationConnectorConfig::GitWiki
        | IntegrationConnectorConfig::HedgeDoc
        | IntegrationConnectorConfig::RpgEngine => Err(AppError::operation(format!(
            "`{}` routes are not reference sources",
            route.connector.as_str()
        ))),
    }
}

/// The profile's endpoint URL, from `url` or the variable `url_env` names.
/// Errors name the variable, never the value.
pub fn resolve_endpoint(
    profile: &IntegrationProfileConfig,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<String, AppError> {
    if let Some(url) = profile.url.as_deref() {
        return Ok(url.to_string());
    }
    let variable = profile
        .url_env
        .as_deref()
        .ok_or_else(|| AppError::operation("the profile has neither `url` nor `url_env`"))?;
    env(variable)
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            AppError::operation(format!(
                "environment variable `{variable}` named by `url_env` is not set"
            ))
        })
}

#[cfg_attr(not(feature = "web"), allow(dead_code))]
pub fn resolve_auth(
    profile: &IntegrationProfileConfig,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<Auth, AppError> {
    let secret = |field: &str, variable: &str| {
        env(variable)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                AppError::operation(format!(
                    "environment variable `{variable}` named by `{field}` is not set"
                ))
            })
    };
    if let Some(variable) = profile.password_env.as_deref() {
        return Ok(Auth::Basic {
            username: profile.username.clone().unwrap_or_default(),
            password: secret("password_env", variable)?,
        });
    }
    if let Some(variable) = profile.token_env.as_deref() {
        return Ok(Auth::Bearer(secret("token_env", variable)?));
    }
    Ok(Auth::None)
}

#[cfg_attr(not(feature = "web"), allow(dead_code))]
/// `webcal://` and `webcals://` are HTTPS (`webcal` predates TLS everywhere,
/// and no feed should be fetched in the clear by default).
pub(crate) fn normalize_feed_url(url: &str) -> String {
    match url.split_once("://") {
        Some((scheme, rest))
            if scheme.eq_ignore_ascii_case("webcal") || scheme.eq_ignore_ascii_case("webcals") =>
        {
            format!("https://{rest}")
        }
        _ => url.to_string(),
    }
}

#[cfg_attr(not(feature = "web"), allow(dead_code))]
/// A digest identifying an endpoint and user without storing either.
pub(crate) fn endpoint_digest(url: &str, auth: &Auth) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(url.as_bytes());
    hasher.update(&[0]);
    if let Auth::Basic { username, .. } = auth {
        hasher.update(username.as_bytes());
    }
    hasher.finalize().to_hex()[..16].to_string()
}

#[cfg_attr(not(feature = "web"), allow(dead_code))]
/// Checks that `body` is an iCalendar object and counts its events.
pub(crate) fn validate_calendar_body(body: &[u8]) -> Result<usize, AppError> {
    let text =
        std::str::from_utf8(body).map_err(|_| AppError::operation("the feed is not UTF-8 text"))?;
    let (calendar, roots) = project(&Document::parse(text));
    if !roots.iter().any(|root| root.name == "VCALENDAR") {
        return Err(AppError::operation(
            "the response is not an iCalendar object (no BEGIN:VCALENDAR)",
        ));
    }
    Ok(calendar.events.len())
}

pub(crate) fn count_contacts(body: &[u8]) -> usize {
    std::str::from_utf8(body).map_or(0, |text| {
        vulcan_core::pim::vcard::project(&Document::parse(text))
            .contacts
            .len()
    })
}

pub(crate) fn count_events(body: &[u8]) -> usize {
    std::str::from_utf8(body).map_or(0, |text| project(&Document::parse(text)).0.events.len())
}

#[cfg_attr(not(feature = "web"), allow(dead_code))]
pub(crate) fn resource(href: &str, etag: Option<String>, body: Vec<u8>) -> Resource {
    Resource {
        href: href.to_string(),
        etag,
        body,
    }
}

fn seconds(value: Option<String>) -> Option<u64> {
    value.and_then(|value| value.parse().ok())
}

pub(crate) fn unix_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile() -> IntegrationProfileConfig {
        IntegrationProfileConfig {
            connector: Some(IntegrationConnectorConfig::Webcal),
            url_env: Some("FEED_URL".into()),
            username: Some("me".into()),
            password_env: Some("FEED_PASSWORD".into()),
            ..IntegrationProfileConfig::default()
        }
    }

    #[test]
    fn endpoints_and_credentials_come_from_named_variables() {
        let env = |name: &str| match name {
            "FEED_URL" => Some(" https://feeds.example.invalid/secret.ics ".to_string()),
            "FEED_PASSWORD" => Some("hunter2".to_string()),
            _ => None,
        };
        assert_eq!(
            resolve_endpoint(&profile(), &env).unwrap(),
            "https://feeds.example.invalid/secret.ics"
        );
        assert_eq!(
            resolve_auth(&profile(), &env).unwrap(),
            Auth::Basic {
                username: "me".into(),
                password: "hunter2".into()
            }
        );
        assert_eq!(
            format!("{:?}", resolve_auth(&profile(), &env).unwrap()),
            "Auth::Basic(..)"
        );

        let none = |_: &str| None;
        let error = resolve_endpoint(&profile(), &none).unwrap_err().to_string();
        assert!(error.contains("`FEED_URL`"), "{error}");
        let error = resolve_auth(&profile(), &none).unwrap_err().to_string();
        assert!(error.contains("`FEED_PASSWORD`"), "{error}");
    }

    #[test]
    fn webcal_urls_become_https() {
        assert_eq!(normalize_feed_url("webcal://h/a.ics"), "https://h/a.ics");
        assert_eq!(normalize_feed_url("WEBCALS://h/a.ics"), "https://h/a.ics");
        assert_eq!(normalize_feed_url("http://h/a.ics"), "http://h/a.ics");
    }

    #[test]
    fn calendar_bodies_are_validated() {
        let body = b"BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:a\r\nDTSTART:20261201T090000Z\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        assert_eq!(validate_calendar_body(body).unwrap(), 1);
        assert!(validate_calendar_body(b"<html>login</html>").is_err());
        assert!(validate_calendar_body(&[0xff, 0xfe]).is_err());
    }

    #[test]
    fn endpoint_digests_change_with_url_and_user_only() {
        let basic = |user: &str, password: &str| Auth::Basic {
            username: user.into(),
            password: password.into(),
        };
        let a = endpoint_digest("https://h/a", &basic("me", "x"));
        assert_eq!(a, endpoint_digest("https://h/a", &basic("me", "rotated")));
        assert_ne!(a, endpoint_digest("https://h/b", &basic("me", "x")));
        assert_ne!(a, endpoint_digest("https://h/a", &basic("you", "x")));
    }
}
