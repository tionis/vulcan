//! Read-only `caldav` and `carddav` sources.
//!
//! - Discovery (RFC 6764): the profile URL may be the collection itself, a
//!   principal, or a server root; `/.well-known/caldav|carddav` is tried when
//!   the root has no principal.
//! - Refresh: `sync-collection` (RFC 6578) with 507 paging, a full resync
//!   when the server rejects the token, and `calendar-multiget` or
//!   `addressbook-multiget` for changed items. Servers without
//!   `sync-collection` get a `CTag` check and an href and `ETag` listing. The listing
//!   also runs at least every [`RECONCILE_SECONDS`] to catch deletions a
//!   server failed to report.
//!
//! Redirects are followed here, not by the HTTP client, so `PROPFIND` and
//! `REPORT` keep their method and body; a redirect to another host is
//! refused so credentials never reach it. Errors never include URLs.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::io::Read;
use std::time::Duration;

use reqwest::blocking::Client;
use reqwest::header::{CONTENT_TYPE, LOCATION};
use reqwest::redirect::Policy;
use reqwest::{Method, StatusCode, Url};
use vulcan_core::config::{
    IntegrationConnectorConfig, IntegrationProfileConfig, IntegrationRouteConfig,
};

use super::delta::SourceDelta;
use super::inbox::{ServerWrite, TaskServer};
use super::replica::{meta, Replica, Resource};
use super::sources::{
    count_contacts, count_events, endpoint_digest, resolve_auth, resolve_endpoint, Auth,
    RefreshOutcome, RefreshReport, DEFAULT_MAX_BODY_BYTES, DEFAULT_MAX_REDIRECTS,
    DEFAULT_MAX_RETRIES, DEFAULT_TIMEOUT_SECONDS,
};
use super::webcal::{status_error, transport_error};
use crate::integrations::check_endpoint_url;
use crate::AppError;

/// How often the full href/ETag listing runs even when sync tokens work.
pub const RECONCILE_SECONDS: u64 = 24 * 60 * 60;
/// Items per multiget request.
const MULTIGET_BATCH: usize = 50;
/// `sync-collection` rounds before giving up on a server that keeps truncating.
const MAX_SYNC_PAGES: usize = 1000;

#[cfg(not(test))]
const RETRY_BASE: Duration = Duration::from_millis(500);
#[cfg(test)]
const RETRY_BASE: Duration = Duration::from_millis(1);

/// What differs between `CalDAV` and `CardDAV`.
#[derive(Clone, Copy)]
struct Kind {
    connector: IntegrationConnectorConfig,
    namespace: &'static str,
    collection_type: &'static str,
    home_set: &'static str,
    data: &'static str,
    multiget: &'static str,
    well_known: &'static str,
}

const CALDAV: Kind = Kind {
    connector: IntegrationConnectorConfig::Caldav,
    namespace: "urn:ietf:params:xml:ns:caldav",
    collection_type: "calendar",
    home_set: "calendar-home-set",
    data: "calendar-data",
    multiget: "calendar-multiget",
    well_known: "/.well-known/caldav",
};

const CARDDAV: Kind = Kind {
    connector: IntegrationConnectorConfig::Carddav,
    namespace: "urn:ietf:params:xml:ns:carddav",
    collection_type: "addressbook",
    home_set: "addressbook-home-set",
    data: "address-data",
    multiget: "addressbook-multiget",
    well_known: "/.well-known/carddav",
};

