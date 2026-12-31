//! Tests over synthetic cookie stores built here; no real browser profile
//! is ever read.

use super::chromium::fixtures::{encrypt_cbc, encrypt_gcm};
use super::*;
use std::cell::Cell;
use std::fmt::Write as _;
use std::path::Path;

pub(crate) const NOW: i64 = 1_800_000_000;
const LATER: i64 = NOW + 86_400;

/// Keys that hand out a fixed password and "unprotect" by stripping a
/// `wrapped:` prefix, counting each request.
pub(crate) struct FakeKeys {
    pub(crate) password: Option<Vec<u8>>,
    pub(crate) calls: Cell<usize>,
}

impl FakeKeys {
    pub(crate) fn with(password: Option<&[u8]>) -> Self {
        Self {
            password: password.map(<[u8]>::to_vec),
            calls: Cell::new(0),
        }
    }
}

impl ChromiumKeys for FakeKeys {
    fn safe_storage_password(
        &self,
        _browser: Browser,
        _platform: Platform,
    ) -> Result<Vec<u8>, CookieError> {
        self.calls.set(self.calls.get() + 1);
        self.password
            .clone()
            .ok_or_else(|| CookieError::new("browser_key_unavailable", "no keyring (test)"))
    }

    fn unprotect(&self, data: &[u8]) -> Result<Vec<u8>, CookieError> {
        self.calls.set(self.calls.get() + 1);
        data.strip_prefix(b"wrapped:")
            .map(<[u8]>::to_vec)
            .ok_or_else(|| CookieError::new("browser_key_unavailable", "not wrapped (test)"))
    }
}

/// A Firefox cookie row: host, path, name, value, secure, expiry seconds,
/// origin attributes.
pub(crate) type FirefoxRow<'a> = (&'a str, &'a str, &'a str, &'a str, bool, i64, &'a str);

pub(crate) fn firefox_store(path: &Path, rows: &[FirefoxRow<'_>]) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("dir");
    let connection = rusqlite::Connection::open(path).expect("open");
    connection
        .execute_batch(
            "PRAGMA journal_mode = WAL;
             CREATE TABLE moz_cookies (id INTEGER PRIMARY KEY, originAttributes TEXT NOT NULL DEFAULT '',
               name TEXT, value TEXT, host TEXT, path TEXT, expiry INTEGER, lastAccessed INTEGER,
               creationTime INTEGER, isSecure INTEGER, isHttpOnly INTEGER, sameSite INTEGER);",
        )
        .expect("schema");
    for (index, (host, path, name, value, secure, expiry, origin)) in rows.iter().enumerate() {
        connection
            .execute(
                "INSERT INTO moz_cookies (originAttributes, name, value, host, path, expiry, lastAccessed, creationTime, isSecure, isHttpOnly, sameSite)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, ?7, ?8, 0, 0)",
                rusqlite::params![origin, name, value, host, path, expiry, i64::try_from(index).expect("index"), i64::from(*secure)],
            )
            .expect("insert");
    }
}

/// A Firefox installation under `root` with the named profiles; the
/// `install_default` one is what the installation uses.
pub(crate) fn firefox_install(root: &Path, profiles: &[&str], install_default: Option<&str>) {
    std::fs::create_dir_all(root).expect("root");
    let mut ini = String::new();
    if let Some(default) = install_default {
        let _ = write!(
            ini,
            "[Install308046B0AF4A39CB]\nDefault=Profiles/{default}\n\n"
        );
    }
    for (index, name) in profiles.iter().enumerate() {
        let _ = write!(
            ini,
            "[Profile{index}]\nName={name}\nIsRelative=1\nPath=Profiles/{name}\n\n"
        );
        std::fs::create_dir_all(root.join("Profiles").join(name)).expect("profile");
    }
    std::fs::write(root.join("profiles.ini"), ini).expect("ini");
}

/// A Chromium cookie row: host, path, name, plaintext value column,
/// encrypted value, secure, expiry seconds (0: session), partition key.
pub(crate) type ChromiumRow<'a> = (
    &'a str,
    &'a str,
    &'a str,
    &'a str,
    Vec<u8>,
    bool,
    i64,
    &'a str,
);

