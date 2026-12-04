//! Links between a note's vault form and its HedgeDoc form (`links =
//! "translate"`, `docs/specs/hedgedoc-connector.md`, "Vault sync").
//!
//! [`LinkContext::render`] turns the links of a vault body into what
//! HedgeDoc understands: a link to a note bound on the route's server
//! becomes `[label](note URL)`, with heading anchors under HedgeDoc's own
//! heading-id rules; a link HedgeDoc cannot follow (a note without a
//! counterpart, an attachment, an unresolved link) becomes its label. The
//! result is a [`Rendering`] that records both forms and where they differ,
//! so a pull can turn HedgeDoc's changes back into vault text with
//! [`Rendering::to_host`]: untouched links come back exactly as written, and
//! only text someone changed in HedgeDoc goes through
//! [`LinkContext::unrender`].

use super::attachments::{obsidian_size, obsidian_size_text, Attachments};
use super::HedgeDocApi;
use crate::AppError;
use hedgesync_core::diff::diff;
use hedgesync_core::markdown::{heading_id, headings, HeaderStyle, ImageSize};
use hedgesync_core::note_ref::{normalize_server_url, split_frontmatter, NoteRef};
use hedgesync_core::operation::Op;
use hedgesync_core::translate::Rendering;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::ops::Range;
use std::path::Path;
use vulcan_core::config::{LinkStylePreference, VaultConfig};
use vulcan_core::editor::EditorResolver;
use vulcan_core::{parse_document, LinkKind, OriginContext, PermissionFilter, RawLink, VaultPaths};

/// What rendering and unrendering need to know about the vault: how links
/// resolve, and which notes have a counterpart on the route's server.
pub(super) struct LinkContext {
    server_url: String,
    style: HeaderStyle,
    config: VaultConfig,
    resolver: EditorResolver,
    document_paths: Vec<String>,
    /// Vault notes bound to a note on the route's server.
    notes: BTreeMap<String, NoteRef>,
    /// The reverse: note ID to vault path.
    paths: BTreeMap<String, String>,
    vault: VaultPaths,
    /// Bodies of link targets read so far, for their headings.
    bodies: RefCell<BTreeMap<String, Option<String>>>,
    /// With `attachments`: uploads and the vault files they are.
    attachments: Option<Attachments>,
}

impl LinkContext {
    /// The context for one route run: every note the permission `filter`
    /// lets the route read, and the bindings to `server_url` among them
    /// (the HedgeSync `property`, or `vulcan.bindings` entries of `route`).
    ///
    /// # Errors
    ///
    /// When the index cannot be read.
    pub(super) fn new(
        paths: &VaultPaths,
        config: &VaultConfig,
        filter: Option<&PermissionFilter>,
        property: &str,
        route: &str,
        server_url: &str,
        style: HeaderStyle,
    ) -> Result<Self, AppError> {
        let index = vulcan_core::properties::load_note_index_with_filter(paths, filter)
            .map_err(AppError::operation)?;
        let mut documents = index
            .values()
            .map(|note| vulcan_core::resolver::ResolverDocument {
                id: note.document_path.clone(),
                path: note.document_path.clone(),
                filename: note.file_name.clone(),
                aliases: note.aliases.clone(),
            })
            .collect::<Vec<_>>();
        // Attachments too, for embeds of them.
        let identities =
            vulcan_core::editor::load_vault_identities(paths).map_err(AppError::operation)?;
        documents.extend(identities.documents.into_iter().filter(|document| {
            !std::path::Path::new(&document.path)
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
                && filter.is_none_or(|filter| filter.is_allowed(&document.path))
        }));
        documents.sort_by(|left, right| left.path.cmp(&right.path));
        let mut context = Self {
            server_url: server_url.to_string(),
            style,
            config: config.clone(),
            resolver: EditorResolver::new(&documents, &[]),
            document_paths: documents
                .iter()
                .map(|document| document.path.clone())
                .collect(),
            notes: BTreeMap::new(),
            paths: BTreeMap::new(),
            vault: paths.clone(),
            bodies: RefCell::new(BTreeMap::new()),
            attachments: None,
        };
        for note in index.values() {
            let Ok(Some(bound)) = super::frontmatter_route_binding(
                &note.frontmatter,
                property,
                Some(route),
                server_url,
            ) else {
                continue;
            };
            if normalize_server_url(&bound.server_url).ok().as_deref() == Some(server_url) {
                context.bind(&note.document_path, bound);
            }
        }
        Ok(context)
    }

