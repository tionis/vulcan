//! `<endpoint>/app/api/…`: the web app's wiki API over HTTP
//! (`docs/specs/web-app.md` §4 and §8).
//!
//! A caller is a person signed in with the web session, read through the
//! permission profile `[hub.humans.<name>] profile` gives them, or a bearer
//! connection, read through its own profile. Either is capped by the
//! listener's ceiling. The reads themselves are `vulcan_app::web_api`.

use serde_json::json;
use vulcan_app::web_api::{handle_web_api, WebApiRequest, WebApiResponse, WebAppAddress};
use vulcan_core::{resolve_device_permission_profile, resolve_permission_profile, VaultPaths};

use crate::hub_web::{json_error, json_response, sign_in_available, web_human};
use crate::mcp_execution::McpRequestCore;
use crate::mcp_http_codec::{McpHttpRequest, McpHttpResponse};
use crate::mcp_http_driver::{authenticate_mcp_http_request, McpHttpDriver};

/// The id of the vault a single-vault listener serves, in app addresses.
pub const SINGLE_VAULT_ID: &str = "default";

/// A vault this listener serves, with the profiles bounding its readers.
struct WebVault {
    id: String,
    paths: VaultPaths,
    /// No reader may exceed this profile.
    ceiling: Option<String>,
    /// The profile of a person who names none.
    default_profile: Option<String>,
}

fn web_vaults<C: McpRequestCore>(context: &McpHttpDriver<'_, C>) -> Vec<WebVault> {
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

/// Who is reading `vault`, and through which profile.
enum Reader {
    /// A declared person, through `profile` (`None`: the vault's default).
    Person {
        human: String,
        profile: Option<String>,
    },
    /// Signed in, but not a person this vault declares.
    Stranger { subject: String },
    /// A bearer connection to this vault.
    Connection { profile: Option<String> },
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
fn reader<C: McpRequestCore>(
    context: &McpHttpDriver<'_, C>,
    request: &McpHttpRequest,
    vault: &WebVault,
) -> Result<Option<Reader>, McpHttpResponse> {
    if let Some((subject, human)) = web_human(context, request, &vault.paths) {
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
        Ok(Some(Reader::Person { profile, .. } | Reader::Connection { profile })) => profile,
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
    let base = crate::web_app::app_base(&context.endpoint);
    let response = handle_web_api(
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
        },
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
                open.push(json!({
                    "id": vault.id,
                    "human": human,
                    "profile": profile,
                    "operator": vulcan_app::hub::is_operator(&config, &human),
                }));
            }
            Ok(Some(Reader::Connection { profile })) => open.push(json!({
                "id": vault.id, "human": null, "profile": profile, "operator": false,
            })),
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
        subject =
            crate::hub_web::session_token(request).and_then(|token| context.hub_web.subject(token));
    }
    json_response(
        200,
        &json!({
            "signed_in": subject.is_some() || !open.is_empty(),
            "subject": subject,
            "vaults": open,
            "sign_in": sign_in_available(context),
            "version": env!("CARGO_PKG_VERSION"),
        }),
    )
}

/// A wiki API answer over HTTP. A file the browser could run script from is
/// always a download with an opaque type.
fn web_api_response(response: WebApiResponse) -> McpHttpResponse {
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