pub(super) fn refresh(
    replica: &mut Replica,
    route: &IntegrationRouteConfig,
    profile: &IntegrationProfileConfig,
    env: &dyn Fn(&str) -> Option<String>,
    now: u64,
) -> Result<RefreshReport, AppError> {
    let kind = if route.connector == IntegrationConnectorConfig::Carddav {
        CARDDAV
    } else {
        CALDAV
    };
    let url = resolve_endpoint(profile, env)?;
    check_endpoint_url(kind.connector, &url).map_err(AppError::operation)?;
    let url = Url::parse(&url).map_err(|_| AppError::operation("the URL is not valid"))?;
    let auth = resolve_auth(profile, env)?;
    let dav = Dav::new(profile, auth, route.max_content_bytes)?;

    let digest = endpoint_digest(url.as_str(), &dav.auth);
    let same_endpoint = replica.meta(meta::ENDPOINT)?.as_deref() == Some(digest.as_str())
        && replica.meta(meta::CONNECTOR)?.as_deref() == Some(kind.connector.as_str());
    if !same_endpoint {
        // Another server, account or connector: nothing stored still applies.
        replica.mark_baseline();
        replica.replace_all(
            &[],
            &[
                (meta::CONNECTOR, Some(kind.connector.as_str())),
                (meta::ENDPOINT, Some(&digest)),
                (meta::COLLECTION, None),
                (meta::SYNC_TOKEN, None),
                (meta::CTAG, None),
                (meta::RECONCILED, None),
                (meta::VCARD_VERSION, None),
                (meta::ETAG, None),
                (meta::LAST_MODIFIED, None),
            ],
        )?;
    }
    let stored = replica
        .meta(meta::COLLECTION)?
        .and_then(|stored| Url::parse(&stored).ok());
    let collection = if let Some(collection) = stored {
        collection
    } else {
        let collection = dav.discover(kind, &url)?;
        replica.set_meta(meta::COLLECTION, Some(collection.as_str()))?;
        collection
    };

    let mut sync = Sync {
        dav: &dav,
        kind,
        collection: &collection,
        replica,
        limit: route.max_documents,
        now,
        changed: false,
    };
    sync.run()?;
    let changed = sync.changed;

    replica.set_meta(meta::REFRESHED, Some(&now.to_string()))?;
    let resources = replica.resources()?;
    let (events, contacts) = if kind.connector == IntegrationConnectorConfig::Carddav {
        (
            0,
            resources
                .iter()
                .map(|resource| count_contacts(&resource.body))
                .sum(),
        )
    } else {
        (
            resources
                .iter()
                .map(|resource| count_events(&resource.body))
                .sum(),
            0,
        )
    };
    Ok(RefreshReport {
        source: String::new(),
        connector: kind.connector,
        outcome: if changed {
            RefreshOutcome::Updated
        } else {
            RefreshOutcome::NotModified
        },
        resources: resources.len(),
        events,
        contacts,
        bytes: dav.received.get(),
        refreshed_unix_seconds: now,
        generation: 0,
        delta: SourceDelta::default(),
        fan_out: None,
        task_inbox: None,
    })
}

/// Conditional writes to the items of a `CalDAV` source's collection, for
/// the task inbox. The collection is the one the replica's refreshes
/// discovered.
pub(super) struct CollectionWriter {
    dav: Dav,
    collection: Url,
}

impl CollectionWriter {
    pub(super) fn open(
        replica: &Replica,
        profile: &IntegrationProfileConfig,
        env: &dyn Fn(&str) -> Option<String>,
    ) -> Result<Self, AppError> {
        let collection = replica
            .meta(meta::COLLECTION)?
            .and_then(|stored| Url::parse(&stored).ok())
            .ok_or_else(|| AppError::operation("the source has not been refreshed yet"))?;
        let dav = Dav::new(profile, resolve_auth(profile, env)?, None)?;
        Ok(Self { dav, collection })
    }

    fn write(
        &self,
        method: &str,
        href: &str,
        etag: Option<&str>,
        body: Option<&str>,
    ) -> Result<ServerWrite, AppError> {
        let url = join(&self.collection, href)?;
        let headers: Vec<(&str, String)> = etag
            .map(|etag| ("If-Match", etag.to_string()))
            .into_iter()
            .collect();
        let reply = self.dav.send_with(
            method,
            &url,
            &headers,
            body.map(|body| ("text/calendar; charset=utf-8", body)),
        )?;
        match reply.status.as_u16() {
            200..=299 => Ok(ServerWrite::Applied),
            404 | 410 => Ok(ServerWrite::Gone),
            412 => Ok(ServerWrite::Changed),
            _ => Err(status_error(reply.status)),
        }
    }
}