    /// Turns on attachments (`attachments = "pull"` or `"both"`).
    pub(super) fn set_attachments(&mut self, attachments: Attachments) {
        self.attachments = Some(attachments);
    }

    pub(super) const fn attachments(&self) -> Option<&Attachments> {
        self.attachments.as_ref()
    }

    /// Downloads the uploads HedgeDoc's `text` names, so unrendering turns
    /// them into vault embeds.
    pub(super) fn fetch_uploads(&self, api: &dyn HedgeDocApi, text: &str) {
        if let Some(attachments) = &self.attachments {
            attachments.fetch(api, text);
        }
    }

    /// Uploads the images the vault body `body` (of the note `path`, whose
    /// file begins with `head`) embeds and HedgeDoc does not have yet,
    /// under `attachments = "both"`.
    pub(super) fn upload_embeds(
        &self,
        api: &dyn HedgeDocApi,
        path: &str,
        head: &str,
        body: &str,
        dry_run: bool,
    ) {
        let Some(attachments) = self.attachments.as_ref().filter(|a| a.uploads()) else {
            return;
        };
        let source = format!("{head}{body}");
        let parsed = parse_document(&source, &self.config);
        for link in &parsed.links {
            if link.link_kind != LinkKind::Embed
                || link.is_note_embed
                || link.byte_offset < head.len()
            {
                continue;
            }
            let resolution = self
                .resolver
                .resolve(path, link, self.config.link_resolution);
            if let Some(target) = resolution.resolved_target_id {
                attachments.upload(api, &target, dry_run);
            }
        }
    }

    /// An attachment embed as HedgeDoc should show it: its upload, when
    /// HedgeDoc has the file as it is now.
    fn render_attachment(&self, path: &str, link: &RawLink) -> Option<String> {
        let attachments = self.attachments.as_ref()?;
        let target = self
            .resolver
            .resolve(path, link, self.config.link_resolution)
            .resolved_target_id?;
        let url = attachments.url_for(&target)?;
        // An embed without alt text is an image without one, as HedgeDoc
        // pastes them, so the two forms map onto each other exactly.
        let (alt, size) = match link.display_text.as_deref() {
            Some(text) => match obsidian_size(text) {
                Some(size) => (String::new(), Some(size)),
                None => match text.rsplit_once('|') {
                    Some((alt, size)) if obsidian_size(size).is_some() => {
                        (alt.to_string(), obsidian_size(size))
                    }
                    _ => (text.to_string(), None),
                },
            },
            None => (String::new(), None),
        };
        let alt = if alt.is_empty() {
            alt
        } else {
            escape_label(&alt)
        };
        Some(hedgesync_core::markdown::image(&alt, &url, size))
    }

