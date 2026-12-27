//! Language diagnostics: what of a note a language checker sees, how its
//! answers map back to the note, and how accepted suggestions are applied.
//!
//! This module never talks to a server. It turns a note into annotated text
//! (the LanguageTool `data` form: runs of prose to check and runs of markup
//! the checker reads only as `interpretAs` context), split into requests no
//! longer than a limit, and maps the offsets a checker reports (UTF-16 code
//! units over the request's original text, markup included, as
//! LanguageTool's `AnnotatedText` counts them) back to byte ranges of the
//! note. Nothing is removed from the note to check it: excluded syntax
//! stays in place as markup, so every offset maps back exactly.
//!
//! Excluded are frontmatter, code, math, HTML, `%%` comments, URLs, tags,
//! block ids, inline field keys, callout markers, wikilink targets, Templater
//! and `{{…}}` template expressions, generated Waypoint and Landmark
//! regions, configured patterns, and optionally whole kinds of blocks.
//! Checking itself (the network request) is the caller's, in `vulcan-app`.

use crate::navigation::{parse_navigation_markers, MarkerForm, NavigationConfig};
use crate::parser::comment_scanner::scan_comment_regions;
use crate::parser::parser_options;
use pulldown_cmark::{Event, LinkType, Parser, Tag, TagEnd};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::sync::OnceLock;

/// What a placeholder for excluded inline content reads as, as the
/// LanguageTool plugin and LTeX send it, so a sentence around inline code
/// still parses as a sentence.
pub const PLACEHOLDER: &str = "DUMMY";

/// Block kinds `ignore_syntax` can exclude on top of the fixed exclusions.
pub const IGNORABLE_SYNTAX: [&str; 5] = [
    "headings",
    "blockquotes",
    "tables",
    "link_text",
    "footnotes",
];

/// Per-note option sources `property_adapters` can select.
pub const PROPERTY_ADAPTERS: [&str; 1] = ["languagetool"];

/// `[language_check]`: the checker `vulcan lint language` asks and what it
/// checks. Checking is always an explicit command; nothing here runs during
/// scans, saves, exports, or daemon indexing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LanguageCheckConfig {
    /// The LanguageTool server, for example `http://localhost:8081` for a
    /// self-hosted one. There is no default: a remote service is only ever
    /// asked when configured here.
    pub endpoint: Option<String>,
    /// Account name for a premium server; sent only with an API key.
    pub username: Option<String>,
    /// Environment variable holding the API key. The key itself never
    /// appears in configuration or reports.
    pub api_key_env: Option<String>,
    /// A language code such as `en-US`, or `auto` to let the server detect
    /// it for each request.
    pub language: String,
    /// The writer's native language, for false-friend rules.
    pub mother_tongue: Option<String>,
    /// Variants preferred when the language is detected, such as `en-GB`.
    pub preferred_variants: Vec<String>,
    /// LanguageTool's picky level: more style and typography rules.
    pub picky: bool,
    pub enabled_rules: Vec<String>,
    pub disabled_rules: Vec<String>,
    pub enabled_categories: Vec<String>,
    pub disabled_categories: Vec<String>,
    /// Words never reported as misspelled.
    pub dictionary: Vec<String>,
    /// Vault files with more such words, one per line (`- word` list items
    /// work too; `#` starts a comment line).
    pub dictionary_files: Vec<String>,
    /// Notes never checked: globs over vault paths.
    pub ignore_paths: Vec<String>,
    /// Regular expressions whose matches are never checked.
    pub ignore_patterns: Vec<String>,
    /// Block kinds left unchecked on top of the fixed exclusions; see
    /// [`IGNORABLE_SYNTAX`].
    pub ignore_syntax: Vec<String>,
    /// Frontmatter property naming a note's language; empty to ignore.
    pub language_property: String,
    /// Plugin frontmatter read as per-note options: `languagetool` reads
    /// `lt-language`, `lt-picky`, `lt-dictionary`, `lt-disabledRules`, and
    /// `lt-disabledCategories`.
    pub property_adapters: Vec<String>,
    /// The longest request, in UTF-16 code units; longer notes are split at
    /// block boundaries.
    pub max_request_chars: usize,
    /// Notes larger than this many bytes are skipped and reported.
    pub max_note_bytes: usize,
    /// The most requests one run sends; 0 for no limit.
    pub max_requests: usize,
    /// Requests in flight at once.
    pub concurrency: usize,
    /// Seconds one request may take.
    pub timeout_seconds: u64,
    /// Further attempts after a timeout, connection error, HTTP 429, or
    /// server error.
    pub retries: usize,
    /// Replacements kept per diagnostic.
    pub max_replacements: usize,
    /// Named overrides selected with `--profile`.
    pub profiles: BTreeMap<String, LanguageCheckProfile>,
}

impl Default for LanguageCheckConfig {
    fn default() -> Self {
        Self {
            endpoint: None,
            username: None,
            api_key_env: None,
            language: "auto".to_string(),
            mother_tongue: None,
            preferred_variants: Vec::new(),
            picky: false,
            enabled_rules: Vec::new(),
            disabled_rules: Vec::new(),
            enabled_categories: Vec::new(),
            disabled_categories: Vec::new(),
            dictionary: Vec::new(),
            dictionary_files: Vec::new(),
            ignore_paths: Vec::new(),
            ignore_patterns: Vec::new(),
            ignore_syntax: Vec::new(),
            language_property: "lang".to_string(),
            property_adapters: vec!["languagetool".to_string()],
            max_request_chars: 20_000,
            max_note_bytes: 1_048_576,
            max_requests: 1_000,
            concurrency: 2,
            timeout_seconds: 30,
            retries: 2,
            max_replacements: 5,
            profiles: BTreeMap::new(),
        }
    }
}

/// `[language_check.profiles.<name>]`: settings that replace the base ones
/// when the profile is selected. Lists replace, they do not extend.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LanguageCheckProfile {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_key_env: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mother_tongue: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preferred_variants: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub picky: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled_rules: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disabled_rules: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled_categories: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disabled_categories: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dictionary: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dictionary_files: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ignore_paths: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ignore_patterns: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ignore_syntax: Option<Vec<String>>,
}

