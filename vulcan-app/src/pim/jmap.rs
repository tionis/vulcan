//! JMAP as a wake-up signal for `CalDAV` and `CardDAV` sources (RFC 8620 §7.3,
//! `docs/specs/calendars-and-contacts.md`, "Live refresh").
//!
//! Only the push channel is used: no JMAP data method is ever called, so
//! items keep their exact bytes and replicas stay server-neutral. This module
//! holds the protocol pieces (session discovery URL and document, the
//! `eventSourceUrl` template, the `text/event-stream` parser, `StateChange`
//! parsing and which routes a change concerns); the daemon holds the
//! connections.

use std::collections::{BTreeMap, BTreeSet};

use reqwest::{RequestBuilder, Url};
use serde::Deserialize;
use vulcan_core::config::{IntegrationConnectorConfig, IntegrationProfileConfig};

use super::sources::{resolve_auth, resolve_endpoint, Auth};
use crate::AppError;

/// The credentials and host a source's profile names, for JMAP discovery.
/// There is no separate JMAP profile: it uses the source's own.
#[derive(Clone)]
pub struct JmapAccount {
    base: Url,
    auth: Auth,
}

impl std::fmt::Debug for JmapAccount {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("JmapAccount(..)")
    }
}

impl JmapAccount {
    /// The account a profile addresses, read with the credentials `env`
    /// provides. Errors name the variable, never the value.
    pub fn for_profile(
        profile: &IntegrationProfileConfig,
        env: &dyn Fn(&str) -> Option<String>,
    ) -> Result<Self, AppError> {
        let url = resolve_endpoint(profile, env)?;
        let base = Url::parse(&url).map_err(|_| AppError::operation("the URL is not valid"))?;
        Ok(Self {
            base,
            auth: resolve_auth(profile, env)?,
        })
    }

    /// One connection serves every source with the same session host and
    /// user.
    #[must_use]
    pub fn key(&self) -> String {
        let user = match &self.auth {
            Auth::Basic { username, .. } => username.as_str(),
            _ => "",
        };
        format!(
            "{}://{}/{user}",
            self.base.scheme(),
            self.base.host_str().unwrap_or_default()
        ) + &self
            .base
            .port()
            .map_or_else(String::new, |port| format!(":{port}"))
    }

    /// `https://<host>/.well-known/jmap` on the source's host.
    #[must_use]
    pub fn session_url(&self) -> Url {
        let mut url = self.base.clone();
        url.set_path("/.well-known/jmap");
        url.set_query(None);
        url.set_fragment(None);
        let _ = url.set_username("");
        let _ = url.set_password(None);
        url
    }

    /// Adds the account's credentials to a request.
    pub fn authorize(&self, request: RequestBuilder) -> RequestBuilder {
        match &self.auth {
            Auth::None => request,
            Auth::Basic { username, password } => request.basic_auth(username, Some(password)),
            Auth::Bearer(token) => request.bearer_auth(token),
        }
    }

    /// Whether `url` is on the account's host, so credentials never follow a
    /// redirect elsewhere.
    #[must_use]
    pub fn same_host(&self, url: &Url) -> bool {
        url.host_str() == self.base.host_str()
            && url.port_or_known_default() == self.base.port_or_known_default()
    }
}

/// The parts of a JMAP session resource (RFC 8620 §2) push needs.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JmapSession {
    #[serde(default)]
    pub event_source_url: Option<String>,
}

impl JmapSession {
    pub fn parse(body: &[u8]) -> Result<Self, AppError> {
        serde_json::from_slice(body)
            .map_err(|_| AppError::operation("the JMAP session is not valid JSON"))
    }

    /// The event source URL with the template of RFC 8620 §7.3 filled in:
    /// all types, no `closeafter`, and a ping interval in seconds.
    #[must_use]
    pub fn event_source(&self, ping_seconds: u32) -> Option<String> {
        let template = self.event_source_url.as_deref()?;
        Some(
            template
                .replace("{types}", "*")
                .replace("{closeafter}", "no")
                .replace("{ping}", &ping_seconds.to_string()),
        )
    }
}

