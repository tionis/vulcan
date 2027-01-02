//! The hub's operator web UI on remote MCP listeners (`<endpoint>/hub`).
//!
//! A person signs in with `IndieAuth`, the listener's sign-in, and gets a
//! session cookie. The signed-in identity URL is matched against the vault's
//! `[hub.humans.<name>] me`, and that person then acts in the hub through the
//! JSON API under `<endpoint>/hub/api/`. The same API also takes the
//! listener's bearer tokens, for programs, which act as their grant.
//!
//! The cookie is `HttpOnly`, `SameSite=Strict` and scoped to `<endpoint>/hub`;
//! a mutating request must be a JSON `POST`, which a cross-site form cannot
//! send, and its `Origin`, when present, must be the listener's own.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use base64::prelude::{Engine as _, BASE64_URL_SAFE_NO_PAD};

use vulcan_app::hub::markdown::{body_html, encode_path, LinkPolicy};
use vulcan_app::hub::{handle_hub_api, HubApiRequest, HubApiResponse};
use vulcan_app::request_log::LocalRequestLog;
use vulcan_core::VaultPaths;

use crate::mcp_execution::McpRequestCore;
use crate::mcp_http_codec::{McpHttpRequest, McpHttpResponse};
use crate::mcp_http_driver::{authenticate_mcp_http_request, create_mcp_http_core, McpHttpDriver};

/// The session cookie's name.
pub const SESSION_COOKIE: &str = "vulcan_web_session";
/// How long a web session lasts after its last use.
pub const SESSION_LIFETIME: Duration =
    Duration::from_secs(crate::mcp_web_sessions::WEB_SESSION_LIFETIME_SECONDS);
const SIGN_IN_LIFETIME: Duration = Duration::from_secs(600);
const MAX_SESSIONS: usize = 256;
const MAX_PENDING: usize = 256;

struct WebSession {
    subject: String,
    expires_at: Instant,
}

/// Where a named remote keeps its sessions.
struct SessionStore {
    store: crate::mcp_state::McpAuthorizationStore,
    remote: crate::mcp_remote::McpRemoteId,
}

struct PendingSignIn {
    verifier: String,
    landing: SignInLanding,
    /// The value of the browser's sign-in cookie, which the callback must
    /// carry: a sign-in finishes only in the browser that started it.
    binder: String,
    /// The session the browser had, ended once the new one exists.
    previous: Option<String>,
    expires_at: Instant,
}

/// A sign-in started at `/login` and finished at the `IndieAuth` callback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignInStart {
    pub state: String,
    pub verifier: String,
    /// The value of the sign-in cookie that binds it to this browser.
    pub binder: String,
}

/// A sign-in taken at its callback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignInTaken {
    pub verifier: String,
    pub landing: SignInLanding,
    pub binder: String,
    pub previous: Option<String>,
}

/// The cookie binding a sign-in to the browser that started it.
pub const SIGN_IN_COOKIE: &str = "vulcan_sign_in";

/// Where a finished web sign-in lands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignInLanding {
    /// `<endpoint>/hub`, which leads into the web app's hub.
    Hub,
    /// The web app, `<endpoint>/app/`.
    App,
    /// A page of the web app: a path [`return_path`] accepted, such as a
    /// post's deep link.
    Return(String),
}

/// The longest return path a sign-in carries.
pub const MAX_RETURN_PATH: usize = 2048;

/// `path` as a place a sign-in may return to, or `None`: a same-origin
/// path starting with `<endpoint>/app/`, at most 2 KiB, without `//`,
/// `\`, control characters, a fragment or dot segments
/// (`docs/specs/hub-attention.md` §7.4). The fragment is restored by the
/// app itself, which never sends it.
#[must_use]
pub fn return_path(path: &str, endpoint: &str) -> Option<String> {
    let app = crate::web_app::app_base(endpoint);
    let refused = path.len() > MAX_RETURN_PATH
        || !path.starts_with(&app)
        || path.contains("//")
        || path.contains('\\')
        || path.contains('#')
        || path.chars().any(char::is_control);
    if refused {
        return None;
    }
    let route = path.split('?').next().unwrap_or_default();
    let dot_segment = route.split('/').any(|segment| {
        let decoded = segment.to_ascii_lowercase().replace("%2e", ".");
        decoded == "." || decoded == ".."
    });
    let encoded_separator =
        route.to_ascii_lowercase().contains("%2f%2f") || route.to_ascii_lowercase().contains("%5c");
    (!dot_segment && !encoded_separator).then(|| path.to_string())
}

/// Web sessions and sign-ins in progress. A named remote's sessions are
/// stored hashed in the daemon's authorization state and survive restarts;
/// a listener without one keeps them in memory. Sessions last 30 days from
/// their last use. Sign-ins in progress are always in memory.
#[derive(Default)]
pub struct HubWebSessions {
    sessions: Mutex<BTreeMap<String, WebSession>>,
    pending: Mutex<BTreeMap<String, PendingSignIn>>,
    stored: Option<SessionStore>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HubWebError {
    Capacity,
    Random,
    Store,
}

impl std::fmt::Display for HubWebError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Capacity => "too many web sign-ins in progress; retry later",
            Self::Random => "could not generate a random token",
            Self::Store => "could not read or store the web session; try again",
        })
    }
}

impl std::fmt::Debug for HubWebSessions {
    // Tokens are credentials: only counts are shown.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("HubWebSessions")
            .field(
                "sessions",
                &self.sessions.lock().map_or(0, |sessions| sessions.len()),
            )
            .field(
                "pending",
                &self.pending.lock().map_or(0, |pending| pending.len()),
            )
            .field("stored", &self.stored.is_some())
            .finish()
    }
}

impl HubWebSessions {
    /// Sessions of named remote `remote`, stored in `store`.
    #[must_use]
    pub fn persistent(
        store: crate::mcp_state::McpAuthorizationStore,
        remote: crate::mcp_remote::McpRemoteId,
    ) -> Self {
        Self {
            stored: Some(SessionStore { store, remote }),
            ..Self::default()
        }
    }

    /// Where the sessions are stored, when they are.
    #[must_use]
    pub fn store(
        &self,
    ) -> Option<(
        &crate::mcp_state::McpAuthorizationStore,
        &crate::mcp_remote::McpRemoteId,
    )> {
        self.stored
            .as_ref()
            .map(|stored| (&stored.store, &stored.remote))
    }

    /// Start a sign-in that lands on `landing`, replacing the browser's
    /// `previous` session once it succeeds: its `state`, the PKCE verifier
    /// to send the challenge for, and the binder for the sign-in cookie.
    pub fn begin_sign_in(
        &self,
        landing: SignInLanding,
        previous: Option<String>,
    ) -> Result<SignInStart, HubWebError> {
        let mut pending = self.pending.lock().expect("hub web lock poisoned");
        let now = Instant::now();
        pending.retain(|_, entry| entry.expires_at >= now);
        if pending.len() >= MAX_PENDING {
            return Err(HubWebError::Capacity);
        }
        let start = SignInStart {
            state: random_token()?,
            verifier: random_token()?,
            binder: random_token()?,
        };
        pending.insert(
            start.state.clone(),
            PendingSignIn {
                verifier: start.verifier.clone(),
                landing,
                binder: start.binder.clone(),
                previous,
                expires_at: now + SIGN_IN_LIFETIME,
            },
        );
        Ok(start)
    }