impl LanguageCheckConfig {
    /// # Errors
    ///
    /// Returns a message naming the first invalid setting.
    pub fn validate(&self) -> Result<(), String> {
        if let Some(endpoint) = &self.endpoint {
            validate_endpoint(endpoint)?;
        }
        if self.language.trim().is_empty() {
            return Err("language_check.language must not be empty (use `auto`)".to_string());
        }
        if self.max_request_chars < 100 {
            return Err("language_check.max_request_chars must be at least 100".to_string());
        }
        if self.max_note_bytes == 0 {
            return Err("language_check.max_note_bytes must be positive".to_string());
        }
        if !(1..=16).contains(&self.concurrency) {
            return Err("language_check.concurrency must be between 1 and 16".to_string());
        }
        if !(1..=600).contains(&self.timeout_seconds) {
            return Err("language_check.timeout_seconds must be between 1 and 600".to_string());
        }
        if self.retries > 5 {
            return Err("language_check.retries must be at most 5".to_string());
        }
        for adapter in &self.property_adapters {
            if !PROPERTY_ADAPTERS.contains(&adapter.as_str()) {
                return Err(format!(
                    "language_check.property_adapters has an unknown adapter `{adapter}` (known: {})",
                    PROPERTY_ADAPTERS.join(", ")
                ));
            }
        }
        validate_lists(self, "language_check")?;
        for (name, profile) in &self.profiles {
            if name.trim().is_empty() {
                return Err("language_check.profiles names must not be empty".to_string());
            }
            let applied = self.overlay(profile);
            if let Some(endpoint) = &applied.endpoint {
                validate_endpoint(endpoint)
                    .map_err(|error| format!("language_check.profiles.{name}: {error}"))?;
            }
            validate_lists(&applied, &format!("language_check.profiles.{name}"))?;
        }
        Ok(())
    }

    /// This config with a named profile applied, or unchanged for `None`.
    ///
    /// # Errors
    ///
    /// Fails for a profile that is not configured.
    pub fn with_profile(&self, name: Option<&str>) -> Result<Self, String> {
        let Some(name) = name else {
            return Ok(self.clone());
        };
        let profile = self.profiles.get(name).ok_or_else(|| {
            let known = self.profiles.keys().cloned().collect::<Vec<_>>();
            if known.is_empty() {
                format!("no language_check profile `{name}` is configured")
            } else {
                format!(
                    "no language_check profile `{name}` is configured (known: {})",
                    known.join(", ")
                )
            }
        })?;
        Ok(self.overlay(profile))
    }

    fn overlay(&self, profile: &LanguageCheckProfile) -> Self {
        let mut config = self.clone();
        macro_rules! set {
            ($($field:ident),*) => {$(
                if let Some(value) = &profile.$field {
                    config.$field = value.clone();
                }
            )*};
        }
        macro_rules! set_option {
            ($($field:ident),*) => {$(
                if let Some(value) = &profile.$field {
                    config.$field = Some(value.clone());
                }
            )*};
        }
        set_option!(endpoint, username, api_key_env, mother_tongue);
        set!(
            language,
            preferred_variants,
            picky,
            enabled_rules,
            disabled_rules,
            enabled_categories,
            disabled_categories,
            dictionary,
            dictionary_files,
            ignore_paths,
            ignore_patterns,
            ignore_syntax
        );
        config
    }

    /// The compiled `ignore_patterns`.
    ///
    /// # Errors
    ///
    /// Names an invalid pattern.
    pub fn compiled_patterns(&self) -> Result<Vec<Regex>, String> {
        self.ignore_patterns
            .iter()
            .map(|pattern| {
                Regex::new(pattern).map_err(|error| {
                    format!("language_check.ignore_patterns has an invalid pattern `{pattern}`: {error}")
                })
            })
            .collect()
    }

    /// Whether `ignore_paths` excludes the vault path.
    ///
    /// # Errors
    ///
    /// Names an invalid glob.
    pub fn ignores_path(&self, path: &str) -> Result<bool, String> {
        for pattern in &self.ignore_paths {
            let glob = globset::Glob::new(pattern).map_err(|error| {
                format!("language_check.ignore_paths has an invalid glob `{pattern}`: {error}")
            })?;
            if glob.compile_matcher().is_match(path) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn ignores_syntax(&self, kind: &str) -> bool {
        self.ignore_syntax.iter().any(|entry| entry == kind)
    }
}

fn validate_endpoint(endpoint: &str) -> Result<(), String> {
    let lower = endpoint.trim().to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return Err(format!(
            "language_check.endpoint must be an http(s) URL (found `{endpoint}`)"
        ));
    }
    if endpoint.contains('@') {
        return Err(
            "language_check.endpoint must not carry credentials; use username and api_key_env"
                .to_string(),
        );
    }
    Ok(())
}

fn validate_lists(config: &LanguageCheckConfig, prefix: &str) -> Result<(), String> {
    for kind in &config.ignore_syntax {
        if !IGNORABLE_SYNTAX.contains(&kind.as_str()) {
            return Err(format!(
                "{prefix}.ignore_syntax has an unknown kind `{kind}` (known: {})",
                IGNORABLE_SYNTAX.join(", ")
            ));
        }
    }
    config.compiled_patterns()?;
    config.ignores_path("")?;
    for path in &config.dictionary_files {
        if path.trim().is_empty() || path.split(['/', '\\']).any(|part| part == "..") {
            return Err(format!(
                "{prefix}.dictionary_files entries must be vault paths (found `{path}`)"
            ));
        }
    }
    Ok(())
}

/// Words from a dictionary file: one per line, `- word` list items too;
/// blank lines, `#` comment lines, and frontmatter are skipped.
#[must_use]
pub fn parse_dictionary_file(text: &str) -> Vec<String> {
    let body = frontmatter_end(text).map_or(text, |end| &text[end..]);
    body.lines()
        .map(str::trim)
        .map(|line| {
            line.strip_prefix("- ")
                .or_else(|| line.strip_prefix("* "))
                .unwrap_or(line)
                .trim()
        })
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(ToString::to_string)
        .collect()
}

fn frontmatter_end(text: &str) -> Option<usize> {
    let rest = text
        .strip_prefix("---\n")
        .or_else(|| text.strip_prefix("---\r\n"))?;
    let start = text.len() - rest.len();
    let mut offset = start;
    for line in rest.split_inclusive('\n') {
        offset += line.len();
        if matches!(line.trim_end(), "---" | "...") {
            return Some(offset);
        }
    }
    None
}

/// Checking options a note sets for itself in its frontmatter.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct NoteCheckOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub picky: Option<bool>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub dictionary: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub disabled_rules: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub disabled_categories: Vec<String>,
}

impl NoteCheckOptions {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }
}

