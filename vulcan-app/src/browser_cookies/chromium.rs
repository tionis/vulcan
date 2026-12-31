//! Chromium-family browsers (Chrome, Chromium, Brave, Edge): profiles under
//! a user data directory, cookies in `Network/Cookies` with values
//! encrypted by a platform key.
//!
//! - Linux: `v10` values use AES-128-CBC with a key derived from the fixed
//!   password `peanuts`; `v11` values use the password Chromium keeps in the
//!   Secret Service or `KWallet`.
//! - macOS: `v10` values use AES-128-CBC with a key derived from the
//!   password in the login Keychain.
//! - Windows: `v10` values use AES-256-GCM with a key that `Local State`
//!   holds encrypted with DPAPI. App-bound `v20` values (Chrome 127 and
//!   later) need a browser service to decrypt and are not supported.
//!
//! Stores of version 24 and later prefix each plaintext with the SHA-256 of
//! the cookie's host, which also confirms the key was right.

use super::{
    keys::ChromiumKeys, Browser, BrowserDirs, CookieError, Platform, RawCookie, StoreLocation,
};
use sha2::Digest as _;
use std::path::PathBuf;

/// Microseconds between 1601-01-01 (Chromium's epoch) and 1970-01-01.
const WINDOWS_EPOCH_OFFSET_SECONDS: i64 = 11_644_473_600;

/// The user data directory of `browser` on `platform`.
fn user_data_dir(browser: Browser, dirs: &BrowserDirs, platform: Platform) -> Option<PathBuf> {
    match platform {
        Platform::Linux => {
            let folder = match browser {
                Browser::Chrome => "google-chrome",
                Browser::Chromium => "chromium",
                Browser::Brave => "BraveSoftware/Brave-Browser",
                Browser::Edge => "microsoft-edge",
                Browser::Firefox => return None,
            };
            dirs.config.as_ref().map(|config| config.join(folder))
        }
        Platform::MacOs => {
            let folder = match browser {
                Browser::Chrome => "Google/Chrome",
                Browser::Chromium => "Chromium",
                Browser::Brave => "BraveSoftware/Brave-Browser",
                Browser::Edge => "Microsoft Edge",
                Browser::Firefox => return None,
            };
            dirs.home
                .as_ref()
                .map(|home| home.join("Library/Application Support").join(folder))
        }
        Platform::Windows => {
            let folder: &[&str] = match browser {
                Browser::Chrome => &["Google", "Chrome", "User Data"],
                Browser::Chromium => &["Chromium", "User Data"],
                Browser::Brave => &["BraveSoftware", "Brave-Browser", "User Data"],
                Browser::Edge => &["Microsoft", "Edge", "User Data"],
                Browser::Firefox => return None,
            };
            dirs.local_app_data.as_ref().map(|base| {
                folder
                    .iter()
                    .fold(base.clone(), |path, part| path.join(part))
            })
        }
    }
}

/// The named profile's directory (its directory name, such as `Profile 1`,
/// or the name the browser shows), or the last used one, else `Default`.
pub(super) fn profile_dir(
    browser: Browser,
    profile: Option<&str>,
    dirs: &BrowserDirs,
    platform: Platform,
) -> Result<PathBuf, CookieError> {
    let Some(root) = user_data_dir(browser, dirs, platform).filter(|root| root.is_dir()) else {
        return Err(CookieError::new(
            "browser_store_unavailable",
            format!(
                "no {} user data directory was found; name the profile directory with `path`",
                browser.name()
            ),
        ));
    };
    let local_state = std::fs::read_to_string(root.join("Local State"))
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok());
    let profile_section = local_state.as_ref().and_then(|state| state.get("profile"));
    let Some(wanted) = profile else {
        let last_used = profile_section
            .and_then(|section| section.get("last_used"))
            .and_then(serde_json::Value::as_str)
            .filter(|name| root.join(name).is_dir())
            .unwrap_or("Default");
        return Ok(root.join(last_used));
    };
    if root.join(wanted).is_dir() && !wanted.contains(['/', '\\']) && wanted != ".." {
        return Ok(root.join(wanted));
    }
    let info = profile_section
        .and_then(|section| section.get("info_cache"))
        .and_then(serde_json::Value::as_object);
    if let Some(info) = info {
        for (directory, entry) in info {
            if entry.get("name").and_then(serde_json::Value::as_str) == Some(wanted)
                && !directory.contains(['/', '\\'])
            {
                return Ok(root.join(directory));
            }
        }
    }
    let known = info
        .map(|info| {
            info.iter()
                .map(|(directory, entry)| {
                    let name = entry
                        .get("name")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or_default();
                    format!("{directory} ({name})")
                })
                .collect::<Vec<_>>()
                .join(", ")
        })
        .filter(|known| !known.is_empty())
        .unwrap_or_else(|| "(none listed)".to_string());
    Err(CookieError::new(
        "browser_store_unavailable",
        format!(
            "{} has no profile `{wanted}`; profiles: {known}",
            browser.name()
        ),
    ))
}