    /// Whether `state` is a web sign-in in progress (rather than an OAuth
    /// authorization, which shares the `IndieAuth` callback).
    #[must_use]
    pub fn is_sign_in(&self, state: &str) -> bool {
        self.pending
            .lock()
            .expect("hub web lock poisoned")
            .get(state)
            .is_some_and(|entry| entry.expires_at >= Instant::now())
    }

    /// The sign-in `state`, which can be taken once.
    pub fn take_sign_in(&self, state: &str) -> Option<SignInTaken> {
        self.pending
            .lock()
            .expect("hub web lock poisoned")
            .remove(state)
            .filter(|entry| entry.expires_at >= Instant::now())
            .map(|entry| SignInTaken {
                verifier: entry.verifier,
                landing: entry.landing,
                binder: entry.binder,
                previous: entry.previous,
            })
    }

    /// A new session for `subject`; returns its token.
    pub fn create(&self, subject: String) -> Result<String, HubWebError> {
        if let Some(stored) = &self.stored {
            return stored
                .store
                .create_web_session(&stored.remote, &subject, unix_now())
                .map(|(_, token)| token)
                .map_err(|_| HubWebError::Store);
        }
        let mut sessions = self.sessions.lock().expect("hub web lock poisoned");
        let now = Instant::now();
        sessions.retain(|_, session| session.expires_at >= now);
        if sessions.len() >= MAX_SESSIONS {
            // The oldest session goes, so a new sign-in always works.
            if let Some(oldest) = sessions
                .iter()
                .min_by_key(|(_, session)| session.expires_at)
                .map(|(token, _)| token.clone())
            {
                sessions.remove(&oldest);
            }
        }
        let token = random_token()?;
        sessions.insert(
            token.clone(),
            WebSession {
                subject,
                expires_at: now + SESSION_LIFETIME,
            },
        );
        Ok(token)
    }

    /// The identity signed in with `token`, while its session lasts; a use
    /// extends it. A store that cannot be read is an error, not "signed
    /// out".
    pub fn subject(&self, token: &str) -> Result<Option<String>, HubWebError> {
        self.lookup(token, true)
    }

    /// As [`Self::subject`], without counting as a use: for checks that
    /// repeat on their own, such as the live stream's.
    pub fn peek(&self, token: &str) -> Result<Option<String>, HubWebError> {
        self.lookup(token, false)
    }

    fn lookup(&self, token: &str, used: bool) -> Result<Option<String>, HubWebError> {
        if let Some(stored) = &self.stored {
            let now = unix_now();
            let found = if used {
                stored.store.web_session_subject(&stored.remote, token, now)
            } else {
                stored.store.web_session_peek(&stored.remote, token, now)
            };
            return found.map_err(|_| HubWebError::Store);
        }
        let mut sessions = self.sessions.lock().expect("hub web lock poisoned");
        let now = Instant::now();
        let Some(session) = sessions
            .get_mut(token)
            .filter(|session| session.expires_at >= now)
        else {
            return Ok(None);
        };
        if used {
            session.expires_at = now + SESSION_LIFETIME;
        }
        Ok(Some(session.subject.clone()))
    }

    pub fn end(&self, token: &str) {
        if let Some(stored) = &self.stored {
            let _ = stored.store.end_web_session(token);
            return;
        }
        self.sessions
            .lock()
            .expect("hub web lock poisoned")
            .remove(token);
    }
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

fn random_token() -> Result<String, HubWebError> {
    let mut bytes = [0_u8; 32];
    getrandom::fill(&mut bytes).map_err(|_| HubWebError::Random)?;
    Ok(BASE64_URL_SAFE_NO_PAD.encode(bytes))
}

/// The session token the request's cookie carries.
#[must_use]
pub fn session_token(request: &McpHttpRequest) -> Option<&str> {
    cookie(request, SESSION_COOKIE)
}

/// The `Set-Cookie` header for `token` (or one that clears the cookie).
#[must_use]
pub fn session_cookie(token: Option<&str>, path: &str, secure: bool) -> (String, String) {
    let secure = if secure { "; Secure" } else { "" };
    let value = match token {
        Some(token) => format!(
            "{SESSION_COOKIE}={token}; Path={path}; HttpOnly; SameSite=Strict; Max-Age={}{secure}",
            SESSION_LIFETIME.as_secs()
        ),
        None => {
            format!("{SESSION_COOKIE}=; Path={path}; HttpOnly; SameSite=Strict; Max-Age=0{secure}")
        }
    };
    ("Set-Cookie".to_string(), value)
}

/// The `Set-Cookie` header binding a sign-in to this browser (or one that
/// clears it). It is sent only to the `IndieAuth` callback, and `Lax`
/// because that callback is a top-level navigation from another site.
#[cfg(feature = "oauth")]
fn sign_in_cookie<C: McpRequestCore>(
    context: &McpHttpDriver<'_, C>,
    binder: Option<&str>,
) -> (String, String) {
    let path = callback_path(context);
    let secure = if secure(context) { "; Secure" } else { "" };
    let (value, age) = match binder {
        Some(binder) => (binder, SIGN_IN_LIFETIME.as_secs()),
        None => ("", 0),
    };
    (
        "Set-Cookie".to_string(),
        format!(
            "{SIGN_IN_COOKIE}={value}; Path={path}; HttpOnly; SameSite=Lax; Max-Age={age}{secure}"
        ),
    )
}

/// The path of the `IndieAuth` callback, where the sign-in cookie goes.
#[cfg(feature = "oauth")]
fn callback_path<C: McpRequestCore>(context: &McpHttpDriver<'_, C>) -> String {
    context
        .oauth_indieauth
        .as_ref()
        .and_then(|indieauth| url::Url::parse(&indieauth.redirect_uri).ok())
        .map_or_else(
            || "/oauth/indieauth/callback".to_string(),
            |url| url.path().to_string(),
        )
}

/// The value of cookie `name` in `request`.
fn cookie<'a>(request: &'a McpHttpRequest, name: &str) -> Option<&'a str> {
    request.headers.get("cookie").and_then(|header| {
        header.split(';').find_map(|pair| {
            let (key, value) = pair.trim().split_once('=')?;
            (key == name && !value.is_empty()).then_some(value)
        })
    })
}

/// The session cookie again, its 30 days starting now, for a request
/// whose session is still valid: the browser's copy slides with the
/// session itself (`GET app/api/me` sends it).
#[must_use]
pub fn refreshed_session_cookie<C: McpRequestCore>(
    context: &McpHttpDriver<'_, C>,
    request: &McpHttpRequest,
) -> Option<(String, String)> {
    let token = session_token(request)?;
    context.hub_web.peek(token).ok()??;
    Some(session_cookie(
        Some(token),
        &cookie_path(context),
        secure(context),
    ))
}