impl TaskServer for CollectionWriter {
    fn complete(
        &self,
        href: &str,
        etag: Option<&str>,
        body: &str,
    ) -> Result<ServerWrite, AppError> {
        self.write("PUT", href, etag, Some(body))
    }

    fn delete(&self, href: &str, etag: Option<&str>) -> Result<ServerWrite, AppError> {
        self.write("DELETE", href, etag, None)
    }
}

/// One refresh of one collection.
struct Sync<'a> {
    dav: &'a Dav,
    kind: Kind,
    collection: &'a Url,
    replica: &'a mut Replica,
    limit: Option<usize>,
    now: u64,
    changed: bool,
}

impl Sync<'_> {
    fn run(&mut self) -> Result<(), AppError> {
        let reconciled = self
            .replica
            .meta(meta::RECONCILED)?
            .and_then(|value| value.parse::<u64>().ok());
        let reconcile_due =
            reconciled.is_none_or(|last| self.now.saturating_sub(last) >= RECONCILE_SECONDS);
        if !reconcile_due {
            let token = self.replica.meta(meta::SYNC_TOKEN)?;
            match self.sync_collection(token.as_deref())? {
                SyncResult::Done => return Ok(()),
                SyncResult::InvalidToken => {
                    // The server forgot our token: what follows is a full resync.
                    self.replica.mark_baseline();
                    match self.sync_collection(None)? {
                        SyncResult::Done => return Ok(()),
                        SyncResult::InvalidToken | SyncResult::Unsupported => {}
                    }
                }
                SyncResult::Unsupported => {}
            }
        }
        self.listing(reconcile_due)
    }

    /// `sync-collection` from `token` (or from scratch). On success the
    /// replica holds the changes and the new token.
    fn sync_collection(&mut self, token: Option<&str>) -> Result<SyncResult, AppError> {
        let initial = token.is_none();
        let mut token = token.map(str::to_string);
        let mut changed = BTreeMap::<String, Option<String>>::new();
        let mut removed = BTreeSet::<String>::new();
        let collection_path = self.collection.path().to_string();
        for _ in 0..MAX_SYNC_PAGES {
            let body = format!(
                r#"<?xml version="1.0" encoding="utf-8"?><d:sync-collection xmlns:d="DAV:"><d:sync-token>{}</d:sync-token><d:sync-level>1</d:sync-level><d:prop><d:getetag/></d:prop></d:sync-collection>"#,
                escape(token.as_deref().unwrap_or_default())
            );
            let reply = self
                .dav
                .send("REPORT", self.collection, Some("0"), Some(&body))?;
            match reply.status.as_u16() {
                207 => {}
                403 | 409 if reply.text().contains("valid-sync-token") => {
                    return Ok(SyncResult::InvalidToken)
                }
                400 | 403 | 405 | 409 | 412 | 415 | 422 | 501 => {
                    return Ok(SyncResult::Unsupported)
                }
                _ => return Err(status_error(reply.status)),
            }
            let multistatus = Multistatus::parse(&reply.text())?;
            let mut truncated = false;
            for response in &multistatus.responses {
                let href = normalize_href(&response.href);
                if same_path(&href, &collection_path) {
                    truncated |= response.status == Some(507);
                    continue;
                }
                if response.status == Some(404) {
                    changed.remove(&href);
                    removed.insert(href);
                } else if let Some(props) = response.props.get("getetag") {
                    removed.remove(&href);
                    changed.insert(href, Some(props.text.clone()));
                } else if response.status.is_none_or(|status| status < 300) {
                    removed.remove(&href);
                    changed.insert(href, None);
                }
            }
            token = multistatus.sync_token.or(token);
            if !truncated {
                let stored = self.replica.etags()?;
                let fetch: Vec<String> = changed
                    .iter()
                    .filter(|(href, etag)| {
                        etag.is_none() || stored.get(*href).cloned().flatten() != **etag
                    })
                    .map(|(href, _)| href.clone())
                    .collect();
                let mut deletes: Vec<String> = removed.into_iter().collect();
                if initial {
                    // A from-scratch sync lists everything that exists.
                    deletes.extend(
                        stored
                            .keys()
                            .filter(|href| !changed.contains_key(*href))
                            .cloned(),
                    );
                }
                self.apply(&fetch, &deletes, &[(meta::SYNC_TOKEN, token.as_deref())])?;
                return Ok(SyncResult::Done);
            }
        }
        Err(AppError::operation(
            "the server kept truncating sync-collection results",
        ))
    }

    /// The `CTag` check and full href and `ETag` listing.
    fn listing(&mut self, force: bool) -> Result<(), AppError> {
        let props = self.dav.propfind(
            self.collection,
            "0",
            "<d:prop><d:sync-token/><cs:getctag/></d:prop>",
        )?;
        let own = props
            .responses
            .first()
            .ok_or_else(|| AppError::operation("the collection did not describe itself"))?;
        let ctag = own.props.get("getctag").map(|prop| prop.text.clone());
        let token = own.props.get("sync-token").map(|prop| prop.text.clone());
        if !force && ctag.is_some() && ctag == self.replica.meta(meta::CTAG)? {
            return Ok(());
        }
        let listing = self.dav.propfind(
            self.collection,
            "1",
            "<d:prop><d:getetag/><d:resourcetype/></d:prop>",
        )?;
        let collection_path = self.collection.path().to_string();
        let mut present = BTreeMap::new();
        for response in &listing.responses {
            let href = normalize_href(&response.href);
            let is_collection = response
                .props
                .get("resourcetype")
                .is_some_and(|prop| prop.children.iter().any(|child| child == "collection"));
            if same_path(&href, &collection_path) || is_collection {
                continue;
            }
            let etag = response.props.get("getetag").map(|prop| prop.text.clone());
            present.insert(href, etag);
        }
        let stored = self.replica.etags()?;
        let fetch: Vec<String> = present
            .iter()
            .filter(|(href, etag)| etag.is_none() || stored.get(*href) != Some(*etag))
            .map(|(href, _)| href.clone())
            .collect();
        let deletes: Vec<String> = stored
            .keys()
            .filter(|href| !present.contains_key(*href))
            .cloned()
            .collect();
        let now = self.now.to_string();
        self.apply(
            &fetch,
            &deletes,
            &[
                (meta::CTAG, ctag.as_deref()),
                (meta::SYNC_TOKEN, token.as_deref()),
                (meta::RECONCILED, Some(&now)),
            ],
        )
    }

    /// Fetches `fetch` with multiget, then stores them, removes `deletes`
    /// and writes `meta` in one transaction.
    fn apply(
        &mut self,
        fetch: &[String],
        deletes: &[String],
        meta_values: &[(&str, Option<&str>)],
    ) -> Result<(), AppError> {
        let stored = self.replica.etags()?.len();
        let total = stored + fetch.len() - deletes.len().min(stored + fetch.len());
        if let Some(limit) = self.limit {
            if total > limit {
                return Err(AppError::operation(format!(
                    "the collection has about {total} items, more than `max_documents` ({limit})"
                )));
            }
        }
        let mut upserts = Vec::new();
        let mut missing = Vec::new();
        for batch in fetch.chunks(MULTIGET_BATCH) {
            let (found, gone) = self.multiget(batch)?;
            upserts.extend(found);
            missing.extend(gone);
        }
        let mut all_deletes = deletes.to_vec();
        all_deletes.extend(missing);
        let mut meta_values = meta_values.to_vec();
        let pinned;
        if self.kind.connector == IntegrationConnectorConfig::Carddav
            && self.replica.meta(meta::VCARD_VERSION)?.is_none()
        {
            pinned = upserts
                .iter()
                .find_map(|resource: &Resource| vcard_version(&resource.body));
            if let Some(version) = pinned.as_deref() {
                meta_values.push((meta::VCARD_VERSION, Some(version)));
            }
        }
        if !upserts.is_empty() || !all_deletes.is_empty() {
            self.changed = true;
        }
        Ok(self
            .replica
            .apply_changes(&upserts, &all_deletes, &meta_values)?)
    }

    fn multiget(&self, hrefs: &[String]) -> Result<(Vec<Resource>, Vec<String>), AppError> {
        let data = if self.kind.connector == IntegrationConnectorConfig::Carddav {
            match self.replica.meta(meta::VCARD_VERSION)? {
                Some(version) => format!(
                    r#"<c:address-data content-type="text/vcard" version="{}"/>"#,
                    escape(&version)
                ),
                None => "<c:address-data/>".to_string(),
            }
        } else {
            "<c:calendar-data/>".to_string()
        };
        let mut body = format!(
            r#"<?xml version="1.0" encoding="utf-8"?><c:{} xmlns:d="DAV:" xmlns:c="{}"><d:prop><d:getetag/>{data}</d:prop>"#,
            self.kind.multiget, self.kind.namespace
        );
        for href in hrefs {
            let _ = write!(body, "<d:href>{}</d:href>", escape(href));
        }
        let _ = write!(body, "</c:{}>", self.kind.multiget);
        let reply = self
            .dav
            .send("REPORT", self.collection, Some("1"), Some(&body))?;
        if reply.status.as_u16() != 207 {
            return Err(status_error(reply.status));
        }
        let multistatus = Multistatus::parse(&reply.text())?;
        let requested: BTreeSet<&str> = hrefs.iter().map(String::as_str).collect();
        let mut found = Vec::new();
        let mut seen = BTreeSet::new();
        for response in multistatus.responses {
            let href = normalize_href(&response.href);
            if !requested.contains(href.as_str()) {
                continue;
            }
            if let Some(data) = response.props.get(self.kind.data) {
                seen.insert(href.clone());
                found.push(Resource {
                    href,
                    etag: response.props.get("getetag").map(|prop| prop.text.clone()),
                    body: data.text.as_bytes().to_vec(),
                });
            }
        }
        let gone = hrefs
            .iter()
            .filter(|href| !seen.contains(*href))
            .cloned()
            .collect();
        Ok((found, gone))
    }
}

