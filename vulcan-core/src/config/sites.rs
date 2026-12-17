//! `[sites.*]`: named reader-facing presentations of a vault
//! (`docs/specs/wiki-shell.md` §2.1).
//!
//! A site is defined in the shared `.vulcan/config.toml`, since its
//! definition binds what readers see. A device (`config.local.toml`, the
//! vault's `[[vault]]` entry in `daemon.toml`, including its `site = "…"`
//! shorthand) may set only `[sites] default` and a defined site's
//! `publish` table; anything else it sets is dropped with a diagnostic, so
//! nothing a device sets can widen what a site shows. Every vault also has
//! the implicit site [`ALL_SITE`] (the whole vault, no selection).
//!
//! `[sites.*]` coexists with the static builder's `[site.profiles.*]` until
//! the static mode moves onto sites.

#![allow(clippy::wildcard_imports)]

use super::*;
use crate::selection::SelectionPlan;
use serde::de::{MapAccess, Visitor};
use serde::ser::SerializeMap;

/// The implicit site every vault has: all notes the reader may read.
pub const ALL_SITE: &str = "all";
/// The longest site name.
pub const SITE_NAME_MAX: usize = 64;

/// `[sites]`: the default site and the site definitions, keyed by name.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SitesConfig {
    /// `[sites] default`: the site the live app opens. `None` means
    /// [`ALL_SITE`].
    pub default: Option<String>,
    pub definitions: BTreeMap<String, SiteDefinition>,
}

impl SitesConfig {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.default.is_none() && self.definitions.is_empty()
    }

    /// The site the live app opens: `[sites] default`, else [`ALL_SITE`].
    #[must_use]
    pub fn default_site(&self) -> &str {
        self.default.as_deref().unwrap_or(ALL_SITE)
    }
}

/// `[sites.<name>]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct SiteDefinition {
    /// The folder the site shows, vault-relative without a trailing `/`;
    /// empty for the whole vault.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub root: String,
    /// The home note, relative to `root`; `.md` may be left out.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub home: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lang: Option<String>,
    /// Which notes under `root` are pages; `None` means all of them. Unlike
    /// an export's plan, a site's may have exclusions without clauses.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selection: Option<SelectionPlan>,
    /// The audience ceiling for static builds and anonymous readers (not
    /// used live yet).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permissions: Option<String>,
    /// `DataviewJS` in the site's pages (not used live yet).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dataview_js: Option<SiteDataviewJsMode>,
    #[serde(skip_serializing_if = "SitePropertiesConfig::is_empty")]
    pub properties: SitePropertiesConfig,
    /// Extra stylesheets, vault-relative (not used live yet).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub css: Vec<String>,
    /// How static output shows links to notes that are not pages (not used
    /// live: there they open under [`ALL_SITE`]).
    pub outside_links: SiteOutsideLinks,
    /// Load `http(s)` images in notes (not used live yet).
    pub remote_images: bool,
    /// Publish SVG and HTML attachments for direct opening (not used live
    /// yet).
    pub active_attachments: bool,
    #[serde(skip_serializing_if = "SitePublishConfig::is_empty")]
    pub publish: SitePublishConfig,
}

impl SiteDefinition {
    /// The home note's vault path as configured (`root` joined with
    /// `home`, `.md` added when missing), if `home` is set.
    #[must_use]
    pub fn configured_home(&self) -> Option<String> {
        let home = self.home.as_deref()?.trim_matches('/');
        let home = if Path::new(home)
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
        {
            home.to_string()
        } else {
            format!("{home}.md")
        };
        Some(join_site_path(&self.root, &home))
    }

    /// Whether the vault path `path` lies under the site's root.
    /// Paths compare in Unicode NFC, so a folder a file system spells
    /// decomposed still matches the configured root.
    #[must_use]
    pub fn contains_path(&self, path: &str) -> bool {
        use unicode_normalization::UnicodeNormalization as _;
        let under = |path: &str| {
            path.strip_prefix(self.root.as_str())
                .is_some_and(|rest| rest.starts_with('/'))
        };
        self.root.is_empty()
            || under(path)
            || (!path.is_ascii() && under(&path.nfc().collect::<String>()))
    }
}