/// One event of a `text/event-stream`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SseEvent {
    pub event: String,
    pub data: String,
}

/// An incremental `text/event-stream` parser: feed it whatever the network
/// delivers, in any chunking, and it yields complete events. Comments and
/// unknown fields are ignored; `\n`, `\r\n` and `\r` end lines.
#[derive(Debug, Default)]
pub struct SseParser {
    buffer: Vec<u8>,
    event: String,
    data: Vec<String>,
    skip_lf: bool,
}

impl SseParser {
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<SseEvent> {
        let mut events = Vec::new();
        for &byte in bytes {
            if self.skip_lf {
                self.skip_lf = false;
                if byte == b'\n' {
                    continue;
                }
            }
            match byte {
                b'\n' => self.end_line(&mut events),
                b'\r' => {
                    self.skip_lf = true;
                    self.end_line(&mut events);
                }
                _ => self.buffer.push(byte),
            }
        }
        events
    }

    fn end_line(&mut self, events: &mut Vec<SseEvent>) {
        let line = String::from_utf8_lossy(&std::mem::take(&mut self.buffer)).into_owned();
        if line.is_empty() {
            if !self.data.is_empty() || !self.event.is_empty() {
                let data = self.data.join("\n");
                self.data.clear();
                events.push(SseEvent {
                    event: if self.event.is_empty() {
                        "message".to_string()
                    } else {
                        std::mem::take(&mut self.event)
                    },
                    data,
                });
                self.event.clear();
            }
            return;
        }
        if line.starts_with(':') {
            return;
        }
        let (field, value) = line.split_once(':').unwrap_or((line.as_str(), ""));
        let value = value.strip_prefix(' ').unwrap_or(value);
        match field {
            "event" => self.event = value.to_string(),
            "data" => self.data.push(value.to_string()),
            _ => {}
        }
    }
}

/// A `StateChange` object (RFC 8620 §7.1): per account, the data types whose
/// state changed.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct StateChange {
    #[serde(default)]
    pub changed: BTreeMap<String, BTreeMap<String, String>>,
}

impl StateChange {
    pub fn parse(data: &str) -> Result<Self, AppError> {
        serde_json::from_str(data)
            .map_err(|_| AppError::operation("a JMAP state event is not a StateChange"))
    }

    /// Every changed type name, across accounts.
    #[must_use]
    pub fn types(&self) -> BTreeSet<&str> {
        self.changed
            .values()
            .flat_map(|types| types.keys().map(String::as_str))
            .collect()
    }
}