    /// A vault embed of the attachment `file` in the note `source`, with
    /// HedgeDoc's `alt` text (Markdown) and size.
    fn vault_embed(&self, source: &str, file: &str, alt: &str, size: Option<ImageSize>) -> String {
        let mut documents = self.document_paths.clone();
        if !documents.iter().any(|path| path == file) {
            documents.push(file.to_string());
        }
        let target = vulcan_core::link_target_text(
            source,
            file,
            &documents,
            self.config.link_resolution,
            LinkStylePreference::Wikilink,
        );
        let alt_text = unescape_label(alt);
        let named = !alt_text.is_empty();
        if self.config.link_style == LinkStylePreference::Wikilink
            && !alt_text.contains('|')
            && !alt_text.contains("]]")
            && !alt_text.contains('\n')
        {
            let mut inner = target;
            if named {
                inner.push('|');
                inner.push_str(&alt_text);
            }
            if let Some(size) = size {
                inner.push('|');
                inner.push_str(&obsidian_size_text(size));
            }
            return format!("![[{inner}]]");
        }
        let mut label = if named {
            alt.to_string()
        } else {
            String::new()
        };
        if let Some(size) = size {
            label.push('|');
            label.push_str(&obsidian_size_text(size));
        }
        format!("![{label}]({})", target.replace(' ', "%20"))
    }

    /// Records that the vault note `path` is bound to `note`.
    pub(super) fn bind(&mut self, path: &str, note: NoteRef) {
        self.paths.insert(note.note_id.clone(), path.to_string());
        self.notes.insert(path.to_string(), note);
    }

    /// The vault body `body` of the note `path` (whose file begins with
    /// `head`) as HedgeDoc should hold it, with warnings about links
    /// HedgeDoc cannot follow.
    pub(super) fn render(&self, path: &str, head: &str, body: &str) -> (Rendering, Vec<String>) {
        let source = format!("{head}{body}");
        let parsed = parse_document(&source, &self.config);
        let mut links = parsed
            .links
            .iter()
            .filter(|link| link.origin_context == OriginContext::Body)
            .filter(|link| link.byte_offset >= head.len())
            .filter(|link| {
                source.get(link.byte_offset..link.byte_offset + link.raw_text.len())
                    == Some(link.raw_text.as_str())
            })
            .collect::<Vec<_>>();
        links.sort_by_key(|link| link.byte_offset);
        let mut rendering = Rendering::new();
        let mut warnings = Vec::new();
        let mut cursor = 0;
        for link in links {
            let start = link.byte_offset - head.len();
            if start < cursor {
                continue;
            }
            let Some(remote) = self.render_link(path, body, link, &mut warnings) else {
                continue;
            };
            rendering.push_same(&body[cursor..start]);
            let end = start + link.raw_text.len();
            rendering.push_span(&body[start..end], &remote);
            cursor = end;
        }
        rendering.push_same(&body[cursor..]);
        (rendering, warnings)
    }

    /// One link as HedgeDoc should show it; `None` keeps it as it is.
    fn render_link(
        &self,
        path: &str,
        body: &str,
        link: &RawLink,
        warnings: &mut Vec<String>,
    ) -> Option<String> {
        match link.link_kind {
            LinkKind::External => return None,
            LinkKind::Embed if !link.is_note_embed => {
                if let Some(image) = self.render_attachment(path, link) {
                    return Some(image);
                }
                let name = link.display_text.clone().unwrap_or_else(|| {
                    link.target_path_candidate
                        .as_deref()
                        .map_or_else(String::new, |target| file_name(target).to_string())
                });
                return Some(format!("{} (in the vault)", escape_label(&name)));
            }
            _ => {}
        }
        let written = link.display_text.as_deref();
        let heading = link.target_heading.as_deref();
        let resolution = self
            .resolver
            .resolve(path, link, self.config.link_resolution);
        let Some(target) = resolution.resolved_target_id else {
            let label = written.map_or_else(
                || {
                    let target = link.target_path_candidate.as_deref().unwrap_or_default();
                    default_label(file_stem(target), heading)
                },
                str::to_string,
            );
            warnings.push(format!(
                "`{}` does not resolve to one note; HedgeDoc shows its label",
                link.raw_text
            ));
            return Some(escape_label(&label));
        };
        if target == path {
            let label = written.or(heading).unwrap_or(file_stem(path)).to_string();
            return Some(match heading {
                Some(heading) => format!(
                    "[{}](#{})",
                    escape_label(&label),
                    self.anchor(path, Some(body), heading)
                ),
                None => escape_label(&label),
            });
        }
        let label = written.map_or_else(
            || default_label(file_stem(&target), heading),
            str::to_string,
        );
        let Some(note) = self.notes.get(&target) else {
            warnings.push(format!(
                "`{}` links to `{target}`, which has no HedgeDoc note on this server; HedgeDoc shows its label",
                link.raw_text
            ));
            return Some(escape_label(&label));
        };
        let mut url = note.url();
        if let Some(heading) = heading {
            url.push('#');
            url.push_str(&self.anchor(&target, None, heading));
        }
        Some(format!("[{}]({url})", escape_label(&label)))
    }

