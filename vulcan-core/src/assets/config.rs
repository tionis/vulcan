//! `[assets.localize]`: where localized assets go, how they are named, and
//! the limits and credentials their downloads run under.

use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// The default file-name template: the first 16 hex digits of the BLAKE3
/// content hash, so the same bytes always land in the same file.
pub const DEFAULT_ASSET_NAME: &str = "{hash:16}";

/// The frontmatter keys searched for asset URLs unless configured.
pub const DEFAULT_FRONTMATTER_FIELDS: [&str; 4] = ["banner", "cover", "image", "thumbnail"];

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetsConfig {
    #[serde(default)]
    pub localize: AssetLocalizeConfig,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[allow(clippy::struct_excessive_bools)]
pub struct AssetLocalizeConfig {
    /// Folder for localized assets, read like `links.attachment_folder`
    /// (`.` or empty is the vault root, `./sub` is relative to the note's
    /// folder) after `{note}` expands to the note's file name without its
    /// extension. Unset: `links.attachment_folder`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    /// File-name template without the extension: `{hash}` or `{hash:N}`
    /// (BLAKE3 hex), `{source}` (the URL's file name without extension),
    /// and `{note}`.
    pub name: String,
    /// Frontmatter keys whose values are localized; `*` means every key
    /// except `source` and `url`, limited to URLs with an image extension.
    pub frontmatter_fields: Vec<String>,
    /// Decode `data:` images into files.
    pub data_images: bool,
    /// Refuse plain `http://` URLs.
    pub https_only: bool,
    /// When non-empty, only these hosts (and their subdomains) are fetched.
    pub allowed_domains: Vec<String>,
    /// Regular expressions; matching URLs are left remote.
    pub exclude_urls: Vec<String>,
    /// Vault folders (or notes) whose notes are never localized.
    pub exclude_paths: Vec<String>,
    /// The largest download or decoded data image, in bytes.
    pub max_bytes: u64,
    pub max_redirects: u32,
    pub timeout_seconds: u64,
    /// Further attempts after a connection failure, 429, or 5xx.
    pub retries: u32,
    /// Downloads in flight at once.
    pub concurrency: usize,
    /// Allow hosts that resolve to loopback, private, or link-local
    /// addresses. Device-local: ignored in a shared `config.toml`.
    pub allow_private_addresses: bool,
    /// Named credential profiles, used only when a run names one.
    /// Device-local: ignored in a shared `config.toml`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub credentials: BTreeMap<String, AssetCredentialProfile>,
}

impl Default for AssetLocalizeConfig {
    fn default() -> Self {
        Self {
            folder: None,
            name: DEFAULT_ASSET_NAME.to_string(),
            frontmatter_fields: DEFAULT_FRONTMATTER_FIELDS
                .iter()
                .map(ToString::to_string)
                .collect(),
            data_images: true,
            https_only: true,
            allowed_domains: Vec::new(),
            exclude_urls: Vec::new(),
            exclude_paths: Vec::new(),
            max_bytes: 20 * 1024 * 1024,
            max_redirects: 5,
            timeout_seconds: 30,
            retries: 2,
            concurrency: 4,
            allow_private_addresses: false,
            credentials: BTreeMap::new(),
        }
    }
}

/// Headers or a cookie sent to the profile's domains. Values never appear
/// in configuration: each names where the secret is read from at run time.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetCredentialProfile {
    /// Hosts (and their subdomains) the credentials may be sent to.
    pub domains: Vec<String>,
    /// Header name to secret source.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, AssetSecretSource>,
    /// A `Cookie` header value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cookie: Option<AssetSecretSource>,
}

/// Where a credential value is read from when a run needs it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AssetSecretSource {
    /// An environment variable.
    pub env: String,
}