/// Whether a change of `types` concerns a source of `connector`.
///
/// Calendar types concern `CalDAV` sources and contact types `CardDAV` sources.
/// Mail types are recognized as irrelevant, so a busy mailbox does not make
/// every calendar refresh; a type this module does not know (a server's own
/// name for tasks, say) concerns every source, rather than missing a change.
#[must_use]
pub fn concerns(connector: IntegrationConnectorConfig, types: &BTreeSet<&str>) -> bool {
    let calendar = |name: &str| {
        matches!(
            name,
            "Calendar" | "CalendarEvent" | "CalendarEventNotification" | "ParticipantIdentity"
        ) || name.starts_with("Task")
    };
    let contacts = |name: &str| matches!(name, "AddressBook" | "ContactCard" | "Contact");
    let irrelevant = |name: &str| {
        matches!(
            name,
            "Email"
                | "Mailbox"
                | "Thread"
                | "EmailDelivery"
                | "EmailSubmission"
                | "Identity"
                | "VacationResponse"
                | "SearchSnippet"
                | "Blob"
                | "PushSubscription"
                | "Quota"
        )
    };
    if types
        .iter()
        .any(|name| !calendar(name) && !contacts(name) && !irrelevant(name))
    {
        return true;
    }
    match connector {
        IntegrationConnectorConfig::Carddav => types.iter().any(|name| contacts(name)),
        _ => types.iter().any(|name| calendar(name)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn types<'a>(names: &[&'a str]) -> BTreeSet<&'a str> {
        names.iter().copied().collect()
    }

    #[test]
    fn the_event_source_template_is_expanded() {
        let session = JmapSession::parse(
            br#"{"capabilities":{},"eventSourceUrl":"https://h/jmap/es/?types={types}&closeafter={closeafter}&ping={ping}"}"#,
        )
        .unwrap();
        assert_eq!(
            session.event_source(60).as_deref(),
            Some("https://h/jmap/es/?types=*&closeafter=no&ping=60")
        );
        assert_eq!(JmapSession::parse(b"{}").unwrap().event_source(60), None);
        assert!(JmapSession::parse(b"<html>").is_err());
    }

    #[test]
    fn the_parser_handles_any_chunking_and_line_ending() {
        let stream = b": comment\r\nevent: ping\r\ndata: {\"interval\":60}\r\n\r\nevent: state\ndata: {\"@type\":\"StateChange\",\ndata: \"changed\":{}}\n\ndata: bare\r\r";
        let whole = SseParser::default().feed(stream);
        assert_eq!(
            whole,
            [
                SseEvent {
                    event: "ping".into(),
                    data: "{\"interval\":60}".into()
                },
                SseEvent {
                    event: "state".into(),
                    data: "{\"@type\":\"StateChange\",\n\"changed\":{}}".into()
                },
                SseEvent {
                    event: "message".into(),
                    data: "bare".into()
                },
            ]
        );
        // Byte by byte gives the same events.
        let mut parser = SseParser::default();
        let mut bytewise = Vec::new();
        for byte in stream {
            bytewise.extend(parser.feed(&[*byte]));
        }
        assert_eq!(bytewise, whole);
    }

    #[test]
    fn state_changes_list_their_types() {
        let change = StateChange::parse(
            r#"{"@type":"StateChange","changed":{"a1":{"CalendarEvent":"s2","Email":"s9"},"a2":{"ContactCard":"s1"}}}"#,
        )
        .unwrap();
        assert_eq!(
            change.types(),
            types(&["CalendarEvent", "ContactCard", "Email"])
        );
        assert!(StateChange::parse("nope").is_err());
    }

    #[test]
    fn changed_types_select_the_sources_they_concern() {
        use IntegrationConnectorConfig::{Caldav, Carddav};
        let event = types(&["CalendarEvent"]);
        assert!(concerns(Caldav, &event));
        assert!(!concerns(Carddav, &event));
        let contact = types(&["ContactCard"]);
        assert!(concerns(Carddav, &contact));
        assert!(!concerns(Caldav, &contact));
        assert!(concerns(Caldav, &types(&["TaskList", "Email"])));
        // Mail alone concerns neither; an unrecognized type concerns both.
        let mail = types(&["Email", "Mailbox", "Thread"]);
        assert!(!concerns(Caldav, &mail) && !concerns(Carddav, &mail));
        let unknown = types(&["Email", "ShinyNewThing"]);
        assert!(concerns(Caldav, &unknown) && concerns(Carddav, &unknown));
    }

    #[test]
    fn accounts_share_a_connection_per_host_and_user_and_keep_credentials_home() {
        let profile = |user: &str, url: &str| IntegrationProfileConfig {
            url: Some(url.into()),
            username: Some(user.into()),
            password_env: Some("PW".into()),
            ..IntegrationProfileConfig::default()
        };
        let env = |name: &str| (name == "PW").then(|| "secret".to_string());
        let calendar =
            JmapAccount::for_profile(&profile("me", "https://dav.example/cal/me/"), &env).unwrap();
        let contacts =
            JmapAccount::for_profile(&profile("me", "https://dav.example/card/me/"), &env).unwrap();
        let other = JmapAccount::for_profile(&profile("you", "https://dav.example/cal/you/"), &env)
            .unwrap();
        assert_eq!(calendar.key(), contacts.key());
        assert_ne!(calendar.key(), other.key());
        assert_eq!(
            calendar.session_url().as_str(),
            "https://dav.example/.well-known/jmap"
        );
        assert!(calendar.same_host(&Url::parse("https://dav.example/jmap/").unwrap()));
        assert!(!calendar.same_host(&Url::parse("https://evil.example/").unwrap()));
        assert_eq!(format!("{calendar:?}"), "JmapAccount(..)");
    }
}