/// The column names of `table`.
pub(super) fn columns(
    connection: &rusqlite::Connection,
    table: &str,
) -> rusqlite::Result<Vec<String>> {
    let mut statement = connection.prepare(&format!("PRAGMA table_info({table})"))?;
    let names = statement
        .query_map([], |row| row.get::<_, String>(1))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if names.is_empty() {
        return Err(rusqlite::Error::QueryReturnedNoRows);
    }
    Ok(names)
}

/// Every unpartitioned cookie, oldest first, and the store's version.
pub(super) fn read_rows(
    connection: &rusqlite::Connection,
) -> rusqlite::Result<(Vec<RawCookie>, i64)> {
    let columns = columns(connection, "cookies")?;
    let has = |name: &str| columns.iter().any(|column| column == name);
    let version = connection
        .query_row("SELECT value FROM meta WHERE key = 'version'", [], |row| {
            row.get::<_, String>(0)
        })
        .ok()
        .and_then(|value| value.parse::<i64>().ok())
        .unwrap_or(0);
    let secure = if has("is_secure") {
        "is_secure"
    } else {
        "secure"
    };
    let has_expires = if has("has_expires") {
        "has_expires"
    } else {
        "1"
    };
    let filter = if has("top_frame_site_key") {
        "WHERE top_frame_site_key = ''"
    } else {
        ""
    };
    let order = if has("creation_utc") {
        "ORDER BY creation_utc"
    } else {
        "ORDER BY rowid"
    };
    let mut statement = connection.prepare(&format!(
        "SELECT host_key, path, name, value, encrypted_value, {secure}, expires_utc, {has_expires} FROM cookies {filter} {order}"
    ))?;
    let rows = statement.query_map([], |row| {
        let expires_utc: i64 = row.get(6)?;
        let has_expires: i64 = row.get(7)?;
        Ok(RawCookie {
            host: row.get(0)?,
            path: row.get(1)?,
            name: row.get(2)?,
            value: row.get(3)?,
            encrypted: row.get::<_, Option<Vec<u8>>>(4)?.unwrap_or_default(),
            secure: row.get::<_, i64>(5)? != 0,
            expires: (has_expires != 0 && expires_utc > 0)
                .then(|| expires_utc / 1_000_000 - WINDOWS_EPOCH_OFFSET_SECONDS),
        })
    })?;
    Ok((rows.collect::<rusqlite::Result<Vec<_>>>()?, version))
}

/// Why a value was not decrypted.
pub(super) enum Undecryptable {
    /// An encryption Vulcan does not support (Windows app-bound `v20`).
    Unsupported,
    /// The key could not be obtained.
    Key(CookieError),
    /// No available key decrypts it.
    Invalid,
}

/// Decrypts values of one store, obtaining each key at most once and only
/// when a value needs it.
pub(super) struct Decryptor<'a> {
    location: &'a StoreLocation,
    keys: &'a dyn ChromiumKeys,
    /// Keys for `v10` (Linux: `peanuts`; macOS: the Keychain password).
    v10: Option<Result<Vec<[u8; 16]>, CookieError>>,
    /// Keys for `v11` on Linux: the keyring password, then the empty one.
    v11: Option<Result<Vec<[u8; 16]>, CookieError>>,
    /// The Windows AES-256 key.
    gcm: Option<Result<[u8; 32], CookieError>>,
}