/// `root` and a path relative to it, joined.
fn join_site_path(root: &str, relative: &str) -> String {
    if root.is_empty() {
        relative.to_string()
    } else {
        format!("{root}/{relative}")
    }
}

/// `[sites.<name>] dataview_js`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SiteDataviewJsMode {
    Off,
    Static,
    On,
}

/// `[sites.<name>] outside_links`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SiteOutsideLinks {
    /// Drop the link and its title.
    #[default]
    Redact,
    /// Keep the link's text, without a URL.
    Text,
}

/// `[sites.<name>] properties`: which properties a note's page shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct SitePropertiesConfig {
    /// When set, only these, in this order.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub show: Vec<String>,
    /// Never these.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub hide: Vec<String>,
}

impl SitePropertiesConfig {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.show.is_empty() && self.hide.is_empty()
    }
}

/// `[sites.<name>.publish]`: static targets, the only site keys a device
/// may override (not used live).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct SitePublishConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deploy_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_dir: Option<PathBuf>,
}

impl SitePublishConfig {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.deploy_path.is_none() && self.base_url.is_none() && self.output_dir.is_none()
    }
}

/// One configuration layer's `[sites]`.
#[derive(Debug, Default, Clone)]
pub(super) struct PartialSitesConfig {
    pub(super) default: Option<String>,
    pub(super) definitions: BTreeMap<String, PartialSiteDefinition>,
}

#[derive(Debug, Deserialize, Default, Clone)]
#[serde(deny_unknown_fields)]
pub(super) struct PartialSiteDefinition {
    pub(super) root: Option<String>,
    pub(super) home: Option<String>,
    pub(super) title: Option<String>,
    pub(super) lang: Option<String>,
    pub(super) selection: Option<SelectionPlan>,
    pub(super) permissions: Option<String>,
    pub(super) dataview_js: Option<SiteDataviewJsMode>,
    pub(super) properties: Option<SitePropertiesConfig>,
    pub(super) css: Option<Vec<String>>,
    pub(super) outside_links: Option<SiteOutsideLinks>,
    pub(super) remote_images: Option<bool>,
    pub(super) active_attachments: Option<bool>,
    pub(super) publish: Option<PartialSitePublishConfig>,
}

#[derive(Debug, Deserialize, Default, Clone)]
#[serde(deny_unknown_fields)]
pub(super) struct PartialSitePublishConfig {
    pub(super) deploy_path: Option<String>,
    pub(super) base_url: Option<String>,
    pub(super) output_dir: Option<PathBuf>,
}

impl PartialSiteDefinition {
    /// The definition keys this layer sets, everything but `publish`.
    fn definition_keys(&self) -> Vec<&'static str> {
        [
            ("root", self.root.is_some()),
            ("home", self.home.is_some()),
            ("title", self.title.is_some()),
            ("lang", self.lang.is_some()),
            ("selection", self.selection.is_some()),
            ("permissions", self.permissions.is_some()),
            ("dataview_js", self.dataview_js.is_some()),
            ("properties", self.properties.is_some()),
            ("css", self.css.is_some()),
            ("outside_links", self.outside_links.is_some()),
            ("remote_images", self.remote_images.is_some()),
            ("active_attachments", self.active_attachments.is_some()),
        ]
        .into_iter()
        .filter_map(|(key, set)| set.then_some(key))
        .collect()
    }
}

/// A `[sites]` table: the default site's name and the sites by name.
type SitesTable<T> = (Option<String>, BTreeMap<String, T>);

/// Reads a `[sites]` table: `default` is the default site's name, every
/// other key a site. Written as a map visitor so the lenient loader still
/// sees the path of an unknown key inside a site.
fn deserialize_sites_table<'de, D, T>(deserializer: D) -> Result<SitesTable<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    struct SitesVisitor<T>(std::marker::PhantomData<T>);

    impl<'de, T: Deserialize<'de>> Visitor<'de> for SitesVisitor<T> {
        type Value = SitesTable<T>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("a table of site definitions and `default`")
        }

        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut default = None;
            let mut definitions = BTreeMap::new();
            while let Some(key) = map.next_key::<String>()? {
                if key == "default" {
                    default = Some(map.next_value::<String>()?);
                } else {
                    let definition = map.next_value::<T>()?;
                    definitions.insert(key, definition);
                }
            }
            Ok((default, definitions))
        }
    }

    deserializer.deserialize_map(SitesVisitor(std::marker::PhantomData))
}

