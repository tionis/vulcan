//! Request and response values for the MCP HTTP listener, the checks every MCP
//! POST and GET passes, and server-sent event frames. hyper does the framing
//! (`mcp_transport`); this module is independent of dispatch and OAuth policy.

use serde_json::Value;
use std::collections::BTreeMap;
use std::io::{self, Write};
use std::net::{IpAddr, SocketAddr};
use ulid::Ulid;

pub const MAX_MCP_HTTP_BODY_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct McpHttpRequest {
    pub method: String,
    pub path: String,
    pub query: String,
    pub headers: BTreeMap<String, String>,
    pub body: Vec<u8>,
    /// The TCP peer the request came from: a reverse proxy when there is
    /// one. `None` for requests made in process. Read the client through
    /// [`McpHttpRequest::client_address`].
    pub peer: Option<SocketAddr>,
    /// Cancelled when the client goes away before its response is
    /// delivered, so work done for it can stop.
    pub cancellation: vulcan_app::execution::ExecutionCancellationToken,
}

impl McpHttpRequest {
    /// The address the request came from. `X-Forwarded-For` counts only
    /// when the peer is one of `trusted_proxies`: the client is then the
    /// rightmost forwarded address that is not itself a trusted proxy,
    /// since entries left of it were written by the client. Without a
    /// trusted peer a forwarded header is ignored and the peer is the
    /// client.
    #[must_use]
    pub fn client_address(&self, trusted_proxies: &[IpAddr]) -> Option<IpAddr> {
        let peer = canonical_ip(self.peer?.ip());
        let trusted = |address: IpAddr| {
            trusted_proxies
                .iter()
                .any(|proxy| canonical_ip(*proxy) == address)
        };
        if !trusted(peer) {
            return Some(peer);
        }
        let Some(forwarded) = self.headers.get("x-forwarded-for") else {
            return Some(peer);
        };
        let mut client = peer;
        for entry in forwarded.rsplit(',') {
            // A malformed entry ends the trusted chain: the proxy that
            // wrote it cannot be told from the client.
            let Some(address) = parse_forwarded_address(entry) else {
                break;
            };
            client = address;
            if !trusted(address) {
                break;
            }
        }
        Some(client)
    }
}

/// One `X-Forwarded-For` entry: an IP address, optionally bracketed (IPv6)
/// or with a port, as some proxies write them.
fn parse_forwarded_address(entry: &str) -> Option<IpAddr> {
    let entry = entry.trim();
    entry
        .parse::<IpAddr>()
        .ok()
        .or_else(|| entry.parse::<SocketAddr>().ok().map(|address| address.ip()))
        .or_else(|| {
            entry
                .strip_prefix('[')
                .and_then(|rest| rest.strip_suffix(']'))
                .and_then(|inner| inner.parse::<IpAddr>().ok())
        })
        .map(canonical_ip)
}

/// An IPv4 address mapped into IPv6 (a dual-stack listener's view of an
/// IPv4 peer) compares as the IPv4 address.
fn canonical_ip(address: IpAddr) -> IpAddr {
    match address {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(IpAddr::V6(v6), IpAddr::V4),
        IpAddr::V4(_) => address,
    }
}

#[derive(Debug)]
pub struct McpHttpResponse {
    pub status: u16,
    pub content_type: Option<&'static str>,
    pub body: Vec<u8>,
    pub extra_headers: Vec<(String, String)>,
}

#[derive(Debug)]
pub struct McpHttpReadError {
    pub status: u16,
    pub message: String,
}

impl McpHttpReadError {
    pub fn bad_request(message: impl Into<String>) -> Self {
        Self {
            status: 400,
            message: message.into(),
        }
    }

    #[must_use]
    pub fn payload_too_large() -> Self {
        Self {
            status: 413,
            message: format!(
                "request body exceeds maximum size of {MAX_MCP_HTTP_BODY_BYTES} bytes"
            ),
        }
    }
}

/// Validate the HTTP envelope and decode one MCP JSON-RPC POST body.
/// Authentication and OAuth-scope checks remain separate host policy.
pub fn parse_mcp_http_post(request: &McpHttpRequest) -> Result<Value, McpHttpReadError> {
    if !request
        .headers
        .get("content-type")
        .is_some_and(|value| value.contains("application/json"))
    {
        return Err(McpHttpReadError::bad_request(
            "MCP POST requests require Content-Type: application/json",
        ));
    }
    if !request.headers.get("accept").is_some_and(|value| {
        value.contains("application/json") && value.contains("text/event-stream")
    }) {
        return Err(McpHttpReadError::bad_request(
            "MCP POST requests require Accept: application/json, text/event-stream",
        ));
    }
    serde_json::from_slice(&request.body)
        .map_err(|error| McpHttpReadError::bad_request(format!("Parse error: {error}")))
}

pub fn validate_mcp_sse_accept(request: &McpHttpRequest) -> Result<(), McpHttpReadError> {
    if request
        .headers
        .get("accept")
        .is_some_and(|value| value.contains("text/event-stream"))
    {
        Ok(())
    } else {
        Err(McpHttpReadError {
            status: 405,
            message: "MCP GET requests require Accept: text/event-stream".to_string(),
        })
    }
}