/// The per-note options in `frontmatter`: the native `language_property`
/// first, then the selected adapters' properties.
#[must_use]
pub fn note_check_options(
    frontmatter: Option<&yaml_serde::Value>,
    config: &LanguageCheckConfig,
) -> NoteCheckOptions {
    let mut options = NoteCheckOptions::default();
    let Some(yaml_serde::Value::Mapping(map)) = frontmatter else {
        return options;
    };
    let string = |key: &str| match map.get(key) {
        Some(yaml_serde::Value::String(value)) if !value.trim().is_empty() => {
            Some(value.trim().to_string())
        }
        _ => None,
    };
    let strings = |key: &str| match map.get(key) {
        Some(yaml_serde::Value::Sequence(items)) => items
            .iter()
            .filter_map(|item| item.as_str().map(|value| value.trim().to_string()))
            .filter(|value| !value.is_empty())
            .collect::<Vec<_>>(),
        Some(yaml_serde::Value::String(value)) if !value.trim().is_empty() => {
            vec![value.trim().to_string()]
        }
        _ => Vec::new(),
    };
    if !config.language_property.trim().is_empty() {
        options.language = string(config.language_property.trim());
    }
    if config
        .property_adapters
        .iter()
        .any(|adapter| adapter == "languagetool")
    {
        // LanguageTool 1.6.0 `main.ts` `getEditorSettings`: `lt-language`
        // (legacy `lt_language`) replaces the language, `lt-picky` the
        // level, and the lists extend the configured ones.
        if options.language.is_none() {
            options.language = string("lt-language").or_else(|| string("lt_language"));
        }
        if let Some(yaml_serde::Value::Bool(picky)) = map.get("lt-picky") {
            options.picky = Some(*picky);
        }
        options.dictionary = strings("lt-dictionary");
        options.disabled_rules = strings("lt-disabledRules");
        options.disabled_categories = strings("lt-disabledCategories");
    }
    options
}

/// How a piece of a note is sent to the checker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SegmentKind {
    /// Prose to check.
    Text,
    /// Syntax the checker only reads as `interpret_as`.
    Markup { interpret_as: String },
}

/// A byte range of the note and how it is sent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Segment {
    pub range: Range<usize>,
    #[serde(flatten)]
    pub kind: SegmentKind,
}

impl Segment {
    #[must_use]
    pub fn is_text(&self) -> bool {
        matches!(self.kind, SegmentKind::Text)
    }
}

/// A note as annotated text: segments covering every byte, in order.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct CheckableNote {
    pub segments: Vec<Segment>,
    /// The note's frontmatter, for per-note options.
    #[serde(skip)]
    pub frontmatter: Option<yaml_serde::Value>,
}

impl CheckableNote {
    /// Whether the note has any prose to check.
    #[must_use]
    pub fn has_text(&self, source: &str) -> bool {
        self.segments
            .iter()
            .any(|segment| segment.is_text() && !source[segment.range.clone()].trim().is_empty())
    }

    /// Whether `range` lies wholly in prose, so replacing it cannot touch
    /// syntax.
    #[must_use]
    pub fn is_text_range(&self, range: &Range<usize>) -> bool {
        let mut covered = range.start;
        for segment in &self.segments {
            if segment.range.end <= covered {
                continue;
            }
            if segment.range.start > covered || !segment.is_text() {
                return false;
            }
            covered = segment.range.end;
            if covered >= range.end {
                return true;
            }
        }
        range.is_empty()
    }

    /// Whether `offset` falls in a prose segment.
    #[must_use]
    pub fn is_text_at(&self, offset: usize) -> bool {
        self.segments
            .iter()
            .any(|segment| segment.is_text() && segment.range.contains(&offset))
    }
}

/// What kind of exclusion a range is, which decides its `interpret_as`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Exclusion {
    /// Read as [`PLACEHOLDER`]: inline content standing in for a word.
    Placeholder,
    /// Read as nothing.
    Silent,
}

fn patterns() -> &'static [(Regex, Exclusion)] {
    static PATTERNS: OnceLock<Vec<(Regex, Exclusion)>> = OnceLock::new();
    PATTERNS.get_or_init(|| {
        [
            // Bare URLs and e-mail addresses.
            (
                r"\b[a-zA-Z][a-zA-Z0-9+.-]*://[^\s<>()\[\]]+",
                Exclusion::Placeholder,
            ),
            (r"\b[\w.+-]+@[\w-]+(?:\.[\w-]+)+\b", Exclusion::Placeholder),
            // Obsidian tags: `#` after whitespace or at a line start.
            (
                r"(?m)(?:^|[\s(])(#[\p{L}\p{N}_/-]*[\p{L}_/-][\p{L}\p{N}_/-]*)",
                Exclusion::Placeholder,
            ),
            // Block ids at a line end.
            (r"(?m)\s(\^[A-Za-z0-9-]+)[ \t]*$", Exclusion::Silent),
            // Dataview inline field keys at a line start and in brackets.
            (
                r"(?m)^[ \t>*+-]*(?:\[[ xX]\][ \t]*)?([\p{L}\p{N}_ -]*[\p{L}\p{N}_-]::)",
                Exclusion::Silent,
            ),
            (
                r"[\[(]([\p{L}\p{N}_ -]*[\p{L}\p{N}_-]::)",
                Exclusion::Silent,
            ),
            // Callout markers.
            (
                r"(?m)^[ \t]*(?:>[ \t]*)+(\[![^\]\n]+\][+-]?)",
                Exclusion::Silent,
            ),
            // Templater and other template expressions.
            (r"(?s)<%.*?%>", Exclusion::Placeholder),
            (r"\{\{[^{}\n]*\}\}", Exclusion::Placeholder),
        ]
        .into_iter()
        .map(|(pattern, exclusion)| (Regex::new(pattern).expect("valid pattern"), exclusion))
        .collect()
    })
}

/// The ranges of `source` the regex excludes: the first capture group if
/// there is one, the whole match otherwise.
fn pattern_ranges(regex: &Regex, source: &str) -> Vec<Range<usize>> {
    regex
        .captures_iter(source)
        .filter_map(|captures| captures.get(1).or_else(|| captures.get(0)))
        .map(|found| found.range())
        .filter(|range| !range.is_empty())
        .collect()
}