pub(crate) fn chromium_store(path: &Path, version: i64, rows: Vec<ChromiumRow<'_>>) {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("dir");
    let connection = rusqlite::Connection::open(path).expect("open");
    connection
        .execute_batch(
            "CREATE TABLE meta(key LONGVARCHAR NOT NULL UNIQUE PRIMARY KEY, value LONGVARCHAR);
             CREATE TABLE cookies(creation_utc INTEGER NOT NULL, host_key TEXT NOT NULL,
               top_frame_site_key TEXT NOT NULL, name TEXT NOT NULL, value TEXT NOT NULL,
               encrypted_value BLOB NOT NULL, path TEXT NOT NULL, expires_utc INTEGER NOT NULL,
               is_secure INTEGER NOT NULL, is_httponly INTEGER NOT NULL,
               last_access_utc INTEGER NOT NULL, has_expires INTEGER NOT NULL);",
        )
        .expect("schema");
    connection
        .execute(
            "INSERT INTO meta (key, value) VALUES ('version', ?1)",
            [version.to_string()],
        )
        .expect("meta");
    for (index, (host, path, name, value, encrypted, secure, expires, partition)) in
        rows.into_iter().enumerate()
    {
        let expires_utc = if expires == 0 {
            0
        } else {
            (expires + 11_644_473_600) * 1_000_000
        };
        connection
            .execute(
                "INSERT INTO cookies VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 0, 0, ?10)",
                rusqlite::params![
                    i64::try_from(index).expect("index"),
                    host,
                    partition,
                    name,
                    value,
                    encrypted,
                    path,
                    expires_utc,
                    i64::from(secure),
                    i64::from(expires != 0)
                ],
            )
            .expect("insert");
    }
}

fn url(text: &str) -> Url {
    Url::parse(text).expect("url")
}

fn domains(list: &[&str]) -> Vec<String> {
    list.iter().map(ToString::to_string).collect()
}

fn linux_dirs(home: &Path) -> BrowserDirs {
    BrowserDirs {
        home: Some(home.to_path_buf()),
        config: Some(home.join(".config")),
        app_data: None,
        local_app_data: None,
    }
}

#[test]
fn firefox_profiles_are_selected_by_install_default_name_or_path() {
    let home = tempfile::tempdir().expect("home");
    let root = home.path().join(".mozilla/firefox");
    firefox_install(&root, &["work", "personal"], Some("personal"));
    std::fs::write(root.join("Profiles/work/cookies.sqlite"), b"").expect("store");
    std::fs::write(root.join("Profiles/personal/cookies.sqlite"), b"").expect("store");
    let dirs = linux_dirs(home.path());

    let located =
        locate_store(Browser::Firefox, None, None, &dirs, Platform::Linux).expect("default");
    assert!(located.profile_dir.ends_with("Profiles/personal"));
    let located =
        locate_store(Browser::Firefox, Some("work"), None, &dirs, Platform::Linux).expect("named");
    assert!(located.cookies.ends_with("Profiles/work/cookies.sqlite"));
    let error = locate_store(
        Browser::Firefox,
        Some("other"),
        None,
        &dirs,
        Platform::Linux,
    )
    .expect_err("unknown profile");
    assert_eq!(error.code, "browser_store_unavailable");
    assert!(
        error.message.contains("work, personal"),
        "{}",
        error.message
    );

    // Without an install default or a Default=1 profile, two profiles are
    // ambiguous.
    firefox_install(&root, &["work", "personal"], None);
    let error =
        locate_store(Browser::Firefox, None, None, &dirs, Platform::Linux).expect_err("ambiguous");
    assert_eq!(error.code, "browser_profile_ambiguous");

    // An explicit profile directory needs no profiles.ini.
    let located = locate_store(
        Browser::Firefox,
        None,
        Some(&root.join("Profiles/work")),
        &BrowserDirs::default(),
        Platform::Linux,
    )
    .expect("path");
    assert!(located.profile_dir.ends_with("Profiles/work"));
}

