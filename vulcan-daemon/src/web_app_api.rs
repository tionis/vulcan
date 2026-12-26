//! `<endpoint>/app/api/…`: the web app's wiki API over HTTP
//! (`docs/specs/web-app.md` §4 and §8).
//!
//! A caller is a person signed in with the web session, read through the
//! permission profile `[hub.humans.<name>] profile` gives them, or a bearer
//! connection, read through its own profile. Either is capped by the
//! listener's ceiling. The reads and the note-management writes
//! themselves are `vulcan_app::web_api`.

use serde_json::json;
use vulcan_app::web_api::{handle_web_api_retained, WebApiRequest, WebApiResponse, WebAppAddress};
use vulcan_core::{resolve_device_permission_profile, resolve_permission_profile, VaultPaths};

use crate::hub_web::{json_error, json_response, sign_in_available};
use crate::mcp_execution::McpRequestCore;
use crate::mcp_http_codec::{McpHttpRequest, McpHttpResponse};
use crate::mcp_http_driver::{authenticate_mcp_http_request, McpHttpDriver};
use crate::mcp_transport::McpHttpConnection;

/// The id of the vault a single-vault listener serves, in app addresses.
pub const SINGLE_VAULT_ID: &str = "default";

/// A vault this listener serves, with the profiles bounding its readers.
pub(crate) struct WebVault {
    pub(crate) id: String,
    pub(crate) paths: VaultPaths,
    /// No reader may exceed this profile.
    ceiling: Option<String>,
    /// The profile of a person who names none.
    default_profile: Option<String>,
}

pub(crate) fn web_vaults<C: McpRequestCore>(context: &McpHttpDriver<'_, C>) -> Vec<WebVault> {
    #[cfg(feature = "oauth")]
    if let Some(runtime) = &context.named_runtime {
        return runtime
            .vaults
            .iter()
            .map(|(id, vault)| WebVault {
                id: id.as_str().to_string(),
                paths: vault.paths.clone(),
                ceiling: Some(vault.ceiling_profile.clone()),
                default_profile: Some(vault.default_profile.clone()),
            })
            .collect();
    }
    vec![WebVault {
        id: SINGLE_VAULT_ID.to_string(),
        paths: context.paths.clone(),
        ceiling: context.requested_profile.clone(),
        default_profile: context.requested_profile.clone(),
    }]
}

/// The hub caller for `human`, signed in on the web, in the vault at `paths`:
/// bounded by the profile the person reads that vault through (their own,
/// else the listener's default, within its ceiling).
pub(crate) fn person_hub_caller<C: McpRequestCore>(
    context: &McpHttpDriver<'_, C>,
    paths: &VaultPaths,
    human: &str,
) -> Result<vulcan_app::hub::HubCaller, String> {
    let vault = web_vaults(context)
        .into_iter()
        .find(|vault| vault.paths.vault_root() == paths.vault_root())
        .ok_or_else(|| "this listener does not serve that vault".to_string())?;
    let profile = person_profile(&vault, human)?;
    let selection =
        resolve_permission_profile(paths, profile.as_deref()).map_err(|e| e.to_string())?;
    let config = vulcan_core::load_vault_config(paths).config.hub;
    vulcan_app::hub::HubCaller::for_person(
        &config,
        human,
        "web",
        &[(selection.name.as_str(), &selection.profile)],
    )
    .map_err(|error| error.to_string())
}

/// The permission guard `human`, signed in on the web, writes the vault at
/// `paths` through (as [`person_hub_caller`] bounds their hub reads), with
/// the profile's name.
pub(crate) fn person_guard<C: McpRequestCore>(
    context: &McpHttpDriver<'_, C>,
    paths: &VaultPaths,
    human: &str,
) -> Result<(vulcan_core::ProfilePermissionGuard, String), String> {
    let vault = web_vaults(context)
        .into_iter()
        .find(|vault| vault.paths.vault_root() == paths.vault_root())
        .ok_or_else(|| "this listener does not serve that vault".to_string())?;
    let profile = person_profile(&vault, human)?;
    let selection =
        resolve_permission_profile(paths, profile.as_deref()).map_err(|e| e.to_string())?;
    let name = selection.name.clone();
    Ok((
        vulcan_core::ProfilePermissionGuard::new(paths, selection),
        name,
    ))
}