enum SyncResult {
    Done,
    InvalidToken,
    Unsupported,
}

struct Dav {
    client: Client,
    auth: Auth,
    max_bytes: usize,
    max_redirects: u32,
    max_retries: u32,
    received: std::cell::Cell<usize>,
}

struct Reply {
    status: StatusCode,
    url: Url,
    body: Vec<u8>,
}

impl Reply {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

impl Dav {
    fn new(
        profile: &IntegrationProfileConfig,
        auth: Auth,
        max_bytes: Option<usize>,
    ) -> Result<Self, AppError> {
        let timeout =
            Duration::from_secs(profile.timeout_seconds.unwrap_or(DEFAULT_TIMEOUT_SECONDS));
        let client = Client::builder()
            .timeout(timeout)
            .connect_timeout(timeout.min(Duration::from_secs(10)))
            .user_agent(concat!("vulcan/", env!("CARGO_PKG_VERSION")))
            .redirect(Policy::none())
            .build()
            .map_err(|error| transport_error(&error))?;
        Ok(Self {
            client,
            auth,
            max_bytes: max_bytes.unwrap_or(DEFAULT_MAX_BODY_BYTES),
            max_redirects: profile.max_redirects.unwrap_or(DEFAULT_MAX_REDIRECTS),
            max_retries: profile.max_retries.unwrap_or(DEFAULT_MAX_RETRIES),
            received: std::cell::Cell::new(0),
        })
    }