/// Split `source` into prose to check and markup.
///
/// Prose is the text of paragraphs, headings, list items, block quotes,
/// table cells, link labels, and footnotes; `config.ignore_syntax` drops
/// whole kinds of those. Code, math, HTML, frontmatter, images, comments,
/// URLs, tags, block ids, inline field keys, callout markers, template
/// expressions, wikilinks without an alias, generated navigation regions,
/// and `ignore_patterns` matches are markup.
///
/// # Errors
///
/// Names an invalid `ignore_patterns` entry.
#[allow(clippy::too_many_lines)]
pub fn checkable_note(
    source: &str,
    config: &LanguageCheckConfig,
    navigation: &NavigationConfig,
) -> Result<CheckableNote, String> {
    let options = parser_options();
    let mut text: Vec<Range<usize>> = Vec::new();
    let mut boundaries: BTreeSet<usize> = BTreeSet::new();
    let mut excluded: Vec<(Range<usize>, Exclusion)> = Vec::new();
    let mut frontmatter = None;
    // Inline code, math, autolinks, and wikilinks without an alias.
    let mut parsed_placeholders: Vec<Range<usize>> = Vec::new();
    // Depth of containers whose text is not prose.
    let mut skip_depth = 0usize;
    let ignore_headings = config.ignores_syntax("headings");
    let ignore_quotes = config.ignores_syntax("blockquotes");
    let ignore_tables = config.ignores_syntax("tables");
    let ignore_link_text = config.ignores_syntax("link_text");
    let ignore_footnotes = config.ignores_syntax("footnotes");

    for (event, range) in Parser::new_ext(source, options).into_offset_iter() {
        match &event {
            Event::Start(tag) => {
                if is_block(tag) {
                    boundaries.insert(range.start);
                }
                let skipped = match tag {
                    Tag::CodeBlock(_) | Tag::HtmlBlock | Tag::Image { .. } => true,
                    Tag::MetadataBlock(_) => {
                        frontmatter = yaml_serde::from_str(
                            source[range.clone()]
                                .trim_start_matches("---")
                                .trim_end()
                                .trim_end_matches("---")
                                .trim_end_matches("..."),
                        )
                        .ok();
                        true
                    }
                    Tag::Heading { .. } => ignore_headings,
                    Tag::BlockQuote(_) => ignore_quotes,
                    Tag::Table(_) => ignore_tables,
                    Tag::FootnoteDefinition(_) => ignore_footnotes,
                    Tag::Link { link_type, .. } => {
                        if matches!(
                            link_type,
                            LinkType::WikiLink { has_pothole: false }
                                | LinkType::Autolink
                                | LinkType::Email
                        ) {
                            excluded.push((range.clone(), Exclusion::Placeholder));
                            parsed_placeholders.push(range.clone());
                            true
                        } else {
                            ignore_link_text
                        }
                    }
                    _ => false,
                };
                if skipped || skip_depth > 0 {
                    skip_depth += 1;
                }
            }
            Event::End(tag_end) => {
                if is_block_end(*tag_end) {
                    boundaries.insert(range.end);
                }
                skip_depth = skip_depth.saturating_sub(1);
            }
            Event::Text(_) | Event::SoftBreak if skip_depth == 0 => {
                text.push(range.clone());
            }
            Event::Code(_) | Event::InlineMath(_) if skip_depth == 0 => {
                excluded.push((range.clone(), Exclusion::Placeholder));
                parsed_placeholders.push(range.clone());
            }
            Event::DisplayMath(_) | Event::Rule => {
                boundaries.insert(range.start);
                boundaries.insert(range.end);
            }
            _ => {}
        }
    }

    for comment in scan_comment_regions(source, options) {
        excluded.push((comment, Exclusion::Silent));
    }
    for marker in parse_navigation_markers(source, navigation).markers {
        if marker.form == MarkerForm::Region {
            excluded.push((marker.owned, Exclusion::Silent));
        }
    }
    for (regex, exclusion) in patterns() {
        for range in pattern_ranges(regex, source) {
            excluded.push((range, *exclusion));
        }
    }
    for regex in config.compiled_patterns()? {
        for found in regex.find_iter(source) {
            if !found.range().is_empty() {
                excluded.push((found.range(), Exclusion::Placeholder));
            }
        }
    }

    let text = merge(text);
    // Pattern matches outside prose, such as a link's destination URL, are
    // syntax already and read as nothing, not as a placeholder word.
    excluded.retain(|(range, exclusion)| {
        *exclusion == Exclusion::Silent
            || text
                .iter()
                .any(|prose| prose.start < range.end && range.start < prose.end)
            || parsed_placeholders.contains(range)
    });
    let text = subtract(&text, &excluded);
    Ok(CheckableNote {
        segments: segments(source, &text, &boundaries, &excluded),
        frontmatter,
    })
}

fn is_block(tag: &Tag<'_>) -> bool {
    matches!(
        tag,
        Tag::Paragraph
            | Tag::Heading { .. }
            | Tag::BlockQuote(_)
            | Tag::CodeBlock(_)
            | Tag::HtmlBlock
            | Tag::List(_)
            | Tag::Item
            | Tag::FootnoteDefinition(_)
            | Tag::Table(_)
            | Tag::TableHead
            | Tag::TableRow
            | Tag::TableCell
            | Tag::MetadataBlock(_)
            | Tag::DefinitionList
            | Tag::DefinitionListTitle
            | Tag::DefinitionListDefinition
    )
}

fn is_block_end(tag: TagEnd) -> bool {
    matches!(
        tag,
        TagEnd::Paragraph
            | TagEnd::Heading(_)
            | TagEnd::BlockQuote(_)
            | TagEnd::CodeBlock
            | TagEnd::HtmlBlock
            | TagEnd::List(_)
            | TagEnd::Item
            | TagEnd::FootnoteDefinition
            | TagEnd::Table
            | TagEnd::TableHead
            | TagEnd::TableRow
            | TagEnd::TableCell
            | TagEnd::MetadataBlock(_)
            | TagEnd::DefinitionList
            | TagEnd::DefinitionListTitle
            | TagEnd::DefinitionListDefinition
    )
}

fn merge(mut ranges: Vec<Range<usize>>) -> Vec<Range<usize>> {
    ranges.sort_by_key(|range| (range.start, range.end));
    let mut merged: Vec<Range<usize>> = Vec::new();
    for range in ranges {
        match merged.last_mut() {
            Some(last) if range.start <= last.end => last.end = last.end.max(range.end),
            _ => merged.push(range),
        }
    }
    merged
}

fn subtract(text: &[Range<usize>], excluded: &[(Range<usize>, Exclusion)]) -> Vec<Range<usize>> {
    let cuts = merge(excluded.iter().map(|(range, _)| range.clone()).collect());
    let mut result = Vec::new();
    for range in text {
        let mut start = range.start;
        for cut in &cuts {
            if cut.end <= start || cut.start >= range.end {
                continue;
            }
            if cut.start > start {
                result.push(start..cut.start);
            }
            start = start.max(cut.end);
        }
        if start < range.end {
            result.push(start..range.end);
        }
    }
    result
}

