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

use super::attachments::Attachments;
use super::HedgeDocApi;
use crate::AppError;
use hedgesync_core::links::{LinkHost, LinkStyle, Links};
use hedgesync_core::markdown::{headings, HeaderStyle};
use hedgesync_core::note_ref::{normalize_server_url, split_frontmatter, NoteRef};
use hedgesync_core::translate::Rendering;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::Path;
use vulcan_core::config::{LinkStylePreference, VaultConfig};
use vulcan_core::editor::EditorResolver;
use vulcan_core::{LinkKind, PermissionFilter, VaultPaths};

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

    /// Uploads the images the vault body `body` (of the note `path`) embeds
    /// and HedgeDoc does not have yet, under `attachments = "both"`.
    pub(super) fn upload_embeds(
        &self,
        api: &dyn HedgeDocApi,
        path: &str,
        _head: &str,
        body: &str,
        dry_run: bool,
    ) {
        let Some(attachments) = self.attachments.as_ref().filter(|a| a.uploads()) else {
            return;
        };
        for file in self.links().embedded_files(path, body) {
            attachments.upload(api, &file, dry_run);
        }
    }

    /// Records that the vault note `path` is bound to `note`.
    pub(super) fn bind(&mut self, path: &str, note: NoteRef) {
        self.paths.insert(note.note_id.clone(), path.to_string());
        self.notes.insert(path.to_string(), note);
    }

    /// The rules of `hedgesync-core`, over this vault.
    fn links(&self) -> Links<'_> {
        Links {
            host: self,
            server_url: &self.server_url,
            header_style: self.style,
        }
    }

    /// The vault body `body` of the note `path` as HedgeDoc should hold it,
    /// with warnings about links HedgeDoc cannot follow.
    pub(super) fn render(&self, path: &str, _head: &str, body: &str) -> (Rendering, Vec<String>) {
        self.links().render(path, body)
    }

    /// Remote text someone changed in HedgeDoc, in vault terms (see
    /// [`Links::unrender`]). `body` is the note's whole text in HedgeDoc,
    /// for its own headings.
    pub(super) fn unrender(&self, path: &str, body: &str, text: &str) -> String {
        self.links().unrender(path, body, text)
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
}

impl LinkHost for LinkContext {
    fn resolve(&self, source: &str, target: &str, wiki: bool) -> Option<String> {
        let kind = if wiki {
            LinkKind::Wikilink
        } else {
            LinkKind::Markdown
        };
        self.resolver
            .resolve_target(source, Some(target), kind, self.config.link_resolution)
            .resolved_target_id
    }

    fn note_url(&self, path: &str) -> Option<String> {
        self.notes.get(path).map(NoteRef::url)
    }

    fn note_for(&self, note_id: &str) -> Option<String> {
        self.paths.get(note_id).cloned().or_else(|| {
            let mut found = self
                .paths
                .iter()
                .filter(|(bound, _)| bound.eq_ignore_ascii_case(note_id));
            let first = found.next()?;
            found.next().is_none().then(|| first.1.clone())
        })
    }

    fn heading_texts(&self, path: &str) -> Option<Vec<String>> {
        self.with_body(path, |body| {
            Some(
                headings(body?, self.style)
                    .into_iter()
                    .map(|heading| heading.text)
                    .collect(),
            )
        })
    }

    fn link_target(&self, source: &str, path: &str) -> String {
        let mut documents = self.document_paths.clone();
        if !documents.iter().any(|document| document == path) {
            documents.push(path.to_string());
        }
        vulcan_core::link_target_text(
            source,
            path,
            &documents,
            self.config.link_resolution,
            LinkStylePreference::Wikilink,
        )
    }

    fn style(&self) -> LinkStyle {
        match self.config.link_style {
            LinkStylePreference::Wikilink => LinkStyle::Wikilink,
            LinkStylePreference::Markdown => LinkStyle::Markdown,
        }
    }

    fn upload_url(&self, path: &str) -> Option<String> {
        self.attachments.as_ref()?.url_for(path)
    }

    fn upload_file(&self, source: &str, url: &str) -> Option<String> {
        self.attachments.as_ref()?.vault_file(source, url)
    }
}

/// See [`hedgesync_core::links::diff_rendering`].
pub(super) fn diff_rendering(host: &str, remote: &str) -> Rendering {
    hedgesync_core::links::diff_rendering(host, remote)
}