/// Whether a cookie-authenticated request may change something: a JSON
/// `POST` whose `Origin`, if sent, is `public_origin`.
#[must_use]
pub fn mutation_allowed(request: &McpHttpRequest, public_origin: Option<&str>) -> bool {
    let json = request
        .headers
        .get("content-type")
        .is_some_and(|value| value.to_ascii_lowercase().starts_with("application/json"));
    let origin_ok = match (request.headers.get("origin"), public_origin) {
        (None, _) => true,
        (Some(origin), Some(expected)) => origin.trim_end_matches('/') == expected,
        (Some(_), None) => false,
    };
    request.method == "POST" && json && origin_ok
}

/// The origin (`scheme://host[:port]`) of `url`.
#[must_use]
pub fn origin_of(url: &str) -> Option<String> {
    let parsed = url::Url::parse(url).ok()?;
    let origin = parsed.origin();
    origin.is_tuple().then(|| origin.ascii_serialization())
}

#[must_use]
pub fn json_response(status: u16, body: &serde_json::Value) -> McpHttpResponse {
    McpHttpResponse {
        status,
        content_type: Some("application/json"),
        body: serde_json::to_vec(body).expect("json should serialize"),
        extra_headers: vec![("Cache-Control".to_string(), "no-store".to_string())],
    }
}

#[must_use]
pub fn json_error(status: u16, code: &str, message: &str) -> McpHttpResponse {
    json_response(
        status,
        &serde_json::json!({ "error": { "code": code, "message": message } }),
    )
}

#[must_use]
pub fn redirect(location: &str, headers: Vec<(String, String)>) -> McpHttpResponse {
    let mut extra_headers = vec![("Location".to_string(), location.to_string())];
    extra_headers.extend(headers);
    McpHttpResponse {
        status: 302,
        content_type: None,
        body: Vec::new(),
        extra_headers,
    }
}

/// Serves `<endpoint>/hub<rest>`: a redirect into the web app, sign-in and
/// sign-out, and the JSON API.
#[must_use]
pub fn handle_hub_web<C: McpRequestCore>(
    context: &McpHttpDriver<'_, C>,
    request: &McpHttpRequest,
    rest: &str,
) -> McpHttpResponse {
    match rest {
        // The hub lives in the web app now; old links and bookmarks land there.
        "" | "/" if request.method == "GET" => {
            let vault = url::form_urlencoded::parse(request.query.as_bytes())
                .find(|(key, _)| key == "vault")
                .map(|(_, value)| value.into_owned());
            let mut location = crate::web_app::app_base(&context.endpoint);
            if let Some(vault) = vault.filter(|vault| !vault.is_empty()) {
                // A path segment: `+` would not read back as a space.
                let segment = url::form_urlencoded::byte_serialize(vault.as_bytes())
                    .collect::<String>()
                    .replace('+', "%20");
                let _ = write!(location, "{segment}/hub/inbox");
            }
            redirect(
                &location,
                vec![("Cache-Control".to_string(), "no-store".to_string())],
            )
        }
        "/login" if request.method == "GET" => {
            let query = url::form_urlencoded::parse(request.query.as_bytes()).collect::<Vec<_>>();
            let to_app = query
                .iter()
                .any(|(key, value)| key == "to" && value == "app");
            // A return path that fails the rules lands on the app's start.
            let back = query
                .iter()
                .find(|(key, _)| key == "return")
                .and_then(|(_, path)| return_path(path, &context.endpoint));
            let landing = match back {
                Some(path) => SignInLanding::Return(path),
                None if to_app => SignInLanding::App,
                None => SignInLanding::Hub,
            };
            begin_web_sign_in(context, landing, session_token(request))
        }
        "/logout" if request.method == "POST" => {
            if let Some(token) = session_token(request) {
                context.hub_web.end(token);
            }
            let mut response = json_response(200, &serde_json::json!({ "signed_in": false }));
            response.extra_headers.push(session_cookie(
                None,
                &cookie_path(context),
                secure(context),
            ));
            response
        }
        "" | "/" | "/login" | "/logout" => {
            json_error(405, "method_not_allowed", "method not allowed")
        }
        api if api.starts_with("/api/") => hub_web_api(context, request, &api["/api/".len()..]),
        _ => json_error(404, "not_found", "not found"),
    }
}

/// The session cookie covers the whole endpoint, so the hub page and the web
/// app (`<endpoint>/app`) share one sign-in.
fn cookie_path<C: McpRequestCore>(context: &McpHttpDriver<'_, C>) -> String {
    let endpoint = context.endpoint.trim_end_matches('/');
    if endpoint.is_empty() {
        "/".to_string()
    } else {
        endpoint.to_string()
    }
}

/// Where a finished sign-in lands.
#[cfg(feature = "oauth")]
fn signed_in_location<C: McpRequestCore>(
    context: &McpHttpDriver<'_, C>,
    landing: SignInLanding,
) -> String {
    match landing {
        SignInLanding::Hub => format!("{}/hub", context.endpoint.trim_end_matches('/')),
        SignInLanding::App => crate::web_app::app_base(&context.endpoint),
        SignInLanding::Return(path) => path,
    }
}

fn secure<C: McpRequestCore>(context: &McpHttpDriver<'_, C>) -> bool {
    public_url(context).is_some_and(|url| url.starts_with("https://"))
}

pub(crate) fn public_url<'a, C: McpRequestCore>(
    context: &'a McpHttpDriver<'_, C>,
) -> Option<&'a str> {
    #[cfg(feature = "oauth")]
    {
        context
            .oauth
            .as_deref()
            .map(vulcan_core::LocalOAuthIssuer::public_url)
    }
    #[cfg(not(feature = "oauth"))]
    {
        let _ = context;
        None
    }
}

pub(crate) fn sign_in_available<C: McpRequestCore>(context: &McpHttpDriver<'_, C>) -> bool {
    #[cfg(feature = "oauth")]
    {
        context.oauth.is_some() && context.oauth_indieauth.is_some()
    }
    #[cfg(not(feature = "oauth"))]
    {
        let _ = context;
        false
    }
}

fn begin_web_sign_in<C: McpRequestCore>(
    context: &McpHttpDriver<'_, C>,
    landing: SignInLanding,
    previous: Option<&str>,
) -> McpHttpResponse {
    #[cfg(feature = "oauth")]
    if let (Some(_), Some(indieauth)) = (&context.oauth, &context.oauth_indieauth) {
        return match context
            .hub_web
            .begin_sign_in(landing, previous.map(str::to_string))
        {
            Ok(start) => {
                let mut response = crate::mcp_oauth_browser::redirect_to_indieauth(
                    indieauth,
                    &start.state,
                    &vulcan_core::pkce_s256_challenge(&start.verifier),
                );
                response
                    .extra_headers
                    .push(sign_in_cookie(context, Some(&start.binder)));
                response
            }
            Err(error) => json_error(503, "unavailable", &error.to_string()),
        };
    }
    let _ = (context, landing, previous);
    json_error(
        503,
        "unavailable",
        "sign-in needs the listener's OAuth with IndieAuth",
    )
}