impl<'a> Decryptor<'a> {
    pub(super) fn new(location: &'a StoreLocation, keys: &'a dyn ChromiumKeys) -> Self {
        Self {
            location,
            keys,
            v10: None,
            v11: None,
            gcm: None,
        }
    }

    pub(super) fn decrypt(
        &mut self,
        host: &str,
        encrypted: &[u8],
        version: i64,
    ) -> Result<String, Undecryptable> {
        let (prefix, body) = encrypted.split_at(encrypted.len().min(3));
        let plain = match (self.location.platform, prefix) {
            (Platform::Windows, b"v10") => {
                let key = self
                    .gcm
                    .get_or_insert_with(|| windows_key(self.location, self.keys))
                    .clone()
                    .map_err(Undecryptable::Key)?;
                decrypt_gcm(&key, body).ok_or(Undecryptable::Invalid)?
            }
            // App-bound (`v20`) values fall to the last arm: unsupported.
            (Platform::Linux | Platform::MacOs, b"v10") => {
                let (platform, browser, keys) =
                    (self.location.platform, self.location.browser, self.keys);
                let candidates = self
                    .v10
                    .get_or_insert_with(|| match platform {
                        Platform::MacOs => keys
                            .safe_storage_password(browser, platform)
                            .map(|password| vec![derive_cbc_key(&password, 1003)]),
                        _ => Ok(vec![derive_cbc_key(b"peanuts", 1)]),
                    })
                    .clone()
                    .map_err(Undecryptable::Key)?;
                decrypt_cbc_any(&candidates, body, host, version).ok_or(Undecryptable::Invalid)?
            }
            (Platform::Linux, b"v11") => {
                let (platform, browser, keys) =
                    (self.location.platform, self.location.browser, self.keys);
                let candidates = self
                    .v11
                    .get_or_insert_with(|| {
                        let mut candidates = Vec::new();
                        let keyring = keys.safe_storage_password(browser, platform);
                        if let Ok(password) = &keyring {
                            candidates.push(derive_cbc_key(password, 1));
                        }
                        // Chromium encrypts with an empty password when the
                        // keyring was unavailable at the time.
                        candidates.push(derive_cbc_key(b"", 1));
                        match keyring {
                            Err(error) if candidates.len() == 1 => {
                                // Keep the error to report should the
                                // empty password fail too.
                                Err(error)
                            }
                            _ => Ok(candidates),
                        }
                    })
                    .clone();
                match candidates {
                    Ok(candidates) => decrypt_cbc_any(&candidates, body, host, version)
                        .ok_or(Undecryptable::Invalid)?,
                    Err(error) => decrypt_cbc_any(&[derive_cbc_key(b"", 1)], body, host, version)
                        .ok_or(Undecryptable::Key(error))?,
                }
            }
            _ => return Err(Undecryptable::Unsupported),
        };
        let plain = strip_host_hash(plain, host, version).ok_or(Undecryptable::Invalid)?;
        String::from_utf8(plain).map_err(|_| Undecryptable::Invalid)
    }
}

/// PBKDF2-HMAC-SHA1 with Chromium's salt.
pub(super) fn derive_cbc_key(password: &[u8], iterations: u32) -> [u8; 16] {
    pbkdf2::pbkdf2_hmac_array::<sha1::Sha1, 16>(password, b"saltysalt", iterations)
}

const CBC_IV: [u8; 16] = [b' '; 16];

fn decrypt_cbc(key: &[u8; 16], body: &[u8]) -> Option<Vec<u8>> {
    use aes::cipher::{block_padding::Pkcs7, BlockModeDecrypt, KeyIvInit};
    if body.is_empty() || !body.len().is_multiple_of(16) {
        return None;
    }
    cbc::Decryptor::<aes::Aes128>::new(key.into(), &CBC_IV.into())
        .decrypt_padded_vec::<Pkcs7>(body)
        .ok()
}

/// The first candidate key that decrypts `body` to a plausible value: its
/// host hash matches (version 24 and later) or it is UTF-8 (earlier).
fn decrypt_cbc_any(
    candidates: &[[u8; 16]],
    body: &[u8],
    host: &str,
    version: i64,
) -> Option<Vec<u8>> {
    candidates.iter().find_map(|key| {
        let plain = decrypt_cbc(key, body)?;
        let checked = strip_host_hash(plain.clone(), host, version)?;
        std::str::from_utf8(&checked).ok()?;
        Some(plain)
    })
}

