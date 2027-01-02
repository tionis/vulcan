//! The web app's static files (`docs/specs/web-app.md` §3), served at
//! `<endpoint>/app/` from the build embedded at compile time.
//!
//! Hashed files under `assets/` are cached for good; every other path below
//! the app that is not a file serves `index.html`, whose `<base href>` is
//! rewritten to the app's address so its relative asset URLs resolve at any
//! depth of client route. A binary built without the app serves a notice.

use crate::mcp_http_codec::{McpHttpRequest, McpHttpResponse};

include!(concat!(env!("OUT_DIR"), "/web_assets.rs"));

/// The `<base>` element of the built `index.html`, replaced when served.
const BASE_PLACEHOLDER: &str = r#"<base href="./" />"#;

/// No inline script or style, nothing from elsewhere, no framing.
const CONTENT_SECURITY_POLICY: &str = "default-src 'none'; script-src 'self'; style-src 'self'; \
     connect-src 'self'; img-src 'self' data:; font-src 'self'; manifest-src 'self'; \
     base-uri 'self'; form-action 'self'; frame-ancestors 'none'";

/// The address the app is served at, ending in `/`.
#[must_use]
pub fn app_base(endpoint: &str) -> String {
    format!("{}/app/", endpoint.trim_end_matches('/'))
}

/// Whether this binary carries a build of the app.
#[must_use]
pub fn is_built() -> bool {
    asset("index.html").is_some()
}

fn asset(path: &str) -> Option<&'static [u8]> {
    WEB_ASSETS
        .iter()
        .find(|(name, _)| *name == path)
        .map(|(_, bytes)| *bytes)
}

/// Answers a request for `<endpoint>/app<rest>` that is not for the API or
/// the live stream.
#[must_use]
pub fn serve_static(endpoint: &str, request: &McpHttpRequest, rest: &str) -> McpHttpResponse {
    if request.method != "GET" && request.method != "HEAD" {
        let mut response = plain(405, "Method Not Allowed");
        response
            .extra_headers
            .push(("Allow".to_string(), "GET, HEAD".to_string()));
        return response;
    }
    let base = app_base(endpoint);
    let Some(path) = rest.strip_prefix('/') else {
        // `<endpoint>/app` without the slash: relative URLs need it.
        return McpHttpResponse {
            status: 308,
            content_type: None,
            body: Vec::new(),
            extra_headers: vec![("Location".to_string(), base)],
        };
    };
    if let Some(bytes) = asset(path).filter(|_| path != "index.html") {
        let cache = if path.starts_with("assets/") {
            "public, max-age=31536000, immutable"
        } else {
            "no-cache"
        };
        return file(bytes, media_type(path), cache);
    }
    if path.starts_with("assets/") {
        // A stale hashed file: never answer it with the page.
        return plain(404, "Not Found");
    }
    page(&base)
}