#[test]
fn unavailable_stores_are_reported_without_reading_anything() {
    let home = tempfile::tempdir().expect("home");
    let dirs = linux_dirs(home.path());
    for browser in [Browser::Firefox, Browser::Chrome, Browser::Brave] {
        let error =
            locate_store(browser, None, None, &dirs, Platform::Linux).expect_err("no browser");
        assert_eq!(error.code, "browser_store_unavailable", "{browser:?}");
    }
    // A profile without a cookie database.
    let profile = home.path().join(".config/chromium/Default");
    std::fs::create_dir_all(&profile).expect("profile");
    let error =
        locate_store(Browser::Chromium, None, None, &dirs, Platform::Linux).expect_err("no store");
    assert_eq!(error.code, "browser_store_unavailable");
    assert!(error.message.contains("no cookie store"));
}

#[test]
fn chromium_profiles_are_selected_by_directory_display_name_or_last_used() {
    let home = tempfile::tempdir().expect("home");
    let root = home.path().join(".config/google-chrome");
    for profile in ["Default", "Profile 1"] {
        chromium_store(&root.join(profile).join("Network/Cookies"), 24, Vec::new());
    }
    std::fs::write(
        root.join("Local State"),
        r#"{"profile":{"last_used":"Profile 1","info_cache":{"Default":{"name":"Personal"},"Profile 1":{"name":"Work"}}}}"#,
    )
    .expect("local state");
    let dirs = linux_dirs(home.path());
    let located = locate_store(Browser::Chrome, None, None, &dirs, Platform::Linux).expect("last");
    assert!(located.profile_dir.ends_with("Profile 1"));
    assert!(located.cookies.ends_with("Profile 1/Network/Cookies"));
    assert!(located.local_state.is_some());
    let located = locate_store(
        Browser::Chrome,
        Some("Personal"),
        None,
        &dirs,
        Platform::Linux,
    )
    .expect("display name");
    assert!(located.profile_dir.ends_with("Default"));
    let located = locate_store(
        Browser::Chrome,
        Some("Default"),
        None,
        &dirs,
        Platform::Linux,
    )
    .expect("directory");
    assert!(located.profile_dir.ends_with("Default"));
    let error = locate_store(Browser::Chrome, Some("../x"), None, &dirs, Platform::Linux)
        .expect_err("traversal");
    assert_eq!(error.code, "browser_store_unavailable");
}

#[test]
fn macos_and_windows_layouts_are_found_under_their_folders() {
    let home = tempfile::tempdir().expect("home");
    let mac = home.path().join("Library/Application Support");
    chromium_store(
        &mac.join("BraveSoftware/Brave-Browser/Default/Cookies"),
        20,
        Vec::new(),
    );
    firefox_install(&mac.join("Firefox"), &["main"], Some("main"));
    std::fs::write(mac.join("Firefox/Profiles/main/cookies.sqlite"), b"").expect("store");
    let dirs = linux_dirs(home.path());
    let brave = locate_store(Browser::Brave, None, None, &dirs, Platform::MacOs).expect("brave");
    assert!(brave.cookies.ends_with("Default/Cookies"));
    locate_store(Browser::Firefox, None, None, &dirs, Platform::MacOs).expect("firefox");

    let windows = BrowserDirs {
        local_app_data: Some(home.path().join("Local")),
        app_data: Some(home.path().join("Roaming")),
        ..BrowserDirs::default()
    };
    chromium_store(
        &home
            .path()
            .join("Local/Microsoft/Edge/User Data/Default/Network/Cookies"),
        24,
        Vec::new(),
    );
    let edge = locate_store(Browser::Edge, None, None, &windows, Platform::Windows).expect("edge");
    assert!(edge.profile_dir.ends_with("User Data/Default"));
    firefox_install(
        &home.path().join("Roaming/Mozilla/Firefox"),
        &["w"],
        Some("w"),
    );
    std::fs::write(
        home.path()
            .join("Roaming/Mozilla/Firefox/Profiles/w/cookies.sqlite"),
        b"",
    )
    .expect("store");
    locate_store(Browser::Firefox, None, None, &windows, Platform::Windows).expect("firefox");
}