fn decrypt_gcm(key: &[u8; 32], body: &[u8]) -> Option<Vec<u8>> {
    use aes_gcm::aead::{Aead, KeyInit};
    if body.len() < 12 + 16 {
        return None;
    }
    let (nonce, ciphertext) = body.split_at(12);
    let cipher = aes_gcm::Aes256Gcm::new_from_slice(key).ok()?;
    let nonce = aes_gcm::Nonce::try_from(nonce).ok()?;
    cipher.decrypt(&nonce, ciphertext).ok()
}

fn strip_host_hash(plain: Vec<u8>, host: &str, version: i64) -> Option<Vec<u8>> {
    if version < 24 {
        return Some(plain);
    }
    let hash = sha2::Sha256::digest(host.as_bytes());
    (plain.len() >= 32 && plain[..32] == hash[..]).then(|| plain[32..].to_vec())
}

/// The AES-256 key `Local State` holds, unprotected with DPAPI.
fn windows_key(location: &StoreLocation, keys: &dyn ChromiumKeys) -> Result<[u8; 32], CookieError> {
    use base64::Engine as _;
    let unavailable = |message: String| CookieError::new("browser_key_unavailable", message);
    let path = location.local_state.as_ref().ok_or_else(|| {
        unavailable(format!(
            "{} has no Local State next to the profile, which holds the cookie key",
            location.browser.name()
        ))
    })?;
    let state = std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .ok_or_else(|| unavailable(format!("{} is not readable JSON", path.display())))?;
    let encoded = state
        .pointer("/os_crypt/encrypted_key")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| unavailable(format!("{} holds no cookie key", path.display())))?;
    let wrapped = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .ok()
        .and_then(|bytes| bytes.strip_prefix(b"DPAPI").map(<[u8]>::to_vec))
        .ok_or_else(|| unavailable(format!("{} holds an unknown key format", path.display())))?;
    let key = keys.unprotect(&wrapped)?;
    <[u8; 32]>::try_from(key.as_slice())
        .map_err(|_| unavailable("the unprotected cookie key is not 32 bytes".to_string()))
}

#[cfg(test)]
pub(crate) mod fixtures {
    //! Encryption the way Chromium does it, for synthetic test stores.
    use super::*;
    use aes::cipher::{block_padding::Pkcs7, BlockModeEncrypt, KeyIvInit};

    pub(crate) fn encrypt_cbc(
        prefix: &[u8],
        password: &[u8],
        iterations: u32,
        host: &str,
        value: &str,
        version: i64,
    ) -> Vec<u8> {
        let key = derive_cbc_key(password, iterations);
        let mut plain = Vec::new();
        if version >= 24 {
            plain.extend_from_slice(&sha2::Sha256::digest(host.as_bytes()));
        }
        plain.extend_from_slice(value.as_bytes());
        let mut out = prefix.to_vec();
        out.extend(
            cbc::Encryptor::<aes::Aes128>::new((&key).into(), &CBC_IV.into())
                .encrypt_padded_vec::<Pkcs7>(&plain),
        );
        out
    }

    /// A Windows `v10` value of `host` (store version 24 and later).
    pub(crate) fn encrypt_gcm(
        key: &[u8; 32],
        nonce: &[u8; 12],
        host: &str,
        value: &str,
    ) -> Vec<u8> {
        use aes_gcm::aead::{Aead, KeyInit};
        let cipher = aes_gcm::Aes256Gcm::new_from_slice(key).expect("key");
        let nonce_value = aes_gcm::Nonce::try_from(&nonce[..]).expect("nonce");
        let mut plain = sha2::Sha256::digest(host.as_bytes()).to_vec();
        plain.extend_from_slice(value.as_bytes());
        let mut out = b"v10".to_vec();
        out.extend_from_slice(nonce);
        out.extend(
            cipher
                .encrypt(&nonce_value, plain.as_slice())
                .expect("encrypt"),
        );
        out
    }
}
