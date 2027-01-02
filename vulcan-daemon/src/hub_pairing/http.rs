//! The pairing endpoints of a named remote (hub-pairing §3): the
//! requester's `<endpoint>/pair` and `<endpoint>/pair/token`, and the
//! approver's `pair/claim`, `pair/approve` and `pair/reject` under the
//! hub's web API, which the web app's Pair page calls.

use serde::Deserialize;
use serde_json::{json, Value};
use ulid::Ulid;

use super::pending::{Approval, ClaimError, ClaimedRequest, PairingAsk, Poll, Refusal, Source};
use super::{approvers, holds_role, pairing_profiles, valid_paired_name, Pairing};
use crate::hub_web::{identity_matches, json_response, mutation_allowed, origin_of, public_url};
use crate::mcp_execution::McpRequestCore;
use crate::mcp_http_codec::{McpHttpRequest, McpHttpResponse};
use crate::mcp_http_driver::McpHttpDriver;
use crate::mcp_remote::{pairing_expiry_preset, pairing_expiry_seconds, DEFAULT_PAIRING_EXPIRY};
use crate::mcp_remote_runtime::{NamedMcpRuntime, NamedMcpVaultRuntime, NamedServiceTokenCreation};
use crate::registry::WikiId;

/// The one answer to a name that is taken, retired, held by a role or
/// waiting in another request: `/pair` is unauthenticated, so it must not
/// tell them apart.
fn name_refused(name: &str) -> String {
    format!("the name `{name}` cannot be paired; choose a name never used on this hub")
}

const NO_SUCH_REQUEST: &str = "no such request";
/// The largest body `/pair` and `/pair/token` read.
const MAX_BODY_BYTES: usize = 4 * 1024;

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// An OAuth-style error (`{"error", "error_description"}`), as RFC 8628
/// answers a device.
fn oauth_error(status: u16, code: &str, description: &str) -> McpHttpResponse {
    json_response(
        status,
        &json!({ "error": code, "error_description": description }),
    )
}

/// The hub web API's error shape, for the Pair page.
fn web_error(status: u16, code: &str, message: &str) -> McpHttpResponse {
    crate::hub_web::json_error(status, code, message)
}

/// What an unauthenticated requester hears when pairing cannot be used:
/// whether it is off, the vault has no approver or the store is unreadable
/// is for `vulcan doctor` and the operator, not the caller.
const UNAVAILABLE: &str = "pairing is not available on this remote";
/// What it hears for a vault, profile or lifetime the remote does not pair:
/// which vaults exist and which profiles are handed out stay unsaid.
const NOT_PAIRED: &str = "this remote does not pair that vault, profile or lifetime";

/// Why a pairing request or decision is refused. The detail goes only to
/// a signed-in approver; the requester hears the fixed texts above.
enum Refused {
    /// Pairing cannot be used on this remote now.
    Unavailable(String),
    /// The remote does not pair what was asked.
    NotPaired(String),
    /// A malformed request, or a name it cannot have: the same text for
    /// both audiences.
    Invalid(String),
}

impl Refused {
    fn oauth(self) -> McpHttpResponse {
        match self {
            Self::Unavailable(_) => oauth_error(404, "pairing_unavailable", UNAVAILABLE),
            Self::NotPaired(_) => oauth_error(400, "invalid_request", NOT_PAIRED),
            Self::Invalid(message) => oauth_error(400, "invalid_request", &message),
        }
    }

    fn web(self) -> McpHttpResponse {
        match self {
            Self::Unavailable(message) => web_error(409, "unavailable", &message),
            Self::NotPaired(message) | Self::Invalid(message) => {
                web_error(400, "invalid_argument", &message)
            }
        }
    }

    fn detail(self) -> String {
        match self {
            Self::Unavailable(message) | Self::NotPaired(message) | Self::Invalid(message) => {
                message
            }
        }
    }
}

fn runtime_and_pairing<'a, C: McpRequestCore>(
    context: &'a McpHttpDriver<'_, C>,
) -> Option<(&'a NamedMcpRuntime, &'a Pairing)> {
    let runtime = context.named_runtime.as_ref()?;
    let pairing = runtime.pairing.as_deref()?;
    Some((runtime, pairing))
}