impl AssetLocalizeConfig {
    /// Checks templates, patterns, and limits.
    ///
    /// # Errors
    ///
    /// Names the first invalid setting.
    pub fn validate(&self) -> Result<(), String> {
        super::naming::validate_name_template(&self.name)
            .map_err(|error| format!("assets.localize.name: {error}"))?;
        if let Some(folder) = &self.folder {
            if folder.split('/').any(|part| part == "..") {
                return Err("assets.localize.folder must stay inside the vault".to_string());
            }
        }
        for pattern in &self.exclude_urls {
            Regex::new(pattern).map_err(|error| {
                format!("assets.localize.exclude_urls has an invalid pattern `{pattern}`: {error}")
            })?;
        }
        if self.max_bytes == 0 {
            return Err("assets.localize.max_bytes must be positive".to_string());
        }
        if self.concurrency == 0 || self.concurrency > 32 {
            return Err("assets.localize.concurrency must be between 1 and 32".to_string());
        }
        if self.timeout_seconds == 0 {
            return Err("assets.localize.timeout_seconds must be positive".to_string());
        }
        if self.max_redirects > 20 {
            return Err("assets.localize.max_redirects must be at most 20".to_string());
        }
        if self.retries > 10 {
            return Err("assets.localize.retries must be at most 10".to_string());
        }
        for (name, profile) in &self.credentials {
            if profile.domains.is_empty() {
                return Err(format!(
                    "assets.localize.credentials.{name} must list the domains it may be sent to"
                ));
            }
            if profile.headers.is_empty() && profile.cookie.is_none() {
                return Err(format!(
                    "assets.localize.credentials.{name} names no header or cookie"
                ));
            }
            for header in profile.headers.keys() {
                if header.is_empty()
                    || !header
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
                {
                    return Err(format!(
                        "assets.localize.credentials.{name} has an invalid header name `{header}`"
                    ));
                }
            }
        }
        Ok(())
    }

    /// The compiled `exclude_urls` patterns; invalid ones are skipped
    /// (validation reports them).
    #[must_use]
    pub fn url_exclusions(&self) -> Vec<Regex> {
        self.exclude_urls
            .iter()
            .filter_map(|pattern| Regex::new(pattern).ok())
            .collect()
    }

    /// Whether the note at `path` is under an excluded folder or is an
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

    /// Whether `host` may be fetched under `allowed_domains`.
    #[must_use]
    pub fn allows_host(&self, host: &str) -> bool {
        self.allowed_domains.is_empty()
            || self
                .allowed_domains
                .iter()
                .any(|domain| host_matches_domain(host, domain))
    }
}

/// Whether `host` is `domain` or one of its subdomains, ignoring case.
#[must_use]
pub fn host_matches_domain(host: &str, domain: &str) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    let domain = domain
        .trim()
        .trim_start_matches("*.")
        .trim_end_matches('.')
        .to_ascii_lowercase();
    !domain.is_empty()
        && (host == domain
            || host
                .strip_suffix(&domain)
                .is_some_and(|rest| rest.ends_with('.')))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_validate() {
        AssetLocalizeConfig::default()
            .validate()
            .expect("defaults are valid");
    }

    #[test]
    fn validation_names_bad_settings() {
        let config = AssetLocalizeConfig {
            name: "{bogus}".into(),
            ..AssetLocalizeConfig::default()
        };
        assert!(config
            .validate()
            .expect_err("unknown token")
            .contains("assets.localize.name"));
        let config = AssetLocalizeConfig {
            exclude_urls: vec!["(".into()],
            ..AssetLocalizeConfig::default()
        };
        assert!(config.validate().is_err());
        let config = AssetLocalizeConfig {
            folder: Some("../outside".into()),
            ..AssetLocalizeConfig::default()
        };
        assert!(config.validate().is_err());
        let mut config = AssetLocalizeConfig::default();
        config.credentials.insert(
            "wiki".into(),
            AssetCredentialProfile {
                domains: Vec::new(),
                ..AssetCredentialProfile::default()
            },
        );
        assert!(config.validate().is_err());
    }

    #[test]
    fn domains_match_hosts_and_subdomains_only() {
        assert!(host_matches_domain("example.com", "example.com"));
        assert!(host_matches_domain("img.Example.com", "example.com"));
        assert!(host_matches_domain("img.example.com", "*.example.com"));
        assert!(!host_matches_domain("badexample.com", "example.com"));
        assert!(!host_matches_domain("example.com.evil", "example.com"));
    }

    #[test]
    fn excluded_paths_match_whole_components() {
        let config = AssetLocalizeConfig {
            exclude_paths: vec!["Archive/".into()],
            ..AssetLocalizeConfig::default()
        };
        assert!(config.excludes_path("Archive/Old.md"));
        assert!(!config.excludes_path("Archived/Old.md"));
    }
}