/// Text segments for `text`, and markup segments for the gaps between them,
/// each read as a placeholder, a paragraph break, a line break, or nothing.
fn segments(
    source: &str,
    text: &[Range<usize>],
    boundaries: &BTreeSet<usize>,
    excluded: &[(Range<usize>, Exclusion)],
) -> Vec<Segment> {
    let mut segments = Vec::new();
    let mut cursor = 0;
    let gap = |segments: &mut Vec<Segment>, gap: Range<usize>| {
        if gap.is_empty() {
            return;
        }
        let interpret_as = interpret_gap(source, &gap, boundaries, excluded);
        segments.push(Segment {
            range: gap,
            kind: SegmentKind::Markup { interpret_as },
        });
    };
    for range in text {
        gap(&mut segments, cursor..range.start);
        segments.push(Segment {
            range: range.clone(),
            kind: SegmentKind::Text,
        });
        cursor = range.end;
    }
    gap(&mut segments, cursor..source.len());
    segments
}

fn interpret_gap(
    source: &str,
    gap: &Range<usize>,
    boundaries: &BTreeSet<usize>,
    excluded: &[(Range<usize>, Exclusion)],
) -> String {
    let boundary = boundaries.range(gap.start..=gap.end).next().copied();
    let placeholder = excluded
        .iter()
        .filter(|(range, exclusion)| {
            *exclusion == Exclusion::Placeholder && range.start < gap.end && gap.start < range.end
        })
        .map(|(range, _)| range.start.max(gap.start))
        .min();
    let newline = source[gap.clone()].contains('\n');
    let has_boundary = boundary.is_some_and(|at| at > 0 && at < source.len())
        || source[gap.clone()].contains("\n\n");
    match (placeholder, has_boundary) {
        (Some(at), true) if boundary.is_some_and(|boundary| boundary <= at) => {
            format!("\n\n{PLACEHOLDER}")
        }
        (Some(_), true) => format!("{PLACEHOLDER}\n\n"),
        (Some(_), false) if newline => format!("{PLACEHOLDER}\n"),
        (Some(_), false) => PLACEHOLDER.to_string(),
        (None, true) => "\n\n".to_string(),
        (None, false) if newline => "\n".to_string(),
        (None, false) => {
            // Syntax between words, such as `**` or a link's `](url)`,
            // reads as nothing, but a gap that separated words reads as a
            // space.
            if source[gap.clone()].chars().any(char::is_whitespace) {
                " ".to_string()
            } else {
                String::new()
            }
        }
    }
}

/// One request's worth of a note: a contiguous byte range and its
/// segments.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CheckChunk {
    pub range: Range<usize>,
    pub segments: Vec<Segment>,
}

/// A LanguageTool annotation, serialized into the `data` parameter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum Annotation<'a> {
    Text {
        text: &'a str,
    },
    Markup {
        markup: &'a str,
        #[serde(rename = "interpretAs", skip_serializing_if = "str::is_empty")]
        interpret_as: &'a str,
    },
}

impl CheckChunk {
    /// The chunk as LanguageTool's `data` value:
    /// `{"annotation":[{"text":…},{"markup":…,"interpretAs":…}]}`.
    #[must_use]
    pub fn data(&self, source: &str) -> String {
        let annotation = self
            .segments
            .iter()
            .map(|segment| match &segment.kind {
                SegmentKind::Text => Annotation::Text {
                    text: &source[segment.range.clone()],
                },
                SegmentKind::Markup { interpret_as } => Annotation::Markup {
                    markup: &source[segment.range.clone()],
                    interpret_as,
                },
            })
            .collect::<Vec<_>>();
        serde_json::json!({ "annotation": annotation }).to_string()
    }

    /// The UTF-16 length of the chunk's original text.
    #[must_use]
    pub fn utf16_len(&self, source: &str) -> usize {
        utf16_len(&source[self.range.clone()])
    }

    /// The byte range of the note for a checker's `offset` and `length`, in
    /// UTF-16 code units from the chunk's start; `None` past the chunk or
    /// inside a character.
    #[must_use]
    pub fn byte_range(&self, source: &str, offset: usize, length: usize) -> Option<Range<usize>> {
        let text = &source[self.range.clone()];
        let start = utf16_to_byte(text, offset)?;
        let end = utf16_to_byte(text, offset.checked_add(length)?)?;
        Some(self.range.start + start..self.range.start + end)
    }
}

#[must_use]
pub fn utf16_len(text: &str) -> usize {
    text.chars().map(char::len_utf16).sum()
}

/// The byte offset of a UTF-16 offset into `text`; `None` past the end or
/// between the halves of a surrogate pair.
#[must_use]
pub fn utf16_to_byte(text: &str, offset: usize) -> Option<usize> {
    let mut units = 0;
    for (index, ch) in text.char_indices() {
        if units == offset {
            return Some(index);
        }
        units += ch.len_utf16();
        if units > offset {
            return None;
        }
    }
    (units == offset).then_some(text.len())
}

/// Split a note into requests of at most `max_chars` UTF-16 code units,
/// breaking at paragraph boundaries where possible and inside a long
/// paragraph at whitespace. Chunks without prose are dropped.
#[must_use]
pub fn chunk_note(source: &str, note: &CheckableNote, max_chars: usize) -> Vec<CheckChunk> {
    let max_chars = max_chars.max(1);
    let mut pieces: Vec<Segment> = Vec::new();
    for segment in &note.segments {
        if utf16_len(&source[segment.range.clone()]) <= max_chars {
            pieces.push(segment.clone());
            continue;
        }
        for range in split_long(source, segment.range.clone(), max_chars) {
            pieces.push(Segment {
                range,
                kind: segment.kind.clone(),
            });
        }
    }

    let mut chunks: Vec<CheckChunk> = Vec::new();
    let mut current: Vec<Segment> = Vec::new();
    let mut current_len = 0;
    // Where the current chunk may end: after a paragraph break.
    let mut last_break: Option<usize> = None;
    for piece in pieces {
        let len = utf16_len(&source[piece.range.clone()]);
        if current_len + len > max_chars && !current.is_empty() {
            let split = last_break.unwrap_or(current.len());
            let rest = current.split_off(split);
            chunks.push(chunk_of(current));
            current = rest;
            current_len = current
                .iter()
                .map(|segment| utf16_len(&source[segment.range.clone()]))
                .sum();
            last_break = None;
        }
        let is_break = matches!(
            &piece.kind,
            SegmentKind::Markup { interpret_as } if interpret_as.contains("\n\n")
        );
        current_len += len;
        current.push(piece);
        if is_break {
            last_break = Some(current.len());
        }
        // A chunk still too long after a paragraph split is cut here.
        while current_len > max_chars && current.len() > 1 {
            let rest = current.split_off(current.len() - 1);
            chunks.push(chunk_of(current));
            current = rest;
            current_len = len;
            last_break = None;
        }
    }
    if !current.is_empty() {
        chunks.push(chunk_of(current));
    }
    chunks.retain(|chunk| {
        chunk
            .segments
            .iter()
            .any(|segment| segment.is_text() && !source[segment.range.clone()].trim().is_empty())
    });
    chunks
}

