//! Firefox: profiles listed in `profiles.ini`, cookies in plain text in
//! `cookies.sqlite`.

use super::{BrowserDirs, CookieError, Platform, RawCookie};
use std::path::{Path, PathBuf};

/// The folders that may hold `profiles.ini`, most common first.
fn roots(dirs: &BrowserDirs, platform: Platform) -> Vec<PathBuf> {
    match platform {
        Platform::Linux => {
            let mut roots = Vec::new();
            if let Some(home) = &dirs.home {
                roots.push(home.join(".mozilla/firefox"));
            }
            if let Some(config) = &dirs.config {
                roots.push(config.join("mozilla/firefox"));
            }
            if let Some(home) = &dirs.home {
                roots.push(home.join("snap/firefox/common/.mozilla/firefox"));
                roots.push(home.join(".var/app/org.mozilla.firefox/.mozilla/firefox"));
            }
            roots
        }
        Platform::MacOs => dirs
            .home
            .iter()
            .map(|home| home.join("Library/Application Support/Firefox"))
            .collect(),
        Platform::Windows => dirs
            .app_data
            .iter()
            .map(|app_data| app_data.join("Mozilla").join("Firefox"))
            .collect(),
    }
}

#[derive(Debug, Default)]
struct ProfileEntry {
    name: String,
    path: String,
    relative: bool,
    default: bool,
}

/// The sections of `profiles.ini`: profiles, and the default profile path
/// of each installation.
fn parse_profiles_ini(text: &str) -> (Vec<ProfileEntry>, Vec<String>) {
    let mut profiles = Vec::new();
    let mut install_defaults = Vec::new();
    let mut section = String::new();
    let mut current: Option<ProfileEntry> = None;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            profiles.extend(current.take());
            section = name.to_string();
            if section.starts_with("Profile") {
                current = Some(ProfileEntry {
                    relative: true,
                    ..ProfileEntry::default()
                });
            }
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let (key, value) = (key.trim(), value.trim());
        if let Some(entry) = current.as_mut() {
            match key {
                "Name" => entry.name = value.to_string(),
                "Path" => entry.path = value.to_string(),
                "IsRelative" => entry.relative = value != "0",
                "Default" => entry.default = value == "1",
                _ => {}
            }
        } else if section.starts_with("Install") && key == "Default" {
            install_defaults.push(value.to_string());
        }
    }
    profiles.extend(current);
    (profiles, install_defaults)
}

fn entry_dir(root: &Path, entry: &ProfileEntry) -> PathBuf {
    if entry.relative {
        root.join(&entry.path)
    } else {
        PathBuf::from(&entry.path)
    }
}

/// The directory of the named profile (its name or directory name), or of
/// the default profile.
pub(super) fn profile_dir(
    profile: Option<&str>,
    dirs: &BrowserDirs,
    platform: Platform,
) -> Result<PathBuf, CookieError> {
    let Some((root, text)) = roots(dirs, platform).into_iter().find_map(|root| {
        std::fs::read_to_string(root.join("profiles.ini"))
            .ok()
            .map(|text| (root, text))
    }) else {
        return Err(CookieError::new(
            "browser_store_unavailable",
            "no Firefox profiles were found (no profiles.ini); name the profile directory with `path`",
        ));
    };
    let (profiles, install_defaults) = parse_profiles_ini(&text);
    if let Some(wanted) = profile {
        return profiles
            .iter()
            .find(|entry| {
                entry.name == wanted
                    || entry.path == wanted
                    || Path::new(&entry.path)
                        .file_name()
                        .is_some_and(|name| name == wanted)
            })
            .map(|entry| entry_dir(&root, entry))
            .ok_or_else(|| {
                CookieError::new(
                    "browser_store_unavailable",
                    format!(
                        "Firefox has no profile `{wanted}`; profiles: {}",
                        names(&profiles)
                    ),
                )
            });
    }
    if let Some(path) = install_defaults.first() {
        let candidate = profiles
            .iter()
            .find(|entry| &entry.path == path)
            .map_or_else(|| root.join(path), |entry| entry_dir(&root, entry));
        return Ok(candidate);
    }
    let defaults = profiles
        .iter()
        .filter(|entry| entry.default)
        .collect::<Vec<_>>();
    match (defaults.as_slice(), profiles.as_slice()) {
        ([entry], _) => Ok(entry_dir(&root, entry)),
        ([], [entry]) => Ok(entry_dir(&root, entry)),
        _ => Err(CookieError::new(
            "browser_profile_ambiguous",
            format!(
                "Firefox has no default profile; name one of: {}",
                names(&profiles)
            ),
        )),
    }
}

fn names(profiles: &[ProfileEntry]) -> String {
    if profiles.is_empty() {
        return "(none)".to_string();
    }
    profiles
        .iter()
        .map(|entry| entry.name.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

/// Every cookie of the default container (no container, private-browsing,
/// or partitioned origin attributes), oldest first.
pub(super) fn read_rows(connection: &rusqlite::Connection) -> rusqlite::Result<Vec<RawCookie>> {
    let columns = super::chromium::columns(connection, "moz_cookies")?;
    let filter = if columns.iter().any(|column| column == "originAttributes") {
        "WHERE originAttributes = ''"
    } else {
        ""
    };
    let order = if columns.iter().any(|column| column == "creationTime") {
        "ORDER BY creationTime"
    } else {
        "ORDER BY rowid"
    };
    let mut statement = connection.prepare(&format!(
        "SELECT host, path, name, value, isSecure, expiry FROM moz_cookies {filter} {order}"
    ))?;
    let rows = statement.query_map([], |row| {
        let expiry: i64 = row.get(5)?;
        // Firefox 128 and later store milliseconds; earlier, seconds.
        let expires = if expiry > 100_000_000_000 {
            expiry / 1000
        } else {
            expiry
        };
        Ok(RawCookie {
            host: row.get(0)?,
            path: row.get(1)?,
            name: row.get(2)?,
            value: row.get(3)?,
            encrypted: Vec::new(),
            secure: row.get::<_, i64>(4)? != 0,
            expires: (expires > 0).then_some(expires),
        })
    })?;
    rows.collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profiles_ini_lists_profiles_and_install_defaults() {
        let (profiles, installs) = parse_profiles_ini(
            "[Install4F96D1932A9F858E]\nDefault=Profiles/abc.default-release\n\n[Profile1]\nName=default\nIsRelative=1\nPath=Profiles/xyz.default\nDefault=1\n\n[Profile0]\nName=default-release\nIsRelative=1\nPath=Profiles/abc.default-release\n\n[General]\nStartWithLastProfile=1\n",
        );
        assert_eq!(installs, vec!["Profiles/abc.default-release"]);
        assert_eq!(profiles.len(), 2);
        assert_eq!(profiles[0].name, "default");
        assert!(profiles[0].default);
        assert!(!profiles[1].default);
    }
}
