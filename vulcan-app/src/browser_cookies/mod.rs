//! Cookies read from a web browser's own cookie store, for asset
//! localization through a credential profile's `browser` source (OBS.6).
//!
//! Locating a store reads only directory listings and profile lists, never
//! cookies, so a dry run can check a profile without touching secrets.
//! Reading copies the store (a running browser keeps it locked) into a
//! private temporary folder, keeps only the cookies one of the profile's
//! domains could receive, and decrypts those in memory. Values never leave
//! [`CookieJar`]: its `Debug` output, its summary, and every error omit them.

mod chromium;
mod firefox;
mod keys;

pub use keys::{ChromiumKeys, SystemKeys};

use std::path::{Path, PathBuf};
use url::Url;
use vulcan_core::assets::host_matches_domain;

/// A supported browser.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Browser {
    Firefox,
    Chrome,
    Chromium,
    Brave,
    Edge,
}

impl Browser {
    /// The browser a configuration names, ignoring case.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "firefox" => Some(Self::Firefox),
            "chrome" => Some(Self::Chrome),
            "chromium" => Some(Self::Chromium),
            "brave" => Some(Self::Brave),
            "edge" => Some(Self::Edge),
            _ => None,
        }
    }

    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Firefox => "firefox",
            Self::Chrome => "chrome",
            Self::Chromium => "chromium",
            Self::Brave => "brave",
            Self::Edge => "edge",
        }
    }

    fn is_chromium(self) -> bool {
        self != Self::Firefox
    }
}

/// The operating system whose store layout and key handling apply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    /// Linux and the other Unix systems that build Chromium the same way.
    Linux,
    MacOs,
    Windows,
}

impl Platform {
    #[must_use]
    pub fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::MacOs
        } else if cfg!(windows) {
            Self::Windows
        } else {
            Self::Linux
        }
    }
}

/// The directories browsers keep their profiles under.
#[derive(Debug, Clone, Default)]
pub struct BrowserDirs {
    pub home: Option<PathBuf>,
    /// `$XDG_CONFIG_HOME`, else `~/.config`.
    pub config: Option<PathBuf>,
    /// `%APPDATA%` (Windows).
    pub app_data: Option<PathBuf>,
    /// `%LOCALAPPDATA%` (Windows).
    pub local_app_data: Option<PathBuf>,
}

impl BrowserDirs {
    #[must_use]
    pub fn from_env() -> Self {
        let var = |name: &str| {
            std::env::var_os(name)
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
        };
        let home = var("HOME").or_else(|| var("USERPROFILE"));
        let config = var("XDG_CONFIG_HOME").or_else(|| home.as_ref().map(|h| h.join(".config")));
        Self {
            home,
            config,
            app_data: var("APPDATA"),
            local_app_data: var("LOCALAPPDATA"),
        }
    }
}

/// Why a store could not be located or read. Messages name browsers,
/// profiles, and paths, never cookie names or values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CookieError {
    pub code: &'static str,
    pub message: String,
}

impl CookieError {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for CookieError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

/// A located cookie store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreLocation {
    pub browser: Browser,
    pub platform: Platform,
    /// The profile directory.
    pub profile_dir: PathBuf,
    /// The cookie database.
    pub cookies: PathBuf,
    /// Chromium's `Local State`, which holds the Windows cookie key.
    pub local_state: Option<PathBuf>,
}

/// Find the cookie store of `browser`'s `profile` (a profile name or
/// directory name; the browser's default without one), or of the profile
/// directory `path`. Reads directory listings and profile lists only.
///
/// # Errors
///
/// `browser_store_unavailable` when no such browser, profile, or store
/// exists, `browser_profile_ambiguous` when no profile is named and none is
/// the default.
pub fn locate_store(
    browser: Browser,
    profile: Option<&str>,
    path: Option<&Path>,
    dirs: &BrowserDirs,
    platform: Platform,
) -> Result<StoreLocation, CookieError> {
    let profile_dir = match path {
        Some(path) => path.to_path_buf(),
        None if browser.is_chromium() => chromium::profile_dir(browser, profile, dirs, platform)?,
        None => firefox::profile_dir(profile, dirs, platform)?,
    };
    if !profile_dir.is_dir() {
        return Err(CookieError::new(
            "browser_store_unavailable",
            format!(
                "the {} profile directory {} does not exist",
                browser.name(),
                profile_dir.display()
            ),
        ));
    }
    let (cookies, local_state) = if browser.is_chromium() {
        let network = profile_dir.join("Network").join("Cookies");
        let cookies = if network.is_file() {
            network
        } else {
            profile_dir.join("Cookies")
        };
        let local_state = profile_dir
            .parent()
            .map(|parent| parent.join("Local State"))
            .filter(|path| path.is_file());
        (cookies, local_state)
    } else {
        (profile_dir.join("cookies.sqlite"), None)
    };
    if !cookies.is_file() {
        return Err(CookieError::new(
            "browser_store_unavailable",
            format!(
                "the {} profile {} has no cookie store",
                browser.name(),
                profile_dir.display()
            ),
        ));
    }
    Ok(StoreLocation {
        browser,
        platform,
        profile_dir,
        cookies,
        local_state,
    })
}