fn chunk_of(segments: Vec<Segment>) -> CheckChunk {
    let start = segments.first().map_or(0, |segment| segment.range.start);
    let end = segments.last().map_or(start, |segment| segment.range.end);
    CheckChunk {
        range: start..end,
        segments,
    }
}

/// `range` cut into pieces of at most `max_chars` UTF-16 code units, after
/// the last whitespace before the limit where there is one.
fn split_long(source: &str, range: Range<usize>, max_chars: usize) -> Vec<Range<usize>> {
    let mut pieces = Vec::new();
    let mut start = range.start;
    while start < range.end {
        let text = &source[start..range.end];
        if utf16_len(text) <= max_chars {
            pieces.push(start..range.end);
            break;
        }
        let mut units = 0;
        let mut limit = text.len();
        let mut last_space = None;
        for (index, ch) in text.char_indices() {
            if units + ch.len_utf16() > max_chars {
                limit = index;
                break;
            }
            units += ch.len_utf16();
            if ch.is_whitespace() {
                last_space = Some(index + ch.len_utf8());
            }
        }
        let cut = last_space.filter(|cut| *cut > 0).unwrap_or(limit).max(
            text.chars().next().map_or(1, char::len_utf8), // always progress
        );
        pieces.push(start..start + cut);
        start += cut;
    }
    pieces
}

/// How a diagnostic is classed: spelling, grammar, style, or other.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticClass {
    Spelling,
    Grammar,
    Style,
    Other,
}

/// Class a match as LanguageTool 1.6.0's `lintClass` (`helpers.ts`) does:
/// spelling for `TYPOS` and the newer spelling rules, style for the style
/// categories, grammar for `GRAMMAR`, other otherwise.
#[must_use]
pub fn diagnostic_class(category_id: &str, rule_id: &str, issue_type: &str) -> DiagnosticClass {
    if rule_id.contains("SPELLING")
        || (rule_id.starts_with("QB_NEW_EN_") && rule_id.contains("ORTHOGRAPHY"))
        || category_id == "TYPOS"
        || issue_type == "misspelling"
    {
        return DiagnosticClass::Spelling;
    }
    match category_id {
        "COLLOQUIALISMS" | "REDUNDANCY" | "STYLE" | "SYNONYMS" | "TYPOGRAPHY" => {
            DiagnosticClass::Style
        }
        "GRAMMAR" => DiagnosticClass::Grammar,
        _ => DiagnosticClass::Other,
    }
}

/// One replacement to apply: the byte range, the text it must still read,
/// and what replaces it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SuggestionEdit {
    /// The diagnostic the edit comes from.
    pub id: String,
    pub start: usize,
    pub end: usize,
    pub expected: String,
    pub replacement: String,
}

/// Why an accepted edit was not applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EditRejection {
    /// The note no longer reads the expected text there.
    Stale,
    /// It overlaps another accepted edit; neither is applied.
    Overlap,
}

/// The edits of one note that apply and those that do not.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SuggestionPlan {
    pub text: String,
    pub applied: Vec<SuggestionEdit>,
    pub rejected: Vec<(SuggestionEdit, EditRejection)>,
}

/// Apply `edits` to `source`. An edit whose range no longer reads its
/// expected text is stale; edits that overlap each other are all rejected,
/// since applying either would change what the other was checked against.
/// The rest apply together.
#[must_use]
pub fn plan_suggestion_edits(source: &str, edits: &[SuggestionEdit]) -> SuggestionPlan {
    let mut ordered: Vec<&SuggestionEdit> = edits.iter().collect();
    ordered.sort_by_key(|edit| (edit.start, edit.end));
    let mut overlapping = vec![false; ordered.len()];
    for index in 0..ordered.len() {
        for other in index + 1..ordered.len() {
            let (a, b) = (ordered[index], ordered[other]);
            if b.start >= a.end && !(a.start == a.end && b.start == a.start) {
                break;
            }
            overlapping[index] = true;
            overlapping[other] = true;
        }
    }
    let mut plan = SuggestionPlan::default();
    let mut output = String::with_capacity(source.len());
    let mut cursor = 0;
    for (edit, overlaps) in ordered.into_iter().zip(overlapping) {
        if overlaps {
            plan.rejected.push((edit.clone(), EditRejection::Overlap));
            continue;
        }
        if edit.start > edit.end || source.get(edit.start..edit.end) != Some(&edit.expected) {
            plan.rejected.push((edit.clone(), EditRejection::Stale));
            continue;
        }
        output.push_str(&source[cursor..edit.start]);
        output.push_str(&edit.replacement);
        cursor = edit.end;
        plan.applied.push(edit.clone());
    }
    output.push_str(&source[cursor..]);
    plan.text = output;
    plan
}

/// A stable id for a diagnostic: its note, range, rule, and text.
#[must_use]
pub fn diagnostic_id(path: &str, range: &Range<usize>, rule_id: &str, text: &str) -> String {
    let mut hasher = blake3::Hasher::new();
    for part in [
        path,
        &range.start.to_string(),
        &range.end.to_string(),
        rule_id,
        text,
    ] {
        hasher.update(part.as_bytes());
        hasher.update(&[0]);
    }
    hasher.finalize().to_hex()[..12].to_string()
}

/// The content hash reports carry, so suggestions are applied only to the
/// text they were found in.
#[must_use]
pub fn content_hash(text: &str) -> String {
    blake3::hash(text.as_bytes()).to_hex().to_string()
}