impl<'de> Deserialize<'de> for PartialSitesConfig {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let (default, definitions) = deserialize_sites_table(deserializer)?;
        Ok(Self {
            default,
            definitions,
        })
    }
}

impl<'de> Deserialize<'de> for SitesConfig {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let (default, definitions) = deserialize_sites_table(deserializer)?;
        Ok(Self {
            default,
            definitions,
        })
    }
}

impl Serialize for SitesConfig {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(None)?;
        if let Some(default) = &self.default {
            map.serialize_entry("default", default)?;
        }
        for (name, definition) in &self.definitions {
            map.serialize_entry(name, definition)?;
        }
        map.end()
    }
}

/// Merges one layer's `[sites]` into `sites`, key by key.
pub(super) fn apply_partial_sites_config(sites: &mut SitesConfig, layer: PartialSitesConfig) {
    if let Some(default) = layer.default {
        sites.default = Some(default);
    }
    for (name, partial) in layer.definitions {
        let target = sites.definitions.entry(name).or_default();
        if let Some(root) = partial.root {
            target.root = root;
        }
        macro_rules! set_option {
            ($($field:ident),*) => {$(
                if partial.$field.is_some() {
                    target.$field = partial.$field;
                }
            )*};
        }
        set_option!(home, title, lang, selection, permissions, dataview_js);
        if let Some(properties) = partial.properties {
            target.properties = properties;
        }
        if let Some(css) = partial.css {
            target.css = css;
        }
        if let Some(outside_links) = partial.outside_links {
            target.outside_links = outside_links;
        }
        if let Some(remote_images) = partial.remote_images {
            target.remote_images = remote_images;
        }
        if let Some(active_attachments) = partial.active_attachments {
            target.active_attachments = active_attachments;
        }
        if let Some(publish) = partial.publish {
            if publish.deploy_path.is_some() {
                target.publish.deploy_path = publish.deploy_path;
            }
            if publish.base_url.is_some() {
                target.publish.base_url = publish.base_url;
            }
            if publish.output_dir.is_some() {
                target.publish.output_dir = publish.output_dir;
            }
        }
    }
}

/// Keeps only what a device layer may set in `[sites]`: `default` and the
/// `publish` table of a site the shared config defines (`known`). The rest
/// is dropped with a diagnostic naming `path`.
pub(super) fn restrict_device_sites(
    layer: &mut PartialSitesConfig,
    known: &SitesConfig,
    path: &Path,
    diagnostics: &mut Vec<ConfigDiagnostic>,
) {
    // A device's default must name a shared site: a typo keeps the shared
    // default instead of opening the whole vault.
    if let Some(default) = layer
        .default
        .take_if(|name| name != ALL_SITE && !known.definitions.contains_key(name.as_str()))
    {
        diagnostics.push(ConfigDiagnostic::message(
            path,
            format!(
                "ignored sites.default = \"{default}\": no such site in the shared .vulcan/config.toml; the shared default stays"
            ),
        ));
    }
    layer.definitions.retain(|name, definition| {
        if !known.definitions.contains_key(name) {
            diagnostics.push(ConfigDiagnostic::message(
                path,
                format!(
                    "ignored [sites.{name}]: sites are defined in the shared .vulcan/config.toml; a device may set only `sites.default` and a defined site's `publish` table"
                ),
            ));
            return false;
        }
        let keys = definition.definition_keys();
        if !keys.is_empty() {
            diagnostics.push(ConfigDiagnostic::message(
                path,
                format!(
                    "ignored sites.{name}.{{{}}}: a site's definition is shared configuration; a device may set only its `publish` table",
                    keys.join(", ")
                ),
            ));
        }
        let publish = definition.publish.take();
        *definition = PartialSiteDefinition {
            publish,
            ..PartialSiteDefinition::default()
        };
        definition.publish.is_some()
    });
}

