//! `[web.archive]`: archive profiles (shared) and archive providers
//! (device-local).

use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// The profile a run uses when it names none and none is configured.
pub const DEFAULT_ARCHIVE_PROFILE: &str = "default";

/// An archive provider adapter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArchiveProviderId {
    /// The Internet Archive's Wayback Machine: snapshot lookup over the CDX
    /// API and captures over Save Page Now 2.
    Wayback,
    /// archive.today: snapshot lookup over its Memento `TimeMap`. It has no
    /// capture API (submission is a browser flow with a CAPTCHA), so this
    /// adapter never captures.
    ArchiveToday,
}

impl ArchiveProviderId {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Wayback => "wayback",
            Self::ArchiveToday => "archive_today",
        }
    }

    /// The name annotations use for `{provider}`.
    #[must_use]
    pub fn display_name(self) -> &'static str {
        match self {
            Self::Wayback => "Wayback Machine",
            Self::ArchiveToday => "archive.today",
        }
    }
}

/// Whether a run may ask providers to capture pages.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArchiveMode {
    /// Capture a new snapshot where a provider can, reusing a snapshot
    /// younger than `freshness_days` instead.
    #[default]
    Capture,
    /// Only record snapshots the providers already have; never capture.
    Lookup,
}

/// How a snapshot is recorded in the note.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArchiveRecord {
    /// Add an annotation link after the original link; the original stays.
    #[default]
    Append,
    /// Point the link at the snapshot instead. The original URL then
    /// survives only inside the snapshot URL.
    Replace,
    /// Add the snapshot URL to a frontmatter list (`frontmatter_key`); the
    /// body stays as written.
    Frontmatter,
}

/// A rewrite applied to a URL before it is archived, as Wayback Archiver's
/// substitution rules do (for example a mobile host to the desktop one).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchiveSubstitution {
    pub find: String,
    #[serde(default)]
    pub replace: String,
    /// `find` is a regular expression and `replace` may use `$1`.
    #[serde(default)]
    pub regex: bool,
}

/// One archive profile: which URLs a run archives, with which providers,
/// and how it records the snapshots. Profiles hold no secrets and belong in
/// the shared config.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
#[allow(clippy::struct_excessive_bools)]
pub struct ArchiveProfile {
    /// Providers in the order they are tried; a later one is the fallback
    /// when an earlier one fails or has no snapshot.
    pub providers: Vec<ArchiveProviderId>,
    pub mode: ArchiveMode,
    pub record: ArchiveRecord,
    /// Annotation text; `{date}` is the snapshot's date in `date_format`
    /// and `{provider}` the provider's name.
    pub link_text: String,
    /// A `strftime` format for `{date}`.
    pub date_format: String,
    /// The frontmatter list `record = "frontmatter"` keeps snapshots in.
    pub frontmatter_key: String,
    /// Also archive URLs held in frontmatter properties, recording them in
    /// `archive_<key>`.
    pub properties: bool,
    /// Archive bare URLs in text, not only links.
    pub bare_urls: bool,
    /// Archive image sources too.
    pub images: bool,
    /// Regular expressions; when any are given a URL must match one.
    pub include: Vec<String>,
    /// Regular expressions; matching URLs are never archived.
    pub exclude: Vec<String>,
    /// When non-empty, only these hosts (and their subdomains).
    pub domains: Vec<String>,
    /// Hosts (and their subdomains) never archived.
    pub exclude_domains: Vec<String>,
    /// Vault folders (or notes) whose notes are never archived.
    pub exclude_paths: Vec<String>,
    /// Applied in order to each URL before it is looked up or captured.
    pub substitutions: Vec<ArchiveSubstitution>,
    /// A snapshot younger than this many days is reused instead of
    /// captured anew, and `--recapture` replaces older annotations. 0: any
    /// existing snapshot counts as current, and captures are always fresh.
    pub freshness_days: u32,
    /// Distinct URLs one run sends to providers; the rest are reported as
    /// deferred for the next run.
    pub max_urls: usize,
    /// URLs resolved at once.
    pub concurrency: usize,
}