/// `index.html` for a client route, addressed at `base`.
fn page(base: &str) -> McpHttpResponse {
    let Some(index) = asset("index.html") else {
        return McpHttpResponse {
            status: 503,
            content_type: Some("text/plain; charset=utf-8"),
            body: b"This vulcan binary was built without its web app. Build it with \
`npm ci && npm run build` in web/ before building vulcan.\n"
                .to_vec(),
            extra_headers: security_headers(),
        };
    };
    let html = String::from_utf8_lossy(index).replacen(
        BASE_PLACEHOLDER,
        &format!(r#"<base href="{}" />"#, escape_attribute(base)),
        1,
    );
    file_owned(
        html.into_bytes(),
        "text/html; charset=utf-8",
        "no-cache, no-store",
    )
}

fn file(bytes: &'static [u8], media_type: &'static str, cache: &str) -> McpHttpResponse {
    file_owned(bytes.to_vec(), media_type, cache)
}

fn file_owned(body: Vec<u8>, media_type: &'static str, cache: &str) -> McpHttpResponse {
    let mut extra_headers = security_headers();
    extra_headers.push(("Cache-Control".to_string(), cache.to_string()));
    McpHttpResponse {
        status: 200,
        content_type: Some(media_type),
        body,
        extra_headers,
    }
}

fn plain(status: u16, message: &str) -> McpHttpResponse {
    McpHttpResponse {
        status,
        content_type: Some("text/plain; charset=utf-8"),
        body: format!("{message}\n").into_bytes(),
        extra_headers: security_headers(),
    }
}

fn security_headers() -> Vec<(String, String)> {
    vec![
        (
            "Content-Security-Policy".to_string(),
            CONTENT_SECURITY_POLICY.to_string(),
        ),
        ("X-Content-Type-Options".to_string(), "nosniff".to_string()),
        ("Referrer-Policy".to_string(), "same-origin".to_string()),
    ]
}

fn media_type(path: &str) -> &'static str {
    match path.rsplit_once('.').map(|(_, extension)| extension) {
        Some("html") => "text/html; charset=utf-8",
        Some("js" | "mjs") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json" | "map") => "application/json",
        Some("webmanifest") => "application/manifest+json",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("ico") => "image/x-icon",
        Some("woff2") => "font/woff2",
        Some("wasm") => "application/wasm",
        Some("txt") => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

fn escape_attribute(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn get(path: &str) -> McpHttpRequest {
        McpHttpRequest {
            peer: None,
            cancellation: vulcan_app::execution::ExecutionCancellationToken::default(),
            method: "GET".into(),
            path: path.into(),
            query: String::new(),
            headers: std::collections::BTreeMap::new(),
            body: Vec::new(),
        }
    }

    fn header<'a>(response: &'a McpHttpResponse, name: &str) -> Option<&'a str> {
        response
            .extra_headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    #[test]
    fn the_app_is_addressed_below_the_endpoint() {
        assert_eq!(app_base("/mcp"), "/mcp/app/");
        assert_eq!(app_base("/"), "/app/");
        let redirect = serve_static("/mcp", &get("/mcp/app"), "");
        assert_eq!(redirect.status, 308);
        assert_eq!(header(&redirect, "Location"), Some("/mcp/app/"));
        let post = McpHttpRequest {
            method: "POST".into(),
            ..get("/mcp/app/")
        };
        assert_eq!(serve_static("/mcp", &post, "/").status, 405);
    }

    #[test]
    fn client_routes_get_the_page_and_missing_assets_do_not() {
        let page = serve_static(
            "/mcp",
            &get("/mcp/app/grimoire/n/Home.md"),
            "/grimoire/n/Home.md",
        );
        assert!(header(&page, "Content-Security-Policy")
            .is_some_and(|policy| policy.contains("frame-ancestors 'none'")));
        if is_built() {
            assert_eq!(page.status, 200);
            let html = String::from_utf8(page.body.clone()).unwrap();
            assert!(html.contains(r#"<base href="/mcp/app/" />"#), "{html}");
            assert_eq!(header(&page, "Cache-Control"), Some("no-cache, no-store"));
        } else {
            assert_eq!(page.status, 503);
            assert!(String::from_utf8_lossy(&page.body).contains("npm run build"));
        }
        assert_eq!(
            serve_static("/mcp", &get("/mcp/app/assets/gone.js"), "/assets/gone.js").status,
            404
        );
    }

    #[test]
    fn hashed_assets_are_cached_for_good() {
        let Some((name, bytes)) = WEB_ASSETS
            .iter()
            .find(|(name, _)| name.starts_with("assets/"))
        else {
            return; // built without the app
        };
        let response = serve_static("/", &get(&format!("/app/{name}")), &format!("/{name}"));
        assert_eq!(response.status, 200);
        assert_eq!(response.body, *bytes);
        assert_eq!(
            header(&response, "Cache-Control"),
            Some("public, max-age=31536000, immutable")
        );
        assert_ne!(response.content_type, Some("application/octet-stream"));
    }

    #[test]
    fn the_base_is_escaped() {
        assert_eq!(escape_attribute(r#"/a"b<c>&"#), "/a&quot;b&lt;c&gt;&amp;");
    }
}