/// One cookie as a browser stores it.
#[derive(Clone)]
struct Cookie {
    /// Lowercase, without a leading dot.
    domain: String,
    /// Sent to `domain` only, not to its subdomains.
    host_only: bool,
    path: String,
    name: String,
    value: String,
    secure: bool,
    /// Seconds since the Unix epoch; `None` for a session cookie.
    expires: Option<i64>,
}

/// A row read from a store before decryption.
struct RawCookie {
    host: String,
    path: String,
    name: String,
    /// The plaintext value column.
    value: String,
    /// Chromium's encrypted value; empty when `value` holds it.
    encrypted: Vec<u8>,
    secure: bool,
    expires: Option<i64>,
}

/// Counts of what a read found, without names or values.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CookieSummary {
    /// Cookies in the store.
    pub stored: usize,
    /// Cookies one of the profile's domains could receive.
    pub in_scope: usize,
    /// In scope but expired.
    pub expired: usize,
    /// In scope but not decryptable with the keys available.
    pub undecryptable: usize,
    /// In scope but encrypted in a way Vulcan does not support, such as
    /// Chrome's app-bound (`v20`) encryption on Windows.
    pub unsupported: usize,
}

/// The cookies a run may send, held in memory only.
#[derive(Clone, Default)]
pub struct CookieJar {
    cookies: Vec<Cookie>,
    pub summary: CookieSummary,
}

impl std::fmt::Debug for CookieJar {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CookieJar")
            .field("cookies", &self.cookies.len())
            .field("summary", &self.summary)
            .finish()
    }
}

impl CookieJar {
    #[must_use]
    pub fn len(&self) -> usize {
        self.cookies.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.cookies.is_empty()
    }

    /// The `Cookie` header a browser would send to `url` at `now` (Unix
    /// seconds): host-only cookies to their exact host, domain cookies to
    /// the domain and its subdomains, path-matched, `Secure` ones over HTTPS
    /// only, unexpired, longest path first. `None` when nothing matches.
    #[must_use]
    pub fn header_for(&self, url: &Url, now: i64) -> Option<String> {
        let host = url
            .host_str()?
            .trim_start_matches('[')
            .trim_end_matches(']')
            .trim_end_matches('.')
            .to_ascii_lowercase();
        let request_path = if url.path().is_empty() {
            "/"
        } else {
            url.path()
        };
        let https = url.scheme() == "https";
        let mut matching = self
            .cookies
            .iter()
            .filter(|cookie| {
                let domain_ok = if cookie.host_only {
                    host == cookie.domain
                } else {
                    host_matches_domain(&host, &cookie.domain)
                };
                domain_ok
                    && path_matches(request_path, &cookie.path)
                    && (https || !cookie.secure)
                    && cookie.expires.is_none_or(|expires| expires > now)
            })
            .collect::<Vec<_>>();
        if matching.is_empty() {
            return None;
        }
        matching.sort_by_key(|cookie| std::cmp::Reverse(cookie.path.len()));
        Some(
            matching
                .iter()
                .map(|cookie| {
                    if cookie.name.is_empty() {
                        cookie.value.clone()
                    } else {
                        format!("{}={}", cookie.name, cookie.value)
                    }
                })
                .collect::<Vec<_>>()
                .join("; "),
        )
    }
}

/// RFC 6265 path matching.
fn path_matches(request: &str, cookie: &str) -> bool {
    let cookie = if cookie.is_empty() { "/" } else { cookie };
    request == cookie
        || (request.starts_with(cookie)
            && (cookie.ends_with('/') || request[cookie.len()..].starts_with('/')))
}

/// Whether a cookie for `domain` could be sent to a host on one of
/// `domains`.
fn in_scope(domain: &str, host_only: bool, domains: &[String]) -> bool {
    domains.iter().any(|allowed| {
        host_matches_domain(domain, allowed) || (!host_only && host_matches_domain(allowed, domain))
    })
}

/// Whether a value can go into a `Cookie` header unchanged.
fn header_safe(text: &str) -> bool {
    text.bytes()
        .all(|byte| (0x20..0x7f).contains(&byte) && byte != b';')
}