fn vault_of<'a>(
    runtime: &'a NamedMcpRuntime,
    requested: Option<&str>,
) -> Result<(&'a WikiId, &'a NamedMcpVaultRuntime), Refused> {
    match requested {
        Some(id) => runtime
            .vaults
            .iter()
            .find(|(wiki, _)| wiki.as_str() == id)
            .ok_or_else(|| Refused::NotPaired(format!("vault `{id}` is not exposed here"))),
        None if runtime.vaults.len() == 1 => Ok(runtime.vaults.iter().next().expect("one vault")),
        None => Err(Refused::NotPaired(
            "this remote exposes several vaults; name one".to_string(),
        )),
    }
}

/// Checks `ask` against the configuration of this moment (hub-pairing §4):
/// at the request, at approval and at redemption.
fn check_ask(
    runtime: &NamedMcpRuntime,
    pairing: &Pairing,
    ask: &PairingAsk,
) -> Result<(), Refused> {
    let Some(settings) = pairing.settings() else {
        return Err(Refused::Unavailable(
            "pairing is not enabled on this remote".to_string(),
        ));
    };
    let (_, vault) = vault_of(runtime, Some(ask.vault.as_str()))?;
    let hub = vulcan_core::load_vault_config(&vault.paths).config.hub;
    if approvers(&hub).is_empty() {
        return Err(Refused::Unavailable(
            "no one can approve pairing requests here: the vault's operator role holds no human who signs in".to_string(),
        ));
    }
    let (allowed, _) = pairing_profiles(&settings, &vault.paths, &vault.ceiling_profile);
    if !allowed.contains(&ask.profile) {
        return Err(Refused::NotPaired(if allowed.is_empty() {
            "pairing hands out no profile here".to_string()
        } else {
            format!(
                "profile `{}` is not one pairing hands out here ({})",
                ask.profile,
                allowed.join(", ")
            )
        }));
    }
    let max = settings.max_expiry();
    let longest = pairing_expiry_seconds(max).unwrap_or(0);
    match pairing_expiry_seconds(&ask.expiry) {
        Some(seconds) if seconds <= longest => {}
        Some(_) => {
            return Err(Refused::NotPaired(format!(
                "a paired token lasts at most {max} here"
            )))
        }
        None => {
            return Err(Refused::Invalid(format!(
                "expiry `{}` is not a preset such as 30d, 90d or 1y",
                ask.expiry
            )))
        }
    }
    if !valid_paired_name(&ask.name) {
        return Err(Refused::Invalid(
            "a paired name must be 1 to 64 ASCII letters, digits or `._-@+`".to_string(),
        ));
    }
    if let Some(label) = &ask.host_label {
        if !valid_paired_name(label) {
            return Err(Refused::Invalid(
                "the host label must be 1 to 64 ASCII letters, digits or `._-@+`".to_string(),
            ));
        }
    }
    let used = runtime
        .authorization_store
        .name_ever_used(&ask.name)
        .map_err(|_| Refused::Unavailable("the grant store cannot be read".to_string()))?;
    if used || holds_role(&hub, &ask.name) {
        return Err(Refused::Invalid(name_refused(&ask.name)));
    }
    Ok(())
}

/// `POST <endpoint>/pair` and `POST <endpoint>/pair/token`.
#[must_use]
pub fn handle_pair<C: McpRequestCore>(
    context: &McpHttpDriver<'_, C>,
    request: &McpHttpRequest,
    rest: &str,
) -> McpHttpResponse {
    let Some((runtime, pairing)) = runtime_and_pairing(context) else {
        return oauth_error(404, "pairing_unavailable", UNAVAILABLE);
    };
    if !mutation_allowed(request, public_url(context).and_then(origin_of).as_deref()) {
        return oauth_error(
            400,
            "invalid_request",
            "a pairing request is a JSON POST without a foreign Origin",
        );
    }
    if request.body.len() > MAX_BODY_BYTES {
        return oauth_error(400, "invalid_request", "the request body is too large");
    }
    match rest {
        "" => request_pairing(context, runtime, pairing, request),
        "/token" => poll(context, runtime, pairing, request),
        _ => oauth_error(404, "not_found", "not found"),
    }
}