    fn propfind(&self, url: &Url, depth: &str, prop: &str) -> Result<Multistatus, AppError> {
        let body = format!(
            r#"<?xml version="1.0" encoding="utf-8"?><d:propfind xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav" xmlns:card="urn:ietf:params:xml:ns:carddav" xmlns:cs="http://calendarserver.org/ns/">{prop}</d:propfind>"#
        );
        let reply = self.send("PROPFIND", url, Some(depth), Some(&body))?;
        if reply.status.as_u16() != 207 {
            return Err(status_error(reply.status));
        }
        Multistatus::parse(&reply.text())
    }

    /// Sends one request, following same-host redirects with the same method
    /// and body, and retrying transient failures.
    fn send(
        &self,
        method: &str,
        url: &Url,
        depth: Option<&str>,
        body: Option<&str>,
    ) -> Result<Reply, AppError> {
        let headers: Vec<(&str, String)> = depth
            .map(|depth| ("Depth", depth.to_string()))
            .into_iter()
            .collect();
        self.send_with(
            method,
            url,
            &headers,
            body.map(|body| ("application/xml; charset=utf-8", body)),
        )
    }

    /// [`Self::send`] with any request headers and a body of any type.
    fn send_with(
        &self,
        method: &str,
        url: &Url,
        headers: &[(&str, String)],
        body: Option<(&str, &str)>,
    ) -> Result<Reply, AppError> {
        let method = Method::from_bytes(method.as_bytes()).map_err(AppError::operation)?;
        let mut url = url.clone();
        for _ in 0..=self.max_redirects {
            let response = self.send_once(&method, &url, headers, body)?;
            let status = response.status();
            let location = response
                .headers()
                .get(LOCATION)
                .and_then(|value| value.to_str().ok())
                .map(str::to_string);
            if status.is_redirection() && status != StatusCode::NOT_MODIFIED {
                let next = location
                    .and_then(|location| url.join(&location).ok())
                    .ok_or_else(|| AppError::operation("a redirect had no usable Location"))?;
                if next.origin() != url.origin() {
                    return Err(AppError::operation(format!(
                        "the server redirected to another host ({}); set the profile URL to that server",
                        next.host_str().unwrap_or("unknown")
                    )));
                }
                url = next;
                continue;
            }
            let mut bytes = Vec::new();
            response
                .take(self.max_bytes as u64 + 1)
                .read_to_end(&mut bytes)
                .map_err(|_| AppError::operation("reading the response failed"))?;
            if bytes.len() > self.max_bytes {
                return Err(AppError::operation(format!(
                    "a response is larger than `max_content_bytes` ({} bytes)",
                    self.max_bytes
                )));
            }
            self.received.set(self.received.get() + bytes.len());
            return Ok(Reply {
                status,
                url,
                body: bytes,
            });
        }
        Err(AppError::operation(
            "following redirects failed: too many redirects",
        ))
    }