    /// The id HedgeDoc gives the heading of `target` a link names: that of
    /// the heading with this text, else the id of the text itself.
    fn anchor(&self, target: &str, body: Option<&str>, heading: &str) -> String {
        let find = |body: &str| {
            headings(body, self.style)
                .into_iter()
                .find(|found| found.text.trim().eq_ignore_ascii_case(heading.trim()))
                .map(|found| found.id)
        };
        let found = match body {
            Some(body) => find(body),
            None => self.with_body(target, |body| body.and_then(find)),
        };
        found.unwrap_or_else(|| heading_id(heading, self.style))
    }

    fn with_body<T>(&self, path: &str, f: impl FnOnce(Option<&str>) -> T) -> T {
        let mut bodies = self.bodies.borrow_mut();
        let body = bodies.entry(path.to_string()).or_insert_with(|| {
            let bytes =
                vulcan_core::paths::secure_read(self.vault.vault_root(), Path::new(path)).ok()?;
            let markdown = String::from_utf8(bytes).ok()?;
            Some(split_frontmatter(&markdown).1.to_string())
        });
        f(body.as_deref())
    }

    /// Remote text someone changed in HedgeDoc, in vault terms: links to
    /// notes bound in the vault and to headings of this note become vault
    /// links in the vault's link style; every other link stays as it is.
    /// `body` is the note's whole text in HedgeDoc, for its own headings.
    pub(super) fn unrender(&self, path: &str, body: &str, text: &str) -> String {
        // Uploads of the route's server become vault embeds first.
        let mut replacements: Vec<(Range<usize>, String)> = Vec::new();
        if let Some(attachments) = &self.attachments {
            for image in super::attachments::images(text) {
                if let Some(file) = attachments.vault_file(path, &image.url) {
                    let embed = self.vault_embed(path, &file, &image.alt, image.size);
                    replacements.push((image.range, embed));
                }
            }
        }
        let parsed = parse_document(text, &self.config);
        let mut links = parsed
            .links
            .iter()
            .filter(|link| {
                text.get(link.byte_offset..link.byte_offset + link.raw_text.len())
                    == Some(link.raw_text.as_str())
            })
            .collect::<Vec<_>>();
        links.sort_by_key(|link| link.byte_offset);
        for link in links {
            let range = link.byte_offset..link.byte_offset + link.raw_text.len();
            if replacements
                .iter()
                .any(|(taken, _)| taken.start < range.end && range.start < taken.end)
            {
                continue;
            }
            let Some((label, destination)) = markdown_link(&link.raw_text) else {
                continue;
            };
            let Some(replacement) = self.unrender_link(path, body, &label, destination) else {
                continue;
            };
            replacements.push((range, replacement));
        }
        replacements.sort_by_key(|(range, _)| range.start);
        let mut out = String::with_capacity(text.len());
        let mut cursor = 0;
        for (range, replacement) in replacements {
            if range.start < cursor {
                continue;
            }
            out.push_str(&text[cursor..range.start]);
            out.push_str(&replacement);
            cursor = range.end;
        }
        out.push_str(&text[cursor..]);
        out
    }