fn request_pairing<C: McpRequestCore>(
    context: &McpHttpDriver<'_, C>,
    runtime: &NamedMcpRuntime,
    pairing: &Pairing,
    request: &McpHttpRequest,
) -> McpHttpResponse {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Body {
        name: String,
        profile: String,
        #[serde(default)]
        vault: Option<String>,
        #[serde(default)]
        expires: Option<String>,
        #[serde(default)]
        host: Option<String>,
    }
    let now = unix_now();
    let source = source_of(context, request);
    if !pairing.pending.admit(source, now) {
        return oauth_error(
            429,
            "too_many_requests",
            "too many pairing requests from this address; try again later",
        );
    }
    let Ok(body) = serde_json::from_slice::<Body>(&request.body) else {
        return oauth_error(
            400,
            "invalid_request",
            "a pairing request takes {\"name\", \"profile\", \"vault\"?, \"expires\"?, \"host\"?}",
        );
    };
    // Off answers alike whatever the request names.
    if pairing.settings().is_none() {
        return Refused::Unavailable(String::new()).oauth();
    }
    let vault = match vault_of(runtime, body.vault.as_deref()) {
        Ok((wiki, _)) => wiki.clone(),
        Err(refused) => return refused.oauth(),
    };
    let ask = PairingAsk {
        name: body.name.trim().to_string(),
        profile: body.profile.trim().to_string(),
        vault,
        expiry: pairing_expiry_preset(body.expires.as_deref().unwrap_or(DEFAULT_PAIRING_EXPIRY))
            .to_string(),
        host_label: body
            .host
            .map(|host| host.trim().to_string())
            .filter(|host| !host.is_empty()),
    };
    // A request naming no expiry gets the default, within the longest.
    let ask = match (body.expires, pairing.settings()) {
        (None, Some(settings))
            if pairing_expiry_seconds(&ask.expiry)
                > pairing_expiry_seconds(settings.max_expiry()) =>
        {
            PairingAsk {
                expiry: settings.max_expiry().to_string(),
                ..ask
            }
        }
        _ => ask,
    };
    if let Err(refused) = check_ask(runtime, pairing, &ask) {
        return refused.oauth();
    }
    let name = ask.name.clone();
    match pairing.pending.insert(ask, source, now) {
        Ok(issued) => {
            let verification =
                public_url(context).map(|url| format!("{}/app/pair", url.trim_end_matches('/')));
            json_response(
                200,
                &json!({
                    "device_code": issued.device_code.expose(),
                    "user_code": issued.user_code,
                    "verification_uri": verification,
                    "expires_in": issued.expires_in,
                    "interval": issued.interval,
                }),
            )
        }
        Err(Refusal::NamePending) => oauth_error(400, "invalid_request", &name_refused(&name)),
        Err(Refusal::TooManyPending) => oauth_error(
            429,
            "too_many_requests",
            "too many pairing requests are waiting on this remote; try again later",
        ),
        Err(Refusal::TooManyFromAddress) => oauth_error(
            429,
            "too_many_requests",
            "too many pairing requests from this address are waiting; try again later",
        ),
    }
}

/// Where a request came from: the client, or a proxy not in
/// `trusted_proxies` that forwarded it (whose clients cannot be told
/// apart), or nowhere for a request made in process.
fn source_of<C: McpRequestCore>(
    context: &McpHttpDriver<'_, C>,
    request: &McpHttpRequest,
) -> Source {
    let Some(address) = context.client_address(request) else {
        return Source::Unknown;
    };
    let untrusted_forward = request.headers.contains_key("x-forwarded-for")
        && request.peer.is_some_and(|peer| {
            peer.ip() == address && !context.trusted_proxies.contains(&peer.ip())
        });
    if untrusted_forward {
        Source::UntrustedProxy(address)
    } else {
        Source::Client(address)
    }
}

fn poll<C: McpRequestCore>(
    context: &McpHttpDriver<'_, C>,
    runtime: &NamedMcpRuntime,
    pairing: &Pairing,
    request: &McpHttpRequest,
) -> McpHttpResponse {
    #[derive(Deserialize)]
    struct Body {
        device_code: String,
    }
    let Ok(body) = serde_json::from_slice::<Body>(&request.body) else {
        return oauth_error(400, "invalid_request", "a poll takes {\"device_code\"}");
    };
    let now = unix_now();
    match pairing.pending.poll(&body.device_code, now) {
        Poll::AuthorizationPending => oauth_error(
            400,
            "authorization_pending",
            "waiting for an approver to enter the code",
        ),
        Poll::SlowDown => oauth_error(400, "slow_down", "poll less often"),
        Poll::AccessDenied => oauth_error(400, "access_denied", "the request was rejected"),
        Poll::ExpiredToken => oauth_error(
            400,
            "expired_token",
            "the request expired or is unknown; ask again",
        ),
        Poll::Token(token) => token_response(token.expose()),
        Poll::Redeem { ask, approval } => {
            match redeem(context, runtime, pairing, &ask, &approval, now) {
                Ok(token) => {
                    pairing.pending.redeemed(&body.device_code, &token, now);
                    token_response(&token)
                }
                Err(message) => {
                    pairing.pending.failed(&body.device_code);
                    audit(
                        runtime,
                        pairing,
                        "pair.failed",
                        &ask,
                        None,
                        Some((&approval.approver, json!({ "reason": message }))),
                    );
                    oauth_error(400, "access_denied", &message)
                }
            }
        }
    }
}