/// Checks the effective `[sites]` once every layer is applied. An invalid
/// site is dropped and a `default` naming no site falls back to
/// [`ALL_SITE`], each with a diagnostic naming `path`.
pub(super) fn validate_sites(
    sites: &mut SitesConfig,
    path: &Path,
    diagnostics: &mut Vec<ConfigDiagnostic>,
) {
    sites.definitions.retain(|name, definition| {
        match normalize_site_definition(name, definition) {
            Ok(()) => true,
            Err(error) => {
                diagnostics.push(ConfigDiagnostic::message(
                    path,
                    format!("ignored [sites.{name}]: {error}"),
                ));
                false
            }
        }
    });
    if let Some(default) = sites.default.as_deref() {
        if default != ALL_SITE && !sites.definitions.contains_key(default) {
            diagnostics.push(ConfigDiagnostic::message(
                path,
                format!(
                    "ignored sites.default = \"{default}\": no such site; the live app opens `{ALL_SITE}`"
                ),
            ));
            sites.default = None;
        }
    }
}

/// Whether `name` may name a site: letters, digits, `-` and `_`, and not a
/// reserved name.
#[must_use]
pub fn valid_site_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= SITE_NAME_MAX
        && name != ALL_SITE
        && name != "default"
        && name
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || "-_".contains(character))
}

/// A relative path: no leading `/`, no `\`, no empty, `.` or `..` segments.
fn relative_path_error(value: &str) -> Option<&'static str> {
    if value.starts_with('/') {
        Some("is absolute")
    } else if value.contains('\\') {
        Some("contains `\\`")
    } else if value
        .split('/')
        .any(|segment| segment.is_empty() || segment == "." || segment == "..")
    {
        Some("has an empty, `.` or `..` segment")
    } else {
        None
    }
}

/// A configured path as the index spells it: trimmed, without a leading
/// `./` or a trailing `/`, in Unicode NFC (as Vulcan names notes).
fn site_path(value: &str) -> String {
    use unicode_normalization::UnicodeNormalization as _;
    let mut path = value.trim();
    while let Some(rest) = path.strip_prefix("./") {
        path = rest.trim_start_matches('/');
    }
    path.trim_end_matches('/').nfc().collect()
}

fn normalize_site_definition(name: &str, site: &mut SiteDefinition) -> Result<(), String> {
    if !valid_site_name(name) {
        return Err(format!(
            "a site name is letters, digits, `-` and `_` (at most {SITE_NAME_MAX}), and not `{ALL_SITE}` or `default`"
        ));
    }
    let root = site_path(&site.root);
    site.root = if root == "." { String::new() } else { root };
    if !site.root.is_empty() {
        if let Some(problem) = relative_path_error(&site.root) {
            return Err(format!("root `{}` {problem}", site.root));
        }
    }
    if let Some(home) = &site.home {
        let trimmed = site_path(home);
        let trimmed = trimmed.as_str();
        if let Some(problem) = (trimmed.is_empty())
            .then_some("is empty")
            .or_else(|| relative_path_error(trimmed))
        {
            return Err(format!(
                "home `{home}` {problem}; it is relative to the root and must stay inside it"
            ));
        }
        site.home = Some(trimmed.to_string());
    }
    if let Some(selection) = &site.selection {
        crate::selection::validate_site_selection_plan(selection)
            .map_err(|error| error.to_string())?;
    }
    if site
        .permissions
        .as_deref()
        .is_some_and(|value| value.trim().is_empty())
    {
        return Err("permissions names no profile".to_string());
    }
    for css in &site.css {
        if let Some(problem) = relative_path_error(css) {
            return Err(format!("css `{css}` {problem}"));
        }
    }
    let keys = site.properties.show.iter().chain(&site.properties.hide);
    if keys.into_iter().any(|key| key.trim().is_empty()) {
        return Err("properties lists an empty key".to_string());
    }
    if let Some(deploy_path) = &site.publish.deploy_path {
        if !deploy_path.starts_with('/') {
            return Err(format!(
                "publish.deploy_path `{deploy_path}` must start with `/`"
            ));
        }
    }
    if let Some(base_url) = &site.publish.base_url {
        if !(base_url.starts_with("https://") || base_url.starts_with("http://")) {
            return Err(format!(
                "publish.base_url `{base_url}` is not an http(s) URL"
            ));
        }
    }
    Ok(())
}