    fn send_once(
        &self,
        method: &Method,
        url: &Url,
        headers: &[(&str, String)],
        body: Option<(&str, &str)>,
    ) -> Result<reqwest::blocking::Response, AppError> {
        let mut attempt = 0;
        loop {
            let mut request = self.client.request(method.clone(), url.clone());
            for (name, value) in headers {
                request = request.header(*name, value);
            }
            if let Some((content_type, body)) = body {
                request = request
                    .header(CONTENT_TYPE, content_type)
                    .body(body.to_string());
            }
            request = match &self.auth {
                Auth::None => request,
                Auth::Basic { username, password } => request.basic_auth(username, Some(password)),
                Auth::Bearer(token) => request.bearer_auth(token),
            };
            let retryable = attempt < self.max_retries;
            match request.send() {
                Err(error) if retryable && (error.is_timeout() || error.is_connect()) => {}
                Err(error) => return Err(transport_error(&error)),
                Ok(response) => {
                    let status = response.status();
                    let transient =
                        status == StatusCode::TOO_MANY_REQUESTS || status.is_server_error();
                    if !(retryable && transient) || status == StatusCode::INSUFFICIENT_STORAGE {
                        return Ok(response);
                    }
                }
            }
            attempt += 1;
            std::thread::sleep(RETRY_BASE * 2_u32.saturating_pow(attempt.min(6)));
        }
    }