impl Default for ArchiveProfile {
    fn default() -> Self {
        Self {
            providers: vec![ArchiveProviderId::Wayback],
            mode: ArchiveMode::Capture,
            record: ArchiveRecord::Append,
            link_text: "(Archived on {date})".to_string(),
            date_format: "%Y-%m-%d".to_string(),
            frontmatter_key: "archives".to_string(),
            properties: false,
            bare_urls: true,
            images: false,
            include: Vec::new(),
            exclude: Vec::new(),
            domains: Vec::new(),
            exclude_domains: Vec::new(),
            exclude_paths: Vec::new(),
            substitutions: Vec::new(),
            freshness_days: 0,
            max_urls: 50,
            concurrency: 2,
        }
    }
}

impl ArchiveProfile {
    /// # Errors
    ///
    /// Names the first invalid setting of profile `name`.
    pub fn validate(&self, name: &str) -> Result<(), String> {
        let prefix = format!("web.archive.profiles.{name}");
        if self.providers.is_empty() {
            return Err(format!(
                "{prefix}.providers must name at least one provider"
            ));
        }
        for (key, patterns) in [("include", &self.include), ("exclude", &self.exclude)] {
            for pattern in patterns {
                Regex::new(&format!("(?i){pattern}")).map_err(|error| {
                    format!("{prefix}.{key} has an invalid pattern `{pattern}`: {error}")
                })?;
            }
        }
        for rule in &self.substitutions {
            if rule.find.is_empty() {
                return Err(format!("{prefix}.substitutions entries need a `find`"));
            }
            if rule.regex {
                Regex::new(&rule.find).map_err(|error| {
                    format!(
                        "{prefix}.substitutions has an invalid pattern `{}`: {error}",
                        rule.find
                    )
                })?;
            }
        }
        if self.record == ArchiveRecord::Frontmatter && self.frontmatter_key.trim().is_empty() {
            return Err(format!("{prefix}.frontmatter_key must not be empty"));
        }
        if !(1..=1000).contains(&self.max_urls) {
            return Err(format!("{prefix}.max_urls must be between 1 and 1000"));
        }
        if !(1..=8).contains(&self.concurrency) {
            return Err(format!("{prefix}.concurrency must be between 1 and 8"));
        }
        if self.freshness_days > 36_500 {
            return Err(format!("{prefix}.freshness_days must be at most 36500"));
        }
        Ok(())
    }

    /// `url` after the substitution rules.
    #[must_use]
    pub fn substitute(&self, url: &str) -> String {
        let mut result = url.to_string();
        for rule in &self.substitutions {
            if rule.regex {
                if let Ok(pattern) = Regex::new(&rule.find) {
                    result = pattern
                        .replace_all(&result, rule.replace.as_str())
                        .into_owned();
                }
            } else {
                result = result.replace(&rule.find, &rule.replace);
            }
        }
        result
    }

    /// Why the profile leaves `url` alone, if it does: `exclude_domains`,
    /// `domains`, `exclude`, or `include`, checked in that order.
    #[must_use]
    pub fn rejects(&self, url: &str) -> Option<&'static str> {
        let host = url_host(url).unwrap_or_default();
        let covered = |domain: &String| host_matches(&host, domain.trim().trim_start_matches("*."));
        if self.exclude_domains.iter().any(covered) {
            return Some("exclude_domains");
        }
        if !self.domains.is_empty() && !self.domains.iter().any(covered) {
            return Some("domains");
        }
        let matches = |pattern: &String| {
            Regex::new(&format!("(?i){pattern}")).is_ok_and(|regex| regex.is_match(url))
        };
        if self.exclude.iter().any(matches) {
            return Some("exclude");
        }
        if !self.include.is_empty() && !self.include.iter().any(matches) {
            return Some("include");
        }
        None
    }

    /// Whether the note at `path` is in an excluded folder or is an
    /// excluded note.
    #[must_use]
    pub fn excludes_path(&self, path: &str) -> bool {
        self.exclude_paths.iter().any(|excluded| {
            let excluded = excluded.trim_matches('/');
            !excluded.is_empty()
                && (path == excluded
                    || path
                        .strip_prefix(excluded)
                        .is_some_and(|rest| rest.starts_with('/')))
        })
    }
}