    fn unrender_link(
        &self,
        path: &str,
        body: &str,
        label: &str,
        destination: &str,
    ) -> Option<String> {
        if let Some(anchor) = destination.strip_prefix('#') {
            let heading = heading_for(body, &percent_decode(anchor), self.style)?;
            return Some(self.vault_link(path, path, Some(&heading), label));
        }
        let rest = destination
            .strip_prefix(&self.server_url)?
            .strip_prefix('/')?;
        let (id, anchor) = rest
            .split_once('#')
            .map_or((rest, None), |(id, anchor)| (id, Some(anchor)));
        let id = id.split_once('?').map_or(id, |(id, _)| id);
        if id.is_empty() || id.contains('/') {
            return None;
        }
        let id = percent_decode(id);
        let target = self.paths.get(&id).or_else(|| {
            let mut found = self
                .paths
                .iter()
                .filter(|(bound, _)| bound.eq_ignore_ascii_case(&id));
            let first = found.next()?;
            found.next().is_none().then_some(first.1)
        })?;
        let heading = anchor.and_then(|anchor| {
            let anchor = percent_decode(anchor);
            if target == path {
                return heading_for(body, &anchor, self.style);
            }
            self.with_body(target, |target_body| {
                heading_for(target_body?, &anchor, self.style)
            })
        });
        Some(self.vault_link(path, target, heading.as_deref(), label))
    }

    /// A new vault link from `source` to `target` (and its heading),
    /// keeping `label` (Markdown, as HedgeDoc held it) unless it is the
    /// label a plain link shows anyway.
    fn vault_link(&self, source: &str, target: &str, heading: Option<&str>, label: &str) -> String {
        let label_text = unescape_label(label);
        let stem = file_stem(target);
        let style = self.config.link_style;
        let own_heading = source == target && heading.is_some();
        let target_text = if own_heading {
            String::new()
        } else {
            vulcan_core::link_target_text(
                source,
                target,
                &self.document_paths,
                self.config.link_resolution,
                style,
            )
        };
        // The label the link shows without an alias, as rendering writes it.
        let plain = match heading {
            Some(heading) if own_heading => label_text == heading,
            heading => label_text == default_label(stem, heading),
        };
        let wikilink = style == LinkStylePreference::Wikilink
            && !label_text.contains('|')
            && !label_text.contains("]]")
            && !label_text.contains('\n');
        if wikilink {
            let mut inner = target_text;
            if let Some(heading) = heading {
                inner.push('#');
                inner.push_str(heading);
            }
            return if plain && !inner.is_empty() {
                format!("[[{inner}]]")
            } else {
                format!("[[{inner}|{label_text}]]")
            };
        }
        let has_extension = Path::new(&target_text)
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("md"));
        let mut destination = if own_heading || has_extension {
            target_text
        } else {
            format!("{target_text}.md")
        };
        if let Some(heading) = heading {
            destination.push('#');
            destination.push_str(heading);
        }
        let destination = destination.replace(' ', "%20");
        format!("[{label}]({destination})")
    }
}