/// 1-based line and column (in characters) of a byte offset.
#[must_use]
pub fn line_column(source: &str, offset: usize) -> (usize, usize) {
    let before = &source[..offset.min(source.len())];
    let line = before.matches('\n').count() + 1;
    let line_start = before.rfind('\n').map_or(0, |index| index + 1);
    (line, before[line_start..].chars().count() + 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prose(source: &str) -> Vec<&str> {
        let note = checkable_note(
            source,
            &LanguageCheckConfig::default(),
            &NavigationConfig::default(),
        )
        .expect("checkable");
        note.segments
            .iter()
            .filter(|segment| segment.is_text())
            .map(|segment| &source[segment.range.clone()])
            .filter(|text| !text.trim().is_empty())
            .collect()
    }

    fn assert_covers(source: &str, note: &CheckableNote) {
        let mut cursor = 0;
        for segment in &note.segments {
            assert_eq!(segment.range.start, cursor, "segments are contiguous");
            cursor = segment.range.end;
        }
        assert_eq!(cursor, source.len(), "segments cover the note");
    }

    #[test]
    fn excludes_frontmatter_code_math_and_urls() {
        let source = "---\ntitle: Teh note\n---\n# A heading\n\nSome `codez` and $x^2$ at https://exmaple.com/teh here.\n\n```\nteh code\n```\n\n$$\nteh\n$$\n";
        let text = prose(source);
        assert_eq!(
            text,
            vec!["A heading", "Some ", " and ", " at ", " here."],
            "{text:?}"
        );
        let note = checkable_note(
            source,
            &LanguageCheckConfig::default(),
            &NavigationConfig::default(),
        )
        .expect("checkable");
        assert_covers(source, &note);
        assert_eq!(
            note.frontmatter
                .as_ref()
                .and_then(|value| value.get("title"))
                .and_then(|value| value.as_str()),
            Some("Teh note")
        );
        let code = note
            .segments
            .iter()
            .find(|segment| source[segment.range.clone()] == *"`codez`")
            .expect("inline code segment");
        assert_eq!(
            code.kind,
            SegmentKind::Markup {
                interpret_as: PLACEHOLDER.to_string()
            }
        );
    }

    #[test]
    fn excludes_obsidian_syntax() {
        let source = "Text with #tag and [[Target]] or [[Target|an alias]] %%hidden teh%% end ^blockid\nstatus:: done\n> [!note] Callout title\n> Body <% tp.date.now() %> and {{VALUE}}.\n![alt teh](image.png)\n";
        let text = prose(source).join("|");
        assert!(!text.contains("#tag"), "{text}");
        assert!(!text.contains("Target"), "{text}");
        assert!(text.contains("an alias"), "{text}");
        assert!(!text.contains("hidden"), "{text}");
        assert!(!text.contains("blockid"), "{text}");
        assert!(!text.contains("status"), "{text}");
        assert!(text.contains("done"), "{text}");
        assert!(!text.contains("[!note]"), "{text}");
        assert!(text.contains("Callout title"), "{text}");
        assert!(!text.contains("tp.date"), "{text}");
        assert!(!text.contains("VALUE"), "{text}");
        assert!(!text.contains("alt teh"), "{text}");
    }

    #[test]
    fn excludes_generated_regions_and_configured_syntax() {
        let source = "# Folder\n\n%% Begin Waypoint %%\n- [[Child teh]]\n- Plain teh text\n%% End Waypoint %%\n\n> quoted teh\n\n| a | b |\n|---|---|\n| teh | x |\n\nSecret ABC-123 here.\n";
        let all = prose(source).join("|");
        assert!(!all.contains("Plain teh"), "{all}");
        assert!(all.contains("quoted teh"), "{all}");
        let config = LanguageCheckConfig {
            ignore_syntax: vec!["headings".into(), "blockquotes".into(), "tables".into()],
            ignore_patterns: vec![r"[A-Z]{3}-\d+".into()],
            ..LanguageCheckConfig::default()
        };
        let note =
            checkable_note(source, &config, &NavigationConfig::default()).expect("checkable");
        assert_covers(source, &note);
        let text = note
            .segments
            .iter()
            .filter(|segment| segment.is_text())
            .map(|segment| &source[segment.range.clone()])
            .collect::<String>();
        assert!(!text.contains("Folder"), "{text}");
        assert!(!text.contains("quoted"), "{text}");
        assert!(!text.contains("teh | x"), "{text}");
        assert!(!text.contains("ABC-123"), "{text}");
        assert!(text.contains("Secret"), "{text}");
    }

    #[test]
    fn paragraph_breaks_and_inline_markup_read_naturally() {
        let source = "First **bold** line.\n\nSecond [label](https://example.com) line.\n";
        let note = checkable_note(
            source,
            &LanguageCheckConfig::default(),
            &NavigationConfig::default(),
        )
        .expect("checkable");
        let chunk = &chunk_note(source, &note, 10_000)[0];
        let data: serde_json::Value = serde_json::from_str(&chunk.data(source)).expect("json");
        let annotation = data["annotation"].as_array().expect("annotation");
        let rebuilt = annotation
            .iter()
            .map(|item| {
                item.get("text")
                    .or_else(|| item.get("markup"))
                    .and_then(serde_json::Value::as_str)
                    .expect("text or markup")
            })
            .collect::<String>();
        assert_eq!(rebuilt, &source[chunk.range.clone()]);
        let interpreted = annotation
            .iter()
            .map(|item| {
                item.get("text")
                    .or_else(|| item.get("interpretAs"))
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("")
            })
            .collect::<String>();
        assert_eq!(
            interpreted.trim_end(),
            "First bold line.\n\nSecond label line."
        );
    }

    #[test]
    fn utf16_offsets_map_to_bytes() {
        let source = "Grüße 😀 aus Köln. Teh end.";
        let note = checkable_note(
            source,
            &LanguageCheckConfig::default(),
            &NavigationConfig::default(),
        )
        .expect("checkable");
        let chunk = &chunk_note(source, &note, 10_000)[0];
        // "Teh" starts after "Grüße 😀 aus Köln. ": the emoji is two UTF-16
        // units.
        let offset = utf16_len("Grüße 😀 aus Köln. ");
        let range = chunk.byte_range(source, offset, 3).expect("range");
        assert_eq!(&source[range], "Teh");
        // Inside the surrogate pair.
        assert_eq!(chunk.byte_range(source, utf16_len("Grüße ") + 1, 1), None);
        assert_eq!(chunk.byte_range(source, 1_000, 1), None);
    }

    #[test]
    fn long_notes_split_at_paragraphs_then_whitespace() {
        let paragraph = "word ".repeat(30);
        let source = format!("{paragraph}\n\n{paragraph}\n\n{}", "long ".repeat(100));
        let note = checkable_note(
            &source,
            &LanguageCheckConfig::default(),
            &NavigationConfig::default(),
        )
        .expect("checkable");
        let chunks = chunk_note(&source, &note, 200);
        assert!(chunks.len() >= 4, "{}", chunks.len());
        let mut cursor = chunks[0].range.start;
        for chunk in &chunks {
            assert!(chunk.utf16_len(&source) <= 200, "{chunk:?}");
            assert!(chunk.range.start >= cursor);
            cursor = chunk.range.end;
        }
        // The first two paragraphs fit and break at the paragraph boundary.
        assert!(source[chunks[0].range.clone()].starts_with("word"));
        assert!(!source[chunks[0].range.clone()].contains("long"));
    }

    #[test]
    fn text_range_checks_refuse_markup() {
        let source = "A **bold** claim.";
        let note = checkable_note(
            source,
            &LanguageCheckConfig::default(),
            &NavigationConfig::default(),
        )
        .expect("checkable");
        assert!(note.is_text_range(&(4..8)));
        assert!(!note.is_text_range(&(0..10)));
        assert!(note.is_text_at(0));
        assert!(!note.is_text_at(2));
    }

    #[test]
    fn per_note_options_read_native_and_languagetool_properties() {
        let yaml: yaml_serde::Value = yaml_serde::from_str(
            "lt-language: de-DE\nlt-picky: true\nlt-dictionary: [Wikilink]\nlt-disabledRules: [GERMAN_SPELLER_RULE]\nlt-disabledCategories: STYLE\n",
        )
        .expect("yaml");
        let config = LanguageCheckConfig::default();
        let options = note_check_options(Some(&yaml), &config);
        assert_eq!(options.language.as_deref(), Some("de-DE"));
        assert_eq!(options.picky, Some(true));
        assert_eq!(options.dictionary, vec!["Wikilink"]);
        assert_eq!(options.disabled_rules, vec!["GERMAN_SPELLER_RULE"]);
        assert_eq!(options.disabled_categories, vec!["STYLE"]);

        let legacy: yaml_serde::Value =
            yaml_serde::from_str("lt_language: en-GB\nlang: fr\n").expect("yaml");
        assert_eq!(
            note_check_options(Some(&legacy), &config)
                .language
                .as_deref(),
            Some("fr"),
            "the native property wins"
        );
        let without = LanguageCheckConfig {
            language_property: String::new(),
            property_adapters: Vec::new(),
            ..config
        };
        assert!(note_check_options(Some(&yaml), &without).is_empty());
    }

    #[test]
    fn profiles_replace_settings_and_validation_names_errors() {
        let mut config = LanguageCheckConfig {
            endpoint: Some("http://localhost:8081".into()),
            disabled_rules: vec!["A".into()],
            ..LanguageCheckConfig::default()
        };
        config.profiles.insert(
            "de".into(),
            LanguageCheckProfile {
                language: Some("de-DE".into()),
                disabled_rules: Some(vec!["B".into()]),
                ..LanguageCheckProfile::default()
            },
        );
        config.validate().expect("valid");
        let applied = config.with_profile(Some("de")).expect("profile");
        assert_eq!(applied.language, "de-DE");
        assert_eq!(applied.disabled_rules, vec!["B"]);
        assert_eq!(applied.endpoint, config.endpoint);
        assert!(config
            .with_profile(Some("missing"))
            .unwrap_err()
            .contains("known: de"));

        for (broken, needle) in [
            (
                LanguageCheckConfig {
                    endpoint: Some("ftp://x".into()),
                    ..LanguageCheckConfig::default()
                },
                "http(s)",
            ),
            (
                LanguageCheckConfig {
                    endpoint: Some("https://user:pw@x".into()),
                    ..LanguageCheckConfig::default()
                },
                "credentials",
            ),
            (
                LanguageCheckConfig {
                    ignore_syntax: vec!["paragraphs".into()],
                    ..LanguageCheckConfig::default()
                },
                "ignore_syntax",
            ),
            (
                LanguageCheckConfig {
                    ignore_patterns: vec!["(".into()],
                    ..LanguageCheckConfig::default()
                },
                "ignore_patterns",
            ),
            (
                LanguageCheckConfig {
                    concurrency: 0,
                    ..LanguageCheckConfig::default()
                },
                "concurrency",
            ),
            (
                LanguageCheckConfig {
                    property_adapters: vec!["grammarly".into()],
                    ..LanguageCheckConfig::default()
                },
                "property_adapters",
            ),
            (
                LanguageCheckConfig {
                    dictionary_files: vec!["../outside.txt".into()],
                    ..LanguageCheckConfig::default()
                },
                "dictionary_files",
            ),
        ] {
            let error = broken.validate().unwrap_err();
            assert!(error.contains(needle), "{error}");
        }
    }

    #[test]
    fn dictionary_files_accept_lines_and_list_items() {
        let words = parse_dictionary_file(
            "---\ntags: [dictionary]\n---\n# Words\n\nVulcan\n- Grimoire\n* Obsidian\n\n",
        );
        assert_eq!(words, vec!["Vulcan", "Grimoire", "Obsidian"]);
    }

    #[test]
    fn suggestion_plans_reject_stale_and_overlapping_edits() {
        let source = "Teh cat sat on teh mat.";
        let edit = |id: &str, start, end, expected: &str, replacement: &str| SuggestionEdit {
            id: id.into(),
            start,
            end,
            expected: expected.into(),
            replacement: replacement.into(),
        };
        let plan = plan_suggestion_edits(
            source,
            &[
                edit("a", 0, 3, "Teh", "The"),
                edit("b", 15, 18, "teh", "the"),
                edit("c", 4, 7, "dog", "cow"),
                edit("d", 8, 11, "sat", "sits"),
                edit("e", 8, 14, "sat on", "lay on"),
            ],
        );
        assert_eq!(plan.text, "The cat sat on the mat.");
        assert_eq!(
            plan.applied
                .iter()
                .map(|edit| edit.id.as_str())
                .collect::<Vec<_>>(),
            vec!["a", "b"]
        );
        let rejected = plan
            .rejected
            .iter()
            .map(|(edit, why)| (edit.id.as_str(), *why))
            .collect::<Vec<_>>();
        assert_eq!(
            rejected,
            vec![
                ("c", EditRejection::Stale),
                ("d", EditRejection::Overlap),
                ("e", EditRejection::Overlap)
            ]
        );
    }

    #[test]
    fn classes_follow_the_languagetool_plugin() {
        assert_eq!(
            diagnostic_class("TYPOS", "MORFOLOGIK_RULE_EN_US", "misspelling"),
            DiagnosticClass::Spelling
        );
        assert_eq!(
            diagnostic_class("X", "QB_NEW_EN_ORTHOGRAPHY_X", ""),
            DiagnosticClass::Spelling
        );
        assert_eq!(
            diagnostic_class("STYLE", "R", "style"),
            DiagnosticClass::Style
        );
        assert_eq!(
            diagnostic_class("GRAMMAR", "R", "grammar"),
            DiagnosticClass::Grammar
        );
        assert_eq!(
            diagnostic_class("MISC", "R", "other"),
            DiagnosticClass::Other
        );
    }

    #[test]
    fn ids_and_positions_are_stable() {
        let id = diagnostic_id("a.md", &(0..3), "RULE", "Teh");
        assert_eq!(id, diagnostic_id("a.md", &(0..3), "RULE", "Teh"));
        assert_ne!(id, diagnostic_id("a.md", &(1..3), "RULE", "Teh"));
        assert_eq!(id.len(), 12);
        assert_eq!(line_column("ab\ncdé f", 8), (2, 5));
    }
}