/// Who is reading `vault`, and through which profile.
pub(crate) enum Reader {
    /// A declared person, through `profile` (`None`: the vault's default).
    Person {
        human: String,
        profile: Option<String>,
    },
    /// Signed in, but not a person this vault declares.
    Stranger { subject: String },
    /// A bearer connection to this vault, with its grant's key and name.
    Connection {
        profile: Option<String>,
        grant: (String, String),
    },
}

/// The profile a person reads through: their own, else the vault's
/// default, refused when it exceeds the ceiling.
fn person_profile(vault: &WebVault, human: &str) -> Result<Option<String>, String> {
    let config = vulcan_core::load_vault_config(&vault.paths).config.hub;
    let own = config
        .humans
        .get(human)
        .and_then(|person| person.profile.clone());
    let profile = own
        .or_else(|| vault.default_profile.clone())
        .or_else(|| vault.ceiling.clone());
    if let (Some(name), Some(ceiling)) = (&profile, &vault.ceiling) {
        let current =
            resolve_permission_profile(&vault.paths, Some(name)).map_err(|e| e.to_string())?;
        let ceiling = resolve_device_permission_profile(&vault.paths, Some(ceiling))
            .map_err(|e| e.to_string())?;
        if !current.grant.is_subset_of(&ceiling.grant) {
            return Err(format!(
                "the profile `{name}` of `{human}` exceeds what this listener exposes"
            ));
        }
    }
    Ok(profile)
}

/// The reader of `vault` behind `request`: its web session first, then a
/// bearer token. `Ok(None)`: not signed in.
pub(crate) fn reader<C: McpRequestCore>(
    context: &McpHttpDriver<'_, C>,
    request: &McpHttpRequest,
    vault: &WebVault,
) -> Result<Option<Reader>, McpHttpResponse> {
    reader_with(context, request, vault, true)
}

/// As [`reader`]; with `used` false a web session's check does not count
/// as a use of it.
fn reader_with<C: McpRequestCore>(
    context: &McpHttpDriver<'_, C>,
    request: &McpHttpRequest,
    vault: &WebVault,
    used: bool,
) -> Result<Option<Reader>, McpHttpResponse> {
    if let Some((subject, human)) =
        crate::hub_web::web_human_with(context, request, &vault.paths, used)?
    {
        return Ok(Some(match human {
            Some(human) => Reader::Person {
                profile: person_profile(vault, &human)
                    .map_err(|message| json_error(403, "permission_denied", &message))?,
                human,
            },
            None => Reader::Stranger { subject },
        }));
    }
    // A listener open without a token (loopback) admits any local caller.
    let authority = match authenticate_mcp_http_request(context, request) {
        Ok(authority) => authority,
        Err(_) if !request.headers.contains_key("authorization") => return Ok(None),
        Err(response) => return Err(response),
    };
    if authority
        .wiki_id
        .as_ref()
        .is_some_and(|wiki| wiki.as_str() != vault.id)
    {
        return Err(json_error(
            403,
            "permission_denied",
            "this connection is to another vault",
        ));
    }
    let config = context
        .inner
        .protocol_config(&authority)
        .map_err(|error| json_error(error.status, "permission_denied", &error.message))?;
    Ok(Some(Reader::Connection {
        profile: config.permission_profile,
        grant: (config.grant_key, config.grant_name),
    }))
}