/// The two forms of an agreed pair, `host` (vault) and `remote` (HedgeDoc),
/// as a [`Rendering`] whose spans are the whole lines where they differ.
/// Used when the remote text is not what rendering `host` gives (HedgeDoc
/// kept a different label, or the route does not push), so a later remote
/// change elsewhere still maps into the vault, and one on those lines is
/// unrendered.
pub(super) fn diff_rendering(host: &str, remote: &str) -> Rendering {
    // Differing regions as (host range, remote range); between them the two
    // texts are equal.
    let mut raw: Vec<(Range<usize>, Range<usize>)> = Vec::new();
    let (mut host_pos, mut remote_pos) = (0, 0);
    let mut open: Option<(usize, usize)> = None;
    for op in diff(host, remote).ops() {
        match op {
            Op::Retain(units) => {
                if let Some((host_start, remote_start)) = open.take() {
                    raw.push((host_start..host_pos, remote_start..remote_pos));
                }
                let end = advance_utf16(host, host_pos, *units);
                remote_pos += end - host_pos;
                host_pos = end;
            }
            Op::Insert(text) => {
                open.get_or_insert((host_pos, remote_pos));
                remote_pos += text.len();
            }
            Op::Delete(units) => {
                open.get_or_insert((host_pos, remote_pos));
                host_pos = advance_utf16(host, host_pos, *units);
            }
        }
    }
    if let Some((host_start, remote_start)) = open {
        raw.push((host_start..host.len(), remote_start..remote.len()));
    }
    // Widened to whole lines (the text around a region is the same on both
    // sides up to the next region, which a widened region then meets and
    // takes in), and never empty on HedgeDoc's side.
    let mut regions: Vec<(Range<usize>, Range<usize>)> = Vec::new();
    for (host_range, remote_range) in raw {
        let back = host_range.start - line_start(host, host_range.start);
        let ahead = line_end(host, host_range.end) - host_range.end;
        let mut region = (
            host_range.start - back..host_range.end + ahead,
            remote_range.start - back.min(remote_range.start)
                ..(remote_range.end + ahead).min(remote.len()),
        );
        if region.1.is_empty() {
            if region.1.end < remote.len() {
                let more = line_end(remote, region.1.end + 1) - region.1.end;
                region.0.end += more;
                region.1.end += more;
            } else if region.1.start > 0 {
                let less = region.1.start - line_start(remote, region.1.start - 1);
                region.0.start -= less;
                region.1.start -= less;
            }
        }
        match regions.last_mut() {
            Some(last) if region.0.start < last.0.end || region.1.start < last.1.end => {
                last.0.end = last.0.end.max(region.0.end);
                last.1.end = last.1.end.max(region.1.end);
            }
            _ => regions.push(region),
        }
    }
    let mut rendering = Rendering::new();
    let mut done = 0;
    for (host_range, remote_range) in regions {
        rendering.push_same(&host[done..host_range.start]);
        rendering.push_span(&host[host_range.clone()], &remote[remote_range]);
        done = host_range.end;
    }
    rendering.push_same(&host[done..]);
    rendering
}

/// Where the line holding `pos` starts.
fn line_start(text: &str, pos: usize) -> usize {
    text[..pos].rfind('\n').map_or(0, |index| index + 1)
}

/// Where the line holding `pos` ends, after its newline; `pos` itself when
/// it is at a line start.
fn line_end(text: &str, pos: usize) -> usize {
    if pos == 0 || text.as_bytes().get(pos - 1) == Some(&b'\n') {
        return pos;
    }
    text[pos..]
        .find('\n')
        .map_or(text.len(), |index| pos + index + 1)
}

/// The byte offset `units` UTF-16 code units after `from`.
fn advance_utf16(text: &str, from: usize, units: usize) -> usize {
    let mut left = units;
    let mut pos = from;
    for character in text[from..].chars() {
        if left == 0 {
            break;
        }
        left = left.saturating_sub(character.len_utf16());
        pos += character.len_utf8();
    }
    pos
}

/// The text of the heading of `body` whose HedgeDoc id is `anchor`.
fn heading_for(body: &str, anchor: &str, style: HeaderStyle) -> Option<String> {
    headings(body, style)
        .into_iter()
        .find(|heading| heading.id == anchor)
        .map(|heading| heading.text.trim().to_string())
}

/// The label and destination of a Markdown link `[label](destination)`;
/// `None` for images and other link forms.
fn markdown_link(raw: &str) -> Option<(String, &str)> {
    let inner = raw.strip_prefix('[')?.strip_suffix(')')?;
    let split = inner.rfind("](")?;
    let label = &inner[..split];
    let destination = inner[split + 2..].trim();
    let destination = destination
        .strip_prefix('<')
        .and_then(|destination| destination.split_once('>'))
        .map_or_else(
            || destination.split_whitespace().next().unwrap_or_default(),
            |(destination, _)| destination,
        );
    Some((label.to_string(), destination))
}