fn firefox_location(dir: &Path) -> StoreLocation {
    locate_store(
        Browser::Firefox,
        None,
        Some(dir),
        &BrowserDirs::default(),
        Platform::Linux,
    )
    .expect("locate")
}

#[test]
fn firefox_cookies_are_filtered_like_a_browser() {
    let dir = tempfile::tempdir().expect("dir");
    firefox_store(
        &dir.path().join("cookies.sqlite"),
        &[
            // A domain cookie for the whole site.
            (".example.com", "/", "session", "s1", true, LATER, ""),
            // Host-only: only img.example.com itself.
            ("img.example.com", "/", "host", "h1", false, LATER, ""),
            // Path-scoped.
            (".example.com", "/private", "deep", "d1", false, LATER, ""),
            // Expired.
            (".example.com", "/", "old", "o1", false, NOW - 10, ""),
            // Expiry in milliseconds (Firefox 128+).
            (".example.com", "/", "ms", "m1", false, LATER * 1000, ""),
            // A container tab: never used.
            (
                ".example.com",
                "/",
                "container",
                "c1",
                false,
                LATER,
                "^userContextId=1",
            ),
            // Out of the profile's domains: never read into the jar.
            (".other.test", "/", "other", "x1", false, LATER, ""),
        ],
    );
    let jar = read_cookies(
        &firefox_location(dir.path()),
        &domains(&["example.com"]),
        &FakeKeys::with(None),
        NOW,
    )
    .expect("read");
    assert_eq!(jar.summary.stored, 6, "the container cookie is not read");
    assert_eq!(jar.summary.in_scope, 5);
    assert_eq!(jar.summary.expired, 1);
    assert_eq!(jar.len(), 4);

    assert_eq!(
        jar.header_for(&url("https://img.example.com/a.png"), NOW)
            .as_deref(),
        Some("session=s1; host=h1; ms=m1")
    );
    // Longest path first.
    assert_eq!(
        jar.header_for(&url("https://example.com/private/a.png"), NOW)
            .as_deref(),
        Some("deep=d1; session=s1; ms=m1")
    );
    // `/privateer` is not under `/private`.
    assert_eq!(
        jar.header_for(&url("https://example.com/privateer"), NOW)
            .as_deref(),
        Some("session=s1; ms=m1")
    );
    // The host-only cookie stays off subdomains; the secure one off HTTP.
    assert_eq!(
        jar.header_for(&url("http://cdn.img.example.com/a.png"), NOW)
            .as_deref(),
        Some("ms=m1")
    );
    // Expiry is checked at request time too.
    assert_eq!(
        jar.header_for(&url("http://example.com/a.png"), LATER + 1),
        None
    );
    assert_eq!(jar.header_for(&url("https://other.test/a.png"), NOW), None);
    assert_eq!(jar.header_for(&url("https://badexample.com/"), NOW), None);
}

#[test]
fn profile_domains_bound_what_is_read() {
    let dir = tempfile::tempdir().expect("dir");
    firefox_store(
        &dir.path().join("cookies.sqlite"),
        &[
            (".example.com", "/", "parent", "p", false, LATER, ""),
            ("example.com", "/", "apex", "a", false, LATER, ""),
            ("img.example.com", "/", "img", "i", false, LATER, ""),
            ("www.example.com", "/", "www", "w", false, LATER, ""),
        ],
    );
    // A profile for img.example.com receives the parent domain's cookie
    // and its own, not the apex's host-only cookie or a sibling's.
    let jar = read_cookies(
        &firefox_location(dir.path()),
        &domains(&["img.example.com"]),
        &FakeKeys::with(None),
        NOW,
    )
    .expect("read");
    assert_eq!(jar.len(), 2);
    assert_eq!(
        jar.header_for(&url("https://img.example.com/"), NOW)
            .as_deref(),
        Some("parent=p; img=i")
    );
}