/// Serves `<endpoint>/app/api/<path>`.
#[must_use]
pub fn handle_web_app_api<C: McpRequestCore>(
    context: &McpHttpDriver<'_, C>,
    request: &McpHttpRequest,
    path: &str,
) -> McpHttpResponse {
    let vaults = web_vaults(context);
    if path == "me" {
        return me(context, request, &vaults);
    }
    let (id, route) = path.split_once('/').unwrap_or((path, ""));
    let id = vulcan_app::web_api::percent_decode(id).unwrap_or_default();
    let Some(vault) = vaults.iter().find(|vault| vault.id == id) else {
        return json_error(404, "not_found", &format!("no vault `{id}` here"));
    };
    let profile = match reader(context, request, vault) {
        Ok(Some(Reader::Person { profile, .. } | Reader::Connection { profile, .. })) => profile,
        Ok(Some(Reader::Stranger { subject })) => {
            return json_error(
                403,
                "permission_denied",
                &format!(
                    "`{subject}` is not a person this vault declares ([hub.humans.<name>] me)"
                ),
            )
        }
        Ok(None) => return json_error(401, "unauthorized", "sign in to read this vault"),
        Err(response) => return response,
    };
    // A change is a JSON `POST` from the listener's own origin, whoever
    // makes it: a session cookie rides along on any request a browser
    // sends, and a loopback listener without a token admits any local
    // caller, a page on another site included.
    if request.method != "GET"
        && !crate::hub_web::mutation_allowed(
            request,
            crate::hub_web::own_origin(context, request).as_deref(),
        )
    {
        return json_error(
            403,
            "permission_denied",
            "a change must be a same-origin JSON POST",
        );
    }
    let base = crate::web_app::app_base(&context.endpoint);
    let response = handle_web_api_retained(
        &vault.paths,
        profile.as_deref(),
        WebAppAddress {
            base: &base,
            vault: &vault.id,
        },
        &WebApiRequest {
            method: &request.method,
            route,
            query: &request.query,
            body: &request.body,
        },
        // The listener keeps renders, and universes and site pages for
        // every vault it serves.
        Some(context.renders.as_ref()),
    );
    web_api_response(response)
}

/// `GET app/api/me`: who is signed in, and the vaults they may open.
fn me<C: McpRequestCore>(
    context: &McpHttpDriver<'_, C>,
    request: &McpHttpRequest,
    vaults: &[WebVault],
) -> McpHttpResponse {
    if request.method != "GET" {
        return json_error(405, "method_not_allowed", "method not allowed");
    }
    let mut subject = None;
    let mut open = Vec::new();
    for vault in vaults {
        match reader(context, request, vault) {
            Ok(Some(Reader::Person { human, profile })) => {
                let config = vulcan_core::load_vault_config(&vault.paths).config.hub;
                let mut entry = json!({
                    "id": vault.id,
                    "human": human,
                    "profile": profile,
                    "operator": vulcan_app::hub::is_operator(&config, &human),
                });
                add_sites(context, &mut entry, &vault.paths, profile.as_deref());
                open.push(entry);
            }
            Ok(Some(Reader::Connection { profile, .. })) => {
                let mut entry = json!({
                    "id": vault.id, "human": null, "profile": profile, "operator": false,
                });
                add_sites(context, &mut entry, &vault.paths, profile.as_deref());
                open.push(entry);
            }
            Ok(Some(Reader::Stranger { subject: who })) => subject = Some(who),
            // A person whose profile cannot be used sees why.
            Err(response) if response.status == 403 => open.push(json!({
                "id": vault.id,
                "error": serde_json::from_slice::<serde_json::Value>(&response.body)
                    .ok()
                    .and_then(|body| body.get("error").cloned()),
            })),
            Ok(None) | Err(_) => {}
        }
    }
    if subject.is_none() {
        if let Some(token) = crate::hub_web::session_token(request) {
            subject = match context.hub_web.subject(token) {
                Ok(subject) => subject,
                Err(error) => return json_error(503, "unavailable", &error.to_string()),
            };
        }
    }
    let mut response = json_response(
        200,
        &json!({
            "signed_in": subject.is_some() || !open.is_empty(),
            "subject": subject,
            "vaults": open,
            "sign_in": sign_in_available(context),
            "version": env!("CARGO_PKG_VERSION"),
        }),
    );
    if let Some(cookie) = crate::hub_web::refreshed_session_cookie(context, request) {
        response.extra_headers.push(cookie);
    }
    response
}