/// The `IndieAuth` callback of a web sign-in: `None` when `state` belongs
/// to an OAuth authorization instead.
#[cfg(feature = "oauth")]
#[must_use]
pub fn finish_web_sign_in<C: McpRequestCore>(
    context: &McpHttpDriver<'_, C>,
    request: &McpHttpRequest,
    params: &BTreeMap<String, String>,
) -> Option<McpHttpResponse> {
    let state = params.get("state")?;
    if !context.hub_web.is_sign_in(state) {
        return None;
    }
    let SignInTaken {
        verifier,
        landing,
        binder,
        previous,
    } = context.hub_web.take_sign_in(state)?;
    let fail = |message: &str| {
        let mut response = json_error(400, "sign_in_failed", message);
        response.extra_headers.push(sign_in_cookie(context, None));
        Some(response)
    };
    // A sign-in finishes only in the browser that started it, so no one can
    // sign a victim in as themselves with a callback link (login CSRF).
    let bound = cookie(request, SIGN_IN_COOKIE)
        .is_some_and(|value| crate::mcp_state::hashes_equal(value, &binder));
    if !bound {
        return fail("this sign-in was started in another browser or has expired; sign in again");
    }
    let (Some(issuer), Some(indieauth)) = (&context.oauth, &context.oauth_indieauth) else {
        return fail("sign-in is not configured for this listener");
    };
    if let Some(error) = params.get("error") {
        return fail(&format!("IndieAuth failed: {error}"));
    }
    let Some(code) = params.get("code") else {
        return fail("missing IndieAuth code");
    };
    let subject = match (context.indieauth_exchange)(
        &indieauth.token_endpoint,
        code,
        &indieauth.redirect_uri,
        &indieauth.client_id,
        &verifier,
    ) {
        Ok(subject) => subject,
        Err(error) => return fail(&error.to_string()),
    };
    if !issuer.subject_allowed(&subject) {
        return Some(json_error(
            403,
            "permission_denied",
            &format!("`{subject}` may not sign in to this listener"),
        ));
    }
    let token = match context.hub_web.create(subject) {
        Ok(token) => token,
        Err(error) => return Some(json_error(503, "unavailable", &error.to_string())),
    };
    // The browser's earlier session ends with the new one.
    if let Some(previous) = previous {
        context.hub_web.end(&previous);
    }
    Some(redirect(
        &signed_in_location(context, landing),
        vec![
            session_cookie(Some(&token), &cookie_path(context), secure(context)),
            sign_in_cookie(context, None),
        ],
    ))
}

/// The vault a web request is about: `?vault=<id>` on a named remote with
/// several, else the listener's.
// Without OAuth there is no named remote, so only one vault and no error.
#[cfg_attr(not(feature = "oauth"), allow(clippy::unnecessary_wraps))]
fn web_vault<C: McpRequestCore>(
    context: &McpHttpDriver<'_, C>,
    request: &McpHttpRequest,
) -> Result<(Option<String>, VaultPaths), McpHttpResponse> {
    let requested = url::form_urlencoded::parse(request.query.as_bytes())
        .find(|(key, _)| key == "vault")
        .map(|(_, value)| value.into_owned());
    #[cfg(feature = "oauth")]
    if let Some(runtime) = &context.named_runtime {
        let id = match requested {
            Some(id) => id,
            None if runtime.vaults.len() == 1 => runtime
                .vaults
                .keys()
                .next()
                .map_or_else(String::new, |id| id.as_str().to_string()),
            None => {
                return Err(json_error(
                    400,
                    "invalid_argument",
                    "this listener serves several vaults; pass ?vault=<id>",
                ))
            }
        };
        return runtime
            .vaults
            .iter()
            .find(|(wiki, _)| wiki.as_str() == id)
            .map(|(_, vault)| (Some(id.clone()), vault.paths.clone()))
            .ok_or_else(|| json_error(404, "not_found", &format!("no vault `{id}` here")));
    }
    let _ = requested;
    Ok((None, context.paths.clone()))
}

/// The hub person signed in with the request's cookie, in `paths`' hub; a
/// session store that cannot be read is a 503, not "signed out".
pub(crate) fn web_human<C: McpRequestCore>(
    context: &McpHttpDriver<'_, C>,
    request: &McpHttpRequest,
    paths: &VaultPaths,
) -> Result<Option<(String, Option<String>)>, McpHttpResponse> {
    web_human_with(context, request, paths, true)
}

/// As [`web_human`]; with `used` false the check does not count as a use
/// of the session (the live stream's repeated checks).
pub(crate) fn web_human_with<C: McpRequestCore>(
    context: &McpHttpDriver<'_, C>,
    request: &McpHttpRequest,
    paths: &VaultPaths,
    used: bool,
) -> Result<Option<(String, Option<String>)>, McpHttpResponse> {
    let Some(token) = session_token(request) else {
        return Ok(None);
    };
    let found = if used {
        context.hub_web.subject(token)
    } else {
        context.hub_web.peek(token)
    };
    let subject = match found {
        Ok(Some(subject)) => subject,
        Ok(None) => return Ok(None),
        Err(error) => return Err(json_error(503, "unavailable", &error.to_string())),
    };
    let config = vulcan_core::load_vault_config(paths).config.hub;
    let human = config.humans.iter().find_map(|(name, human)| {
        let me = human.me.as_deref()?;
        identity_matches(me, &subject).then(|| name.clone())
    });
    Ok(Some((subject, human)))
}

pub(crate) fn identity_matches(configured: &str, subject: &str) -> bool {
    #[cfg(feature = "oauth")]
    {
        vulcan_core::subjects_match(configured, subject)
    }
    #[cfg(not(feature = "oauth"))]
    {
        configured == subject
    }
}