#[test]
fn a_locked_store_is_copied_before_reading() {
    let dir = tempfile::tempdir().expect("dir");
    let store = dir.path().join("cookies.sqlite");
    firefox_store(&store, &[(".example.com", "/", "a", "1", false, LATER, "")]);
    // A running browser holds a write transaction open.
    let browser = rusqlite::Connection::open(&store).expect("open");
    browser
        .execute_batch("PRAGMA locking_mode = EXCLUSIVE; BEGIN EXCLUSIVE; INSERT INTO moz_cookies (name, value, host, path, expiry, isSecure) VALUES ('b', '2', '.example.com', '/', 1900000000, 0);")
        .expect("lock");
    let jar = read_cookies(
        &firefox_location(dir.path()),
        &domains(&["example.com"]),
        &FakeKeys::with(None),
        NOW,
    )
    .expect("read despite the lock");
    assert_eq!(
        jar.header_for(&url("https://example.com/"), NOW).as_deref(),
        Some("a=1")
    );
    browser.execute_batch("ROLLBACK").expect("rollback");
    drop(browser);
    // The browser's files are untouched by the read.
    assert!(!dir.path().join("cookies.sqlite-journal").exists());
}

#[test]
fn a_store_that_is_not_a_cookie_database_is_unreadable() {
    let dir = tempfile::tempdir().expect("dir");
    std::fs::write(dir.path().join("cookies.sqlite"), b"not a database at all").expect("write");
    let error = read_cookies(
        &firefox_location(dir.path()),
        &domains(&["example.com"]),
        &FakeKeys::with(None),
        NOW,
    )
    .expect_err("unreadable");
    assert_eq!(error.code, "browser_store_unreadable");
}

fn chromium_location(profile: &Path, browser: Browser, platform: Platform) -> StoreLocation {
    let mut location = locate_store(
        browser,
        None,
        Some(profile),
        &BrowserDirs::default(),
        platform,
    )
    .expect("locate");
    location.platform = platform;
    location
}

#[test]
fn linux_chromium_values_decrypt_with_peanuts_and_the_keyring() {
    let root = tempfile::tempdir().expect("root");
    let profile = root.path().join("Default");
    let host = ".example.com";
    chromium_store(
        &profile.join("Network/Cookies"),
        24,
        vec![
            (
                "example.com",
                "/",
                "basic",
                "",
                encrypt_cbc(b"v10", b"peanuts", 1, "example.com", "b1", 24),
                true,
                LATER,
                "",
            ),
            (
                host,
                "/",
                "keyring",
                "",
                encrypt_cbc(b"v11", b"hunter2", 1, host, "k1", 24),
                true,
                0,
                "",
            ),
            (host, "/", "plain", "p1", Vec::new(), true, LATER, ""),
            // A partitioned (CHIPS) cookie is never sent outside its
            // top-level site.
            (
                host,
                "/",
                "partitioned",
                "",
                encrypt_cbc(b"v10", b"peanuts", 1, host, "x", 24),
                true,
                LATER,
                "https://other.test",
            ),
            // The hash prefix of another host: tampered or misfiled.
            (
                host,
                "/",
                "misfiled",
                "",
                encrypt_cbc(b"v10", b"peanuts", 1, "evil.test", "m", 24),
                true,
                LATER,
                "",
            ),
        ],
    );
    let keys = FakeKeys::with(Some(b"hunter2"));
    let jar = read_cookies(
        &chromium_location(&profile, Browser::Chrome, Platform::Linux),
        &domains(&["example.com"]),
        &keys,
        NOW,
    )
    .expect("read");
    assert_eq!(keys.calls.get(), 1, "the keyring is asked once");
    assert_eq!(jar.summary.undecryptable, 1);
    assert_eq!(
        jar.header_for(&url("https://example.com/a.png"), NOW)
            .as_deref(),
        Some("basic=b1; keyring=k1; plain=p1")
    );
}