/// Adds the vault's sites (`default_site`, `sites`) to a `me` entry, as
/// the reader reading through `profile` sees them.
fn add_sites<C: McpRequestCore>(
    context: &McpHttpDriver<'_, C>,
    entry: &mut serde_json::Value,
    paths: &VaultPaths,
    profile: Option<&str>,
) {
    let Ok(selection) = resolve_permission_profile(paths, profile) else {
        return;
    };
    let guard = vulcan_core::ProfilePermissionGuard::new(paths, selection);
    if let (Some(entry), serde_json::Value::Object(sites)) = (
        entry.as_object_mut(),
        vulcan_app::web_api::sites::web_sites(paths, &guard, Some(context.renders.site_cache())),
    ) {
        entry.extend(sites);
    }
}

/// A wiki API answer over HTTP. A file the browser could run script from is
/// always a download with an opaque type.
fn web_api_response(response: WebApiResponse) -> McpHttpResponse {
    if let Some(log) = &response.log {
        eprintln!("web app API: {log}");
    }
    let Some(file) = response.file else {
        let mut http = json_response(response.status, &response.body);
        http.extra_headers
            .push(("Cache-Control".to_string(), "no-store".to_string()));
        return http;
    };
    let name = file.name.replace(
        |character: char| !character.is_ascii_alphanumeric() && !".-_ ".contains(character),
        "_",
    );
    let disposition = if file.inline { "inline" } else { "attachment" };
    McpHttpResponse {
        status: 200,
        content_type: Some(file.media_type),
        body: file.bytes,
        extra_headers: vec![
            (
                "Content-Disposition".to_string(),
                format!("{disposition}; filename=\"{name}\""),
            ),
            ("X-Content-Type-Options".to_string(), "nosniff".to_string()),
            (
                "Content-Security-Policy".to_string(),
                "default-src 'none'; sandbox".to_string(),
            ),
            ("Cache-Control".to_string(), "private, no-cache".to_string()),
        ],
    }
}

/// How the live stream paces itself.
#[derive(Debug, Clone, Copy)]
pub struct LiveTiming {
    /// How often it looks for changes.
    pub poll: std::time::Duration,
    /// A comment line at least this often keeps proxies from closing it,
    /// and is how a stream learns that its client left.
    pub keepalive: std::time::Duration,
}

pub const LIVE_TIMING: LiveTiming = LiveTiming {
    poll: std::time::Duration::from_secs(1),
    keepalive: std::time::Duration::from_secs(5),
};

/// Who reads, as far as the stream must notice a change: the person (if
/// any) and the profile.
fn reader_key(reader: &Reader) -> Option<(Option<&str>, Option<&str>)> {
    match reader {
        Reader::Person { human, profile } => Some((Some(human), profile.as_deref())),
        Reader::Connection { profile, .. } => Some((None, profile.as_deref())),
        Reader::Stranger { .. } => None,
    }
}

/// `GET <endpoint>/app/live?vault=<id>`: the live stream of `vault.changed`,
/// `hub.event`, `hub.unread` and `sync.status` events
/// (`docs/specs/web-app.md` §5). It ends when the reader's session or
/// profile changes, or when `keep_going(tick)` says so (tests).
pub fn handle_web_app_live<C: McpRequestCore>(
    context: &McpHttpDriver<'_, C>,
    request: &McpHttpRequest,
    stream: &mut McpHttpConnection,
    timing: LiveTiming,
    keep_going: impl FnMut(u32) -> bool,
) -> std::io::Result<()> {
    handle_web_app_live_with(
        context,
        request,
        stream,
        timing,
        keep_going,
        &vulcan_app::mcp_sync::vault_sync_status,
    )
}

