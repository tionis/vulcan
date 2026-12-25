use crate::bases::{BasesEvalReport, BasesEvaluatedView, BasesRow};
use crate::config::LinkResolutionMode;
use crate::config::{load_vault_config, VaultConfig};
use crate::dataview_js::{DataviewJsOutput, DataviewJsResult};
use crate::dql::{DqlDiagnostic, DqlQueryResult, DqlQueryType};
use crate::dynamic_content::{
    evaluate_dynamic_regions, is_base_path, resolve_note_embed_content, DynamicContentContext,
    DynamicOutcome, NoteEmbedContext,
};
use crate::dynamic_content::{LinkDestination, LinkUniverse, StoreNotes};
use crate::emit::{emit, EmitContext, EmitOptions, LinkTarget, SafeHtml};
use crate::note_lookup::NoteLookup;
use crate::parse_document;
use crate::parser::tree::{Embed as TreeEmbed, Image as TreeImage, Link as TreeLink, LinkSyntax};
use crate::parser::{
    fragment_parser_options, parser_options, LinkKind, ParseDiagnosticKind, ParsedDocument,
};
use crate::paths::VaultPaths;
use crate::permissions::PermissionGuard;
use crate::properties::{load_note_index, load_note_index_with_guard, NoteRecord};
use crate::tasks::TasksQueryResult;
use pulldown_cmark::{
    html, CowStr, Event as MarkdownEvent, LinkType, Parser as MarkdownParser, Tag as MarkdownTag,
    TagEnd as MarkdownTagEnd,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, OnceLock};