fn hub_web_api<C: McpRequestCore>(
    context: &McpHttpDriver<'_, C>,
    request: &McpHttpRequest,
    path: &str,
) -> McpHttpResponse {
    // Pairing decisions are about the remote, not one vault's hub.
    #[cfg(feature = "oauth")]
    if let Some(action) = path.strip_prefix("pair/") {
        return crate::hub_pairing::http::web_pair(context, request, action);
    }
    let (vault, paths) = match web_vault(context, request) {
        Ok(found) => found,
        Err(response) => return response,
    };
    let api_request = HubApiRequest {
        method: &request.method,
        path,
        query: &request.query,
        body: &request.body,
        content_type: request.headers.get("content-type").map(String::as_str),
    };
    let signed_in = match web_human(context, request, &paths) {
        Ok(signed_in) => signed_in,
        Err(response) => return response,
    };
    if let Some((subject, human)) = signed_in {
        let Some(human) = human else {
            return stranger_api(context, request, path, &subject, vault.as_deref());
        };
        if request.method != "GET"
            && !mutation_allowed(request, public_url(context).and_then(origin_of).as_deref())
        {
            return json_error(
                403,
                "permission_denied",
                "a change must be a same-origin JSON POST",
            );
        }
        let config = vulcan_core::load_vault_config(&paths).config.hub;
        let operator = vulcan_app::hub::is_operator(&config, &human);
        if let Some(response) =
            web_device_routes(context, request, path, vault.as_deref(), &subject, operator)
        {
            return response;
        }
        let log = operator.then(LocalRequestLog::for_device).flatten();
        let caller = match crate::web_app_api::person_hub_caller(context, &paths, &human) {
            Ok(caller) => caller,
            Err(message) => return json_error(403, "permission_denied", &message),
        };
        if let Some(thread) = vulcan_app::hub::make_task_thread(&request.method, path) {
            return make_task(context, request, &paths, &human, &caller, thread);
        }
        let response = handle_hub_api(&paths, &caller, log.as_ref(), &api_request);
        let mut body = response.body;
        // The web app shows post bodies as sanitized Markdown.
        with_body_html(context, request, vault.as_deref(), &mut body);
        if path == "webhooks" {
            if let Some(state) = vulcan_core::vulcan_user_state_dir() {
                with_doorbell_statuses(&mut body, &crate::hub_delivery::doorbell_statuses(&state));
            }
        }
        if path == "me" {
            if let Some(object) = body.as_object_mut() {
                object.insert("signed_in".into(), true.into());
                object.insert("subject".into(), subject.into());
                object.insert("vault".into(), vault.into());
                object.insert("sign_in".into(), sign_in_available(context).into());
            }
        }
        return api_response(HubApiResponse { body, ..response });
    }
    let authority = match authenticate_mcp_http_request(context, request) {
        Ok(authority) => authority,
        Err(_) if path == "me" => {
            return json_response(
                200,
                &serde_json::json!({
                    "signed_in": false, "human": null, "vault": vault,
                    "sign_in": sign_in_available(context),
                }),
            )
        }
        Err(response) => return response,
    };
    // A connection is no person, so never an operator.
    if ["admin", "grants"]
        .iter()
        .any(|route| path == *route || path.starts_with(&format!("{route}/")))
    {
        return json_error(
            403,
            "permission_denied",
            "the operator views are for operators signed in on the web",
        );
    }
    let core = match create_mcp_http_core(context, &authority) {
        Ok(core) => core,
        Err(response) => return response,
    };
    let session = url::form_urlencoded::parse(request.query.as_bytes())
        .find(|(key, _)| key == "session")
        .map(|(_, value)| value.into_owned());
    match core.hub_api(session.as_deref(), &api_request) {
        Some(response) => api_response(response),
        None => json_error(404, "not_found", "this connection has no hub API"),
    }
}

/// `POST threads/<id>/make-task` for a person on the web: the task note
/// is written under the person's profile, whose guard is found here.
fn make_task<C: McpRequestCore>(
    context: &McpHttpDriver<'_, C>,
    request: &McpHttpRequest,
    paths: &VaultPaths,
    human: &str,
    caller: &vulcan_app::hub::HubCaller,
    thread: &str,
) -> McpHttpResponse {
    let (guard, profile) = match crate::web_app_api::person_guard(context, paths, human) {
        Ok(found) => found,
        Err(message) => return json_error(403, "permission_denied", &message),
    };
    api_response(vulcan_app::hub::handle_make_task(
        paths,
        caller,
        &guard,
        &profile,
        thread,
        &request.body,
    ))
}

/// The listener's own origin: its public URL's, else the request's host
/// on loopback.
pub(crate) fn own_origin<C: McpRequestCore>(
    context: &McpHttpDriver<'_, C>,
    request: &McpHttpRequest,
) -> Option<String> {
    public_url(context).and_then(origin_of).or_else(|| {
        request
            .headers
            .get("host")
            .map(|host| format!("http://{}", host.to_ascii_lowercase()))
    })
}

/// The hub API for someone signed in who is not a person of this hub:
/// who they are, and their own web sessions.
fn stranger_api<C: McpRequestCore>(
    context: &McpHttpDriver<'_, C>,
    request: &McpHttpRequest,
    path: &str,
    subject: &str,
    vault: Option<&str>,
) -> McpHttpResponse {
    if path == "me" {
        return json_response(
            200,
            &serde_json::json!({
                "signed_in": true, "subject": subject, "human": null,
                "vault": vault, "sign_in": sign_in_available(context),
            }),
        );
    }
    if path == "sessions" || path.starts_with("sessions/") {
        if request.method != "GET"
            && !mutation_allowed(request, public_url(context).and_then(origin_of).as_deref())
        {
            return json_error(
                403,
                "permission_denied",
                "a change must be a same-origin JSON POST",
            );
        }
        return web_sessions(context, request, path, subject, false);
    }
    json_error(
        403,
        "permission_denied",
        &format!("`{subject}` is not a person this hub declares ([hub.humans.<name>] me)"),
    )
}

/// The routes about the listener rather than the hub: connection grants
/// and the operator views (operators only), and web sessions.
fn web_device_routes<C: McpRequestCore>(
    context: &McpHttpDriver<'_, C>,
    request: &McpHttpRequest,
    path: &str,
    vault: Option<&str>,
    subject: &str,
    operator: bool,
) -> Option<McpHttpResponse> {
    if path == "grants" || path.starts_with("grants/") {
        return Some(if !operator {
            json_error(403, "permission_denied", "the grant list is for operators")
        } else if path == "grants" && request.method == "GET" {
            web_grants(context, vault)
        } else if path == "grants/token" {
            web_create_token(context, vault, request, subject)
        } else {
            web_grant_action(context, vault, request, path)
        });
    }
    if let Some(response) =
        crate::web_admin::admin_routes(context, request, path, subject, operator)
    {
        return Some(response);
    }
    (path == "sessions" || path.starts_with("sessions/"))
        .then(|| web_sessions(context, request, path, subject, operator))
}

/// `GET sessions` lists the remote's web sessions, `POST
/// sessions/<id>/revoke` ends one: a person's own, or for an operator
/// anyone's. Sessions kept in memory (no named remote) are not listed.
fn web_sessions<C: McpRequestCore>(
    context: &McpHttpDriver<'_, C>,
    request: &McpHttpRequest,
    path: &str,
    subject: &str,
    operator: bool,
) -> McpHttpResponse {
    let Some((store, remote)) = context.hub_web.store() else {
        return json_response(200, &serde_json::json!({ "sessions": [], "stored": false }));
    };
    let current = session_token(request).and_then(|token| {
        store
            .web_session_id(remote, token, unix_now())
            .ok()
            .flatten()
    });
    let visible = |session: &crate::mcp_web_sessions::WebSessionReport| {
        operator || session.subject == subject
    };
    if path == "sessions" && request.method == "GET" {
        return match store.list_web_sessions(Some(remote), unix_now()) {
            Ok(sessions) => {
                let sessions = sessions
                    .into_iter()
                    .filter(|session| visible(session))
                    .map(|session| {
                        let mut value = serde_json::to_value(&session).unwrap_or_default();
                        value["current"] = (Some(session.id) == current).into();
                        value
                    })
                    .collect::<Vec<_>>();
                json_response(
                    200,
                    &serde_json::json!({ "sessions": sessions, "stored": true }),
                )
            }
            Err(error) => json_error(500, "internal_error", &error.to_string()),
        };
    }
    let id = path
        .strip_prefix("sessions/")
        .and_then(|rest| rest.strip_suffix("/revoke"))
        .filter(|_| request.method == "POST")
        .and_then(|id| id.parse::<ulid::Ulid>().ok());
    let Some(id) = id else {
        return json_error(404, "not_found", "not found");
    };
    match store.revoke_web_session(id, false, |session| {
        &session.remote_id == remote && visible(session)
    }) {
        Ok(Some(session)) => json_response(200, &serde_json::json!({ "revoked": session })),
        Ok(None) => json_error(404, "not_found", &format!("no web session `{id}`")),
        Err(error) => json_error(500, "internal_error", &error.to_string()),
    }
}