/// Where a live stream learns a vault's sync state: this process's sync
/// host, or a stand-in in tests.
pub(crate) type SyncSource<'a> = &'a dyn Fn(&std::path::Path) -> Option<vulcan_sync::SyncStatus>;

/// The hub caller a live stream follows for `human`: none for a bearer
/// connection or a person the hub does not declare.
fn live_hub_caller(
    paths: &vulcan_core::VaultPaths,
    human: Option<&str>,
    guard: &vulcan_core::ProfilePermissionGuard,
) -> Result<Option<vulcan_app::hub::HubCaller>, McpHttpResponse> {
    let Some(human) = human else {
        return Ok(None);
    };
    let config = vulcan_core::load_vault_config(paths).config.hub;
    match vulcan_app::hub::HubCaller::for_person(
        &config,
        human,
        "web",
        &[(guard.selection().name.as_str(), &guard.selection().profile)],
    ) {
        Ok(caller) => Ok(Some(caller)),
        // A person the hub does not declare follows the vault only.
        Err(_) if !config.humans.contains_key(human) => Ok(None),
        Err(error) => Err(json_error(403, "permission_denied", &error.to_string())),
    }
}

/// [`handle_web_app_live`] reading sync state from `sync`.
#[allow(clippy::too_many_lines)] // one stream's whole life, in order
pub(crate) fn handle_web_app_live_with<C: McpRequestCore>(
    context: &McpHttpDriver<'_, C>,
    request: &McpHttpRequest,
    stream: &mut McpHttpConnection,
    timing: LiveTiming,
    mut keep_going: impl FnMut(u32) -> bool,
    sync: SyncSource<'_>,
) -> std::io::Result<()> {
    use vulcan_app::web_api::live::{HubWatch, LiveSyncStatus, SyncWatch, VaultWatch};
    use vulcan_core::PermissionGuard as _;

    let LiveReader {
        vault,
        first,
        human,
        guard,
        site,
    } = match live_reader(context, request) {
        Ok(reader) => reader,
        Err(response) => return stream.respond(response),
    };
    // Vault changes cover the site's pages (`?site=`, the default site
    // when absent).
    let cache = context.renders.site_cache();
    let mut site_pages = match vulcan_app::web_api::live::LiveSitePages::start(
        &vault.paths,
        site.clone(),
        guard.clone(),
        Some(cache),
    ) {
        Ok(pages) => pages,
        Err(failure) => return stream.respond(web_api_response(failure.response(&site.name))),
    };
    let mut vault_watch = match VaultWatch::start(&vault.paths) {
        Ok(watch) => watch,
        Err(error) => return stream.respond(json_error(500, "failed", &error.to_string())),
    };
    let resumed = request
        .headers
        .get("last-event-id")
        .and_then(|last| last.trim().parse::<u64>().ok());
    let hub_watch = match live_hub_caller(&vault.paths, human.as_deref(), &guard) {
        Ok(caller) => caller,
        Err(response) => return stream.respond(response),
    };
    let mut hub_watch = hub_watch.map(|caller| HubWatch::new(caller, resumed));
    // A bearer connection follows the vault's files only.
    let mut sync_watch = human.is_some().then(SyncWatch::default);
    let detailed = guard.check_git().is_ok();
    if !stream.start_waiting_event_stream()? {
        return Ok(());
    }
    if resumed.is_some() {
        // Vault changes are not kept between connections: whatever the
        // client shows may be stale.
        write_live_event(stream, None, "reset", &json!({}))?;
    }
    let mut quiet = std::time::Duration::ZERO;
    let mut tick = 0;
    let mut presence = LivePresence::new(&vault.paths, guard.selection().name.clone());
    loop {
        let mut sent = false;
        for event in presence.poll(&context.collab) {
            write_live_event(stream, None, "presence", &event)?;
            sent = true;
        }
        if let Some(watch) = hub_watch.as_mut() {
            match watch.poll(&vault.paths) {
                Ok(update) => {
                    for event in &update.events {
                        write_live_event(stream, Some(event.position), "hub.event", event)?;
                        sent = true;
                    }
                    if let Some(unread) = update.unread {
                        write_live_event(stream, None, "hub.unread", &json!({ "unread": unread }))?;
                        sent = true;
                    }
                }
                Err(error) => return write_live_closed(stream, &error.to_string()),
            }
        }
        if let Some(watch) = sync_watch.as_mut() {
            let current =
                sync(vault.paths.vault_root()).map(|status| LiveSyncStatus::new(&status, detailed));
            if let Some(status) = watch.poll(current) {
                write_live_event(stream, None, "sync.status", &status)?;
                sent = true;
            }
        }
        match vault_watch.poll_site(&vault.paths, &mut site_pages, Some(cache)) {
            Ok(Some(changes)) => {
                write_live_event(stream, None, "vault.changed", &changes)?;
                sent = true;
            }
            Ok(None) => {}
            Err(error) => {
                if let vulcan_app::web_api::live::LiveWatchError::Site(failure) = &error {
                    eprintln!("web app live stream, site `{}`: {}", site.name, failure.0);
                }
                return write_live_closed(stream, &error.to_string());
            }
        }
        if !keep_going(tick) {
            return Ok(());
        }
        // The first round replayed what the client missed; from here on
        // the stream only waits.
        if tick == 0 {
            stream.leave_request_limit();
        }
        tick += 1;
        std::thread::sleep(timing.poll);
        quiet = if sent {
            std::time::Duration::ZERO
        } else {
            quiet + timing.poll
        };
        if live_reader_changed(context, request, &vault, &first) {
            return write_live_closed(stream, "the session or its profile changed");
        }
        if quiet >= timing.keepalive {
            crate::mcp_http_codec::write_mcp_http_sse_keepalive(stream)?;
            quiet = std::time::Duration::ZERO;
        }
    }
}