#[test]
fn linux_v11_values_fall_back_to_the_empty_password() {
    let root = tempfile::tempdir().expect("root");
    let profile = root.path().join("Default");
    chromium_store(
        &profile.join("Cookies"),
        18,
        vec![(
            ".example.com",
            "/",
            "a",
            "",
            encrypt_cbc(b"v11", b"", 1, ".example.com", "1", 18),
            false,
            LATER,
            "",
        )],
    );
    let jar = read_cookies(
        &chromium_location(&profile, Browser::Chromium, Platform::Linux),
        &domains(&["example.com"]),
        &FakeKeys::with(None),
        NOW,
    )
    .expect("read");
    assert_eq!(
        jar.header_for(&url("https://example.com/"), NOW).as_deref(),
        Some("a=1")
    );
}

#[test]
fn an_unavailable_keyring_is_an_error_when_nothing_decrypts() {
    let root = tempfile::tempdir().expect("root");
    let profile = root.path().join("Default");
    chromium_store(
        &profile.join("Cookies"),
        24,
        vec![(
            ".example.com",
            "/",
            "a",
            "",
            encrypt_cbc(b"v11", b"hunter2", 1, ".example.com", "1", 24),
            false,
            LATER,
            "",
        )],
    );
    let error = read_cookies(
        &chromium_location(&profile, Browser::Chrome, Platform::Linux),
        &domains(&["example.com"]),
        &FakeKeys::with(None),
        NOW,
    )
    .expect_err("no key");
    assert_eq!(error.code, "browser_key_unavailable");
}

#[test]
fn keys_are_not_requested_when_no_cookie_in_scope_needs_them() {
    let root = tempfile::tempdir().expect("root");
    let profile = root.path().join("Default");
    chromium_store(
        &profile.join("Cookies"),
        24,
        vec![(
            ".other.test",
            "/",
            "a",
            "",
            encrypt_cbc(b"v11", b"hunter2", 1, ".other.test", "1", 24),
            false,
            LATER,
            "",
        )],
    );
    let keys = FakeKeys::with(Some(b"hunter2"));
    let jar = read_cookies(
        &chromium_location(&profile, Browser::Chrome, Platform::Linux),
        &domains(&["example.com"]),
        &keys,
        NOW,
    )
    .expect("read");
    assert!(jar.is_empty());
    assert_eq!(keys.calls.get(), 0);
}

#[test]
fn macos_chromium_values_use_the_keychain_password() {
    let root = tempfile::tempdir().expect("root");
    let profile = root.path().join("Default");
    chromium_store(
        &profile.join("Cookies"),
        24,
        vec![(
            ".example.com",
            "/",
            "a",
            "",
            encrypt_cbc(b"v10", b"keychain-pw", 1003, ".example.com", "mac", 24),
            true,
            LATER,
            "",
        )],
    );
    let keys = FakeKeys::with(Some(b"keychain-pw"));
    let jar = read_cookies(
        &chromium_location(&profile, Browser::Edge, Platform::MacOs),
        &domains(&["example.com"]),
        &keys,
        NOW,
    )
    .expect("read");
    assert_eq!(
        jar.header_for(&url("https://example.com/"), NOW).as_deref(),
        Some("a=mac")
    );
    // The wrong password decrypts nothing and says so.
    let error = read_cookies(
        &chromium_location(&profile, Browser::Edge, Platform::MacOs),
        &domains(&["example.com"]),
        &FakeKeys::with(None),
        NOW,
    )
    .expect_err("no keychain");
    assert_eq!(error.code, "browser_key_unavailable");
}