fn token_response(token: &str) -> McpHttpResponse {
    json_response(
        200,
        &json!({ "access_token": token, "token_type": "Bearer" }),
    )
}

/// Creates the approved grant, after checking the approved request once
/// more; the store checks the name again inside its own write.
fn redeem<C: McpRequestCore>(
    context: &McpHttpDriver<'_, C>,
    runtime: &NamedMcpRuntime,
    pairing: &Pairing,
    ask: &PairingAsk,
    approval: &Approval,
    now: u64,
) -> Result<String, String> {
    let approved = PairingAsk {
        profile: approval.profile.clone(),
        expiry: approval.expiry.clone(),
        ..ask.clone()
    };
    check_ask(runtime, pairing, &approved).map_err(Refused::detail)?;
    let vault = runtime
        .vaults
        .get(&ask.vault)
        .ok_or("the vault is no longer exposed here")?;
    // The approver must still be one, and the profile no wider than it
    // was when approved: a commit in between cannot widen the grant.
    if !approves(&vault.paths, &approval.approver) {
        return Err("the approver is no longer an operator of the vault; ask again".to_string());
    }
    let now_allowed =
        vulcan_core::resolve_permission_profile(&vault.paths, Some(&approval.profile))
            .map_err(|error| error.to_string())?;
    if !now_allowed.grant.is_subset_of(&approval.permissions) {
        return Err(format!(
            "profile `{}` allows more than when it was approved; ask again",
            approval.profile
        ));
    }
    let audience = public_url(context).ok_or("this listener has no public URL")?;
    let (grant, token) = runtime
        .create_service_token(
            &NamedServiceTokenCreation {
                remote_instance_id: context.instance_id,
                subject: &pairing.subject,
                audience,
                wiki_id: Some(&ask.vault),
                name: &ask.name,
                permission_profile: Some(&approval.profile),
                expires: &approval.expiry,
                now,
                replaces: None,
                id: None,
                pairing_approver: Some(&approval.approver),
            },
            false,
        )
        // The store's own text names the reason (a name already used);
        // the requester is told only that it failed.
        .map_err(|_| "the approved token could not be created; ask again".to_string())?;
    let token = token.ok_or("no token was made")?;
    audit(
        runtime,
        pairing,
        "pair.redeemed",
        &approved,
        Some((grant.id, approval)),
        None,
    );
    Ok(token.expose().to_string())
}

/// A request-log line for a claimed request: never its codes or token.
fn audit(
    runtime: &NamedMcpRuntime,
    pairing: &Pairing,
    method: &str,
    ask: &PairingAsk,
    grant: Option<(Ulid, &Approval)>,
    decision: Option<(&str, Value)>,
) {
    let Some(sink) = &pairing.request_log else {
        return;
    };
    let vault = runtime
        .vaults
        .get(&ask.vault)
        .map_or_else(String::new, |vault| {
            vault.paths.vault_root().display().to_string()
        });
    let (approver, mut arguments) = match decision {
        Some((approver, arguments)) => (approver.to_string(), arguments),
        None => (String::new(), json!({})),
    };
    let approver = grant.map_or(approver, |(_, approval)| approval.approver.clone());
    arguments["approver"] = approver.clone().into();
    arguments["name"] = ask.name.clone().into();
    arguments["profile"] = ask.profile.clone().into();
    arguments["expiry"] = ask.expiry.clone().into();
    arguments["vault"] = ask.vault.as_str().into();
    if let Some(label) = &ask.host_label {
        arguments["host_label"] = label.clone().into();
    }
    let record = vulcan_app::request_log::RequestRecord {
        id: Ulid::new().to_string(),
        time: vulcan_app::hub::format_time(jiff::Timestamp::now()),
        server: runtime.remote_id.to_string(),
        vault,
        grant: grant.map(|(id, _)| id.to_string()),
        grant_name: Some(ask.name.clone()),
        session: None,
        client: Some(approver),
        profile: ask.profile.clone(),
        method: method.to_string(),
        tool: None,
        arguments,
        outcome: "ok".to_string(),
        latency_ms: 0,
        result_bytes: 0,
        truncated: false,
        paged: false,
    };
    let _ = sink.record(&record);
}