    /// Finds the collection to read from the profile URL.
    fn discover(&self, kind: Kind, url: &Url) -> Result<Url, AppError> {
        let home_set = format!(
            "<d:prop><d:resourcetype/><d:current-user-principal/><{prefix}:{home}/></d:prop>",
            prefix = if kind.connector == IntegrationConnectorConfig::Carddav {
                "card"
            } else {
                "c"
            },
            home = kind.home_set
        );
        let describe_url = |target: &Url| -> Result<Option<(Url, DavResponse)>, AppError> {
            let body = format!(
                r#"<?xml version="1.0" encoding="utf-8"?><d:propfind xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav" xmlns:card="urn:ietf:params:xml:ns:carddav">{home_set}</d:propfind>"#
            );
            let reply = self.send("PROPFIND", target, Some("0"), Some(&body))?;
            if reply.status.as_u16() != 207 {
                if matches!(reply.status.as_u16(), 401 | 403) {
                    return Err(status_error(reply.status));
                }
                return Ok(None);
            }
            let multistatus = Multistatus::parse(&reply.text())?;
            Ok(multistatus
                .responses
                .into_iter()
                .next()
                .map(|response| (reply.url, response)))
        };

        let mut found = describe_url(url)?;
        if found.is_none()
            || found
                .as_ref()
                .is_some_and(|(_, response)| response.is_empty())
        {
            let mut well_known = url.clone();
            well_known.set_path(kind.well_known);
            well_known.set_query(None);
            found = describe_url(&well_known)?;
        }
        let (base, response) = found.ok_or_else(|| {
            AppError::operation(format!(
                "no {} collection, principal, or service was found at the URL",
                kind.connector.as_str()
            ))
        })?;
        if response.has_type(kind.collection_type) {
            return Ok(base);
        }
        let home = if let Some(home) = response.href_prop(kind.home_set) {
            home
        } else {
            let principal = response
                .href_prop("current-user-principal")
                .ok_or_else(|| {
                    AppError::operation("the server reported no principal for this account")
                })?;
            let principal = join(&base, &principal)?;
            let (_, described) = describe_url(&principal)?
                .ok_or_else(|| AppError::operation("the principal could not be read"))?;
            described.href_prop(kind.home_set).ok_or_else(|| {
                AppError::operation(format!("the principal has no {}", kind.home_set))
            })?
        };
        let home = join(&base, &home)?;
        let listing = self.propfind(
            &home,
            "1",
            "<d:prop><d:resourcetype/><d:displayname/></d:prop>",
        )?;
        let collections: Vec<(String, String)> = listing
            .responses
            .iter()
            .filter(|response| response.has_type(kind.collection_type))
            .map(|response| {
                let name = response
                    .props
                    .get("displayname")
                    .map(|prop| prop.text.clone())
                    .filter(|name| !name.is_empty())
                    .unwrap_or_else(|| response.href.clone());
                (normalize_href(&response.href), name)
            })
            .collect();
        match collections.as_slice() {
            [(href, _)] => join(&home, href),
            [] => Err(AppError::operation(format!(
                "the account has no {} collection",
                kind.collection_type
            ))),
            many => Err(AppError::operation(format!(
                "the account has {} {} collections; set the profile URL to one of: {}",
                many.len(),
                kind.collection_type,
                many.iter()
                    .map(|(href, name)| format!("{name} ({href})"))
                    .collect::<Vec<_>>()
                    .join(", ")
            ))),
        }
    }
}

fn join(base: &Url, href: &str) -> Result<Url, AppError> {
    let joined = base
        .join(href)
        .map_err(|_| AppError::operation("the server returned an invalid href"))?;
    if joined.origin() != base.origin() {
        return Err(AppError::operation(
            "the server pointed to another host; set the profile URL to that server",
        ));
    }
    Ok(joined)
}

/// The path of an href, decoded the way servers compare them.
fn normalize_href(href: &str) -> String {
    let href = href.trim();
    match Url::parse(href) {
        Ok(url) => url.path().to_string(),
        Err(_) => href.to_string(),
    }
}

fn same_path(left: &str, right: &str) -> bool {
    left.trim_end_matches('/') == right.trim_end_matches('/')
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn vcard_version(body: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(body).ok()?;
    text.lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.trim()
                .eq_ignore_ascii_case("VERSION")
                .then(|| value.trim().to_string())
        })
        .filter(|version| matches!(version.as_str(), "3.0" | "4.0"))
}