#[test]
fn windows_chromium_values_use_the_local_state_key_and_skip_app_bound_ones() {
    use base64::Engine as _;
    let root = tempfile::tempdir().expect("root");
    let profile = root.path().join("Default");
    let key = [7u8; 32];
    let mut wrapped = b"DPAPI".to_vec();
    wrapped.extend_from_slice(b"wrapped:");
    wrapped.extend_from_slice(&key);
    std::fs::create_dir_all(&profile).expect("profile");
    std::fs::write(
        root.path().join("Local State"),
        format!(
            r#"{{"os_crypt":{{"encrypted_key":"{}"}}}}"#,
            base64::engine::general_purpose::STANDARD.encode(&wrapped)
        ),
    )
    .expect("local state");
    let mut bound = b"v20".to_vec();
    bound.extend_from_slice(&[0u8; 40]);
    chromium_store(
        &profile.join("Network/Cookies"),
        24,
        vec![
            (
                ".example.com",
                "/",
                "a",
                "",
                encrypt_gcm(&key, &[1; 12], ".example.com", "win"),
                true,
                LATER,
                "",
            ),
            (".example.com", "/", "bound", "", bound, true, LATER, ""),
        ],
    );
    let keys = FakeKeys::with(None);
    let jar = read_cookies(
        &chromium_location(&profile, Browser::Chrome, Platform::Windows),
        &domains(&["example.com"]),
        &keys,
        NOW,
    )
    .expect("read");
    assert_eq!(keys.calls.get(), 1);
    assert_eq!(jar.summary.unsupported, 1);
    assert_eq!(
        jar.header_for(&url("https://example.com/"), NOW).as_deref(),
        Some("a=win")
    );
}

#[cfg(windows)]
#[test]
fn windows_dpapi_unprotects_a_real_local_state_key() {
    use base64::Engine as _;
    let root = tempfile::tempdir().expect("root");
    let profile = root.path().join("Default");
    let key = [9u8; 32];
    let mut wrapped = b"DPAPI".to_vec();
    wrapped.extend(vulcan_winacl::protect_user_data(&key).expect("protect"));
    std::fs::create_dir_all(&profile).expect("profile");
    std::fs::write(
        root.path().join("Local State"),
        format!(
            r#"{{"os_crypt":{{"encrypted_key":"{}"}}}}"#,
            base64::engine::general_purpose::STANDARD.encode(&wrapped)
        ),
    )
    .expect("local state");
    let value = encrypt_gcm(&key, &[2; 12], ".example.com", "dpapi");
    chromium_store(
        &profile.join("Network/Cookies"),
        24,
        vec![(".example.com", "/", "a", "", value, true, LATER, "")],
    );
    let jar = read_cookies(
        &chromium_location(&profile, Browser::Chrome, Platform::Windows),
        &domains(&["example.com"]),
        &SystemKeys::default(),
        NOW,
    )
    .expect("read");
    assert_eq!(
        jar.header_for(&url("https://example.com/"), NOW).as_deref(),
        Some("a=dpapi")
    );
}

#[test]
fn values_never_appear_in_debug_output_or_errors() {
    let dir = tempfile::tempdir().expect("dir");
    firefox_store(
        &dir.path().join("cookies.sqlite"),
        &[(".example.com", "/", "sid", "TOPSECRET", true, LATER, "")],
    );
    let jar = read_cookies(
        &firefox_location(dir.path()),
        &domains(&["example.com"]),
        &FakeKeys::with(None),
        NOW,
    )
    .expect("read");
    let shown = format!("{jar:?} {:?}", jar.summary);
    assert!(
        !shown.contains("TOPSECRET") && !shown.contains("sid"),
        "{shown}"
    );
}

#[test]
fn browser_names_parse_case_insensitively() {
    assert_eq!(Browser::parse("Firefox"), Some(Browser::Firefox));
    assert_eq!(Browser::parse("BRAVE"), Some(Browser::Brave));
    assert_eq!(Browser::parse("safari"), None);
    for name in vulcan_core::assets::SUPPORTED_BROWSERS {
        assert_eq!(Browser::parse(name).map(Browser::name), Some(name));
    }
}