/// `POST pair/claim`, `pair/approve` and `pair/reject` (`{"code",
/// "profile"?, "expiry"?}`) under the hub's web API: an approver enters
/// a code, sees the request and decides it.
#[must_use]
pub fn web_pair<C: McpRequestCore>(
    context: &McpHttpDriver<'_, C>,
    request: &McpHttpRequest,
    action: &str,
) -> McpHttpResponse {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Body {
        code: String,
        #[serde(default)]
        profile: Option<String>,
        #[serde(default)]
        expiry: Option<String>,
    }
    let Some((runtime, pairing)) = runtime_and_pairing(context) else {
        return web_error(404, "not_found", "pairing is not enabled on this remote");
    };
    if request.method != "POST" {
        return web_error(405, "method_not_allowed", "method not allowed");
    }
    if !mutation_allowed(request, public_url(context).and_then(origin_of).as_deref()) {
        return web_error(
            403,
            "permission_denied",
            "a change must be a same-origin JSON POST",
        );
    }
    let subject =
        match crate::hub_web::session_token(request).map(|token| context.hub_web.subject(token)) {
            Some(Ok(Some(subject))) => subject,
            Some(Err(error)) => return web_error(503, "unavailable", &error.to_string()),
            Some(Ok(None)) | None => {
                return web_error(
                    401,
                    "unauthenticated",
                    "sign in to approve a pairing request",
                )
            }
        };
    if !runtime
        .vaults
        .values()
        .any(|vault| approves(&vault.paths, &subject))
    {
        return web_error(
            403,
            "permission_denied",
            "pairing requests are approved by the vault's operators",
        );
    }
    let Ok(body) = serde_json::from_slice::<Body>(&request.body) else {
        return web_error(
            400,
            "invalid_argument",
            "a pairing decision takes {\"code\", \"profile\"?, \"expiry\"?}",
        );
    };
    let now = unix_now();
    let claimed = match claim(runtime, pairing, &body.code, &subject, now) {
        Ok(claimed) => claimed,
        Err(response) => return response,
    };
    match action {
        "claim" => claimed_view(runtime, pairing, &claimed),
        "approve" => approve(
            runtime,
            pairing,
            &body.code,
            &subject,
            &claimed,
            body.profile,
            body.expiry,
            now,
        ),
        "reject" => match pairing.pending.reject(&body.code, &subject, now) {
            Ok(ask) => {
                audit(
                    runtime,
                    pairing,
                    "pair.rejected",
                    &ask,
                    None,
                    Some((&subject, json!({}))),
                );
                json_response(200, &json!({ "rejected": true }))
            }
            Err(error) => claim_error(error),
        },
        _ => web_error(404, "not_found", "not found"),
    }
}

/// Whether `subject` signs in as a human of the vault's `operator` role.
fn approves(paths: &vulcan_core::VaultPaths, subject: &str) -> bool {
    let hub = vulcan_core::load_vault_config(paths).config.hub;
    hub.humans.iter().any(|(name, human)| {
        human
            .me
            .as_deref()
            .is_some_and(|me| identity_matches(me, subject))
            && vulcan_app::hub::is_operator(&hub, name)
    })
}

/// The waiting request `code` names, when `subject` may decide it: an
/// operator of its vault. Anything else reads as a wrong code.
fn claim(
    runtime: &NamedMcpRuntime,
    pairing: &Pairing,
    code: &str,
    subject: &str,
    now: u64,
) -> Result<ClaimedRequest, McpHttpResponse> {
    let claimed = pairing
        .pending
        .claim(code, subject, now)
        .map_err(claim_error)?;
    let allowed = runtime
        .vaults
        .get(&claimed.ask.vault)
        .is_some_and(|vault| approves(&vault.paths, subject));
    if !allowed {
        pairing.pending.count_wrong_code(subject, now);
        return Err(claim_error(ClaimError::NoSuchRequest));
    }
    Ok(claimed)
}

fn claim_error(error: ClaimError) -> McpHttpResponse {
    match error {
        ClaimError::NoSuchRequest => web_error(404, "not_found", NO_SUCH_REQUEST),
        ClaimError::Locked => web_error(
            429,
            "locked",
            "too many wrong codes; the form is locked for up to an hour",
        ),
    }
}