pub use crate::dynamic_content::{
    DataviewJsRenderPolicy as HtmlDataviewJsPolicy, RenderDiagnostic as HtmlRenderDiagnostic,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum HtmlRawHtmlPolicy {
    #[default]
    Sanitize,
    Passthrough,
    Strip,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HtmlLinkTargets {
    pub note_hrefs: HashMap<String, String>,
    pub asset_hrefs: HashMap<String, String>,
    pub tag_hrefs: HashMap<String, String>,
}

#[derive(Clone, Copy)]
pub struct HtmlRenderOptions<'a> {
    pub source_path: Option<&'a str>,
    /// Read authority; queries and embeds see only notes this guard can
    /// read. Load the renderer with the same guard.
    pub guard: Option<&'a dyn PermissionGuard>,
    /// Permission profile name handed to `DataviewJS`.
    pub permission_profile: Option<&'a str>,
    pub full_document: bool,
    pub link_targets: Option<&'a HtmlLinkTargets>,
    pub dataview_js_policy: HtmlDataviewJsPolicy,
    /// Publication output that must be reproducible: `static` `DataviewJS`
    /// may not read wall-clock time. Interactive views leave this unset.
    pub deterministic: bool,
    pub raw_html_policy: HtmlRawHtmlPolicy,
    pub max_embed_depth: usize,
    /// Render a note embed that cannot be shown (missing, hidden, cyclic)
    /// as nothing instead of an error notice, for pages readers see; the
    /// failure is still reported in the diagnostics.
    pub quiet_embed_failures: bool,
    /// The host's note store, such as a long-lived session's snapshot,
    /// which DQL and Tasks blocks read through instead of loading from the
    /// cache themselves; every block of a render then sees one cache state
    /// and reuses the notes the session retains. Requires `guard`.
    pub note_store: Option<&'a dyn crate::note_store::NoteStore>,
}

impl Default for HtmlRenderOptions<'_> {
    fn default() -> Self {
        Self {
            source_path: None,
            guard: None,
            permission_profile: None,
            full_document: true,
            link_targets: None,
            dataview_js_policy: HtmlDataviewJsPolicy::Off,
            deterministic: false,
            raw_html_policy: HtmlRawHtmlPolicy::Sanitize,
            max_embed_depth: 4,
            quiet_embed_failures: false,
            note_store: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HtmlRenderHeading {
    pub level: u8,
    pub text: String,
    pub id: String,
}

/// The version of the HTML the renderer writes: 2 is the document tree's
/// emitter (Unicode `h-` heading ids, Obsidian markup classes).
pub const HTML_RENDER_VERSION: u32 = 2;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HtmlRenderResult {
    /// [`HTML_RENDER_VERSION`] of the renderer that wrote `html`.
    #[serde(default)]
    pub version: u32,
    pub html: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub headings: Vec<HtmlRenderHeading>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<HtmlRenderDiagnostic>,
}

#[derive(Debug, Clone)]
pub struct VaultHtmlRenderer {
    paths: VaultPaths,
    config: VaultConfig,
    /// Every readable note, loaded on first use by a render without a note
    /// store.
    note_index: Arc<OnceLock<Option<HashMap<String, NoteRecord>>>>,
    /// Resolves links and embeds over the vault, admitting `note_index`'s
    /// documents; built on the first link a render resolves.
    links: Arc<OnceLock<Option<LinkUniverse>>>,
    guarded: bool,
    /// Shared by the `DataviewJS` sessions of every note this renders.
    js_universe: crate::DataviewJsUniverse,
}

#[derive(Debug, Default)]
struct HtmlRenderState {
    embed_stack: Vec<String>,
    /// Renders entered so far; the first is the page itself, the others
    /// embedded notes and Markdown in query results.
    depth: usize,
    /// Id namespaces handed to nested renders, so their ids stay apart.
    namespaces: usize,
    /// Render with the pipeline before the document tree, for comparing
    /// the two (`VaultHtmlRenderer::render_legacy`).
    legacy: bool,
}

struct HtmlRenderEnvironment<'a> {
    config: &'a VaultConfig,
    /// The eagerly loaded universe; `None` when reading through a note store.
    note_index: &'a dyn Fn() -> Option<&'a HashMap<String, NoteRecord>>,
    /// What dynamic content reaches: the eager universe, or a lookup through
    /// the note store.
    notes: &'a dyn Fn() -> Option<&'a dyn NoteLookup>,
    links: &'a dyn Fn() -> Option<&'a LinkUniverse>,
    link_targets: &'a HtmlLinkTargets,
    dataview_js_policy: HtmlDataviewJsPolicy,
    deterministic: bool,
    guard: Option<&'a dyn PermissionGuard>,
    permission_profile: Option<&'a str>,
    raw_html_policy: HtmlRawHtmlPolicy,
    max_embed_depth: usize,
    quiet_embed_failures: bool,
    js_universe: &'a crate::DataviewJsUniverse,
    note_store: Option<&'a dyn crate::note_store::NoteStore>,
}

#[derive(Debug, Clone)]
struct HtmlMarkdownReplacement {
    start: usize,
    end: usize,
    replacement: String,
}

#[derive(Debug, Default)]
struct RenderedMarkdownHtml {
    html: String,
    raw_html_events: usize,
    sanitized_raw_html_events: usize,
    stripped_raw_html_events: usize,
}

/// How the renderer resolves links to notes.
#[derive(Clone, Copy)]
struct NoteLinkContext<'a> {
    targets: &'a HtmlLinkTargets,
    folder_notes: &'a crate::folder_notes::FolderNotesConfig,
    links: &'a dyn Fn() -> Option<&'a LinkUniverse>,
    mode: LinkResolutionMode,
    /// Link fragments as the pipeline before the document tree wrote
    /// heading ids.
    legacy: bool,
}

/// What a rendered link's destination becomes.
enum LinkRewrite {
    Href(String),
    /// Leave the destination as written.
    Keep,
    /// A link to a note the reader cannot reach: rendered without href.
    Unresolved,
}

impl VaultHtmlRenderer {
    #[must_use]
    pub fn load(paths: &VaultPaths) -> Self {
        Self::load_with_guard(paths, None)
    }

    /// Prepare for the vault context visible to `guard`, or the whole vault.
    /// Every render must pass the same guard. The notes load on first use,
    /// and never for renders that read through a note store.
    #[must_use]
    pub fn load_with_guard(paths: &VaultPaths, guard: Option<&dyn PermissionGuard>) -> Self {
        let config = load_vault_config(paths).config;
        Self {
            paths: paths.clone(),
            config,
            note_index: Arc::new(OnceLock::new()),
            links: Arc::new(OnceLock::new()),
            guarded: guard.is_some(),
            js_universe: crate::DataviewJsUniverse::new(),
        }
    }

    /// Share `universe` with the `DataviewJS` sessions of this render, for
    /// a host that keeps one across requests while the cache is unchanged.
    #[must_use]
    pub fn with_js_universe(mut self, universe: crate::DataviewJsUniverse) -> Self {
        self.js_universe = universe;
        self
    }

    /// # Panics
    ///
    /// Panics when `options.guard` disagrees with the guard the renderer was
    /// loaded with, since the loaded note universe would not match.
    #[must_use]
    pub fn render(&self, source: &str, options: &HtmlRenderOptions<'_>) -> HtmlRenderResult {
        self.render_with(source, options, false)
    }

    /// [`Self::render`] through the pipeline before the document tree, for
    /// the differential run that compares the two. Goes with that run.
    #[doc(hidden)]
    #[must_use]
    pub fn render_legacy(&self, source: &str, options: &HtmlRenderOptions<'_>) -> HtmlRenderResult {
        self.render_with(source, options, true)
    }

    /// Every link of `source`'s tree, by its source text, with where the
    /// renderer sends it.
    #[cfg(test)]
    fn tree_link_targets(
        &self,
        source: &str,
        source_path: &str,
        targets: &HtmlLinkTargets,
    ) -> Vec<(String, LinkTarget)> {
        let note_index = || self.note_index_for(None);
        let notes = || note_index().map(|index| index as &dyn NoteLookup);
        let links = || {
            self.links
                .get_or_init(|| {
                    notes().and_then(|notes| {
                        LinkUniverse::load(&self.paths, &self.config, notes, self.guarded)
                    })
                })
                .as_ref()
        };
        let env = HtmlRenderEnvironment {
            config: &self.config,
            note_index: &note_index,
            notes: &notes,
            links: &links,
            link_targets: targets,
            dataview_js_policy: HtmlDataviewJsPolicy::Off,
            deterministic: false,
            guard: None,
            permission_profile: None,
            raw_html_policy: HtmlRawHtmlPolicy::Sanitize,
            max_embed_depth: 1,
            quiet_embed_failures: true,
            js_universe: &self.js_universe,
            note_store: None,
        };
        let parsed = crate::parser::parse_document_at(source, &self.config, source_path);
        let tree = crate::parser::tree::parse_tree_in_dialect(
            source,
            true,
            crate::parser::dialect_at(&self.config, source_path),
        );
        let mut state = HtmlRenderState::default();
        let mut diagnostics = Vec::new();
        let mut context = TreeRenderContext {
            paths: &self.paths,
            source_path: Some(source_path),
            parsed: &parsed,
            env: &env,
            state: &mut state,
            diagnostics: &mut diagnostics,
        };
        let mut found = Vec::new();
        tree.visit_inlines(&mut |inline| {
            if let crate::parser::tree::InlineKind::Link(link) = &inline.kind {
                found.push((source[inline.range.clone()].to_string(), link.clone()));
            }
        });
        found
            .into_iter()
            .map(|(raw, link)| (raw, context.link(&link)))
            .collect()
    }

    /// The renderer's note universe, loaded under `guard` on first use.
    fn note_index_for(
        &self,
        guard: Option<&dyn PermissionGuard>,
    ) -> Option<&HashMap<String, NoteRecord>> {
        self.note_index
            .get_or_init(|| match guard {
                Some(guard) => load_note_index_with_guard(&self.paths, guard).ok(),
                None => load_note_index(&self.paths).ok(),
            })
            .as_ref()
    }

    fn render_with(
        &self,
        source: &str,
        options: &HtmlRenderOptions<'_>,
        legacy: bool,
    ) -> HtmlRenderResult {
        assert!(
            options.guard.is_some() == self.guarded,
            "a render must use the guard the renderer was loaded with"
        );
        let empty_targets = HtmlLinkTargets::default();
        let store_notes = StoreNotes::from_store(options.note_store, options.guard);
        let store_links = std::cell::OnceCell::new();
        let from_store = options.note_store.is_some();
        let note_index = || {
            (!from_store)
                .then(|| self.note_index_for(options.guard))
                .flatten()
        };
        let notes = || {
            if from_store {
                store_notes.get().map(|lookup| lookup as &dyn NoteLookup)
            } else {
                note_index().map(|index| index as &dyn NoteLookup)
            }
        };
        let links = || {
            let load = || {
                notes().and_then(|notes| {
                    LinkUniverse::load(&self.paths, &self.config, notes, self.guarded)
                })
            };
            if from_store {
                store_links.get_or_init(load).as_ref()
            } else {
                self.links.get_or_init(load).as_ref()
            }
        };
        let env = HtmlRenderEnvironment {
            config: &self.config,
            note_index: &note_index,
            notes: &notes,
            links: &links,
            link_targets: options.link_targets.unwrap_or(&empty_targets),
            dataview_js_policy: options.dataview_js_policy,
            deterministic: options.deterministic,
            guard: options.guard,
            permission_profile: options.permission_profile,
            raw_html_policy: options.raw_html_policy,
            max_embed_depth: options.max_embed_depth.max(1),
            quiet_embed_failures: options.quiet_embed_failures,
            js_universe: &self.js_universe,
            note_store: options.note_store,
        };
        let mut state = HtmlRenderState {
            legacy,
            ..HtmlRenderState::default()
        };
        render_html_internal(
            &self.paths,
            source,
            options.source_path,
            options.full_document,
            &env,
            &mut state,
        )
    }
}

#[must_use]
pub fn render_vault_html(
    paths: &VaultPaths,
    source: &str,
    options: &HtmlRenderOptions<'_>,
) -> HtmlRenderResult {
    VaultHtmlRenderer::load_with_guard(paths, options.guard).render(source, options)
}

#[must_use]
pub fn render_note_html(paths: &VaultPaths, source_path: &str, source: &str) -> HtmlRenderResult {
    render_vault_html(
        paths,
        source,
        &HtmlRenderOptions {
            source_path: Some(source_path),
            full_document: true,
            ..HtmlRenderOptions::default()
        },
    )
}

#[must_use]
pub fn render_note_fragment_html(
    paths: &VaultPaths,
    source_path: Option<&str>,
    source: &str,
) -> HtmlRenderResult {
    render_vault_html(
        paths,
        source,
        &HtmlRenderOptions {
            source_path,
            full_document: false,
            ..HtmlRenderOptions::default()
        },
    )
}

fn render_html_internal(
    paths: &VaultPaths,
    source: &str,
    source_path: Option<&str>,
    full_document: bool,
    env: &HtmlRenderEnvironment<'_>,
    state: &mut HtmlRenderState,
) -> HtmlRenderResult {
    if state.legacy {
        return render_legacy_html(paths, source, source_path, full_document, env, state);
    }
    let top = state.depth == 0;
    state.depth += 1;
    let rendered = render_tree_html(paths, source, source_path, full_document, top, env, state);
    state.depth -= 1;
    rendered
}

/// Parse `source` into a document tree, put the dynamic content's HTML
/// into it, and emit it.
fn render_tree_html(
    paths: &VaultPaths,
    source: &str,
    source_path: Option<&str>,
    full_document: bool,
    top: bool,
    env: &HtmlRenderEnvironment<'_>,
    state: &mut HtmlRenderState,
) -> HtmlRenderResult {
    let dialect = source_path.map_or(crate::parser::MarkdownDialect::Obsidian, |path| {
        crate::parser::dialect_at(env.config, path)
    });
    let parsed = crate::parser::parse_document_in_dialect(source, env.config, dialect);
    let mut diagnostics = parsed
        .diagnostics
        .iter()
        .map(|diagnostic| HtmlRenderDiagnostic {
            kind: parse_diagnostic_kind_name(diagnostic.kind).to_string(),
            message: diagnostic.message.clone(),
        })
        .collect::<Vec<_>>();
    let replacements = dynamic_replacements(
        paths,
        source,
        source_path,
        &parsed,
        env,
        state,
        &mut diagnostics,
    );
    let mut tree = crate::parser::tree::parse_tree_in_dialect(source, full_document, dialect);
    diagnostics.extend(tree.diagnostics.iter().map(|message| HtmlRenderDiagnostic {
        kind: "unsupported_syntax".to_string(),
        message: message.clone(),
    }));
    let ranges = replacements
        .iter()
        .enumerate()
        .map(|(index, replacement)| (replacement.start..replacement.end, index))
        .collect::<Vec<_>>();
    let missed = tree.splice_rendered(source, &ranges);
    if !missed.is_empty() {
        // Such as an inline field whose range cuts a link or code span:
        // its source shows as written.
        diagnostics.push(HtmlRenderDiagnostic {
            kind: "dynamic_content_unplaced".to_string(),
            message: format!(
                "{} inline field(s) or query result(s) could not be placed and show as written",
                missed.len()
            ),
        });
    }
    let fragments = replacements
        .into_iter()
        .map(|replacement| SafeHtml::trusted(replacement.replacement))
        .collect::<Vec<_>>();
    let namespace = (!top).then(|| {
        state.namespaces += 1;
        format!("e{}", state.namespaces)
    });
    let emitted = {
        let mut context = TreeRenderContext {
            paths,
            source_path,
            parsed: &parsed,
            env,
            state,
            diagnostics: &mut diagnostics,
        };
        emit(
            &tree,
            &fragments,
            &mut context,
            &EmitOptions {
                strict_line_breaks: env.config.strict_line_breaks,
                lines: top.then_some(source),
                id_namespace: namespace.as_deref(),
                raw_html: env.raw_html_policy,
            },
        )
    };
    push_raw_html_diagnostics(&emitted, &mut diagnostics);
    let headings = emitted
        .headings
        .into_iter()
        .map(|heading| HtmlRenderHeading {
            level: heading.level,
            text: heading.text,
            id: heading.id,
        })
        .collect::<Vec<_>>();
    HtmlRenderResult {
        version: HTML_RENDER_VERSION,
        html: emitted.html,
        title: select_render_title(source_path, &headings),
        headings,
        diagnostics,
    }
}

/// What the emitter did to raw HTML, for the author.
fn push_raw_html_diagnostics(
    emitted: &crate::emit::Emitted,
    diagnostics: &mut Vec<HtmlRenderDiagnostic>,
) {
    if emitted.raw_html_sanitized > 0 {
        diagnostics.push(HtmlRenderDiagnostic {
            kind: "raw_html_sanitized".to_string(),
            message: format!(
                "sanitized {} raw HTML fragment(s) during HTML rendering",
                emitted.raw_html_sanitized
            ),
        });
    }
    if emitted.raw_html_stripped > 0 {
        diagnostics.push(HtmlRenderDiagnostic {
            kind: "raw_html_stripped".to_string(),
            message: format!(
                "stripped {} raw HTML fragment(s) during HTML rendering",
                emitted.raw_html_stripped
            ),
        });
    }
}

/// What the emitter asks of a render: link targets by the vault's
/// resolver, embeds rendered under the same guard, tag pages.
struct TreeRenderContext<'a, 'e> {
    paths: &'a VaultPaths,
    source_path: Option<&'a str>,
    parsed: &'a ParsedDocument,
    env: &'a HtmlRenderEnvironment<'e>,
    state: &'a mut HtmlRenderState,
    diagnostics: &'a mut Vec<HtmlRenderDiagnostic>,
}

impl EmitContext for TreeRenderContext<'_, '_> {
    fn link(&mut self, link: &TreeLink) -> LinkTarget {
        // A wikilink wrapped across lines names its target with spaces, as
        // the index reads it.
        let wrapped;
        let destination = if link.syntax == LinkSyntax::Wiki && link.destination.contains('\n') {
            wrapped = link
                .destination
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            wrapped.as_str()
        } else {
            link.destination.as_str()
        };
        if link.syntax == LinkSyntax::Autolink {
            return LinkTarget::External(destination.to_string());
        }
        // A heading or block of this page.
        if let Some(fragment) = destination.strip_prefix('#') {
            return LinkTarget::Internal(format!("#{}", fragment_id(fragment)));
        }
        let link_type = match link.syntax {
            LinkSyntax::Wiki => LinkType::WikiLink {
                has_pothole: link.has_display,
            },
            LinkSyntax::Markdown | LinkSyntax::Autolink => LinkType::Inline,
        };
        let context = NoteLinkContext {
            targets: self.env.link_targets,
            folder_notes: &self.env.config.folder_notes,
            links: self.env.links,
            mode: self.env.config.link_resolution,
            legacy: false,
        };
        let source_path = self.source_path.unwrap_or_default();
        match rewrite_link_destination(source_path, link_type, destination, context) {
            LinkRewrite::Href(href) if href.is_empty() => LinkTarget::Text,
            LinkRewrite::Href(href) => link_target(encode_url(&href)),
            LinkRewrite::Unresolved => LinkTarget::Unresolved,
            LinkRewrite::Keep if destination.is_empty() => LinkTarget::Text,
            LinkRewrite::Keep if is_external_href(destination) => {
                link_target(encode_url(destination))
            }
            // A vault path as written; its fragment names an element.
            LinkRewrite::Keep => match destination.split_once('#') {
                Some((path, fragment)) if !fragment.is_empty() => {
                    link_target(encode_url(&format!("{path}#{}", fragment_id(fragment))))
                }
                _ => link_target(encode_url(destination)),
            },
        }
    }

    fn image_source(&mut self, image: &TreeImage) -> Option<String> {
        let source_path = self.source_path.unwrap_or_default();
        match rewrite_image_destination(
            source_path,
            &image.destination,
            &self.env.link_targets.asset_hrefs,
        ) {
            Some(source) if source.is_empty() => None,
            Some(source) => Some(encode_url(&source)),
            None => Some(encode_url(&image.destination)),
        }
    }

    fn embed(
        &mut self,
        embed: &TreeEmbed,
        range: &std::ops::Range<usize>,
        _block: bool,
    ) -> SafeHtml {
        if !embed.is_note() {
            return SafeHtml::trusted(render_asset_embed_html(
                self.source_path,
                Some(embed.path()).filter(|path| !path.is_empty()),
                embed.display.as_deref(),
                embed.size,
                self.env,
            ));
        }
        let link = self
            .parsed
            .links
            .iter()
            .find(|link| link.link_kind == LinkKind::Embed && link.byte_offset == range.start);
        let html = match link {
            Some(link) => render_note_embed_html(
                self.paths,
                self.source_path,
                link,
                self.env,
                self.state,
                self.diagnostics,
            ),
            None if self.env.quiet_embed_failures => String::new(),
            None => render_message_html("Embed error:", "the embed could not be read"),
        };
        SafeHtml::trusted(html)
    }

    fn tag_href(&mut self, tag: &str) -> Option<String> {
        self.env.link_targets.tag_hrefs.get(tag).cloned()
    }
}

/// An href the resolver produced: external when it has a scheme or is a
/// fragment of another page's form, else a vault link.
fn link_target(href: String) -> LinkTarget {
    if href.contains("://") || href.starts_with("mailto:") || href.starts_with("tel:") {
        LinkTarget::External(href)
    } else {
        LinkTarget::Internal(href)
    }
}

/// The element id a link fragment names: a block (`^id`) as written, a
/// heading by its id.
fn fragment_id(fragment: &str) -> String {
    if fragment.starts_with('^') {
        fragment.to_string()
    } else {
        crate::emit::heading_id(fragment)
    }
}

/// Percent-encode what may not stand in a URL as written (spaces,
/// quotes, angle brackets, non-ASCII), keeping its delimiters and any
/// existing escapes, as the Markdown renderer did.
fn encode_url(url: &str) -> String {
    let mut encoded = String::with_capacity(url.len());
    for byte in url.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~:/?#[]@!$&'()*+,;=%".contains(&byte) {
            encoded.push(char::from(byte));
        } else {
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
}

/// The pipeline before the document tree: dynamic content spliced into
/// the source as placeholders, rendered by pulldown-cmark's HTML writer.
/// Kept only for the differential run (`render_legacy`).
fn render_legacy_html(
    paths: &VaultPaths,
    source: &str,
    source_path: Option<&str>,
    full_document: bool,
    env: &HtmlRenderEnvironment<'_>,
    state: &mut HtmlRenderState,
) -> HtmlRenderResult {
    let parsed = parse_document(source, env.config);
    let mut diagnostics = parsed
        .diagnostics
        .iter()
        .map(|diagnostic| HtmlRenderDiagnostic {
            kind: parse_diagnostic_kind_name(diagnostic.kind).to_string(),
            message: diagnostic.message.clone(),
        })
        .collect::<Vec<_>>();
    let (rendered_markdown, fragments) = render_markdown_with_replacements(
        paths,
        source,
        source_path,
        &parsed,
        env,
        state,
        &mut diagnostics,
    );
    let headings = collect_headings(&parsed);
    let rendered = render_markdown_html_with_targets(
        &rendered_markdown,
        source_path,
        full_document,
        NoteLinkContext {
            targets: env.link_targets,
            folder_notes: &env.config.folder_notes,
            links: env.links,
            mode: env.config.link_resolution,
            legacy: true,
        },
        env.raw_html_policy,
        env.config.strict_line_breaks,
    );
    if rendered.sanitized_raw_html_events > 0 {
        diagnostics.push(HtmlRenderDiagnostic {
            kind: "raw_html_sanitized".to_string(),
            message: format!(
                "sanitized {} raw HTML fragment(s) during HTML rendering",
                rendered.sanitized_raw_html_events
            ),
        });
    }
    if rendered.stripped_raw_html_events > 0 {
        diagnostics.push(HtmlRenderDiagnostic {
            kind: "raw_html_stripped".to_string(),
            message: format!(
                "stripped {} raw HTML fragment(s) during HTML rendering",
                rendered.stripped_raw_html_events
            ),
        });
    }
    let mut html = restore_rendered_fragments(&rendered.html, &fragments);
    if !headings.is_empty() {
        html = inject_heading_ids(&html, &headings);
    }
    HtmlRenderResult {
        version: 1,
        html,
        title: select_render_title(source_path, &headings),
        headings,
        diagnostics,
    }
}

/// The HTML of a note's inline fields and dynamic regions (queries,
/// inline expressions, base embeds) by source range.
fn dynamic_replacements(
    paths: &VaultPaths,
    source: &str,
    source_path: Option<&str>,
    parsed: &ParsedDocument,
    env: &HtmlRenderEnvironment<'_>,
    state: &mut HtmlRenderState,
    diagnostics: &mut Vec<HtmlRenderDiagnostic>,
) -> Vec<HtmlMarkdownReplacement> {
    let mut replacements = Vec::new();

    for field in crate::dynamic_content::rendered_inline_fields(parsed) {
        replacements.push(HtmlMarkdownReplacement {
            start: field.byte_range.start,
            end: field.byte_range.end,
            replacement: render_inline_field_html(
                paths,
                source,
                &field,
                source_path,
                env,
                state,
                diagnostics,
            ),
        });
    }

    // Through a note store, only what reads other notes looks them up.
    let notes =
        if env.note_store.is_none() || crate::dynamic_content::needs_note_index(parsed, true) {
            (env.notes)()
        } else {
            None
        };
    let ctx = DynamicContentContext {
        paths,
        config: env.config,
        note_index: (env.note_index)(),
        notes,
        guard: env.guard,
        permission_profile: env.permission_profile,
        dataview_js: env.dataview_js_policy,
        deterministic: env.deterministic,
        js_universe: Some(env.js_universe),
        note_store: env.note_store,
    };
    for region in evaluate_dynamic_regions(&ctx, source_path, source, parsed, diagnostics) {
        let replacement = render_dynamic_outcome_html(
            paths,
            &region.outcome,
            source_path,
            env,
            state,
            diagnostics,
        );
        replacements.push(HtmlMarkdownReplacement {
            start: region.start,
            end: region.end,
            replacement,
        });
    }
    replacements
}

fn render_markdown_with_replacements(
    paths: &VaultPaths,
    source: &str,
    source_path: Option<&str>,
    parsed: &ParsedDocument,
    env: &HtmlRenderEnvironment<'_>,
    state: &mut HtmlRenderState,
    diagnostics: &mut Vec<HtmlRenderDiagnostic>,
) -> (String, Vec<String>) {
    let mut replacements =
        dynamic_replacements(paths, source, source_path, parsed, env, state, diagnostics);
    for link in &parsed.links {
        if link.link_kind != LinkKind::Embed {
            continue;
        }
        if link
            .target_path_candidate
            .as_deref()
            .is_some_and(is_base_path)
        {
            // Evaluated with the other dynamic regions above.
            continue;
        }
        let replacement = if link.is_note_embed {
            render_note_embed_html(paths, source_path, link, env, state, diagnostics)
        } else {
            render_asset_embed_html(
                source_path,
                link.target_path_candidate.as_deref(),
                link.display_text.as_deref(),
                None,
                env,
            )
        };
        replacements.push(HtmlMarkdownReplacement {
            start: link.byte_offset,
            end: link.byte_offset + link.raw_text.len(),
            replacement,
        });
    }

    for tag in &parsed.tags {
        // Frontmatter tags carry no position in the body (offset 0), so only
        // splice tags whose source text is the inline `#tag` itself.
        let inline = source
            .get(tag.byte_offset..)
            .and_then(|rest| rest.strip_prefix('#'))
            .is_some_and(|rest| rest.starts_with(tag.tag_text.as_str()));
        if !inline {
            continue;
        }
        let Some(href) = env.link_targets.tag_hrefs.get(&tag.tag_text) else {
            continue;
        };
        replacements.push(HtmlMarkdownReplacement {
            start: tag.byte_offset,
            end: tag.byte_offset + tag.tag_text.len() + 1,
            replacement: format!(
                "<a class=\"tag-link\" href=\"{}\">#{}</a>",
                escape_html_text(href),
                escape_html_text(&tag.tag_text)
            ),
        });
    }

    apply_markdown_replacements(source, replacements)
}

fn render_dynamic_outcome_html(
    paths: &VaultPaths,
    outcome: &DynamicOutcome,
    source_path: Option<&str>,
    env: &HtmlRenderEnvironment<'_>,
    state: &mut HtmlRenderState,
    diagnostics: &mut [HtmlRenderDiagnostic],
) -> String {
    match outcome {
        DynamicOutcome::InlineValue(value) => {
            render_json_value_html(paths, value, source_path, env, state, diagnostics)
        }
        DynamicOutcome::Unevaluated(expression) => escape_html_text(expression),
        DynamicOutcome::InlineError(error) => render_message_html("Dataview inline error:", error),
        DynamicOutcome::InlineJs(result) => strip_paragraph_wrapper(
            &render_dataview_js_result_html(paths, result, source_path, env, state, diagnostics),
        ),
        DynamicOutcome::InlineJsDisabled => {
            render_message_html("DataviewJS disabled:", "inline DataviewJS is turned off")
        }
        DynamicOutcome::Hidden => String::new(),
        DynamicOutcome::Dql(result) => {
            render_dql_query_html(paths, result, source_path, env, state, diagnostics)
        }
        DynamicOutcome::DataviewJs(result) => {
            render_dataview_js_result_html(paths, result, source_path, env, state, diagnostics)
        }
        DynamicOutcome::Tasks(result) => {
            render_tasks_query_html(paths, result, source_path, env, state, diagnostics)
        }
        DynamicOutcome::Base(report) => {
            // Chart marks that stand for one note link to its page.
            let note_hrefs = &env.link_targets.note_hrefs;
            let href = |path: &str| {
                note_hrefs
                    .get(path)
                    .or_else(|| note_hrefs.get(path.strip_suffix(".md").unwrap_or(path)))
                    .cloned()
            };
            render_bases_report_html(report, &href)
        }
        DynamicOutcome::Numerals(outcome) => render_numerals_html(outcome),
        DynamicOutcome::MetaBind(field) => crate::metabind::field_html(field, escape_html_text)
            .unwrap_or_else(|| {
                let (block, markdown) = crate::metabind::field_markdown(field);
                let html =
                    render_html_internal(paths, &markdown, source_path, false, env, state).html;
                if block {
                    html
                } else {
                    strip_paragraph_wrapper(&html)
                }
            }),
        DynamicOutcome::Disabled { title, message } | DynamicOutcome::Error { title, message } => {
            render_message_html(title, message)
        }
    }
}

fn render_note_embed_html(
    paths: &VaultPaths,
    source_path: Option<&str>,
    link: &crate::RawLink,
    env: &HtmlRenderEnvironment<'_>,
    state: &mut HtmlRenderState,
    diagnostics: &mut Vec<HtmlRenderDiagnostic>,
) -> String {
    let embed = match resolve_note_embed_content(
        &NoteEmbedContext {
            paths,
            config: env.config,
            links: (env.links)(),
            max_depth: env.max_embed_depth,
        },
        source_path,
        link,
        &state.embed_stack,
    ) {
        Ok(embed) => embed,
        Err(failure) => {
            let rendered = if env.quiet_embed_failures {
                String::new()
            } else {
                render_message_html("Embed error:", &failure.message)
            };
            diagnostics.push(failure.into_diagnostic());
            return rendered;
        }
    };
    state.embed_stack.push(embed.key);
    let rendered = render_html_internal(
        paths,
        &embed.content,
        Some(&embed.target_path),
        false,
        env,
        state,
    );
    let _ = state.embed_stack.pop();
    // Problems inside the embedded note belong to this render too.
    diagnostics.extend(rendered.diagnostics);
    format!(
        "<section class=\"note-embed\" data-note-path=\"{}\">{}</section>",
        escape_html_text(&embed.target_path),
        rendered.html
    )
}

fn render_asset_embed_html(
    source_path: Option<&str>,
    candidate: Option<&str>,
    display: Option<&str>,
    size: Option<crate::parser::tree::ImageSize>,
    env: &HtmlRenderEnvironment<'_>,
) -> String {
    let resolved = candidate
        .and_then(|candidate| resolve_relative_asset_path(source_path, candidate))
        .or_else(|| candidate.map(ToOwned::to_owned))
        .unwrap_or_else(|| "Attachment".to_string());
    let href = resolve_asset_href(
        source_path.unwrap_or_default(),
        &resolved,
        None,
        &env.link_targets.asset_hrefs,
    )
    .unwrap_or(resolved.clone());
    let label = display
        .filter(|text| !text.trim().is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| {
            Path::new(&resolved)
                .file_name()
                .and_then(|value| value.to_str())
                .map(ToOwned::to_owned)
        })
        .unwrap_or_else(|| "Attachment".to_string());
    let extension = Path::new(&resolved)
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if !crate::emit::safe_url(&href) {
        return format!(
            "<span class=\"asset-embed asset-embed-unavailable\">{}</span>",
            escape_html_text(&label)
        );
    }
    let dimensions = size.map_or_else(String::new, |size| {
        let height = size
            .height
            .map_or_else(String::new, |height| format!(" height=\"{height}\""));
        format!(" width=\"{}\"{height}", size.width)
    });

    match extension.as_str() {
        "png" | "jpg" | "jpeg" | "gif" | "svg" | "webp" | "bmp" | "tif" | "tiff" => format!(
            "<figure class=\"asset-embed asset-embed-image\"><img src=\"{}\" alt=\"{}\"{dimensions} /></figure>",
            escape_html_text(&href),
            escape_html_text(&label)
        ),
        "mp3" | "wav" | "ogg" => format!(
            "<audio class=\"asset-embed asset-embed-audio\" controls=\"controls\" src=\"{}\">{}</audio>",
            escape_html_text(&href),
            escape_html_text(&label)
        ),
        "mp4" | "mov" | "webm" | "avi" => format!(
            "<video class=\"asset-embed asset-embed-video\" controls=\"controls\" src=\"{}\">{}</video>",
            escape_html_text(&href),
            escape_html_text(&label)
        ),
        "pdf" => format!(
            "<figure class=\"asset-embed asset-embed-pdf\"><iframe src=\"{}\" title=\"{}\"></iframe><figcaption><a href=\"{}\">{}</a></figcaption></figure>",
            escape_html_text(&href),
            escape_html_text(&label),
            escape_html_text(&href),
            escape_html_text(&label)
        ),
        _ => format!(
            "<p class=\"asset-embed asset-embed-link\"><a href=\"{}\">{}</a></p>",
            escape_html_text(&href),
            escape_html_text(&label)
        ),
    }
}

fn render_inline_field_html(
    paths: &VaultPaths,
    source: &str,
    field: &crate::dynamic_content::RenderedInlineField<'_>,
    source_path: Option<&str>,
    env: &HtmlRenderEnvironment<'_>,
    state: &mut HtmlRenderState,
    diagnostics: &mut [HtmlRenderDiagnostic],
) -> String {
    let value_html = render_json_value_html(
        paths,
        &Value::String(field.value_text.to_string()),
        source_path,
        env,
        state,
        diagnostics,
    );
    // Like Dataview, a parenthesized field shows only its value.
    if field.is_parenthesized() {
        return format!(
            "<span class=\"dataview-inline-field dataview-inline-field-value\">{value_html}</span>"
        );
    }
    format!(
        "<span class=\"dataview-inline-field\"><span class=\"dataview-inline-field-key\">{}</span><span class=\"dataview-inline-field-separator\">:</span> <span class=\"dataview-inline-field-value\">{}</span></span>",
        escape_html_text(field.written_key(source)),
        value_html
    )
}

/// A value shown inline, as Dataview shows inline fields and expressions:
/// lists and objects joined with commas.
fn render_json_value_html(
    paths: &VaultPaths,
    value: &Value,
    source_path: Option<&str>,
    env: &HtmlRenderEnvironment<'_>,
    state: &mut HtmlRenderState,
    _diagnostics: &mut [HtmlRenderDiagnostic],
) -> String {
    render_literal_html(paths, value, source_path, env, state, false, 0)
}

/// A table cell or list item, as Dataview shows them: lists and objects
/// expand into nested lists.
fn render_cell_value_html(
    paths: &VaultPaths,
    value: &Value,
    source_path: Option<&str>,
    env: &HtmlRenderEnvironment<'_>,
    state: &mut HtmlRenderState,
    _diagnostics: &mut [HtmlRenderDiagnostic],
) -> String {
    render_literal_html(paths, value, source_path, env, state, true, 0)
}

/// Dataview's `Lit`: null as its default `renderNullAs` (`-`), strings as
/// Markdown, and lists and objects either expanded into nested lists or
/// joined inline, at most `maxRecursiveRenderDepth` (4) levels deep.
fn render_literal_html(
    paths: &VaultPaths,
    value: &Value,
    source_path: Option<&str>,
    env: &HtmlRenderEnvironment<'_>,
    state: &mut HtmlRenderState,
    expanded: bool,
    depth: usize,
) -> String {
    const MAX_DEPTH: usize = 4;
    if depth >= MAX_DEPTH {
        return "...".to_string();
    }
    let child = |value: &Value, state: &mut HtmlRenderState| {
        render_literal_html(paths, value, source_path, env, state, expanded, depth + 1)
    };
    match value {
        Value::String(text) => strip_paragraph_wrapper(
            &render_html_internal(paths, text, source_path, false, env, state).html,
        ),
        Value::Null => "-".to_string(),
        Value::Bool(flag) => escape_html_text(&flag.to_string()),
        Value::Number(number) => escape_html_text(&crate::dynamic_content::format_number(number)),
        Value::Array(items) if expanded => {
            let mut rendered =
                String::from("<ul class=\"dataview dataview-ul dataview-result-list-ul\">");
            for item in items {
                let item = child(item, state);
                write!(
                    rendered,
                    "<li class=\"dataview-result-list-li\">{item}</li>"
                )
                .expect("writing to string cannot fail");
            }
            rendered.push_str("</ul>");
            rendered
        }
        Value::Array(items) if items.is_empty() => "&lt;Empty List&gt;".to_string(),
        Value::Array(items) => {
            let parts = items
                .iter()
                .map(|item| child(item, state))
                .collect::<Vec<_>>();
            format!(
                "<span class=\"dataview dataview-result-list-span\">{}</span>",
                parts.join(", ")
            )
        }
        // A duration inside an object, as scripts hand it over.
        Value::Object(object)
            if object.len() == 2
                && object.contains_key("millis")
                && object.contains_key("text") =>
        {
            escape_html_text(object["text"].as_str().unwrap_or_default())
        }
        Value::Object(object) if expanded => {
            let mut rendered =
                String::from("<ul class=\"dataview dataview-ul dataview-result-object-ul\">");
            for (key, item) in object {
                let item = child(item, state);
                write!(
                    rendered,
                    "<li class=\"dataview dataview-li dataview-result-object-li\">{}: {item}</li>",
                    escape_html_text(key)
                )
                .expect("writing to string cannot fail");
            }
            rendered.push_str("</ul>");
            rendered
        }
        Value::Object(object) if object.is_empty() => "&lt;Empty Object&gt;".to_string(),
        Value::Object(object) => {
            let parts = object
                .iter()
                .map(|(key, item)| format!("{}: {}", escape_html_text(key), child(item, state)))
                .collect::<Vec<_>>();
            format!(
                "<span class=\"dataview dataview-result-object-span\">{}</span>",
                parts.join(", ")
            )
        }
    }
}

fn render_dql_query_html(
    paths: &VaultPaths,
    result: &DqlQueryResult,
    source_path: Option<&str>,
    env: &HtmlRenderEnvironment<'_>,
    state: &mut HtmlRenderState,
    diagnostics: &mut [HtmlRenderDiagnostic],
) -> String {
    let mut sections = Vec::new();
    let body = match result.query_type {
        DqlQueryType::Table => {
            render_dql_table_html(paths, result, source_path, env, state, diagnostics)
        }
        DqlQueryType::List => {
            render_dql_list_html(paths, result, source_path, env, state, diagnostics)
        }
        DqlQueryType::Task => {
            render_dql_task_html(paths, result, source_path, env, state, diagnostics)
        }
        DqlQueryType::Calendar => {
            render_dql_calendar_html(paths, result, source_path, env, state, diagnostics)
        }
    };
    if !body.is_empty() {
        sections.push(body);
    }
    let diagnostics_html = render_dql_diagnostics_html(&result.diagnostics);
    if !diagnostics_html.is_empty() {
        sections.push(diagnostics_html);
    }
    sections.join("\n")
}

fn render_dataview_js_result_html(
    paths: &VaultPaths,
    result: &DataviewJsResult,
    source_path: Option<&str>,
    env: &HtmlRenderEnvironment<'_>,
    state: &mut HtmlRenderState,
    diagnostics: &mut [HtmlRenderDiagnostic],
) -> String {
    if result.outputs.is_empty() {
        return result.value.as_ref().map_or_else(String::new, |value| {
            render_json_value_html(paths, value, source_path, env, state, diagnostics)
        });
    }

    result
        .outputs
        .iter()
        .map(|output| match output {
            DataviewJsOutput::Query { result } => {
                render_dql_query_html(paths, result, source_path, env, state, diagnostics)
            }
            DataviewJsOutput::Table { headers, rows } => {
                render_value_table_html(paths, headers, rows, source_path, env, state, diagnostics)
            }
            DataviewJsOutput::List { items } => {
                render_value_list_html(paths, items, source_path, env, state, diagnostics)
            }
            DataviewJsOutput::TaskList {
                tasks,
                group_by_file,
            } => render_task_values_html(
                paths,
                tasks,
                *group_by_file,
                source_path,
                env,
                state,
                diagnostics,
            ),
            // As Dataview, the text of these is Markdown.
            DataviewJsOutput::Paragraph { text } => {
                let inner = compact_markdown_html(paths, text, source_path, env, state);
                if inner.contains("</p>") {
                    // Several paragraphs cannot nest in one.
                    inner
                } else {
                    format!("<p>{inner}</p>")
                }
            }
            DataviewJsOutput::Span { text } => format!(
                "<span>{}</span>",
                compact_markdown_html(paths, text, source_path, env, state)
            ),
            DataviewJsOutput::Header { level, text } => {
                let level = (*level).clamp(1, 6);
                format!(
                    "<h{level}>{}</h{level}>",
                    compact_markdown_html(paths, text, source_path, env, state)
                )
            }
            DataviewJsOutput::Element {
                element,
                text,
                attrs,
            } => render_generic_element_html(
                element,
                &compact_markdown_html(paths, text, source_path, env, state),
                attrs,
            ),
            DataviewJsOutput::ValueElement {
                element,
                value,
                attrs,
                ..
            } => render_generic_element_html(
                element,
                &render_cell_value_html(paths, value, source_path, env, state, diagnostics),
                attrs,
            ),
            // Sanitized as raw HTML in notes is.
            DataviewJsOutput::Html { html, .. } => sanitize_html_fragment(html),
        })
        .filter(|section| !section.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

fn render_tasks_query_html(
    paths: &VaultPaths,
    result: &TasksQueryResult,
    source_path: Option<&str>,
    env: &HtmlRenderEnvironment<'_>,
    state: &mut HtmlRenderState,
    diagnostics: &mut [HtmlRenderDiagnostic],
) -> String {
    if result.tasks.is_empty() {
        return "<p>No matching tasks.</p>".to_string();
    }
    // Task text is Markdown: links resolve and inline fields render as in
    // the task's own note.
    let mut render_item = |task: &Value| {
        let status = task.get("status").and_then(Value::as_str).unwrap_or(" ");
        let text = task.get("text").cloned().unwrap_or(Value::Null);
        let text_html = render_json_value_html(paths, &text, source_path, env, state, diagnostics);
        match task.get("path").and_then(Value::as_str) {
            Some(path) if !path.is_empty() => format!(
                "<li><span class=\"task-status\">[{status}]</span> <span class=\"task-text\">{text_html}</span> <span class=\"task-path\">{}</span></li>",
                escape_html_text(path)
            ),
            _ => format!(
                "<li><span class=\"task-status\">[{status}]</span> <span class=\"task-text\">{text_html}</span></li>"
            ),
        }
    };

    if !result.groups.is_empty() {
        let mut rendered = String::from("<div class=\"tasks-query-groups\">");
        for group in &result.groups {
            writeln!(
                rendered,
                "<section class=\"tasks-query-group\"><h4>{}: {}</h4><ul>",
                escape_html_text(&group.field),
                escape_html_text(&render_plain_json_value(&group.key))
            )
            .expect("writing to string cannot fail");
            for task in &group.tasks {
                rendered.push_str(&render_item(task));
            }
            rendered.push_str("</ul></section>");
        }
        rendered.push_str("</div>");
        return rendered;
    }

    let mut rendered = String::from("<ul class=\"tasks-query-list\">");
    for task in &result.tasks {
        rendered.push_str(&render_item(task));
    }
    rendered.push_str("</ul>");
    rendered
}

#[allow(clippy::format_collect)]
fn render_bases_report_html(
    report: &BasesEvalReport,
    href: &dyn Fn(&str) -> Option<String>,
) -> String {
    let mut sections = Vec::new();
    for view in &report.views {
        sections.push(render_bases_view_html(view, href));
    }
    // Informational notes (a plugin view shown as a table) stay out of
    // rendered pages.
    let warnings = report
        .diagnostics
        .iter()
        .filter(|diagnostic| !diagnostic.severity.is_info())
        .collect::<Vec<_>>();
    if !warnings.is_empty() {
        let items = warnings
            .iter()
            .map(|diagnostic| format!("<li>{}</li>", escape_html_text(&diagnostic.message)))
            .collect::<String>();
        sections.push(format!(
            "<section class=\"bases-diagnostics\"><h4>Diagnostics</h4><ul>{items}</ul></section>"
        ));
    }
    sections.join("\n")
}

fn render_bases_view_html(
    view: &BasesEvaluatedView,
    href: &dyn Fn(&str) -> Option<String>,
) -> String {
    let title = view
        .name
        .as_deref()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or(&view.view_type);
    let body = if view.view_type.eq_ignore_ascii_case("tasknoteskanban") {
        render_bases_kanban_html(view)
    } else if view.view_type.eq_ignore_ascii_case("tasknotestasklist") {
        render_bases_task_list_html(view)
    } else if let Some(chart) = &view.chart {
        // The chart, with its rows a click away.
        format!(
            "{}<details class=\"bases-chart-rows\"><summary>{} rows</summary>{}</details>",
            crate::bases_chart_render::render_chart_svg_linked(chart, href),
            view.rows.len(),
            render_bases_table_html(view)
        )
    } else if let Some(canvas) = &view.canvas {
        format!(
            "{}<details class=\"bases-chart-rows\"><summary>{} rows</summary>{}</details>",
            crate::bases_canvas::render_canvas_svg(canvas, href),
            view.rows.len(),
            render_bases_table_html(view)
        )
    } else if let Some(calendar) = &view.calendar {
        format!(
            "{}<details class=\"bases-chart-rows\"><summary>{} rows</summary>{}</details>",
            crate::bases_calendar::render_calendar_html(calendar, href),
            view.rows.len(),
            render_bases_table_html(view)
        )
    } else {
        render_bases_table_html(view)
    };
    format!(
        "<section class=\"base-view base-view-{}\"><h4>{}</h4>{}</section>",
        escape_html_text(&view.view_type.to_ascii_lowercase()),
        escape_html_text(title),
        body
    )
}

fn render_bases_table_html(view: &BasesEvaluatedView) -> String {
    let mut rendered = String::from("<table class=\"bases-table\"><thead><tr>");
    for column in &view.columns {
        write!(
            rendered,
            "<th>{}</th>",
            escape_html_text(&column.display_name)
        )
        .expect("writing to string cannot fail");
    }
    rendered.push_str("</tr></thead><tbody>");
    for row in &view.rows {
        rendered.push_str("<tr>");
        for column in &view.columns {
            let value = row.cells.get(&column.key).unwrap_or(&Value::Null);
            write!(
                rendered,
                "<td>{}</td>",
                escape_html_text(&render_plain_json_value(value))
            )
            .expect("writing to string cannot fail");
        }
        rendered.push_str("</tr>");
    }
    rendered.push_str("</tbody></table>");
    rendered
}

fn render_bases_task_list_html(view: &BasesEvaluatedView) -> String {
    let mut rendered = String::from("<ul class=\"bases-task-list\">");
    for row in &view.rows {
        rendered.push_str(&render_bases_row_item_html(row));
    }
    rendered.push_str("</ul>");
    rendered
}

fn render_bases_kanban_html(view: &BasesEvaluatedView) -> String {
    let mut grouped = HashMap::<String, Vec<&BasesRow>>::new();
    for row in &view.rows {
        let key = row
            .group_value
            .as_ref()
            .map(render_plain_json_value)
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "Ungrouped".to_string());
        grouped.entry(key).or_default().push(row);
    }
    let mut keys = grouped.keys().cloned().collect::<Vec<_>>();
    keys.sort();
    let mut rendered = String::from("<div class=\"bases-kanban\">");
    for key in keys {
        rendered.push_str("<section class=\"bases-kanban-column\">");
        write!(rendered, "<h5>{}</h5><ul>", escape_html_text(&key))
            .expect("writing to string cannot fail");
        for row in grouped.remove(&key).unwrap_or_default() {
            rendered.push_str(&render_bases_row_item_html(row));
        }
        rendered.push_str("</ul></section>");
    }
    rendered.push_str("</div>");
    rendered
}

fn render_bases_row_item_html(row: &BasesRow) -> String {
    let text = row
        .cells
        .values()
        .find(|value| !value.is_null())
        .map(render_plain_json_value)
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| row.file_name.clone());
    format!(
        "<li><span class=\"bases-row-text\">{}</span> <span class=\"bases-row-path\">{}</span></li>",
        escape_html_text(&text),
        escape_html_text(&row.document_path)
    )
}

fn render_dql_table_html(
    paths: &VaultPaths,
    result: &DqlQueryResult,
    source_path: Option<&str>,
    env: &HtmlRenderEnvironment<'_>,
    state: &mut HtmlRenderState,
    diagnostics: &mut [HtmlRenderDiagnostic],
) -> String {
    let headers = result.columns.clone();
    let rows = result
        .rows
        .iter()
        .map(|row| {
            headers
                .iter()
                .map(|column| {
                    render_cell_value_html(
                        paths,
                        &row[column],
                        source_path,
                        env,
                        state,
                        diagnostics,
                    )
                })
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    render_html_table_from_cells(&headers, &rows, "dql-table")
}

fn render_dql_list_html(
    paths: &VaultPaths,
    result: &DqlQueryResult,
    source_path: Option<&str>,
    env: &HtmlRenderEnvironment<'_>,
    state: &mut HtmlRenderState,
    diagnostics: &mut [HtmlRenderDiagnostic],
) -> String {
    if result.rows.is_empty() {
        return String::new();
    }
    let mut rendered = String::from("<ul class=\"dql-list\">");
    for row in &result.rows {
        let item_html = match result.columns.as_slice() {
            [column] => {
                render_cell_value_html(paths, &row[column], source_path, env, state, diagnostics)
            }
            [left, right, ..] => format!(
                "{}: {}",
                render_cell_value_html(paths, &row[left], source_path, env, state, diagnostics),
                render_cell_value_html(paths, &row[right], source_path, env, state, diagnostics)
            ),
            [] => escape_html_text(&serde_json::to_string(row).unwrap_or_default()),
        };
        write!(rendered, "<li>{item_html}</li>").expect("writing to string cannot fail");
    }
    rendered.push_str("</ul>");
    rendered
}

fn render_dql_task_html(
    paths: &VaultPaths,
    result: &DqlQueryResult,
    source_path: Option<&str>,
    env: &HtmlRenderEnvironment<'_>,
    state: &mut HtmlRenderState,
    diagnostics: &mut [HtmlRenderDiagnostic],
) -> String {
    if result.rows.is_empty() {
        return String::new();
    }
    let mut rendered = String::from("<div class=\"dql-task-groups\">");
    render_task_layout_html(
        &result.task_layout(),
        0,
        &mut rendered,
        &mut |value, state, diagnostics| {
            render_json_value_html(paths, value, source_path, env, state, diagnostics)
        },
        state,
        diagnostics,
    );
    rendered.push_str("</div>");
    rendered
}

/// A TASK result as Dataview's task view shows it: each group key as an
/// `<h4>` (deeper for nested groups) over its tasks, and the tasks as one
/// list with subtasks nested.
fn render_task_layout_html(
    layout: &crate::dql::DqlTaskLayout<'_>,
    depth: usize,
    rendered: &mut String,
    value_html: &mut dyn FnMut(&Value, &mut HtmlRenderState, &mut [HtmlRenderDiagnostic]) -> String,
    state: &mut HtmlRenderState,
    diagnostics: &mut [HtmlRenderDiagnostic],
) {
    match layout {
        crate::dql::DqlTaskLayout::Tasks(tasks) => {
            render_task_items_html(tasks, rendered, value_html, state, diagnostics);
        }
        crate::dql::DqlTaskLayout::Groups(groups) => {
            let level = (4 + depth).min(6);
            for (key, inner) in groups {
                let key_html = value_html(key, state, diagnostics);
                write!(
                    rendered,
                    "<section class=\"dql-task-group\"><h{level}>{key_html}</h{level}>"
                )
                .expect("writing to string cannot fail");
                render_task_layout_html(inner, depth + 1, rendered, value_html, state, diagnostics);
                rendered.push_str("</section>");
            }
        }
    }
}

fn render_task_items_html(
    tasks: &[&Value],
    rendered: &mut String,
    value_html: &mut dyn FnMut(&Value, &mut HtmlRenderState, &mut [HtmlRenderDiagnostic]) -> String,
    state: &mut HtmlRenderState,
    diagnostics: &mut [HtmlRenderDiagnostic],
) {
    rendered.push_str("<ul class=\"contains-task-list\">");
    for task in tasks {
        let status = task["status"].as_str().unwrap_or(" ");
        let text = value_html(&task["text"], state, diagnostics);
        write!(
            rendered,
            "<li><span class=\"task-status\">[{}]</span> {text}",
            escape_html_text(status)
        )
        .expect("writing to string cannot fail");
        let children = task["children"]
            .as_array()
            .map_or_else(Vec::new, |children| children.iter().collect::<Vec<_>>());
        if !children.is_empty() {
            render_task_items_html(&children, rendered, value_html, state, diagnostics);
        }
        rendered.push_str("</li>");
    }
    rendered.push_str("</ul>");
}

fn render_dql_calendar_html(
    paths: &VaultPaths,
    result: &DqlQueryResult,
    source_path: Option<&str>,
    env: &HtmlRenderEnvironment<'_>,
    state: &mut HtmlRenderState,
    diagnostics: &mut [HtmlRenderDiagnostic],
) -> String {
    if result.rows.is_empty() {
        return "<p>No calendar entries.</p>".to_string();
    }
    let file_column = result.columns.get(1).map_or("File", String::as_str);
    let mut current_date = None::<String>;
    let mut rendered = String::from("<div class=\"dql-calendar-groups\">");
    for row in &result.rows {
        let date = row["date"].as_str().unwrap_or_default().to_string();
        if current_date.as_deref() != Some(date.as_str()) {
            if current_date.is_some() {
                rendered.push_str("</ul></section>");
            }
            current_date = Some(date.clone());
            write!(
                rendered,
                "<section class=\"dql-calendar-group\"><h4>{}</h4><ul>",
                escape_html_text(&date)
            )
            .expect("writing to string cannot fail");
        }
        let text = render_json_value_html(
            paths,
            &row[file_column],
            source_path,
            env,
            state,
            diagnostics,
        );
        write!(rendered, "<li>{text}</li>").expect("writing to string cannot fail");
    }
    if current_date.is_some() {
        rendered.push_str("</ul></section>");
    }
    rendered.push_str("</div>");
    rendered
}

#[allow(clippy::format_collect)]
fn render_dql_diagnostics_html(diagnostics: &[DqlDiagnostic]) -> String {
    if diagnostics.is_empty() {
        return String::new();
    }
    let items = diagnostics
        .iter()
        .map(|diagnostic| format!("<li>{}</li>", escape_html_text(&diagnostic.message)))
        .collect::<String>();
    format!("<section class=\"dql-diagnostics\"><h4>Diagnostics</h4><ul>{items}</ul></section>")
}

fn render_value_table_html(
    paths: &VaultPaths,
    headers: &[String],
    rows: &[Vec<Value>],
    source_path: Option<&str>,
    env: &HtmlRenderEnvironment<'_>,
    state: &mut HtmlRenderState,
    diagnostics: &mut [HtmlRenderDiagnostic],
) -> String {
    let cells = rows
        .iter()
        .map(|row| {
            row.iter()
                .map(|value| {
                    render_cell_value_html(paths, value, source_path, env, state, diagnostics)
                })
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    render_html_table_from_cells(headers, &cells, "dataview-table")
}

fn render_value_list_html(
    paths: &VaultPaths,
    values: &[Value],
    source_path: Option<&str>,
    env: &HtmlRenderEnvironment<'_>,
    state: &mut HtmlRenderState,
    diagnostics: &mut [HtmlRenderDiagnostic],
) -> String {
    let mut rendered = String::from("<ul class=\"dataview-list\">");
    for value in values {
        write!(
            rendered,
            "<li>{}</li>",
            render_cell_value_html(paths, value, source_path, env, state, diagnostics)
        )
        .expect("writing to string cannot fail");
    }
    rendered.push_str("</ul>");
    rendered
}

fn render_task_values_html(
    paths: &VaultPaths,
    tasks: &[Value],
    group_by_file: bool,
    source_path: Option<&str>,
    env: &HtmlRenderEnvironment<'_>,
    state: &mut HtmlRenderState,
    diagnostics: &mut [HtmlRenderDiagnostic],
) -> String {
    if tasks.is_empty() {
        return String::new();
    }
    let mut rendered = String::new();
    let mut current_file = None::<String>;
    if group_by_file {
        rendered.push_str("<div class=\"dataview-task-groups\">");
    } else {
        rendered.push_str("<ul class=\"dataview-task-list\">");
    }
    for task in tasks {
        let file = task
            .get("path")
            .and_then(Value::as_str)
            .or_else(|| {
                task.get("file")
                    .and_then(|file| file.get("path"))
                    .and_then(Value::as_str)
            })
            .unwrap_or("<unknown>")
            .to_string();
        if group_by_file && current_file.as_deref() != Some(file.as_str()) {
            if current_file.is_some() {
                rendered.push_str("</ul></section>");
            }
            current_file = Some(file.clone());
            write!(
                rendered,
                "<section class=\"dataview-task-group\"><h4>{}</h4><ul>",
                escape_html_text(&file)
            )
            .expect("writing to string cannot fail");
        }
        let status = task.get("status").and_then(Value::as_str).unwrap_or(" ");
        let text = task.get("text").cloned().unwrap_or(Value::Null);
        let text_html = render_json_value_html(paths, &text, source_path, env, state, diagnostics);
        write!(
            rendered,
            "<li><span class=\"task-status\">[{status}]</span> {text_html}</li>"
        )
        .expect("writing to string cannot fail");
    }
    if group_by_file {
        if current_file.is_some() {
            rendered.push_str("</ul></section>");
        }
        rendered.push_str("</div>");
    } else {
        rendered.push_str("</ul>");
    }
    rendered
}

/// `dv.el`'s element around its already rendered content. The element
/// and its attributes pass the raw-HTML sanitizer, so a script cannot add
/// a `<script>`, an event handler, or a `javascript:` link; an element the
/// sanitizer drops leaves just its content.
fn render_generic_element_html(
    element: &str,
    content_html: &str,
    attrs: &serde_json::Map<String, Value>,
) -> String {
    let tag = element
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_'))
        .collect::<String>();
    if tag.is_empty() {
        return content_html.to_string();
    }
    let rendered_attrs = attrs
        .iter()
        .filter_map(|(key, value)| {
            let value = value.as_str()?;
            Some(format!(
                " {}=\"{}\"",
                escape_html_text(key),
                escape_html_text(value)
            ))
        })
        .collect::<String>();
    let shell = sanitize_html_fragment(&format!("<{tag}{rendered_attrs}></{tag}>"));
    let closing = format!("</{}>", tag.to_ascii_lowercase());
    match shell.strip_suffix(&closing) {
        Some(opening) => format!("{opening}{content_html}{closing}"),
        None => format!("{shell}{content_html}"),
    }
}

/// Markdown rendered as Dataview's `renderCompactMarkdown` does: a lone
/// paragraph loses its `<p>`.
fn compact_markdown_html(
    paths: &VaultPaths,
    text: &str,
    source_path: Option<&str>,
    env: &HtmlRenderEnvironment<'_>,
    state: &mut HtmlRenderState,
) -> String {
    strip_paragraph_wrapper(&render_html_internal(paths, text, source_path, false, env, state).html)
}

fn render_markdown_html_with_targets(
    source: &str,
    source_path: Option<&str>,
    full_document: bool,
    links: NoteLinkContext<'_>,
    raw_html_policy: HtmlRawHtmlPolicy,
    strict_line_breaks: bool,
) -> RenderedMarkdownHtml {
    let empty_path = String::new();
    let source_path = source_path.unwrap_or(&empty_path);
    let options = if full_document {
        parser_options()
    } else {
        fragment_parser_options()
    };
    let mut rendered_html = RenderedMarkdownHtml::default();
    let link_targets = links.targets;
    // Links do not nest, so one flag pairs an unresolved link with its end.
    let mut in_unresolved_link = false;
    let parser = MarkdownParser::new_ext(source, options).map(|event| match event {
        MarkdownEvent::Start(MarkdownTag::Link {
            link_type,
            dest_url,
            title,
            id,
        }) => match rewrite_link_destination(source_path, link_type, &dest_url, links) {
            LinkRewrite::Unresolved => {
                in_unresolved_link = true;
                MarkdownEvent::InlineHtml(CowStr::from("<a class=\"is-unresolved\">"))
            }
            rewrite => MarkdownEvent::Start(MarkdownTag::Link {
                link_type,
                dest_url: match rewrite {
                    LinkRewrite::Href(href) => CowStr::from(href),
                    _ => dest_url,
                },
                title,
                id,
            }),
        },
        MarkdownEvent::End(MarkdownTagEnd::Link) if in_unresolved_link => {
            in_unresolved_link = false;
            MarkdownEvent::InlineHtml(CowStr::from("</a>"))
        }
        MarkdownEvent::Start(MarkdownTag::Image {
            link_type,
            dest_url,
            title,
            id,
        }) => MarkdownEvent::Start(MarkdownTag::Image {
            link_type,
            dest_url: rewrite_image_destination(source_path, &dest_url, &link_targets.asset_hrefs)
                .map(CowStr::from)
                .unwrap_or(dest_url),
            title,
            id,
        }),
        MarkdownEvent::Html(raw) => rewrite_raw_html_event(
            raw,
            raw_html_policy,
            &mut rendered_html.raw_html_events,
            &mut rendered_html.sanitized_raw_html_events,
            &mut rendered_html.stripped_raw_html_events,
            true,
        ),
        MarkdownEvent::InlineHtml(raw) => rewrite_raw_html_event(
            raw,
            raw_html_policy,
            &mut rendered_html.raw_html_events,
            &mut rendered_html.sanitized_raw_html_events,
            &mut rendered_html.stripped_raw_html_events,
            false,
        ),
        // Obsidian shows single line breaks unless strictLineBreaks is set.
        MarkdownEvent::SoftBreak if !strict_line_breaks => MarkdownEvent::HardBreak,
        other => other,
    });

    html::push_html(&mut rendered_html.html, parser);
    rendered_html.html = annotate_runtime_render_targets(rendered_html.html);
    rendered_html
}

fn annotate_runtime_render_targets(mut html: String) -> String {
    // Mermaid stays a plain fenced code block on the server. Themes or custom
    // frontends can opt into client-side diagram rendering by looking for this
    // stable marker and replacing the block when a Mermaid runtime is present.
    html = html.replace(
        "<pre><code class=\"language-mermaid\">",
        "<pre data-site-mermaid-source=\"true\"><code class=\"language-mermaid\">",
    );
    // Math is emitted as stable HTML wrappers containing the original TeX
    // source. Downstream shells can style these directly or post-process them
    // with KaTeX/MathJax-like runtimes.
    html = html.replace(
        "<span class=\"math math-inline\">",
        "<span class=\"math math-inline\" data-site-math=\"inline\">",
    );
    html = html.replace(
        "<span class=\"math math-display\">",
        "<span class=\"math math-display\" data-site-math=\"display\">",
    );
    html.replace(
        "<div class=\"math math-display\">",
        "<div class=\"math math-display\" data-site-math=\"display\">",
    )
}

fn rewrite_raw_html_event<'a>(
    raw: CowStr<'a>,
    policy: HtmlRawHtmlPolicy,
    raw_html_events: &mut usize,
    sanitized_events: &mut usize,
    stripped_events: &mut usize,
    block: bool,
) -> MarkdownEvent<'a> {
    *raw_html_events += 1;
    match policy {
        HtmlRawHtmlPolicy::Passthrough => {
            if block {
                MarkdownEvent::Html(raw)
            } else {
                MarkdownEvent::InlineHtml(raw)
            }
        }
        HtmlRawHtmlPolicy::Sanitize => {
            let sanitized = sanitize_html_fragment(raw.as_ref());
            if sanitized != raw.as_ref() {
                *sanitized_events += 1;
            }
            if block {
                MarkdownEvent::Html(CowStr::from(sanitized))
            } else {
                MarkdownEvent::InlineHtml(CowStr::from(sanitized))
            }
        }
        HtmlRawHtmlPolicy::Strip => {
            *stripped_events += 1;
            MarkdownEvent::Text(CowStr::from(String::new()))
        }
    }
}

fn sanitize_html_fragment(raw: &str) -> String {
    crate::emit::sanitize_raw_html(raw)
}

fn rewrite_link_destination(
    source_document_path: &str,
    link_type: LinkType,
    destination: &str,
    links: NoteLinkContext<'_>,
) -> LinkRewrite {
    if !is_safe_render_url(destination) {
        return LinkRewrite::Href(String::new());
    }
    if destination.is_empty() || is_external_href(destination) {
        return LinkRewrite::Keep;
    }
    let (path_part, fragment) = destination
        .split_once('#')
        .map_or((destination, None), |(path, fragment)| {
            (path, Some(fragment))
        });
    let is_wikilink = matches!(link_type, LinkType::WikiLink { .. });
    let kind = if is_wikilink {
        LinkKind::Wikilink
    } else {
        LinkKind::Markdown
    };
    // The vault's resolver decides first, over every indexed document as
    // for the index, so links by name, alias, or case variant reach their
    // note and never retarget to a visible namesake of a hidden one.
    let resolved = if path_part.is_empty() {
        None
    } else {
        (links.links)().map(|universe| {
            universe.resolve(source_document_path, Some(path_part), kind, links.mode)
        })
    };
    if let Some(LinkDestination::Resolved(path)) = &resolved {
        let href = resolve_note_href(
            "",
            path,
            fragment,
            &links.targets.note_hrefs,
            links.folder_notes,
            links.legacy,
        )
        .or_else(|| resolve_asset_href("", path, fragment, &links.targets.asset_hrefs));
        return href.map_or(LinkRewrite::Keep, LinkRewrite::Href);
    }
    // In a SilverBullet space, SilverBullet's answer is final: it follows no
    // relative wiki links and has no folder notes.
    if matches!(resolved, Some(LinkDestination::NotFound))
        && (links.links)()
            .is_some_and(|universe| universe.follows_silverbullet(source_document_path))
    {
        return if names_note(path_part, is_wikilink) {
            LinkRewrite::Unresolved
        } else {
            LinkRewrite::Keep
        };
    }
    // Folder notes and assets the resolver does not name. These tables hold
    // only what the reader may see, keyed by path, so a hidden target is not
    // found here by another name.
    let href = resolve_note_href(
        source_document_path,
        path_part,
        fragment,
        &links.targets.note_hrefs,
        links.folder_notes,
        links.legacy,
    )
    .or_else(|| {
        resolve_asset_href(
            source_document_path,
            path_part,
            fragment,
            &links.targets.asset_hrefs,
        )
    });
    match (href, resolved) {
        (Some(href), _) => LinkRewrite::Href(href),
        (None, Some(LinkDestination::NotFound)) if names_note(path_part, is_wikilink) => {
            LinkRewrite::Unresolved
        }
        (None, _) => LinkRewrite::Keep,
    }
}

/// Whether an unresolved link target names a note, so that it renders as an
/// unresolved link: any wikilink but one to a media attachment, and a
/// Markdown link to a `.md` file or a path without an extension.
fn names_note(target: &str, is_wikilink: bool) -> bool {
    match Path::new(target)
        .extension()
        .and_then(|extension| extension.to_str())
    {
        None => true,
        Some(extension) if is_wikilink => !crate::parser::is_attachment_extension(extension),
        Some(extension) => extension.eq_ignore_ascii_case("md"),
    }
}

fn rewrite_image_destination(
    source_document_path: &str,
    destination: &str,
    asset_targets: &HashMap<String, String>,
) -> Option<String> {
    if !is_safe_render_url(destination) {
        return Some(String::new());
    }
    if destination.is_empty() || is_external_href(destination) {
        return None;
    }
    let (path_part, fragment) = destination
        .split_once('#')
        .map_or((destination, None), |(path, fragment)| {
            (path, Some(fragment))
        });
    resolve_asset_href(source_document_path, path_part, fragment, asset_targets)
}

fn collect_headings(parsed: &ParsedDocument) -> Vec<HtmlRenderHeading> {
    let mut seen = HashMap::<String, usize>::new();
    parsed
        .headings
        .iter()
        .map(|heading| {
            let slug = legacy_slug(&heading.text);
            let count = seen.entry(slug.clone()).or_insert(0);
            *count += 1;
            let id = if *count == 1 {
                slug
            } else {
                format!("{slug}-{}", *count)
            };
            HtmlRenderHeading {
                level: heading.level,
                text: heading.text.clone(),
                id,
            }
        })
        .collect()
}

fn inject_heading_ids(html: &str, headings: &[HtmlRenderHeading]) -> String {
    let mut rendered = String::with_capacity(html.len() + headings.len() * 16);
    let mut cursor = 0_usize;
    for heading in headings {
        let needle = format!("<h{}>", heading.level);
        let Some(relative_start) = html[cursor..].find(&needle) else {
            continue;
        };
        let start = cursor + relative_start;
        rendered.push_str(&html[cursor..start]);
        write!(
            rendered,
            "<h{} id=\"{}\">",
            heading.level,
            escape_html_text(&heading.id)
        )
        .expect("writing to string cannot fail");
        cursor = start + needle.len();
    }
    rendered.push_str(&html[cursor..]);
    rendered
}

/// The content of `html` when it is a single paragraph, else `html`.
fn strip_paragraph_wrapper(html: &str) -> String {
    let trimmed = html.trim();
    trimmed
        .strip_prefix("<p>")
        .and_then(|value| value.strip_suffix("</p>"))
        .filter(|inner| !inner.contains("</p>"))
        .unwrap_or(trimmed)
        .trim()
        .to_string()
}

fn render_html_table_from_cells(
    headers: &[String],
    rows: &[Vec<String>],
    class_name: &str,
) -> String {
    let mut rendered = format!(
        "<table class=\"{}\"><thead><tr>",
        escape_html_text(class_name)
    );
    for header in headers {
        write!(rendered, "<th>{}</th>", escape_html_text(header))
            .expect("writing to string cannot fail");
    }
    rendered.push_str("</tr></thead><tbody>");
    for row in rows {
        rendered.push_str("<tr>");
        for cell in row {
            write!(rendered, "<td>{cell}</td>").expect("writing to string cannot fail");
        }
        rendered.push_str("</tr>");
    }
    rendered.push_str("</tbody></table>");
    rendered
}

/// Splice the renderer's HTML into `source` as placeholders, returning the
/// HTML fragments they stand for. The renderer's own HTML is trusted: it
/// must not pass through the raw-HTML sanitizer meant for user content,
/// which cleans each inline tag on its own and so closes every `<span>` or
/// `<a>` at once. [`restore_rendered_fragments`] puts it back after the
/// Markdown is rendered.
fn apply_markdown_replacements(
    source: &str,
    mut replacements: Vec<HtmlMarkdownReplacement>,
) -> (String, Vec<String>) {
    let mut fragments = Vec::new();
    replacements.sort_by(|left, right| left.start.cmp(&right.start).then(right.end.cmp(&left.end)));
    let mut rendered = String::new();
    let mut cursor = 0_usize;
    for replacement in replacements {
        if replacement.start < cursor
            || replacement.end < replacement.start
            || replacement.end > source.len()
        {
            continue;
        }
        rendered.push_str(&source[cursor..replacement.start]);
        rendered.push_str(&fragment_placeholder(fragments.len()));
        fragments.push(replacement.replacement);
        cursor = replacement.end;
    }
    rendered.push_str(&source[cursor..]);
    (rendered, fragments)
}

/// Private-use characters pass through Markdown rendering unescaped.
fn fragment_placeholder(index: usize) -> String {
    format!("\u{E000}{index}\u{E001}")
}

fn restore_rendered_fragments(html: &str, fragments: &[String]) -> String {
    if fragments.is_empty() {
        return html.to_string();
    }
    let mut restored = html.to_string();
    for (index, fragment) in fragments.iter().enumerate() {
        let placeholder = fragment_placeholder(index);
        // A block on its own line became a paragraph; drop the wrapper.
        restored = restored.replace(&format!("<p>{placeholder}</p>"), fragment);
        restored = restored.replace(&placeholder, fragment);
    }
    restored
}

pub(crate) fn resolve_relative_asset_path(
    source_document_path: Option<&str>,
    target: &str,
) -> Option<String> {
    let target = target.trim();
    if target.is_empty() {
        return None;
    }
    let source_document_path = source_document_path?;
    let source_dir = Path::new(source_document_path).parent()?;
    Some(normalize_target_path(
        &source_dir.join(target).to_string_lossy(),
    ))
}

fn normalize_target_path(path: &str) -> String {
    let mut normalized = PathBuf::new();
    for component in Path::new(path).components() {
        match component {
            Component::Prefix(_) | Component::RootDir | Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            Component::Normal(part) => normalized.push(part),
        }
    }
    normalized.to_string_lossy().replace('\\', "/")
}

fn resolve_lookup_keys(source_document_path: &str, path_part: &str) -> Vec<String> {
    let trimmed = path_part.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }

    let mut keys = Vec::new();
    let mut push_key = |candidate: String| {
        if !candidate.is_empty() && !keys.contains(&candidate) {
            keys.push(candidate);
        }
    };

    let direct = trimmed.trim_start_matches("./").to_string();
    push_key(direct.clone());
    let normalized_direct = normalize_target_path(&direct);
    push_key(normalized_direct.clone());

    if trimmed.starts_with('.') || trimmed.contains('/') {
        if let Some(source_dir) = Path::new(source_document_path).parent() {
            let joined = normalize_target_path(&source_dir.join(trimmed).to_string_lossy());
            push_key(joined);
        }
    }

    keys
}

fn resolve_note_href(
    source_document_path: &str,
    path_part: &str,
    fragment: Option<&str>,
    targets: &HashMap<String, String>,
    folder_notes: &crate::folder_notes::FolderNotesConfig,
    legacy: bool,
) -> Option<String> {
    for key in resolve_lookup_keys(source_document_path, path_part) {
        let mut candidates = vec![key.clone()];
        let has_markdown_extension = Path::new(&key)
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("md"));
        if !has_markdown_extension {
            candidates.push(format!("{key}.md"));
            if let Some(folder_note) = folder_notes.note_path_for_folder(&key) {
                candidates.push(folder_note);
            }
        }
        if has_markdown_extension {
            let stem = Path::new(&key).with_extension("");
            let normalized = stem.to_string_lossy().replace('\\', "/");
            if !normalized.is_empty() {
                candidates.push(normalized);
            }
        }
        for candidate in candidates {
            let Some(target) = targets.get(&candidate) else {
                continue;
            };
            let mut rewritten = target.clone();
            if let Some(fragment) = fragment.filter(|value| !value.is_empty()).map(|value| {
                if legacy {
                    legacy_slug(value)
                } else {
                    fragment_id(value)
                }
            }) {
                rewritten.push('#');
                rewritten.push_str(&fragment);
            }
            return Some(rewritten);
        }
    }
    None
}

fn resolve_asset_href(
    source_document_path: &str,
    path_part: &str,
    fragment: Option<&str>,
    targets: &HashMap<String, String>,
) -> Option<String> {
    for key in resolve_lookup_keys(source_document_path, path_part) {
        let Some(target) = targets.get(&key) else {
            continue;
        };
        let mut rewritten = target.clone();
        if let Some(fragment) = fragment.filter(|value| !value.is_empty()) {
            rewritten.push('#');
            rewritten.push_str(fragment);
        }
        return Some(rewritten);
    }
    None
}

/// The fragment a link to the heading `text` carries in rendered HTML:
/// the heading's id.
#[must_use]
pub fn slugify_fragment(text: &str) -> String {
    crate::emit::heading_id(text)
}

/// Heading ids as the pipeline before the document tree wrote them.
fn legacy_slug(text: &str) -> String {
    let mut slug = String::new();
    let mut last_was_dash = false;
    for character in text.trim().chars() {
        let lower = character.to_ascii_lowercase();
        if lower.is_ascii_alphanumeric() {
            slug.push(lower);
            last_was_dash = false;
        } else if !last_was_dash {
            slug.push('-');
            last_was_dash = true;
        }
    }
    let slug = slug.trim_matches('-').to_string();
    if slug.is_empty() {
        "section".to_string()
    } else {
        slug
    }
}

fn is_external_href(destination: &str) -> bool {
    destination.starts_with('#')
        || destination.starts_with("mailto:")
        || destination.starts_with("tel:")
        || destination.starts_with("obsidian:")
        || destination.contains("://")
}

fn is_safe_render_url(destination: &str) -> bool {
    if destination.trim() != destination || destination.chars().any(char::is_control) {
        return false;
    }
    let Some(colon_index) = destination.find(':') else {
        return true;
    };
    let path_delimiter = destination
        .find(['/', '?', '#'])
        .unwrap_or(destination.len());
    if colon_index > path_delimiter {
        return true;
    }
    matches!(
        destination[..colon_index].to_ascii_lowercase().as_str(),
        "http" | "https" | "mailto" | "tel" | "obsidian"
    )
}

/// A Numerals block as lines of input and result spans, the structure the
/// plugin renders; TeX parts become math spans for the page's math renderer.
fn render_numerals_html(outcome: &crate::numerals::NumeralsOutcome) -> String {
    use crate::numerals::{NumeralsOutcome, NumeralsStyle};
    use std::fmt::Write as _;
    let math = |tex: &str| {
        format!(
            "<span class=\"math math-inline\">{}</span>",
            escape_html_text(tex)
        )
    };
    match outcome {
        NumeralsOutcome::Inline { text, tex: true } => math(text),
        NumeralsOutcome::Inline { text, tex: false } => escape_html_text(text),
        NumeralsOutcome::Error { message, .. } => render_message_html("Numerals error:", message),
        NumeralsOutcome::Block { style, output, .. } => {
            let style_class = match style {
                NumeralsStyle::Plain => "numerals-plain",
                NumeralsStyle::Tex => "numerals-tex",
                NumeralsStyle::Highlight => "numerals-syntax",
            };
            let mut html = format!("<div class=\"numerals-block {style_class}\">");
            for line in &output.lines {
                let class = if line.emitter {
                    "numerals-line numerals-emitter"
                } else {
                    "numerals-line"
                };
                let comment = line.comment.as_deref().map_or_else(String::new, |comment| {
                    format!(
                        "<span class=\"numerals-inline-comment\">{}</span>",
                        escape_html_text(comment)
                    )
                });
                let (input, result) = match (&line.tex_input, &line.tex_result, &line.result) {
                    (Some(input), Some(result), _) => (math(input), math(result)),
                    (_, _, Some(result)) => {
                        (escape_html_text(&line.input), escape_html_text(result))
                    }
                    _ => (escape_html_text(&line.input), String::new()),
                };
                let _ = write!(
                    html,
                    "<div class=\"{class}\"><span class=\"numerals-input\">{input}{comment}</span><span class=\"numerals-result\">{result}</span></div>"
                );
            }
            if let Some(error) = &output.error {
                let _ = write!(
                    html,
                    "<div class=\"numerals-line numerals-error-line\"><span class=\"numerals-input\">{}</span><span class=\"numerals-result\"><span class=\"numerals-error-name\">{}:</span> <span class=\"numerals-error-message\">{}</span></span></div>",
                    escape_html_text(&error.input),
                    escape_html_text(&error.name),
                    escape_html_text(&error.message)
                );
            }
            for warning in &output.warnings {
                let _ = write!(
                    html,
                    "<div class=\"numerals-warning\">{}</div>",
                    escape_html_text(warning)
                );
            }
            html.push_str("</div>");
            html
        }
    }
}

fn render_message_html(title: &str, message: &str) -> String {
    format!(
        "<div class=\"render-message\"><strong>{}</strong> {}</div>",
        escape_html_text(title),
        escape_html_text(message)
    )
}

fn escape_html_text(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#39;"),
            _ => escaped.push(character),
        }
    }
    escaped
}