/// The label a link without an alias shows.
fn default_label(stem: &str, heading: Option<&str>) -> String {
    match heading {
        Some(heading) if !stem.is_empty() => format!("{stem} > {heading}"),
        Some(heading) => heading.to_string(),
        None => stem.to_string(),
    }
}

/// A label as Markdown link text. Never empty: a span HedgeDoc shows as
/// nothing could not be told apart from its neighbours when a line changes.
fn escape_label(label: &str) -> String {
    let label = if label.trim().is_empty() {
        "link"
    } else {
        label
    };
    let mut escaped = String::with_capacity(label.len());
    for character in label.chars() {
        if matches!(character, '\\' | '[' | ']') {
            escaped.push('\\');
        }
        escaped.push(character);
    }
    escaped
}

fn unescape_label(label: &str) -> String {
    let mut text = String::with_capacity(label.len());
    let mut characters = label.chars();
    while let Some(character) = characters.next() {
        if character == '\\' {
            if let Some(next) = characters.next() {
                if !matches!(next, '\\' | '[' | ']') {
                    text.push('\\');
                }
                text.push(next);
                continue;
            }
        }
        text.push(character);
    }
    text
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && bytes[index + 1].is_ascii_hexdigit()
            && bytes[index + 2].is_ascii_hexdigit()
        {
            let hex = |byte: u8| match byte {
                b'0'..=b'9' => byte - b'0',
                b'a'..=b'f' => byte - b'a' + 10,
                _ => byte - b'A' + 10,
            };
            out.push(hex(bytes[index + 1]) * 16 + hex(bytes[index + 2]));
            index += 3;
            continue;
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| text.to_string())
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn file_stem(path: &str) -> &str {
    let name = file_name(path);
    name.strip_suffix(".md").unwrap_or(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn differing_regions_become_spans_that_translate_back() {
        let host = "One [[Plan]] two ü\nthree [[Notes]]\n";
        let remote = "One [Plan](u/plan) two ü\nthree Notes\n";
        let rendering = diff_rendering(host, remote);
        assert_eq!(rendering.host(), host);
        assert_eq!(rendering.remote(), remote);
        assert!(!rendering.spans().is_empty());
        // A changed line is taken as HedgeDoc has it; the other keeps its
        // vault form.
        let edited = remote.replace("two", "2");
        assert_eq!(
            rendering.to_host(&edited, str::to_string),
            "One [Plan](u/plan) 2 ü\nthree [[Notes]]\n"
        );
        let added = format!("{remote}four\n");
        assert_eq!(
            rendering.to_host(&added, str::to_string),
            format!("{host}four\n")
        );
        // Lines only the vault has keep a line of HedgeDoc's text with them.
        let rendering = diff_rendering("a\nvault only\nb\n", "a\nb\n");
        assert!(rendering.spans().iter().all(|span| !span.remote.is_empty()));
        assert_eq!(
            rendering.to_host("a\nb\nc\n", str::to_string),
            "a\nvault only\nb\nc\n"
        );
    }

    #[test]
    fn labels_escape_and_markdown_links_split() {
        assert_eq!(escape_label("a [b] \\ c"), "a \\[b\\] \\\\ c");
        assert_eq!(unescape_label(&escape_label("a [b] \\ c")), "a [b] \\ c");
        assert_eq!(
            markdown_link("[a [b]](https://x/y#z \"t\")"),
            Some(("a [b]".to_string(), "https://x/y#z"))
        );
        assert_eq!(markdown_link("![a](b)"), None);
        assert_eq!(
            percent_decode("Next%20steps%E2%80%99"),
            "Next steps\u{2019}"
        );
        assert_eq!(percent_decode("100%"), "100%");
    }
}