/// [`add_body_html`] for the web app of `vault` on this listener.
fn with_body_html<C: McpRequestCore>(
    context: &McpHttpDriver<'_, C>,
    request: &McpHttpRequest,
    vault: Option<&str>,
    body: &mut serde_json::Value,
) {
    let vault = vault.unwrap_or(crate::web_app_api::SINGLE_VAULT_ID);
    let own_origin = own_origin(context, request);
    let app_path = crate::web_app::app_base(&context.endpoint);
    let policy = LinkPolicy {
        own_origin: own_origin.as_deref(),
        app_path: Some(&app_path),
    };
    add_body_html(body, &policy, vault);
}

/// Adds `body_html`, the body as sanitized HTML, to every post and ask in
/// a hub API result (`docs/specs/hub-attention.md` §7.3). Wikilinks become
/// app links relative to the app's base (`<vault>/n/<note>`); nothing an
/// agent writes becomes markup that acts.
fn add_body_html(value: &mut serde_json::Value, policy: &LinkPolicy<'_>, vault: &str) {
    match value {
        serde_json::Value::Object(object) => {
            // A post has a sender, an ask an asker.
            let has_author = ["sender", "asker"]
                .iter()
                .any(|key| object.get(*key).is_some_and(serde_json::Value::is_object));
            let is_post = object.get("id").is_some_and(serde_json::Value::is_string) && has_author;
            if is_post {
                if let Some(body) = object.get("body").and_then(serde_json::Value::as_str) {
                    let html = body_html(body, policy, &|note| {
                        Some(format!("{}/n/{}", encode_path(vault), encode_path(note)))
                    });
                    object.insert("body_html".into(), html.into());
                }
            }
            for child in object.values_mut() {
                add_body_html(child, policy, vault);
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                add_body_html(item, policy, vault);
            }
        }
        _ => {}
    }
}

/// The connection grants of this named remote's vault, with their state.
/// An API response over HTTP. Files are always downloads of opaque bytes,
/// so an uploaded page or script never runs in the hub's origin.
fn api_response(response: HubApiResponse) -> McpHttpResponse {
    let Some(file) = response.file else {
        return json_response(response.status, &response.body);
    };
    let (descriptor, bytes) = *file;
    let name = descriptor
        .name
        .as_deref()
        .unwrap_or(&descriptor.sha256)
        .replace(
            |character: char| !character.is_ascii_alphanumeric() && !".-_".contains(character),
            "_",
        );
    McpHttpResponse {
        status: 200,
        content_type: Some("application/octet-stream"),
        body: bytes,
        extra_headers: vec![
            (
                "Content-Disposition".to_string(),
                format!("attachment; filename=\"{name}\""),
            ),
            ("X-Content-Type-Options".to_string(), "nosniff".to_string()),
            ("X-Vulcan-Blob-Type".to_string(), descriptor.media_type),
            (
                "Cache-Control".to_string(),
                "private, max-age=31536000, immutable".to_string(),
            ),
        ],
    }
}

fn web_grants<C: McpRequestCore>(
    context: &McpHttpDriver<'_, C>,
    vault: Option<&str>,
) -> McpHttpResponse {
    #[cfg(feature = "oauth")]
    if let Some(runtime) = &context.named_runtime {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs());
        return match runtime
            .authorization_store
            .list_grants(Some(&runtime.remote_id))
        {
            Ok(grants) => {
                let grants = grants
                    .into_iter()
                    .filter(|grant| vault.is_none_or(|vault| grant.wiki_id.as_str() == vault))
                    .map(|grant| {
                        let state = if grant.revoked_at.is_some() {
                            "revoked"
                        } else if grant.expires_at <= now {
                            "expired"
                        } else {
                            "active"
                        };
                        let mut value = serde_json::to_value(&grant).unwrap_or_default();
                        if let Some(object) = value.as_object_mut() {
                            object.insert("state".into(), state.into());
                        }
                        value
                    })
                    .collect::<Vec<_>>();
                let (profiles, default_profile) = token_profiles(runtime, vault);
                json_response(
                    200,
                    &serde_json::json!({
                        "grants": grants,
                        "token_profiles": profiles,
                        "default_profile": default_profile,
                    }),
                )
            }
            Err(error) => json_error(500, "failed", &error.to_string()),
        };
    }
    let _ = (context, vault);
    json_response(200, &serde_json::json!({ "grants": [] }))
}

/// The permission profiles a token made in the browser for `vault` may
/// have, those within the remote's ceiling, and the one it gets by default.
#[cfg(feature = "oauth")]
fn token_profiles(
    runtime: &crate::mcp_remote_runtime::NamedMcpRuntime,
    vault: Option<&str>,
) -> (Vec<String>, Option<String>) {
    let found = match vault {
        Some(id) => runtime.vaults.iter().find(|(wiki, _)| wiki.as_str() == id),
        None if runtime.vaults.len() == 1 => runtime.vaults.iter().next(),
        None => None,
    };
    let Some((_, vault)) = found else {
        return (Vec::new(), None);
    };
    let Ok(ceiling) =
        vulcan_core::resolve_device_permission_profile(&vault.paths, Some(&vault.ceiling_profile))
    else {
        return (Vec::new(), None);
    };
    let profiles = vulcan_core::load_permission_profiles(&vault.paths)
        .profiles
        .into_keys()
        .filter(|name| {
            vulcan_core::resolve_permission_profile(&vault.paths, Some(name))
                .is_ok_and(|selected| selected.grant.is_subset_of(&ceiling.grant))
        })
        .collect();
    (profiles, Some(vault.default_profile.clone()))
}

/// `POST grants/token` creates a service token for this vault, as
/// `vulcan mcp connections create-token` does: `{name, expires, profile}`,
/// the profile within the remote's ceiling (its default profile when
/// absent). The answer carries the token, the only time it is shown; only
/// its hash is kept.
fn web_create_token<C: McpRequestCore>(
    context: &McpHttpDriver<'_, C>,
    vault: Option<&str>,
    request: &McpHttpRequest,
    subject: &str,
) -> McpHttpResponse {
    if request.method != "POST" {
        return json_error(405, "method_not_allowed", "a token is made with a POST");
    }
    #[cfg(feature = "oauth")]
    if let Some(runtime) = &context.named_runtime {
        #[derive(serde::Deserialize)]
        struct Creation {
            name: String,
            expires: String,
            #[serde(default)]
            profile: Option<String>,
        }
        let Ok(creation) = serde_json::from_slice::<Creation>(&request.body) else {
            return json_error(
                400,
                "invalid_argument",
                "a token takes {\"name\": \"…\", \"expires\": \"30d\", \"profile\": \"…\"}",
            );
        };
        let wiki = match vault.map(crate::registry::WikiId::parse).transpose() {
            Ok(wiki) => wiki,
            Err(error) => return json_error(400, "invalid_argument", &error.to_string()),
        };
        let Some(audience) = public_url(context) else {
            return json_error(404, "not_found", "this listener has no public URL");
        };
        let created = runtime.create_service_token(
            &crate::mcp_remote_runtime::NamedServiceTokenCreation {
                remote_instance_id: context.instance_id,
                subject,
                audience,
                wiki_id: wiki.as_ref(),
                name: creation.name.trim(),
                permission_profile: creation
                    .profile
                    .as_deref()
                    .map(str::trim)
                    .filter(|profile| !profile.is_empty()),
                expires: &creation.expires,
                now: unix_now(),
                replaces: None,
                id: None,
                pairing_approver: None,
            },
            false,
        );
        return match created {
            Ok((grant, Some(token))) => {
                let mut grant = serde_json::to_value(&grant).unwrap_or_default();
                grant["state"] = "active".into();
                json_response(
                    201,
                    &serde_json::json!({ "grant": grant, "token": token.expose() }),
                )
            }
            Ok((_, None)) => json_error(500, "failed", "no token was made"),
            Err(message) => json_error(400, "invalid_argument", &message),
        };
    }
    let _ = (context, vault, request, subject);
    json_error(404, "not_found", "this listener has no grants")
}