fn render_plain_json_value(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        Value::Bool(flag) => flag.to_string(),
        Value::Number(number) => crate::dynamic_content::format_number(number),
        other => serde_json::to_string(other).unwrap_or_else(|_| other.to_string()),
    }
}

fn parse_diagnostic_kind_name(kind: ParseDiagnosticKind) -> &'static str {
    match kind {
        ParseDiagnosticKind::HtmlLink => "html_link",
        ParseDiagnosticKind::LinkInComment => "link_in_comment",
        ParseDiagnosticKind::MalformedFrontmatter => "malformed_frontmatter",
        ParseDiagnosticKind::UnsupportedSyntax => "unsupported_syntax",
        ParseDiagnosticKind::ResourceLimit => "resource_limit",
    }
}

fn select_render_title(
    source_path: Option<&str>,
    headings: &[HtmlRenderHeading],
) -> Option<String> {
    headings
        .iter()
        .find(|heading| heading.level == 1)
        .map(|heading| heading.text.clone())
        .or_else(|| {
            source_path.and_then(|path| {
                Path::new(path)
                    .file_stem()
                    .and_then(|value| value.to_str())
                    .map(ToOwned::to_owned)
            })
        })
}

#[cfg(test)]
mod tests {
    use super::{
        render_note_fragment_html, render_note_html, render_vault_html, HtmlDataviewJsPolicy,
        HtmlRawHtmlPolicy, HtmlRenderOptions, VaultHtmlRenderer,
    };
    use crate::{scan_vault, ScanMode, VaultPaths};
    use std::fs;
    use tempfile::TempDir;