pub fn write_mcp_http_sse_event(stream: &mut impl Write, message: &Value) -> Result<(), io::Error> {
    let payload = serde_json::to_string(message).expect("sse payload should serialize");
    let event_id = Ulid::new().to_string();
    let frame = format!("id: {event_id}\nevent: message\ndata: {payload}\n\n");
    stream.write_all(frame.as_bytes())?;
    stream.flush()
}

pub fn write_mcp_http_sse_keepalive(stream: &mut impl Write) -> Result<(), io::Error> {
    stream.write_all(b": keepalive\n\n")?;
    stream.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn post_and_sse_preflight_preserve_http_error_contract() {
        let mut request = McpHttpRequest {
            cancellation: vulcan_app::execution::ExecutionCancellationToken::default(),
            method: "POST".to_string(),
            path: "/mcp".to_string(),
            query: String::new(),
            headers: BTreeMap::new(),
            body: br#"{"method":"tools/list"}"#.to_vec(),
            peer: None,
        };
        let error = parse_mcp_http_post(&request).unwrap_err();
        assert_eq!(error.status, 400);
        assert_eq!(
            error.message,
            "MCP POST requests require Content-Type: application/json"
        );
        request
            .headers
            .insert("content-type".into(), "application/json".into());
        assert!(parse_mcp_http_post(&request)
            .unwrap_err()
            .message
            .contains("require Accept"));
        request.headers.insert(
            "accept".into(),
            "application/json, text/event-stream".into(),
        );
        assert_eq!(
            parse_mcp_http_post(&request).unwrap()["method"],
            "tools/list"
        );
        request.body = b"{".to_vec();
        assert!(parse_mcp_http_post(&request)
            .unwrap_err()
            .message
            .starts_with("Parse error:"));
        request
            .headers
            .insert("accept".into(), "application/json".into());
        assert_eq!(validate_mcp_sse_accept(&request).unwrap_err().status, 405);
        request
            .headers
            .insert("accept".into(), "text/event-stream".into());
        assert!(validate_mcp_sse_accept(&request).is_ok());
    }

    #[test]
    fn client_address_reads_forwarded_for_only_from_trusted_proxies() {
        let request = |peer: &str, forwarded: Option<&str>| McpHttpRequest {
            cancellation: vulcan_app::execution::ExecutionCancellationToken::default(),
            method: "POST".to_string(),
            path: "/pair".to_string(),
            query: String::new(),
            headers: forwarded.map_or_else(BTreeMap::new, |value| {
                BTreeMap::from([("x-forwarded-for".to_string(), value.to_string())])
            }),
            body: Vec::new(),
            peer: Some(peer.parse().expect("peer")),
        };
        let ip = |value: &str| value.parse::<IpAddr>().expect("ip");
        let proxies = [ip("127.0.0.1"), ip("10.0.0.2")];

        // In process: no address at all.
        let mut local = request("127.0.0.1:1", None);
        local.peer = None;
        assert_eq!(local.client_address(&proxies), None);
        // An untrusted peer is the client, whatever it forwards.
        assert_eq!(
            request("203.0.113.9:4000", Some("198.51.100.1")).client_address(&proxies),
            Some(ip("203.0.113.9"))
        );
        // Without trusted proxies the forwarded header never counts.
        assert_eq!(
            request("127.0.0.1:4000", Some("198.51.100.1")).client_address(&[]),
            Some(ip("127.0.0.1"))
        );
        // A trusted peer without a header is the client.
        assert_eq!(
            request("127.0.0.1:4000", None).client_address(&proxies),
            Some(ip("127.0.0.1"))
        );
        // The rightmost untrusted entry wins; entries left of it are the
        // client's own and may be forged.
        assert_eq!(
            request("127.0.0.1:4000", Some("6.6.6.6, 198.51.100.1, 10.0.0.2"))
                .client_address(&proxies),
            Some(ip("198.51.100.1"))
        );
        // Ports, brackets and IPv4-mapped peers.
        assert_eq!(
            request("[::ffff:127.0.0.1]:4000", Some("198.51.100.1:5555")).client_address(&proxies),
            Some(ip("198.51.100.1"))
        );
        assert_eq!(
            request("127.0.0.1:4000", Some("[2001:db8::1]")).client_address(&proxies),
            Some(ip("2001:db8::1"))
        );
        // A malformed entry stops at the last proxy that wrote a valid one.
        assert_eq!(
            request("127.0.0.1:4000", Some("198.51.100.1, garbage")).client_address(&proxies),
            Some(ip("127.0.0.1"))
        );
        // Every entry trusted: the leftmost one is the best known.
        assert_eq!(
            request("127.0.0.1:4000", Some("10.0.0.2")).client_address(&proxies),
            Some(ip("10.0.0.2"))
        );
    }

    #[test]
    fn sse_codec_writes_bounded_protocol_frames() {
        let mut output = Vec::new();
        write_mcp_http_sse_event(&mut output, &serde_json::json!({"method": "ping"}))
            .expect("event");
        write_mcp_http_sse_keepalive(&mut output).expect("keepalive");
        let text = String::from_utf8(output).expect("UTF-8 frames");
        let event = text.as_str();
        let id = event
            .lines()
            .next()
            .expect("event ID")
            .strip_prefix("id: ")
            .expect("ID prefix");
        assert!(id.parse::<Ulid>().is_ok());
        assert!(event.contains("event: message\ndata: {\"method\":\"ping\"}\n\n"));
        assert!(text.ends_with(": keepalive\n\n"));
    }
}