fn url_host(url: &str) -> Option<String> {
    let (_, rest) = url.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let host = authority.rsplit('@').next()?;
    let host = host.split(':').next()?;
    (!host.is_empty()).then(|| host.trim_end_matches('.').to_ascii_lowercase())
}

fn host_matches(host: &str, domain: &str) -> bool {
    let domain = domain.trim_end_matches('.').to_ascii_lowercase();
    !domain.is_empty()
        && (host == domain
            || host
                .strip_suffix(domain.as_str())
                .is_some_and(|prefix| prefix.ends_with('.')))
}

/// The Wayback Machine adapter's device settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WaybackProviderConfig {
    /// Where API requests go; snapshot URLs are always written with
    /// `https://web.archive.org`.
    pub endpoint: String,
    /// The environment variable holding the Save Page Now access key.
    pub access_key_env: String,
    /// The environment variable holding the Save Page Now secret key.
    pub secret_key_env: String,
    pub timeout_seconds: u64,
    /// Further attempts after a timeout, connection error, HTTP 429, or
    /// server error.
    pub retries: u32,
    /// Seconds between capture status checks.
    pub poll_interval_seconds: u64,
    /// Seconds one capture may take before it counts as timed out.
    pub max_wait_seconds: u64,
}

impl Default for WaybackProviderConfig {
    fn default() -> Self {
        Self {
            endpoint: super::WAYBACK_PUBLIC_BASE.to_string(),
            access_key_env: "VULCAN_WAYBACK_ACCESS_KEY".to_string(),
            secret_key_env: "VULCAN_WAYBACK_SECRET_KEY".to_string(),
            timeout_seconds: 30,
            retries: 2,
            poll_interval_seconds: 5,
            max_wait_seconds: 120,
        }
    }
}

/// The archive.today adapter's device settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ArchiveTodayProviderConfig {
    pub endpoint: String,
    pub timeout_seconds: u64,
    pub retries: u32,
}

impl Default for ArchiveTodayProviderConfig {
    fn default() -> Self {
        Self {
            endpoint: "https://archive.ph".to_string(),
            timeout_seconds: 30,
            retries: 1,
        }
    }
}

/// Provider endpoints, credential variable names, timeouts, and retries.
/// Device-local: ignored in a shared `config.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ArchiveProvidersConfig {
    pub wayback: WaybackProviderConfig,
    pub archive_today: ArchiveTodayProviderConfig,
}

impl ArchiveProvidersConfig {
    /// # Errors
    ///
    /// Names the first invalid setting.
    pub fn validate(&self) -> Result<(), String> {
        let wayback = &self.wayback;
        for (name, endpoint, timeout, retries) in [
            (
                "wayback",
                &wayback.endpoint,
                wayback.timeout_seconds,
                wayback.retries,
            ),
            (
                "archive_today",
                &self.archive_today.endpoint,
                self.archive_today.timeout_seconds,
                self.archive_today.retries,
            ),
        ] {
            let prefix = format!("web.archive.providers.{name}");
            if !(endpoint.starts_with("https://") || endpoint.starts_with("http://")) {
                return Err(format!("{prefix}.endpoint must be an http(s) URL"));
            }
            if endpoint.contains('@') {
                return Err(format!(
                    "{prefix}.endpoint must not embed credentials; name environment variables instead"
                ));
            }
            if !(1..=600).contains(&timeout) {
                return Err(format!(
                    "{prefix}.timeout_seconds must be between 1 and 600"
                ));
            }
            if retries > 10 {
                return Err(format!("{prefix}.retries must be at most 10"));
            }
        }
        if wayback.access_key_env.trim().is_empty() || wayback.secret_key_env.trim().is_empty() {
            return Err(
                "web.archive.providers.wayback credential variable names must not be empty"
                    .to_string(),
            );
        }
        if !(1..=300).contains(&wayback.poll_interval_seconds) {
            return Err(
                "web.archive.providers.wayback.poll_interval_seconds must be between 1 and 300"
                    .to_string(),
            );
        }
        if !(1..=3600).contains(&wayback.max_wait_seconds) {
            return Err(
                "web.archive.providers.wayback.max_wait_seconds must be between 1 and 3600"
                    .to_string(),
            );
        }
        Ok(())
    }
}