    #[test]
    fn renders_links_and_embeds_in_silverbullet_spaces_by_silverbullet_rules() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let root = temp_dir.path();
        for (path, text) in [
            (
                ".vulcan/config.toml",
                "[silverbullet]\nspaces = [\"Space\"]\n",
            ),
            ("Space/Notes.md", "root body\n"),
            ("Space/docs/Notes.md", "near body\n"),
        ] {
            let target = root.join(path);
            fs::create_dir_all(target.parent().unwrap()).unwrap();
            fs::write(target, text).unwrap();
        }
        let paths = VaultPaths::new(root);
        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        // The exact path from the space root wins over the nearer note.
        let result = render_note_html(&paths, "Space/docs/Page.md", "![[Notes]]\n");
        assert!(result.html.contains("root body"), "{}", result.html);
        assert!(!result.html.contains("near body"), "{}", result.html);

        // `%%` and `$…$` are text, and `${…}` holds no link.
        let result = render_note_html(
            &paths,
            "Space/docs/Page.md",
            "%% kept %% $5 and $10 ${query[[Notes]]}\n",
        );
        assert!(result.html.contains("%% kept %%"), "{}", result.html);
        assert!(result.html.contains("$5 and $10"), "{}", result.html);
        assert!(result.html.contains("${query[[Notes]]}"), "{}", result.html);
        assert!(!result.html.contains("href"), "{}", result.html);
        // Outside the space, `%%` is still a comment.
        let result = render_note_html(&paths, "Page.md", "%% hidden %% shown\n");
        assert!(!result.html.contains("hidden"), "{}", result.html);
    }

    #[test]
    fn inline_expressions_in_silverbullet_spaces_resolve_by_silverbullet_rules() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let root = temp_dir.path();
        for (path, text) in [
            (
                ".vulcan/config.toml",
                "[silverbullet]\nspaces = [\"Space\"]\n",
            ),
            ("Space/Notes.md", "---\nstatus: rootstatus\n---\n"),
            ("Space/docs/Notes.md", "---\nstatus: nearstatus\n---\n"),
            ("Space/docs/Page.md", "`= [[Notes]].status`\n"),
        ] {
            let target = root.join(path);
            fs::create_dir_all(target.parent().unwrap()).unwrap();
            fs::write(target, text).unwrap();
        }
        let paths = VaultPaths::new(root);
        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let result = render_note_html(&paths, "Space/docs/Page.md", "`= [[Notes]].status`\n");
        assert!(result.html.contains("rootstatus"), "{}", result.html);
    }

    fn build_render_vault() -> (TempDir, VaultPaths) {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should exist");
        fs::create_dir_all(vault_root.join("assets")).expect("assets dir should exist");
        fs::write(
            vault_root.join("Dashboard.md"),
            concat!(
                "---\nstatus: draft\n---\n\n",
                "# Dashboard\n\n",
                "owner:: [[People/Alice]]\n\n",
                "![[assets/logo.png]]\n\n",
                "```dataview\n",
                "TABLE file.name AS Name FROM \"People\"\n",
                "```\n\n",
                "```tasks\n",
                "not done\n",
                "```\n",
            ),
        )
        .expect("dashboard should write");
        fs::create_dir_all(vault_root.join("People")).expect("people dir");
        fs::write(
            vault_root.join("People/Alice.md"),
            "# Alice\n\n- [ ] Follow up\n",
        )
        .expect("alice should write");
        fs::write(vault_root.join("assets/logo.png"), b"logo").expect("asset should write");
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        (temp_dir, paths)
    }

    fn copy_dir(source: &std::path::Path, destination: &std::path::Path) {
        fs::create_dir_all(destination).expect("destination should be created");
        for entry in fs::read_dir(source).expect("fixture should read") {
            let entry = entry.expect("entry should read");
            let target = destination.join(entry.file_name());
            if entry.file_type().expect("file type").is_dir() {
                copy_dir(&entry.path(), &target);
            } else {
                fs::copy(entry.path(), target).expect("fixture file should copy");
            }
        }
    }

    fn vault_files(root: &std::path::Path, folder: &std::path::Path, files: &mut Vec<String>) {
        for entry in fs::read_dir(folder).expect("folder should read") {
            let entry = entry.expect("entry should read");
            let path = entry.path();
            let relative = path.strip_prefix(root).expect("inside the vault");
            if relative.starts_with(".vulcan") || relative.starts_with(".obsidian") {
                continue;
            }
            if entry.file_type().expect("file type").is_dir() {
                vault_files(root, &path, files);
            } else {
                files.push(relative.to_string_lossy().replace('\\', "/"));
            }
        }
    }

    /// The resolver oracle (docs/specs/wiki-shell.md §3.2): over every
    /// fixture vault, each link the renderer draws goes where `vulcan
    /// links` says it resolves, and a link the index leaves unresolved
    /// gets no page.
    #[test]
    fn rendered_links_resolve_like_the_index_over_every_fixture_vault() {
        use super::LinkTarget;
        let is_note = |path: &str| {
            std::path::Path::new(path)
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
        };
        let fixtures =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures/vaults");
        let mut checked = 0;
        let mut names = fs::read_dir(&fixtures)
            .expect("fixtures should read")
            .map(|entry| entry.expect("entry").file_name())
            .collect::<Vec<_>>();
        names.sort();
        for name in names {
            let temp_dir = TempDir::new().expect("temp dir should be created");
            let root = temp_dir.path().join("vault");
            copy_dir(&fixtures.join(&name), &root);
            fs::create_dir_all(root.join(".vulcan")).expect(".vulcan dir should exist");
            // The SilverBullet fixture is a space, which `.vulcan/` (not in
            // Git) declares; renders must agree with the index there too.
            if name == "silverbullet" {
                fs::write(
                    root.join(".vulcan/config.toml"),
                    "[silverbullet]\nspaces = [\"Space\"]\n",
                )
                .expect("config should write");
            }
            let paths = VaultPaths::new(&root);
            scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
            let mut files = Vec::new();
            vault_files(&root, &root, &mut files);
            let href = |path: &str| {
                let prefix = if is_note(path) { "/n/" } else { "/a/" };
                format!("{prefix}{path}")
            };
            let mut notes = crate::properties::load_note_index(&paths)
                .expect("note index should load")
                .into_values()
                .map(|note| note.document_path)
                .filter(|path| is_note(path))
                .collect::<Vec<_>>();
            notes.sort();
            let assets = files
                .iter()
                .filter(|path| !is_note(path))
                .collect::<Vec<_>>();
            let targets = super::HtmlLinkTargets {
                note_hrefs: notes
                    .iter()
                    .map(|path| ((*path).clone(), href(path)))
                    .collect(),
                asset_hrefs: assets
                    .iter()
                    .map(|path| ((*path).clone(), href(path)))
                    .collect(),
                ..super::HtmlLinkTargets::default()
            };
            let renderer = VaultHtmlRenderer::load(&paths);
            for note in &notes {
                let report = crate::query_links(&paths, note).expect("links should query");
                let mut pool = std::collections::HashMap::<_, std::collections::VecDeque<_>>::new();
                for record in report.links {
                    pool.entry(record.raw_text.clone())
                        .or_default()
                        .push_back(record);
                }
                let source = fs::read_to_string(root.join(note)).expect("note should read");
                for (raw, target) in renderer.tree_link_targets(&source, note, &targets) {
                    let record = pool
                        .get_mut(&raw)
                        .and_then(std::collections::VecDeque::pop_front)
                        .unwrap_or_else(|| {
                            panic!("{name:?} {note}: `{raw}` is a link the index does not have")
                        });
                    let page = match &target {
                        // A heading or block of the note itself.
                        LinkTarget::Internal(page) if page.starts_with('#') => {
                            Some(super::encode_url(&href(note)))
                        }
                        LinkTarget::Internal(page)
                            if page.starts_with("/n/") || page.starts_with("/a/") =>
                        {
                            Some(page.split('#').next().unwrap_or_default().to_string())
                        }
                        _ => None,
                    };
                    let expected = record
                        .resolved_target_path
                        .as_deref()
                        .map(|path| super::encode_url(&href(path)));
                    assert_eq!(
                        page, expected,
                        "{name:?} {note}: `{raw}` renders as {target:?}"
                    );
                    checked += 1;
                }
            }
        }
        assert!(checked >= 50, "only {checked} links were checked");
    }

    #[test]
    fn note_html_renders_github_tables_and_strikethrough() {
        let (_temp_dir, paths) = build_render_vault();
        let source = concat!(
            "| Who | Note |\n",
            "|-----|------|\n",
            "| [[People/Alice\\|Alice]] | ~~old~~ new |\n",
        );

        let rendered = render_note_html(&paths, "Table.md", source);

        assert!(
            rendered.html.contains("<table data-line=\"0\">"),
            "{}",
            rendered.html
        );
        assert!(rendered.html.contains("<th>Who</th>"), "{}", rendered.html);
        assert!(
            rendered.html.contains("<del>old</del>"),
            "{}",
            rendered.html
        );
        assert!(
            rendered.html.contains(">Alice</a>") && !rendered.html.contains("| Who |"),
            "an escaped alias pipe stays inside its cell: {}",
            rendered.html
        );
    }

    #[test]
    fn note_html_renders_headings_assets_and_dynamic_blocks() {
        let (_temp_dir, paths) = build_render_vault();
        let source = fs::read_to_string(paths.vault_root().join("Dashboard.md"))
            .expect("dashboard should read");

        let rendered = render_note_html(&paths, "Dashboard.md", &source);

        assert!(
            rendered.html.contains(">Dashboard</h1>")
                && rendered.html.contains("<h1 id=\"h-dashboard\""),
            "{}",
            rendered.html
        );
        assert!(rendered
            .html
            .contains("class=\"asset-embed asset-embed-image\""));
        assert!(rendered.html.contains("Alice"));
        assert!(rendered.html.contains("class=\"tasks-query-list\""));
        assert!(
            !rendered.html.contains("status: draft"),
            "frontmatter should stay out of rendered html"
        );
    }

    #[test]
    fn note_html_marks_math_and_mermaid_for_optional_runtime_enhancement() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should exist");
        fs::write(
            vault_root.join("Home.md"),
            concat!(
                "# Home\n\n",
                "Inline math: $x + y$.\n\n",
                "$$\n",
                "x^2 + y^2 = z^2\n",
                "$$\n\n",
                "```mermaid\n",
                "flowchart TD\n",
                "  A --> B\n",
                "```\n",
            ),
        )
        .expect("home should write");
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let source =
            fs::read_to_string(paths.vault_root().join("Home.md")).expect("home should read");

        let rendered = render_note_html(&paths, "Home.md", &source);

        assert!(rendered.html.contains(r#"data-site-math="inline""#));
        assert!(rendered.html.contains(r#"data-site-math="display""#));
        assert!(rendered.html.contains(r#"data-site-mermaid-source="true""#));
        assert!(rendered.html.contains(r#"class="language-mermaid""#));
    }

    #[test]
    fn note_html_rewrites_markdown_paths_without_extensions() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should exist");
        fs::write(
            vault_root.join(".vulcan/config.toml"),
            "[folder_notes]\nplacement = \"inside\"\nname = \"index\"\n",
        )
        .expect("folder-note config should write");
        let paths = VaultPaths::new(&vault_root);
        let link_targets = super::HtmlLinkTargets {
            note_hrefs: std::collections::HashMap::from([
                (
                    "Projects/Alpha.md".to_string(),
                    "/notes/projects/alpha/".to_string(),
                ),
                ("Guides/index.md".to_string(), "/notes/guides/".to_string()),
            ]),
            ..super::HtmlLinkTargets::default()
        };

        let rendered = render_vault_html(
            &paths,
            "[Alpha](Projects/Alpha) and [Guides](Guides)",
            &HtmlRenderOptions {
                source_path: Some("Home.md"),
                full_document: false,
                link_targets: Some(&link_targets),
                ..HtmlRenderOptions::default()
            },
        );

        assert!(rendered
            .html
            .contains(r#"<a class="internal-link" href="/notes/projects/alpha/">Alpha</a>"#));
        assert!(rendered
            .html
            .contains(r#"<a class="internal-link" href="/notes/guides/">Guides</a>"#));
    }

    #[test]
    fn note_html_renders_task_list_checkboxes() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should exist");
        let paths = VaultPaths::new(&vault_root);

        let rendered = render_vault_html(
            &paths,
            "- [ ] Todo\n- [x] Done\n",
            &HtmlRenderOptions {
                source_path: Some("Checklist.md"),
                full_document: false,
                ..HtmlRenderOptions::default()
            },
        );

        assert!(rendered.html.contains(r#"type="checkbox""#));
        assert!(rendered.html.contains("Todo"));
        assert!(rendered.html.contains("Done"));
    }

    #[test]
    fn loaded_html_renderer_matches_one_shot_output_across_notes() {
        let (_temp_dir, paths) = build_render_vault();
        let html_renderer = VaultHtmlRenderer::load(&paths);

        for path in ["Dashboard.md", "People/Alice.md"] {
            let source =
                fs::read_to_string(paths.vault_root().join(path)).expect("note source should read");
            let actual = html_renderer.render(
                &source,
                &HtmlRenderOptions {
                    source_path: Some(path),
                    full_document: true,
                    ..HtmlRenderOptions::default()
                },
            );

            assert_eq!(actual, render_note_html(&paths, path, &source));
        }
    }

    #[test]
    fn fragment_html_keeps_fragment_semantics() {
        let (_temp_dir, paths) = build_render_vault();
        let rendered = render_note_fragment_html(&paths, Some("Dashboard.md"), "---\n\nAfter");

        assert!(
            rendered.html.contains("<hr data-line=\"0\">"),
            "{}",
            rendered.html
        );
        assert!(rendered.html.contains("<p data-line=\"2\">After</p>"));
    }

    #[test]
    fn numbers_render_like_dataview() {
        assert_eq!(super::render_plain_json_value(&serde_json::json!(1.0)), "1");
        assert_eq!(
            super::render_plain_json_value(&serde_json::json!(1.5)),
            "1.5"
        );
        assert_eq!(super::render_plain_json_value(&serde_json::json!(3)), "3");
    }

    #[test]
    fn renderer_html_bypasses_the_raw_html_sanitizer() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should exist");
        let paths = VaultPaths::new(&vault_root);
        let mut targets = super::HtmlLinkTargets::default();
        targets
            .tag_hrefs
            .insert("project".to_string(), "/tags/project".to_string());

        let rendered = render_vault_html(
            &paths,
            "status:: active and #project <span onclick=\"evil()\">user</span>\n",
            &HtmlRenderOptions {
                link_targets: Some(&targets),
                full_document: false,
                ..HtmlRenderOptions::default()
            },
        );

        let html = rendered.html;
        assert!(
            html.contains("<span class=\"dataview-inline-field-key\">status</span>"),
            "{html}"
        );
        assert!(
            html.contains("<a class=\"tag\" href=\"/tags/project\">#project</a>"),
            "{html}"
        );
        assert!(!html.contains("onclick"), "{html}");
        assert!(!html.contains('\u{E000}'), "{html}");
    }

    /// Wikilinks reach the note the index resolves them to, whatever name
    /// they use, and links to missing notes render without an href.
    #[test]
    fn wikilinks_render_to_the_notes_the_index_resolves() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should exist");
        fs::create_dir_all(vault_root.join("Sub Folder")).expect("sub folder");
        fs::create_dir_all(vault_root.join("Journal")).expect("journal folder");
        fs::write(
            vault_root.join("Home.md"),
            "---\naliases: [Start]\n---\n# Home\n",
        )
        .expect("home should write");
        fs::write(vault_root.join("Sub Folder/Deep Note.md"), "# Deep\n").expect("deep note");
        fs::write(vault_root.join("Café.md"), "# Café\n").expect("cafe note");
        fs::create_dir_all(vault_root.join("files")).expect("files folder");
        fs::write(vault_root.join("files/report.pdf"), b"%PDF").expect("report");
        let source = concat!(
            "[[Deep Note]] [[deep note|Lower]] [[Start|alias]] [[Café]] ",
            "[[Deep Note#Deep|Heading]] [[Missing Note]] [[missing.pdf]] ",
            "[[report.pdf]] [[data.csv]] [[Note v1.2]]\n",
        );
        fs::write(vault_root.join("Journal/Links.md"), source).expect("links note");
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let link_targets = super::HtmlLinkTargets {
            note_hrefs: [
                "Home.md",
                "Sub Folder/Deep Note.md",
                "Café.md",
                "Journal/Links.md",
            ]
            .into_iter()
            .map(|path| (path.to_string(), format!("/n/{path}")))
            .collect(),
            asset_hrefs: std::collections::HashMap::from([(
                "files/report.pdf".to_string(),
                "/a/files/report.pdf".to_string(),
            )]),
            ..super::HtmlLinkTargets::default()
        };

        let html = render_vault_html(
            &paths,
            source,
            &HtmlRenderOptions {
                source_path: Some("Journal/Links.md"),
                full_document: false,
                link_targets: Some(&link_targets),
                ..HtmlRenderOptions::default()
            },
        )
        .html;

        for expected in [
            r#"<a class="internal-link" href="/n/Sub%20Folder/Deep%20Note.md">Deep Note</a>"#,
            r#"<a class="internal-link" href="/n/Sub%20Folder/Deep%20Note.md">Lower</a>"#,
            r#"<a class="internal-link" href="/n/Home.md">alias</a>"#,
            r#"<a class="internal-link" href="/n/Caf%C3%A9.md">Café</a>"#,
            r#"<a class="internal-link" href="/n/Sub%20Folder/Deep%20Note.md#h-deep">Heading</a>"#,
            r#"<a class="internal-link is-unresolved">Missing Note</a>"#,
            r#"<a class="internal-link" href="missing.pdf">missing.pdf</a>"#,
            r#"<a class="internal-link" href="/a/files/report.pdf">report.pdf</a>"#,
            r#"<a class="internal-link is-unresolved">data.csv</a>"#,
            r#"<a class="internal-link is-unresolved">Note v1.2</a>"#,
        ] {
            assert!(html.contains(expected), "missing {expected} in {html}");
        }
        // The hrefs agree with the index's resolution.
        let report = crate::query_links(&paths, "Journal/Links.md").expect("links should query");
        let resolved = report
            .links
            .iter()
            .filter_map(|link| link.resolved_target_path.as_deref())
            .collect::<Vec<_>>();
        assert_eq!(
            resolved,
            [
                "Sub Folder/Deep Note.md",
                "Sub Folder/Deep Note.md",
                "Home.md",
                "Café.md",
                "Sub Folder/Deep Note.md",
                "files/report.pdf",
            ]
        );
    }

    #[test]
    fn a_wikilink_wrapped_across_lines_links_its_target() {
        let (_temp_dir, paths) = build_render_vault();
        let html = render_note_fragment_html(
            &paths,
            Some("Dashboard.md"),
            "See [[People/Alice#Some\n    heading|Alice]].",
        )
        .html;
        assert!(
            html.contains(
                r#"<a class="internal-link" href="People/Alice#h-some-heading">Alice</a>"#
            ),
            "{html}"
        );
    }

    /// A note the reader may not see renders exactly like a missing one:
    /// links and embeds to it never retarget to a visible namesake, and
    /// Dataview values linking it carry no address.
    #[test]
    fn hidden_link_targets_render_like_missing_notes() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        for folder in [".vulcan", "Private", "Archive", "Pub"] {
            fs::create_dir_all(vault_root.join(folder)).expect("folder should exist");
        }
        fs::write(
            vault_root.join(".vulcan/config.toml"),
            "[permissions.profiles.public]\nread = { allow = [\"folder:**\"], deny = [\"folder:Private/**\"] }\n",
        )
        .expect("config should write");
        fs::write(
            vault_root.join("Private/Plan.md"),
            "# Hidden plan\n\nhunter2\n",
        )
        .expect("private plan");
        fs::write(
            vault_root.join("Archive/Plan.md"),
            "# Archived plan\n\nold news\n",
        )
        .expect("archived plan");
        fs::write(vault_root.join("Pub/A.md"), "Links [[Private/Plan]].\n").expect("pub note");
        let source = concat!(
            "Hidden [[Private/Plan]] missing [[Private/Nothing]] name [[Plan]]\n\n",
            "![[Private/Plan]]\n\n![[Private/Nothing]]\n\n",
            "Inline `= [[Private/Plan]]` and `= [[Private/Nothing]]`.\n\n",
            "```dataview\nTABLE file.outlinks FROM \"Pub\"\n```\n",
        );
        fs::write(vault_root.join("Home.md"), source).expect("home note");
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let profile = crate::resolve_permission_profile(&paths, Some("public"))
            .expect("profile should resolve");
        let guard = crate::ProfilePermissionGuard::new(&paths, profile);
        let link_targets = super::HtmlLinkTargets {
            note_hrefs: ["Home.md", "Archive/Plan.md", "Pub/A.md"]
                .into_iter()
                .map(|path| (path.to_string(), format!("/n/{path}")))
                .collect(),
            ..super::HtmlLinkTargets::default()
        };

        let html = VaultHtmlRenderer::load_with_guard(&paths, Some(&guard))
            .render(
                source,
                &HtmlRenderOptions {
                    source_path: Some("Home.md"),
                    guard: Some(&guard),
                    full_document: false,
                    link_targets: Some(&link_targets),
                    ..HtmlRenderOptions::default()
                },
            )
            .html;

        for leaked in [
            "hunter2",
            "Hidden plan",
            "Archived plan",
            "Archive/Plan",
            "href=\"Private",
        ] {
            assert!(!html.contains(leaked), "`{leaked}` in {html}");
        }
        for expected in [
            r#"<a class="internal-link is-unresolved">Private/Plan</a>"#,
            r#"<a class="internal-link is-unresolved">Plan</a>"#,
        ] {
            assert!(html.contains(expected), "missing {expected} in {html}");
        }
        // Hidden and missing targets are indistinguishable.
        assert_eq!(
            html.matches(r#"<a class="internal-link is-unresolved">Private/Plan</a>"#)
                .count(),
            html.matches(r#"<a class="internal-link is-unresolved">Private/Nothing</a>"#)
                .count()
                + 1,
            "{html}"
        );
        assert_eq!(
            html.matches("could not resolve embedded note `![[Private/Plan]]`")
                .count(),
            html.matches("could not resolve embedded note `![[Private/Nothing]]`")
                .count(),
            "{html}"
        );
    }

    #[test]
    fn frontmatter_tags_do_not_splice_links_into_the_metadata_fence() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should exist");
        let paths = VaultPaths::new(&vault_root);
        let mut targets = super::HtmlLinkTargets::default();
        for tag in ["home", "inline"] {
            targets
                .tag_hrefs
                .insert(tag.to_string(), format!("/tags/{tag}/"));
        }

        let rendered = render_vault_html(
            &paths,
            "---\ntags: [home]\naliases: [Start]\n---\n\n# Home\n\nBody #inline\n",
            &HtmlRenderOptions {
                source_path: Some("Home.md"),
                link_targets: Some(&targets),
                ..HtmlRenderOptions::default()
            },
        );

        let html = rendered.html;
        assert!(!html.contains("ags: [home]"), "{html}");
        assert!(!html.contains("aliases"), "{html}");
        assert!(!html.contains("/tags/home/"), "{html}");
        assert!(
            html.contains("<h1 id=\"h-home\" data-line=\"5\">Home</h1>"),
            "{html}"
        );
        assert!(
            html.contains("<a class=\"tag\" href=\"/tags/inline/\">#inline</a>"),
            "{html}"
        );
    }

    #[test]
    fn dataviewjs_static_policy_can_render_js_output() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should exist");
        fs::write(
            vault_root.join("Home.md"),
            concat!(
                "# Home\n\n",
                "```dataviewjs\n",
                "dv.paragraph('Hello from JS')\n",
                "```\n",
            ),
        )
        .expect("home should write");
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let source =
            fs::read_to_string(paths.vault_root().join("Home.md")).expect("home should read");

        let rendered = render_vault_html(
            &paths,
            &source,
            &HtmlRenderOptions {
                source_path: Some("Home.md"),
                dataview_js_policy: HtmlDataviewJsPolicy::Static,
                ..HtmlRenderOptions::default()
            },
        );

        assert!(rendered.html.contains("Hello from JS"));
    }

    /// Cells and list items show values as Dataview's `Lit` does; inline
    /// values join lists with commas.
    #[test]
    fn script_values_render_like_dataview() {
        use std::fmt::Write as _;

        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should exist");
        let source = concat!(
            "```dataviewjs\n",
            "dv.table(['a', 'b', 'c'], [[null, ['x', 'y'], { due: 1, tags: [] }]]);\n",
            "dv.list([null, [1, 2]]);\n",
            "```\n\n",
            "Inline: `= list(1, null)`\n",
        );
        fs::write(vault_root.join("Home.md"), source).expect("home should write");
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");

        let html = render_vault_html(
            &paths,
            source,
            &HtmlRenderOptions {
                source_path: Some("Home.md"),
                dataview_js_policy: HtmlDataviewJsPolicy::Static,
                ..HtmlRenderOptions::default()
            },
        )
        .html;

        let list = |items: &[&str]| {
            let mut rendered =
                String::from("<ul class=\"dataview dataview-ul dataview-result-list-ul\">");
            for item in items {
                write!(
                    rendered,
                    "<li class=\"dataview-result-list-li\">{item}</li>"
                )
                .unwrap();
            }
            rendered + "</ul>"
        };
        for expected in [
            "<td>-</td>".to_string(),
            format!("<td>{}</td>", list(&["x", "y"])),
            "<li class=\"dataview dataview-li dataview-result-object-li\">due: 1</li>".to_string(),
            format!(
                "<li class=\"dataview dataview-li dataview-result-object-li\">tags: {}</li>",
                list(&[])
            ),
            "<li>-</li>".to_string(),
            format!("<li>{}</li>", list(&["1", "2"])),
            "<span class=\"dataview dataview-result-list-span\">1, -</span>".to_string(),
        ] {
            assert!(html.contains(&expected), "missing {expected} in {html}");
        }
    }

    /// As Dataview, `dv.paragraph`, `dv.span`, `dv.header`, and `dv.el`
    /// render their text as Markdown, and `dv.el` cannot smuggle markup the
    /// raw-HTML sanitizer would remove.
    #[test]
    fn script_text_renders_as_markdown_and_elements_are_sanitized() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should exist");
        let source = concat!(
            "```dataviewjs\n",
            "dv.paragraph('**bold** and [[Other]]');\n",
            "dv.paragraph('one\\n\\ntwo');\n",
            "dv.span('*em*');\n",
            "dv.header(2, '`code`');\n",
            "dv.el('b', '*x*', { cls: 'tag' });\n",
            "dv.el('a', 'click', { attr: { href: 'javascript:alert(1)', onclick: 'alert(2)' } });\n",
            "dv.el('script', 'alert(3)');\n",
            "```\n",
        );
        fs::write(vault_root.join("Home.md"), source).expect("home should write");
        fs::write(vault_root.join("Other.md"), "# Other\n").expect("other should write");
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");

        let html = render_vault_html(
            &paths,
            source,
            &HtmlRenderOptions {
                source_path: Some("Home.md"),
                dataview_js_policy: HtmlDataviewJsPolicy::Static,
                ..HtmlRenderOptions::default()
            },
        )
        .html;

        for expected in [
            "<p><strong>bold</strong> and <a",
            "<p>one</p>\n<p>two</p>",
            "<span><em>em</em></span>",
            "<h2><code>code</code></h2>",
            "<em>x</em></b>",
            "click</a>",
        ] {
            assert!(html.contains(expected), "missing {expected} in {html}");
        }
        for forbidden in ["javascript:", "onclick", "<script", "<p><p>"] {
            assert!(!html.contains(forbidden), "found {forbidden} in {html}");
        }
    }

    /// As Dataview's `renderValue` with lists expanded, `dv.paragraph` and
    /// its kin render a value that is not text as a table cell shows it:
    /// null as `-`, a link as a link, a list or object as a nested list;
    /// numbers stay text and `undefined` renders nothing.
    #[test]
    fn script_values_render_as_dataview_values() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should exist");
        let source = concat!(
            "```dataviewjs\n",
            "dv.paragraph(null);\n",
            "dv.paragraph(['a', dv.fileLink('Other')]);\n",
            "dv.span({ k: 1 });\n",
            "dv.header(3, dv.fileLink('Other'));\n",
            "dv.el('div', [1, 2], { cls: 'v' });\n",
            "dv.paragraph(undefined);\n",
            "dv.paragraph(42);\n",
            "const later = dv.paragraph([9]);\n",
            "later.textContent = 'replaced';\n",
            "```\n",
        );
        fs::write(vault_root.join("Home.md"), source).expect("home should write");
        fs::write(vault_root.join("Other.md"), "# Other\n").expect("other should write");
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");

        let html = render_vault_html(
            &paths,
            source,
            &HtmlRenderOptions {
                source_path: Some("Home.md"),
                dataview_js_policy: HtmlDataviewJsPolicy::Static,
                ..HtmlRenderOptions::default()
            },
        )
        .html;

        let list = "<ul class=\"dataview dataview-ul dataview-result-list-ul\">";
        for expected in [
            "<p>-</p>".to_string(),
            format!("<p>{list}<li class=\"dataview-result-list-li\">a</li><li class=\"dataview-result-list-li\"><a"),
            "<span><ul class=\"dataview dataview-ul dataview-result-object-ul\">".to_string(),
            "<h3><a".to_string(),
            format!("<div class=\"v\">{list}<li class=\"dataview-result-list-li\">1</li>"),
            "<p></p>".to_string(),
            "<p>42</p>".to_string(),
            "replaced</p>".to_string(),
        ] {
            assert!(html.contains(&expected), "missing {expected} in {html}");
        }
        assert!(!html.contains("undefined"), "{html}");
        assert!(!html.contains("[object"), "{html}");
        assert!(
            !html.contains(">9<"),
            "text did not replace the value: {html}"
        );
    }

    #[test]
    fn dataviewjs_static_policy_surfaces_wall_clock_errors_when_deterministic() {
        let temp_dir = TempDir::new().expect("temp dir should be created");
        let vault_root = temp_dir.path().join("vault");
        fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should exist");
        fs::write(
            vault_root.join("Home.md"),
            concat!("# Home\n\n", "```dataviewjs\n", "Date.now()\n", "```\n",),
        )
        .expect("home should write");
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let source =
            fs::read_to_string(paths.vault_root().join("Home.md")).expect("home should read");

        let rendered = render_vault_html(
            &paths,
            &source,
            &HtmlRenderOptions {
                source_path: Some("Home.md"),
                dataview_js_policy: HtmlDataviewJsPolicy::Static,
                deterministic: true,
                ..HtmlRenderOptions::default()
            },
        );

        assert!(rendered.html.contains("DataviewJS error:"));
        assert!(rendered
            .html
            .contains("DataviewJS static mode does not allow wall-clock time via Date.now()"));
    }

    #[test]
    fn raw_html_is_sanitized_by_default() {
        let (_temp_dir, paths) = build_render_vault();
        let rendered = render_vault_html(
            &paths,
            "<aside class=\"callout\">Visible</aside><script>alert('x')</script>",
            &HtmlRenderOptions::default(),
        );

        assert!(rendered.html.contains("Visible"));
        assert!(!rendered.html.contains("<script>alert('x')</script>"));
        assert!(rendered
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.kind == "raw_html_sanitized"));
    }

    #[test]
    fn raw_html_sanitizer_removes_annotation_xml_script_gadgets() {
        let (_temp_dir, paths) = build_render_vault();
        let rendered = render_vault_html(
            &paths,
            "<math><annotation-xml encoding=\"text/html\"><script>alert(1)</script></annotation-xml></math>",
            &HtmlRenderOptions::default(),
        );

        assert!(!rendered.html.contains("annotation-xml"));
        assert!(!rendered.html.contains("<script"));
    }

    #[test]
    fn markdown_links_reject_active_url_schemes() {
        let (_temp_dir, paths) = build_render_vault();
        let rendered = render_vault_html(
            &paths,
            "[script](javascript:alert(1)) ![payload](data:text/html;base64,PHNjcmlwdD4=) [safe](https://example.test)",
            &HtmlRenderOptions::default(),
        );

        assert!(!rendered.html.contains("javascript:"));
        assert!(!rendered.html.contains("data:text/html"));
        assert!(rendered.html.contains("href=\"https://example.test\""));
    }

    #[test]
    fn raw_html_sanitize_policy_strips_unsafe_tags_and_reports_it() {
        let (_temp_dir, paths) = build_render_vault();
        let rendered = render_vault_html(
            &paths,
            "<div class=\"callout\">Visible</div><script>alert('x')</script>",
            &HtmlRenderOptions {
                raw_html_policy: HtmlRawHtmlPolicy::Sanitize,
                ..HtmlRenderOptions::default()
            },
        );

        assert!(rendered.html.contains("Visible"));
        assert!(!rendered.html.contains("<script>alert('x')</script>"));
        assert!(rendered
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.kind == "raw_html_sanitized"));
    }

    #[test]
    fn raw_html_strip_policy_removes_fragments_and_reports_it() {
        let (_temp_dir, paths) = build_render_vault();
        let rendered = render_vault_html(
            &paths,
            "Before <div class=\"callout\">Visible</div> After",
            &HtmlRenderOptions {
                raw_html_policy: HtmlRawHtmlPolicy::Strip,
                ..HtmlRenderOptions::default()
            },
        );

        assert!(rendered.html.contains("Before"));
        assert!(rendered.html.contains("After"));
        assert!(!rendered.html.contains("callout"));
        assert!(rendered.html.contains("Visible"));
        assert!(rendered
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.kind == "raw_html_stripped"));
    }
}