/// One `<d:response>`: its href, its own status, and the properties of its
/// `200` propstats by local name.
#[derive(Debug, Default)]
struct DavResponse {
    href: String,
    status: Option<u16>,
    props: BTreeMap<String, Prop>,
}

#[derive(Debug, Default)]
struct Prop {
    text: String,
    children: Vec<String>,
    hrefs: Vec<String>,
}

impl DavResponse {
    fn is_empty(&self) -> bool {
        self.props.is_empty()
    }

    fn has_type(&self, local: &str) -> bool {
        self.props
            .get("resourcetype")
            .is_some_and(|prop| prop.children.iter().any(|child| child == local))
    }

    fn href_prop(&self, name: &str) -> Option<String> {
        self.props.get(name)?.hrefs.first().cloned()
    }
}

#[derive(Debug, Default)]
struct Multistatus {
    responses: Vec<DavResponse>,
    sync_token: Option<String>,
}

impl Multistatus {
    fn parse(text: &str) -> Result<Self, AppError> {
        let document = roxmltree::Document::parse(text)
            .map_err(|_| AppError::operation("the server sent malformed XML"))?;
        let root = document.root_element();
        if !is_dav(root, "multistatus") {
            return Err(AppError::operation("the server did not send a multistatus"));
        }
        let mut multistatus = Self::default();
        for child in root.children().filter(roxmltree::Node::is_element) {
            if is_dav(child, "sync-token") {
                multistatus.sync_token = Some(node_text(child));
            } else if is_dav(child, "response") {
                multistatus.responses.push(parse_response(child));
            }
        }
        Ok(multistatus)
    }
}

fn parse_response(node: roxmltree::Node<'_, '_>) -> DavResponse {
    let mut response = DavResponse::default();
    for child in node.children().filter(roxmltree::Node::is_element) {
        if is_dav(child, "href") {
            response.href = node_text(child);
        } else if is_dav(child, "status") {
            response.status = parse_status(&node_text(child));
        } else if is_dav(child, "propstat") {
            let status = child
                .children()
                .find(|node| is_dav(*node, "status"))
                .and_then(|node| parse_status(&node_text(node)));
            if status.is_some_and(|status| !(200..300).contains(&status)) {
                continue;
            }
            let Some(prop) = child.children().find(|node| is_dav(*node, "prop")) else {
                continue;
            };
            for value in prop.children().filter(roxmltree::Node::is_element) {
                response.props.insert(
                    value.tag_name().name().to_string(),
                    Prop {
                        text: node_text(value),
                        children: value
                            .children()
                            .filter(roxmltree::Node::is_element)
                            .map(|node| node.tag_name().name().to_string())
                            .collect(),
                        hrefs: value
                            .children()
                            .filter(|node| is_dav(*node, "href"))
                            .map(node_text)
                            .collect(),
                    },
                );
            }
        }
    }
    response
}

fn is_dav(node: roxmltree::Node<'_, '_>, local: &str) -> bool {
    node.is_element()
        && node.tag_name().name() == local
        && node.tag_name().namespace() == Some("DAV:")
}

/// The text of a node and its descendants, trimmed; `calendar-data` is
/// returned as is apart from surrounding whitespace.
fn node_text(node: roxmltree::Node<'_, '_>) -> String {
    node.descendants()
        .filter(roxmltree::Node::is_text)
        .filter_map(|node| node.text())
        .collect::<String>()
        .trim()
        .to_string()
}

fn parse_status(text: &str) -> Option<u16> {
    text.split_whitespace().nth(1)?.parse().ok()
}

#[cfg(test)]
mod live_tests;
#[cfg(test)]
mod tests;