/// `[web.archive]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WebArchiveConfig {
    /// The profile a run uses without `--profile`.
    pub default_profile: String,
    /// Named profiles. Without any, `default` is the built-in profile.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub profiles: BTreeMap<String, ArchiveProfile>,
    /// Device-local provider settings.
    pub providers: ArchiveProvidersConfig,
}

impl Default for WebArchiveConfig {
    fn default() -> Self {
        Self {
            default_profile: DEFAULT_ARCHIVE_PROFILE.to_string(),
            profiles: BTreeMap::new(),
            providers: ArchiveProvidersConfig::default(),
        }
    }
}

impl WebArchiveConfig {
    /// The profile named `name`, or the default profile.
    ///
    /// # Errors
    ///
    /// Fails when the profile does not exist or is invalid.
    pub fn profile(&self, name: Option<&str>) -> Result<(String, ArchiveProfile), String> {
        let name = name.unwrap_or(&self.default_profile);
        let profile = match self.profiles.get(name) {
            Some(profile) => profile.clone(),
            None if name == DEFAULT_ARCHIVE_PROFILE => ArchiveProfile::default(),
            None => {
                let known = self.profiles.keys().cloned().collect::<Vec<_>>();
                return Err(if known.is_empty() {
                    format!("unknown archive profile `{name}`: no [web.archive.profiles] are configured")
                } else {
                    format!(
                        "unknown archive profile `{name}`; configured: {}",
                        known.join(", ")
                    )
                });
            }
        };
        profile.validate(name)?;
        Ok((name.to_string(), profile))
    }

    /// # Errors
    ///
    /// Names the first invalid profile or provider setting.
    pub fn validate(&self) -> Result<(), String> {
        for (name, profile) in &self.profiles {
            profile.validate(name)?;
        }
        self.providers.validate()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_profile_exists_without_configuration() {
        let config = WebArchiveConfig::default();
        let (name, profile) = config.profile(None).unwrap();
        assert_eq!(name, "default");
        assert_eq!(profile.providers, vec![ArchiveProviderId::Wayback]);
        assert!(config.profile(Some("other")).is_err());
        config.validate().unwrap();
    }

    #[test]
    fn filters_and_substitutions() {
        let profile = ArchiveProfile {
            exclude_domains: vec!["private.example".into()],
            exclude: vec![r"\.pdf$".into()],
            substitutions: vec![
                ArchiveSubstitution {
                    find: "://m.".into(),
                    replace: "://".into(),
                    regex: false,
                },
                ArchiveSubstitution {
                    find: r"\?utm_[^#]*".into(),
                    replace: String::new(),
                    regex: true,
                },
            ],
            ..ArchiveProfile::default()
        };
        assert_eq!(
            profile.rejects("https://a.private.example/x"),
            Some("exclude_domains")
        );
        assert_eq!(profile.rejects("https://a.example/x.PDF"), Some("exclude"));
        assert_eq!(profile.rejects("https://a.example/x"), None);
        assert_eq!(
            profile.substitute("https://m.example.com/a?utm_source=x"),
            "https://example.com/a"
        );
        let only = ArchiveProfile {
            domains: vec!["example.com".into()],
            include: vec!["/keep/".into()],
            ..ArchiveProfile::default()
        };
        assert_eq!(only.rejects("https://other.org/keep/"), Some("domains"));
        assert_eq!(
            only.rejects("https://www.example.com/drop/"),
            Some("include")
        );
        assert_eq!(only.rejects("https://www.example.com/keep/"), None);
        assert!(!only.excludes_path("x.md"));
    }

    #[test]
    fn validation_names_the_setting() {
        let bad = ArchiveProfile {
            exclude: vec!["(".into()],
            ..ArchiveProfile::default()
        };
        assert!(bad
            .validate("p")
            .unwrap_err()
            .contains("web.archive.profiles.p.exclude"));
        let none = ArchiveProfile {
            providers: Vec::new(),
            ..ArchiveProfile::default()
        };
        assert!(none.validate("p").is_err());
        let mut providers = ArchiveProvidersConfig::default();
        providers.wayback.endpoint = "https://user:pw@example.com".into();
        assert!(providers.validate().unwrap_err().contains("credentials"));
    }
}