/// The profiles and expiries an approver may narrow a request to: those
/// pairing hands out that are no wider than asked.
fn narrower_choices(
    runtime: &NamedMcpRuntime,
    pairing: &Pairing,
    ask: &PairingAsk,
) -> (Vec<String>, Vec<&'static str>) {
    let profiles = match (pairing.settings(), runtime.vaults.get(&ask.vault)) {
        (Some(settings), Some(vault)) => {
            let requested =
                vulcan_core::resolve_permission_profile(&vault.paths, Some(&ask.profile));
            pairing_profiles(&settings, &vault.paths, &vault.ceiling_profile)
                .0
                .into_iter()
                .filter(|name| {
                    name == &ask.profile
                        || matches!(
                            (&requested, vulcan_core::resolve_permission_profile(&vault.paths, Some(name))),
                            (Ok(requested), Ok(candidate)) if candidate.grant.is_subset_of(&requested.grant)
                        )
                })
                .collect()
        }
        _ => Vec::new(),
    };
    let longest = pairing_expiry_seconds(&ask.expiry).unwrap_or(0);
    let expiries = crate::mcp_grant_expiry::EXPIRY_PRESETS
        .iter()
        .filter(|preset| preset.seconds <= longest)
        .map(|preset| preset.value)
        .collect();
    (profiles, expiries)
}

fn claimed_view(
    runtime: &NamedMcpRuntime,
    pairing: &Pairing,
    claimed: &ClaimedRequest,
) -> McpHttpResponse {
    let (profiles, expiries) = narrower_choices(runtime, pairing, &claimed.ask);
    json_response(
        200,
        &json!({
            "request": {
                "name": claimed.ask.name,
                "profile": claimed.ask.profile,
                "vault": claimed.ask.vault.as_str(),
                "expiry": claimed.ask.expiry,
                "host_label": claimed.ask.host_label,
                "source": match claimed.source {
                    Source::Client(address) => Some(address.to_string()),
                    Source::UntrustedProxy(_) | Source::Unknown => None,
                },
                "behind_proxy": matches!(claimed.source, Source::UntrustedProxy(_)),
                "requested_at": claimed.requested_at,
                "expires_at": claimed.expires_at,
                "sponsor": null,
            },
            "profiles": profiles,
            "expiries": expiries,
        }),
    )
}

#[allow(clippy::too_many_arguments)]
fn approve(
    runtime: &NamedMcpRuntime,
    pairing: &Pairing,
    code: &str,
    subject: &str,
    claimed: &ClaimedRequest,
    profile: Option<String>,
    expiry: Option<String>,
    now: u64,
) -> McpHttpResponse {
    let ask = &claimed.ask;
    // Everything the request asked is checked again, as of now.
    if let Err(refused) = check_ask(runtime, pairing, ask) {
        return refused.web();
    }
    let profile = profile.map_or_else(|| ask.profile.clone(), |profile| profile.trim().to_string());
    let expiry = expiry.map_or_else(
        || ask.expiry.clone(),
        |expiry| pairing_expiry_preset(&expiry).to_string(),
    );
    let (profiles, expiries) = narrower_choices(runtime, pairing, ask);
    if !profiles.contains(&profile) {
        return Refused::Invalid(format!(
            "profile `{profile}` is not one this request may be narrowed to"
        ))
        .web();
    }
    if !expiries.contains(&expiry.as_str()) {
        return Refused::Invalid(format!(
            "expiry `{expiry}` is not one this request may be narrowed to"
        ))
        .web();
    }
    let Some(permissions) = runtime.vaults.get(&ask.vault).and_then(|vault| {
        vulcan_core::resolve_permission_profile(&vault.paths, Some(&profile))
            .ok()
            .map(|resolved| Box::new(resolved.grant))
    }) else {
        return Refused::Invalid(format!("profile `{profile}` does not resolve")).web();
    };
    let approval = Approval {
        approver: subject.to_string(),
        profile: profile.clone(),
        expiry: expiry.clone(),
        permissions,
    };
    if let Err(error) = pairing.pending.approve(code, ask, approval, now) {
        return claim_error(error);
    }
    let narrowed = PairingAsk {
        profile: profile.clone(),
        expiry: expiry.clone(),
        ..ask.clone()
    };
    audit(
        runtime,
        pairing,
        "pair.approved",
        &narrowed,
        None,
        Some((
            subject,
            json!({ "requested_profile": ask.profile, "requested_expiry": ask.expiry }),
        )),
    );
    json_response(
        200,
        &json!({ "approved": true, "profile": profile, "expiry": expiry }),
    )
}

#[cfg(test)]
#[path = "http_tests.rs"]
mod tests;