/// Read the cookies of `location` that a host on `domains` could receive,
/// decrypting Chromium values with `keys`. Expired cookies (at `now`, Unix
/// seconds) are dropped.
///
/// # Errors
///
/// `browser_store_locked` when the browser keeps the store from being
/// copied, `browser_store_unreadable` for a store that is not a cookie
/// database, `browser_key_unavailable` when no cookie in scope could be
/// decrypted because the key could not be obtained.
pub fn read_cookies(
    location: &StoreLocation,
    domains: &[String],
    keys: &dyn ChromiumKeys,
    now: i64,
) -> Result<CookieJar, CookieError> {
    let copy = copy_store(&location.cookies)?;
    let connection = rusqlite::Connection::open(copy.path().join("cookies.sqlite"))
        .map_err(|_| unreadable(location))?;
    let (rows, meta_version) = if location.browser.is_chromium() {
        chromium::read_rows(&connection).map_err(|_| unreadable(location))?
    } else {
        (
            firefox::read_rows(&connection).map_err(|_| unreadable(location))?,
            0,
        )
    };
    drop(connection);
    drop(copy);

    let mut summary = CookieSummary {
        stored: rows.len(),
        ..CookieSummary::default()
    };
    let mut decryptor = chromium::Decryptor::new(location, keys);
    let mut cookies = Vec::new();
    let mut key_error = None;
    for row in rows {
        let host = row.host.to_ascii_lowercase();
        let host_only = !host.starts_with('.');
        let domain = host.trim_start_matches('.').to_string();
        if !in_scope(&domain, host_only, domains) {
            continue;
        }
        summary.in_scope += 1;
        if row.expires.is_some_and(|expires| expires <= now) {
            summary.expired += 1;
            continue;
        }
        let value = if row.encrypted.is_empty() {
            row.value
        } else {
            match decryptor.decrypt(&row.host, &row.encrypted, meta_version) {
                Ok(value) => value,
                Err(chromium::Undecryptable::Unsupported) => {
                    summary.unsupported += 1;
                    continue;
                }
                Err(chromium::Undecryptable::Key(error)) => {
                    summary.undecryptable += 1;
                    key_error.get_or_insert(error);
                    continue;
                }
                Err(chromium::Undecryptable::Invalid) => {
                    summary.undecryptable += 1;
                    continue;
                }
            }
        };
        if !header_safe(&value) || !header_safe(&row.name) || row.name.contains('=') {
            summary.undecryptable += 1;
            continue;
        }
        cookies.push(Cookie {
            domain,
            host_only,
            path: row.path,
            name: row.name,
            value,
            secure: row.secure,
            expires: row.expires,
        });
    }
    if cookies.is_empty() {
        if let Some(error) = key_error {
            return Err(error);
        }
    }
    Ok(CookieJar { cookies, summary })
}

fn unreadable(location: &StoreLocation) -> CookieError {
    CookieError::new(
        "browser_store_unreadable",
        format!(
            "{} is not a readable {} cookie store",
            location.cookies.display(),
            location.browser.name()
        ),
    )
}

/// Copy the store and its write-ahead log into a private temporary folder,
/// so the browser's lock does not block the read and the read never
/// changes the browser's files.
fn copy_store(cookies: &Path) -> Result<tempfile::TempDir, CookieError> {
    let directory = tempfile::Builder::new()
        .prefix("vulcan-cookies-")
        .tempdir()
        .map_err(|error| {
            CookieError::new(
                "browser_store_unreadable",
                format!("could not create a temporary folder: {error}"),
            )
        })?;
    let copy = |from: &Path, to: &str| {
        std::fs::copy(from, directory.path().join(to)).map_err(|error| {
            // ERROR_SHARING_VIOLATION and ERROR_LOCK_VIOLATION: the browser
            // holds the file open exclusively (Chromium on Windows).
            if matches!(error.raw_os_error(), Some(32 | 33)) && cfg!(windows) {
                CookieError::new(
                    "browser_store_locked",
                    format!(
                        "{} is locked by the running browser; close it and retry",
                        from.display()
                    ),
                )
            } else {
                CookieError::new(
                    "browser_store_unreadable",
                    format!("could not copy {}: {error}", from.display()),
                )
            }
        })
    };
    copy(cookies, "cookies.sqlite")?;
    let mut wal = cookies.as_os_str().to_owned();
    wal.push("-wal");
    let wal = PathBuf::from(wal);
    if wal.is_file() {
        copy(&wal, "cookies.sqlite-wal")?;
    }
    Ok(directory)
}

#[cfg(test)]
pub(crate) mod tests;