/// `presence` on the live stream (design §11): who is in each co-edited
/// note the reader may read, checked against the document's live text so
/// a tag that hides a note hides its presence too (§8.1).
struct LivePresence {
    paths: VaultPaths,
    profile: String,
    since: u64,
    /// Paths whose presence the reader was shown, so a note that turns
    /// hidden is reported empty once.
    shown: std::collections::BTreeSet<String>,
}

impl LivePresence {
    fn new(paths: &VaultPaths, profile: String) -> Self {
        Self {
            paths: paths.clone(),
            profile,
            since: 0,
            shown: std::collections::BTreeSet::new(),
        }
    }

    fn poll(
        &mut self,
        collab: &vulcan_app::collab::service::CollabService,
    ) -> Vec<serde_json::Value> {
        use vulcan_app::collab::host::{Access, CollabAuthority, Principal};
        let (version, changes) = collab.presence_since(self.since);
        self.since = version;
        let authority = vulcan_app::collab::vault::ProfileAuthority::new(&self.paths);
        let reader = Principal {
            key: String::new(),
            name: String::new(),
            profile: Some(self.profile.clone()),
            grant: None,
        };
        let mut events = Vec::new();
        for change in changes {
            if change.root != self.paths.vault_root() {
                continue;
            }
            let visible = matches!(
                authority.access(&reader, &change.path, &change.text),
                Access::Read | Access::Write
            );
            let people: Vec<serde_json::Value> = if visible {
                change
                    .people
                    .iter()
                    .map(|person| {
                        json!({
                            "name": person.name,
                            "color": person.color,
                            "mode": person.mode,
                        })
                    })
                    .collect()
            } else if self.shown.contains(&change.path) {
                Vec::new()
            } else {
                continue;
            };
            if people.is_empty() {
                self.shown.remove(&change.path);
            } else {
                self.shown.insert(change.path.clone());
            }
            events.push(json!({ "path": change.path, "people": people }));
        }
        events
    }
}

/// The vault a live stream follows and who follows it.
struct LiveReader {
    vault: WebVault,
    first: Reader,
    human: Option<String>,
    guard: vulcan_core::ProfilePermissionGuard,
    /// The site whose pages its vault changes cover.
    site: vulcan_core::sites::ResolvedSite,
}