/// Adds to each webhook of a `GET webhooks` result how its doorbell went
/// (`delivery`), from the delivery worker's statuses. Webhook ids are
/// unique, so a status is found by its key's webhook id alone.
fn with_doorbell_statuses(
    body: &mut serde_json::Value,
    statuses: &BTreeMap<String, crate::hub_delivery::DoorbellStatus>,
) {
    let Some(webhooks) = body
        .get_mut("webhooks")
        .and_then(serde_json::Value::as_array_mut)
    else {
        return;
    };
    for webhook in webhooks {
        let Some(id) = webhook.get("id").and_then(serde_json::Value::as_str) else {
            continue;
        };
        let status = statuses
            .iter()
            .find(|(key, _)| {
                key.rsplit_once('/')
                    .is_some_and(|(_, webhook)| webhook == id)
            })
            .map_or_else(Default::default, |(_, status)| status.clone());
        if let Some(object) = webhook.as_object_mut() {
            object.insert(
                "delivery".into(),
                serde_json::to_value(status).unwrap_or_default(),
            );
        }
    }
}

/// `POST grants/<id>/revoke`, or `POST grants/<id>/rename` with
/// `{"name": "…"}` (`null` clears it), on a grant of this remote's vault.
fn web_grant_action<C: McpRequestCore>(
    context: &McpHttpDriver<'_, C>,
    vault: Option<&str>,
    request: &McpHttpRequest,
    path: &str,
) -> McpHttpResponse {
    let mut parts = path.split('/').skip(1);
    let (Some(id), Some(action), None) = (parts.next(), parts.next(), parts.next()) else {
        return json_error(404, "not_found", "no such grant action");
    };
    if request.method != "POST" {
        return json_error(405, "method_not_allowed", "grant actions are POSTs");
    }
    #[cfg(feature = "oauth")]
    if let Some(runtime) = &context.named_runtime {
        let Ok(id) = id.parse::<ulid::Ulid>() else {
            return json_error(400, "invalid_argument", "a grant id is a ULID");
        };
        let store = &runtime.authorization_store;
        let ours = store.show_grant(id).ok().filter(|grant| {
            grant.remote_id == runtime.remote_id
                && vault.is_none_or(|vault| grant.wiki_id.as_str() == vault)
        });
        if ours.is_none() {
            return json_error(404, "not_found", "no such grant here");
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs());
        let result = match action {
            "revoke" => store.revoke_grant(id, now, false),
            "rename" => {
                let body: serde_json::Value =
                    serde_json::from_slice(&request.body).unwrap_or_default();
                let name = match body.get("name") {
                    Some(serde_json::Value::String(name)) if !name.trim().is_empty() => {
                        Some(name.trim().to_string())
                    }
                    Some(serde_json::Value::Null | serde_json::Value::String(_)) => None,
                    _ => {
                        return json_error(
                            400,
                            "invalid_argument",
                            "rename takes {\"name\": \"…\"}, or null to clear it",
                        )
                    }
                };
                store.rename_grant(id, name, now, false)
            }
            _ => return json_error(404, "not_found", "no such grant action"),
        };
        return match result {
            Ok(grant) => json_response(200, &serde_json::json!({ "grant": grant })),
            Err(crate::mcp_state::McpStateError::Invalid(message)) => {
                json_error(400, "invalid_argument", &message)
            }
            Err(error) => json_error(500, "failed", &error.to_string()),
        };
    }
    let _ = (context, vault, id, action);
    json_error(404, "not_found", "this listener has no grants")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn return_paths_stay_in_the_app() {
        let ok = "/mcp/app/grimoire/hub/post/01ABC?x=1";
        assert_eq!(return_path(ok, "/mcp").as_deref(), Some(ok));
        assert_eq!(
            return_path("/app/grimoire/hub/t/01A", "/").as_deref(),
            Some("/app/grimoire/hub/t/01A")
        );
        for refused in [
            "https://evil.example/mcp/app/",
            "//evil.example/mcp/app/",
            "/mcp/app//evil.example",
            "/mcp/app/\\evil.example",
            "/mcp/hub/logout",
            "/mcp/oauth/authorize?x",
            "/mcp/app/../oauth/authorize",
            "/mcp/app/%2e%2E/oauth",
            "/mcp/app/%2F%2Fevil",
            "/mcp/app/a\nb",
            "/mcp/app/a#frag",
            "/mcp/appx/",
            "",
        ] {
            assert_eq!(return_path(refused, "/mcp"), None, "{refused:?}");
        }
        let long = format!("/mcp/app/{}", "a".repeat(MAX_RETURN_PATH));
        assert_eq!(return_path(&long, "/mcp"), None);
    }

    #[test]
    fn web_posts_carry_sanitized_html_bodies() {
        let mut body = serde_json::json!({
            "thread": {"id": "t1", "title": "T"},
            "posts": [{
                "id": "p1", "sender": {"grant": "a"},
                "body": "**Hi** <img src=x onerror=alert(1)> [[Plan]] [x](https://hub.example/mcp/oauth/authorize)"
            }],
            "question": {"id": "p2", "sender": {"grant": "a"}, "body": "[app](https://hub.example/mcp/app/v/n/A)"},
        });
        let policy = LinkPolicy {
            own_origin: Some("https://hub.example"),
            app_path: Some("/mcp/app/"),
        };
        add_body_html(&mut body, &policy, "my vault");
        let html = body["posts"][0]["body_html"].as_str().unwrap();
        assert!(html.contains("<strong>Hi</strong>"), "{html}");
        assert!(html.contains("&lt;img"), "{html}");
        assert!(!html.contains("<img"), "{html}");
        assert!(html.contains(r#"href="my%20vault/n/Plan""#), "{html}");
        assert!(!html.contains("oauth"), "{html}");
        assert!(body["question"]["body_html"]
            .as_str()
            .unwrap()
            .contains(r#"href="https://hub.example/mcp/app/v/n/A""#));
        assert!(body["thread"].get("body_html").is_none());
    }

    /// The hub's own results, not hand-written JSON: an ask list, the
    /// inbox's threads with their question, and a thread, as the web app
    /// gets them.
    #[test]
    fn real_hub_results_carry_html_bodies() {
        let temporary = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(temporary.path().join(".vulcan")).unwrap();
        std::fs::write(
            temporary.path().join(".vulcan/config.toml"),
            "[hub]\nenabled = true\n\n[hub.humans.eric]\n\n[hub.humans.anna]\n",
        )
        .unwrap();
        let paths = VaultPaths::new(temporary.path());
        let call = |who: &str, method: &str, path: &str, body: &str| {
            let response = handle_hub_api(
                &paths,
                &vulcan_app::hub::HubCaller::human_via(who, "web"),
                None,
                &HubApiRequest {
                    method,
                    path,
                    query: "",
                    body: body.as_bytes(),
                    content_type: Some("application/json"),
                },
            );
            assert_eq!(response.status, 200, "{path}: {}", response.body);
            let mut body = response.body;
            let policy = LinkPolicy {
                own_origin: Some("https://hub.example"),
                app_path: Some("/mcp/app/"),
            };
            add_body_html(&mut body, &policy, "v");
            body
        };
        call(
            "anna",
            "POST",
            "ask",
            r#"{"to":"human:eric","type":"decision","title":"Lunch","body":"- **Pizza**\n- `Sushi`","choices":["Pizza","Sushi"]}"#,
        );
        let asks = call("eric", "GET", "asks", "");
        let html = asks["asks"][0]["body_html"].as_str().unwrap();
        assert!(html.contains("<strong>Pizza</strong>"), "{html}");
        call(
            "anna",
            "POST",
            "post",
            r#"{"to":"human:eric","body":"Which **one**?\n\n```\nACTION  rm -rf\n```","expects_reply":true}"#,
        );
        let inbox = call("eric", "GET", "inbox/threads", "");
        let question = inbox["threads"]
            .as_array()
            .unwrap()
            .iter()
            .find_map(|thread| thread["question"]["body_html"].as_str())
            .unwrap();
        assert!(question.contains("<strong>one</strong>"), "{question}");
        assert!(question.contains("<pre>"), "{question}");
        let thread = inbox["threads"][0]["thread"]["id"].as_str().unwrap();
        let page = call("eric", "GET", &format!("threads/{thread}"), "");
        assert!(page["posts"][0]["body_html"].is_string(), "{page}");
    }

    #[test]
    fn web_asks_carry_sanitized_html_bodies() {
        let mut body = serde_json::json!({
            "asks": [{
                "id": "a1", "asker": {"grant": "a", "display": "a"}, "title": "Pick",
                "body": "- **one**\n- two <script>alert(1)</script>",
                "answer": {"by": {"grant": "b"}, "text": "**no**"}
            }]
        });
        let policy = LinkPolicy {
            own_origin: Some("https://hub.example"),
            app_path: Some("/mcp/app/"),
        };
        add_body_html(&mut body, &policy, "v");
        let html = body["asks"][0]["body_html"].as_str().unwrap();
        assert!(html.contains("<li><strong>one</strong></li>"), "{html}");
        assert!(html.contains("&lt;script"), "{html}");
        assert!(!html.contains("<script"), "{html}");
        // An answer is not an ask: it has no id of its own.
        assert!(body["asks"][0]["answer"].get("body_html").is_none());
    }

    #[test]
    fn webhooks_carry_their_doorbell_status() {
        let mut body = serde_json::json!({
            "webhooks": [{"id": "01RUNG"}, {"id": "01NEW"}]
        });
        let statuses = BTreeMap::from([(
            "notes/01RUNG".to_string(),
            crate::hub_delivery::DoorbellStatus {
                last_rung_at: Some("2026-12-16T22:00:00Z".to_string()),
                last_failed_at: Some("2026-12-16T21:00:00Z".to_string()),
                last_error: Some("http_503".to_string()),
                failures: 0,
            },
        )]);
        with_doorbell_statuses(&mut body, &statuses);
        assert_eq!(
            body["webhooks"][0]["delivery"]["last_rung_at"],
            "2026-12-16T22:00:00Z"
        );
        assert_eq!(body["webhooks"][0]["delivery"]["last_error"], "http_503");
        // One the worker has not tried yet has an empty status.
        assert_eq!(body["webhooks"][1]["delivery"]["failures"], 0);
        assert!(body["webhooks"][1]["delivery"]
            .get("last_rung_at")
            .is_none());
    }

    fn request(headers: &[(&str, &str)]) -> McpHttpRequest {
        McpHttpRequest {
            peer: None,
            cancellation: vulcan_app::execution::ExecutionCancellationToken::default(),
            method: "POST".to_string(),
            path: "/mcp/hub/api/post".to_string(),
            query: String::new(),
            headers: headers
                .iter()
                .map(|(name, value)| ((*name).to_string(), (*value).to_string()))
                .collect(),
            body: Vec::new(),
        }
    }

    #[test]
    fn sign_ins_are_taken_once_and_sessions_resolve_their_subject() {
        let sessions = HubWebSessions::default();
        let landing = SignInLanding::Return("/mcp/app/v/hub/post/01A".to_string());
        let start = sessions
            .begin_sign_in(landing.clone(), Some("old".to_string()))
            .unwrap();
        let state = start.state.clone();
        assert!(sessions.is_sign_in(&state));
        assert_eq!(
            sessions.take_sign_in(&state),
            Some(SignInTaken {
                verifier: start.verifier,
                landing,
                binder: start.binder,
                previous: Some("old".to_string()),
            })
        );
        assert_eq!(sessions.take_sign_in(&state), None);
        assert!(!sessions.is_sign_in(&state));
        let token = sessions
            .create("https://eric.example/".to_string())
            .unwrap();
        assert_eq!(
            sessions.subject(&token).unwrap().as_deref(),
            Some("https://eric.example/")
        );
        assert!(sessions.peek(&token).unwrap().is_some());
        sessions.end(&token);
        assert_eq!(sessions.subject(&token).unwrap(), None);
    }

    #[test]
    fn the_cookie_is_found_among_others_and_set_strictly() {
        let request = request(&[("cookie", "a=1; vulcan_web_session=tok; b=2")]);
        assert_eq!(session_token(&request), Some("tok"));
        let (_, cookie) = session_cookie(Some("tok"), "/mcp/hub", true);
        assert!(cookie.contains("HttpOnly"));
        assert!(cookie.contains("SameSite=Strict"));
        assert!(cookie.contains("Path=/mcp/hub"));
        assert!(cookie.ends_with("; Secure"));
        let (_, cleared) = session_cookie(None, "/mcp/hub", false);
        assert!(cleared.contains("Max-Age=0"));
    }

    #[test]
    fn mutations_need_json_and_the_listener_origin() {
        let origin = Some("https://hub.example");
        assert!(mutation_allowed(
            &request(&[("content-type", "application/json")]),
            origin
        ));
        assert!(mutation_allowed(
            &request(&[
                ("content-type", "application/json"),
                ("origin", "https://hub.example")
            ]),
            origin
        ));
        assert!(!mutation_allowed(
            &request(&[
                ("content-type", "application/json"),
                ("origin", "https://evil.example")
            ]),
            origin
        ));
        assert!(!mutation_allowed(
            &request(&[("content-type", "application/x-www-form-urlencoded")]),
            origin
        ));
        assert_eq!(
            origin_of("https://hub.example/mcp").as_deref(),
            Some("https://hub.example")
        );
    }
}