/// Who opens a live stream on which vault, or the answer refusing them.
/// Whether a live stream's reader is no longer `first`. A session store
/// that cannot be read at the moment changes nothing (the stream goes on
/// to the next tick), and the recheck is not a use of a web session: an
/// open tab alone does not keep it alive.
fn live_reader_changed<C: McpRequestCore>(
    context: &McpHttpDriver<'_, C>,
    request: &McpHttpRequest,
    vault: &WebVault,
    first: &Reader,
) -> bool {
    let current = match reader_with(context, request, vault, false) {
        Ok(current) => current,
        Err(response) if response.status == 503 => return false,
        Err(_) => None,
    };
    current.as_ref().and_then(reader_key) != reader_key(first)
}

fn live_reader<C: McpRequestCore>(
    context: &McpHttpDriver<'_, C>,
    request: &McpHttpRequest,
) -> Result<LiveReader, McpHttpResponse> {
    if request.method != "GET" {
        return Err(json_error(405, "method_not_allowed", "method not allowed"));
    }
    let vaults = web_vaults(context);
    let requested = url::form_urlencoded::parse(request.query.as_bytes())
        .find(|(key, _)| key == "vault")
        .map(|(_, value)| value.into_owned());
    let vault = match requested {
        Some(id) => vaults.into_iter().find(|vault| vault.id == id),
        None if vaults.len() == 1 => vaults.into_iter().next(),
        None => {
            return Err(json_error(
                400,
                "invalid_argument",
                "this listener serves several vaults; pass ?vault=<id>",
            ))
        }
    };
    let Some(vault) = vault else {
        return Err(json_error(404, "not_found", "no such vault here"));
    };
    let first = match reader(context, request, &vault) {
        Ok(Some(Reader::Stranger { subject })) => {
            return Err(json_error(
                403,
                "permission_denied",
                &format!("`{subject}` is not a person this vault declares"),
            ))
        }
        Ok(Some(reader)) => reader,
        Ok(None) => {
            return Err(json_error(
                401,
                "unauthorized",
                "sign in to follow this vault",
            ))
        }
        Err(response) => return Err(response),
    };
    let (human, profile) = match &first {
        Reader::Person { human, profile } => (Some(human.clone()), profile.clone()),
        Reader::Connection { profile, .. } => (None, profile.clone()),
        Reader::Stranger { .. } => unreachable!("refused above"),
    };
    let guard = match resolve_permission_profile(&vault.paths, profile.as_deref()) {
        Ok(selection) => vulcan_core::ProfilePermissionGuard::new(&vault.paths, selection),
        Err(error) => return Err(json_error(403, "permission_denied", &error.to_string())),
    };
    let requested_site = url::form_urlencoded::parse(request.query.as_bytes())
        .find(|(key, _)| key == "site")
        .map(|(_, value)| value.into_owned());
    let sites = vulcan_core::load_vault_config(&vault.paths).config.sites;
    let site = vulcan_core::sites::resolve_site(&sites, requested_site.as_deref())
        .map_err(|error| json_error(404, "not_found", &error.to_string()))?;
    Ok(LiveReader {
        vault,
        first,
        human,
        guard,
        site,
    })
}

fn write_live_event(
    stream: &mut impl std::io::Write,
    id: Option<u64>,
    event: &str,
    data: &impl serde::Serialize,
) -> std::io::Result<()> {
    let data = serde_json::to_string(data).map_err(std::io::Error::other)?;
    let id = id.map_or_else(String::new, |id| format!("id: {id}\n"));
    // One frame, one write: each write is a chunk of its own.
    stream.write_all(format!("{id}event: {event}\ndata: {data}\n\n").as_bytes())?;
    stream.flush()
}

fn write_live_closed(stream: &mut impl std::io::Write, reason: &str) -> std::io::Result<()> {
    write_live_event(stream, None, "closed", &json!({ "reason": reason }))
}
