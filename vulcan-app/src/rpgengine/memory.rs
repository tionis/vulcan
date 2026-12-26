//! An in-memory rpg-engine wiki for tests: pages, a feed with cursors, the
//! listing's keyset pages, and the answers the server gives (410 resync for
//! a cursor below the floor, 404 for an unreadable page), plus the writes of
//! rpg-engine's step 13d: creates with client ids and an audience, updates
//! against `If-Match` (412 and a recorded conflict when stale), widening
//! refused in place and done by replacing, redirects from replaced ids,
//! modes, detaching, the trash, and files by BLAKE3.
//!
//! Canonicalising is a model of the server's, enough for the connector's
//! tests: line endings become LF with one trailing LF, links to ids not made
//! yet are cut (`link.forward`), links a page's readers could not open are
//! cut (`link.cut`), references to replaced ids name their replacement, and
//! file embeds the page does not name are `file.missing`.

use super::{
    canonical_hash, file_hash, By, Canonical, Capabilities, CreatePage, FeedEvent, FeedPage,
    FeedResult, Limits, Listing, Page, PageEntry, PageResult, Refusal, RpgEngineApi, RpgError,
    ServerInfo, Shelf, TokenInfo, TokenWiki, UpdatePage, Wiki, WriteDiagnostic, WriteResult,
    Written, API_NAME, API_VERSION, API_VERSION_2, PUSH_FEATURES, PUSH_FEATURES_V2,
    REQUIRED_FEATURES, REQUIRED_FEATURES_V2,
};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

/// A wiki held in memory. Mutate it with [`MemoryRpgEngine::put`],
/// [`MemoryRpgEngine::remove`], and [`MemoryRpgEngine::push_event`]; reads
/// and writes count requests so tests can check what a run did.
#[derive(Debug)]
pub struct MemoryRpgEngine {
    inner: RefCell<Inner>,
}

#[derive(Debug)]
struct Inner {
    wiki: String,
    integration: String,
    features: Vec<String>,
    audiences: Vec<String>,
    shelves: Vec<Shelf>,
    pages: BTreeMap<String, Page>,
    /// Trashed pages, by id.
    trash: BTreeMap<String, Page>,
    /// Replaced ids and the pages they now name.
    redirects: BTreeMap<String, String>,
    /// Pages detached from the integration: refused to it for good.
    detached: BTreeSet<String>,
    /// Uploaded bytes by page and hash.
    files: BTreeMap<(String, String), Vec<u8>>,
    events: Vec<FeedEvent>,
    /// Events before this index are gone: a cursor below it is 410.
    floor: usize,
    page_reads: usize,
    list_reads: usize,
    writes: usize,
    list_limit: u32,
    next_rev: u64,
    /// Refusals the next writes answer, for tests of rare server answers.
    injected: Vec<Refusal>,
    /// The API version served: 1, or 2 after [`MemoryRpgEngine::switch_to_v2`].
    api_version: u32,
}

impl MemoryRpgEngine {
    /// An empty wiki `wiki` with the given shelves, read and written by
    /// integration `integration` with a GM token (`all` and `restricted`).
    #[must_use]
    pub fn new(wiki: &str, integration: &str, shelves: Vec<Shelf>) -> Self {
        Self {
            inner: RefCell::new(Inner {
                wiki: wiki.to_string(),
                integration: integration.to_string(),
                features: REQUIRED_FEATURES
                    .iter()
                    .chain(PUSH_FEATURES)
                    .map(ToString::to_string)
                    .collect(),
                audiences: vec!["all".to_string(), "restricted".to_string()],
                shelves,
                pages: BTreeMap::new(),
                trash: BTreeMap::new(),
                redirects: BTreeMap::new(),
                detached: BTreeSet::new(),
                files: BTreeMap::new(),
                events: Vec::new(),
                floor: 0,
                page_reads: 0,
                list_reads: 0,
                writes: 0,
                list_limit: 500,
                next_rev: 1,
                injected: Vec::new(),
                api_version: API_VERSION,
            }),
        }
    }

    /// Sets or replaces a page without recording an event (the listing's
    /// base state).
    pub fn put(&self, page: Page) {
        self.inner
            .borrow_mut()
            .pages
            .insert(page.entry.id.clone(), page);
    }

    /// Removes a page without recording an event.
    pub fn remove(&self, id: &str) {
        self.inner.borrow_mut().pages.remove(id);
    }

    /// Appends an event to the feed.
    pub fn push_event(&self, event: FeedEvent) {
        self.inner.borrow_mut().events.push(event);
    }

    /// Drops every event so far: older cursors get 410.
    pub fn raise_floor(&self) {
        let mut inner = self.inner.borrow_mut();
        inner.floor = inner.events.len();
    }

    /// Serves the wiki over v2 from now on, as a v2 token minted to succeed
    /// the v1 integration sees it: v2's features and a `gm` or `readers`
    /// class in place of audiences, a new revision for every page (each
    /// class has its own), and cursors of v1 refused (`sync.invalid`).
    pub fn switch_to_v2(&self) {
        let mut inner = self.inner.borrow_mut();
        inner.api_version = API_VERSION_2;
        inner.features = REQUIRED_FEATURES_V2
            .iter()
            .chain(PUSH_FEATURES_V2)
            .map(ToString::to_string)
            .collect();
        let ids = inner.pages.keys().cloned().collect::<Vec<_>>();
        for id in ids {
            let rev = inner.rev();
            if let Some(page) = inner.pages.get_mut(&id) {
                page.entry.rev = rev;
            }
        }
    }

    /// Serves a token of another integration from now on (a new token that
    /// succeeds none).
    pub fn set_integration(&self, integration: &str) {
        self.inner.borrow_mut().integration = integration.to_string();
    }

    /// Announces only `features`.
    pub fn set_features(&self, features: &[&str]) {
        self.inner.borrow_mut().features = features.iter().map(ToString::to_string).collect();
    }

    /// Gives the token only `audiences` (`["all"]`: a players' route).
    pub fn set_audiences(&self, audiences: &[&str]) {
        self.inner.borrow_mut().audiences = audiences.iter().map(ToString::to_string).collect();
    }

    /// Lists at most `limit` pages per listing request.
    pub fn set_list_limit(&self, limit: u32) {
        self.inner.borrow_mut().list_limit = limit;
    }

    /// Makes the next write answer `refusal` instead of acting.
    pub fn inject_refusal(&self, refusal: Refusal) {
        self.inner.borrow_mut().injected.push(refusal);
    }

    /// How many single pages were read.
    #[must_use]
    pub fn page_reads(&self) -> usize {
        self.inner.borrow().page_reads
    }

    /// How many listing pages were read.
    #[must_use]
    pub fn list_reads(&self) -> usize {
        self.inner.borrow().list_reads
    }

    /// How many writes were answered (refusals included).
    #[must_use]
    pub fn writes(&self) -> usize {
        self.inner.borrow().writes
    }

    /// A live page as it is now.
    #[must_use]
    pub fn page_now(&self, id: &str) -> Option<Page> {
        self.inner.borrow().pages.get(id).cloned()
    }

    /// Every live page.
    #[must_use]
    pub fn pages(&self) -> Vec<Page> {
        self.inner.borrow().pages.values().cloned().collect()
    }

    /// Whether `id` is in the trash.
    #[must_use]
    pub fn trashed(&self, id: &str) -> bool {
        self.inner.borrow().trash.contains_key(id)
    }

    /// The bytes uploaded for a page's file.
    #[must_use]
    pub fn file_bytes(&self, id: &str, hash: &str) -> Option<Vec<u8>> {
        self.inner
            .borrow()
            .files
            .get(&(id.to_string(), hash.to_string()))
            .cloned()
    }

    /// A GM edits a page in the app: a new body, a new revision, an
    /// `update` event with no cause.
    pub fn edit_from_app(&self, id: &str, markdown: &str) {
        let mut inner = self.inner.borrow_mut();
        let rev = inner.rev();
        if let Some(page) = inner.pages.get_mut(id) {
            page.markdown = markdown.to_string();
            page.entry.hash = canonical_hash(markdown);
            page.entry.rev = rev;
            page.entry.by = Some(By::user("gm"));
        }
        inner.record_update(id, None, &By::user("gm"));
    }

    /// The server changes a page with no one editing (a link shown or cut,
    /// a re-render): an `update` with `cause`.
    pub fn server_update(&self, id: &str, cause: &str, markdown: &str) {
        let mut inner = self.inner.borrow_mut();
        let rev = inner.rev();
        if let Some(page) = inner.pages.get_mut(id) {
            page.markdown = markdown.to_string();
            page.entry.hash = canonical_hash(markdown);
            page.entry.rev = rev;
        }
        inner.record_update(id, Some(cause), &By::default());
    }

    /// A GM switches a page to App leads in the app.
    pub fn set_mode_from_app(&self, id: &str, mode: &str) {
        let mut inner = self.inner.borrow_mut();
        let rev = inner.rev();
        let Some(page) = inner.pages.get_mut(id) else {
            return;
        };
        page.entry.mode = Some(mode.to_string());
        page.entry.rev.clone_from(&rev);
        let hash = page.entry.hash.clone();
        inner.events.push(FeedEvent {
            mode: Some(mode.to_string()),
            rev: Some(rev),
            hash: Some(hash),
            by: Some(By::user("gm")),
            ..event("mode", id)
        });
    }

    /// A GM chooses "Keep mine" on a conflict: the vault hash is declined.
    pub fn settle_keep_mine(&self, id: &str, declined: &str) {
        let mut inner = self.inner.borrow_mut();
        if let Some(page) = inner.pages.get_mut(id) {
            page.entry.declined = Some(declined.to_string());
        }
        let rev = inner.pages.get(id).map(|page| page.entry.rev.clone());
        inner.events.push(FeedEvent {
            resolution: Some("app".to_string()),
            declined: Some(declined.to_string()),
            rev,
            by: Some(By::user("gm")),
            ..event("settled", id)
        });
    }
}

impl By {
    fn user(user: &str) -> Self {
        Self {
            user: Some(user.to_string()),
            integration: None,
        }
    }
}

fn event(kind: &str, page: &str) -> FeedEvent {
    FeedEvent {
        at: Some("2026-12-04T00:00:00Z".to_string()),
        wiki: None,
        page: page.to_string(),
        kind: kind.to_string(),
        parts: Vec::new(),
        rev: None,
        hash: None,
        entry: None,
        parent: None,
        order: None,
        shelf: None,
        audience: None,
        readers: None,
        mode: None,
        integration: None,
        replaced_by: None,
        replaced: None,
        cause: None,
        resolution: None,
        declined: None,
        by: None,
    }
}

fn refusal(status: u16, code: &str) -> WriteResult {
    WriteResult::Refused(Box::new(Refusal {
        status,
        code: code.to_string(),
        ..Refusal::default()
    }))
}

/// `[text](rpg:page:<id>[#slug])` links in `markdown`: (start, end, text,
/// id, rest after the id up to `)`).
fn page_links(markdown: &str) -> Vec<(usize, usize, String, String, String)> {
    let mut links = Vec::new();
    let mut from = 0;
    while let Some(found) = markdown[from..].find("](rpg:page:") {
        let close_text = from + found;
        let Some(open) = markdown[..close_text].rfind('[') else {
            from = close_text + 1;
            continue;
        };
        let target_start = close_text + "](rpg:page:".len();
        let Some(close) = markdown[target_start..].find(')') else {
            break;
        };
        let address = &markdown[target_start..target_start + close];
        let (id, rest) = match address.find('#') {
            Some(hash) => (&address[..hash], &address[hash..]),
            None => (address, ""),
        };
        links.push((
            open,
            target_start + close + 1,
            markdown[open + 1..close_text].to_string(),
            id.to_string(),
            rest.to_string(),
        ));
        from = target_start + close + 1;
    }
    links
}

impl Inner {
    fn rev(&mut self) -> String {
        self.next_rev += 1;
        format!("r{:022}", self.next_rev)
    }

    /// The cursor at `index`, marked with the version that made it.
    fn cursor_at(&self, index: usize) -> String {
        if self.api_version == API_VERSION_2 {
            format!("v{index}")
        } else {
            format!("c{index}")
        }
    }

    fn restricted(&self) -> bool {
        self.audiences
            .iter()
            .any(|audience| audience == "restricted")
    }

    fn by(&self) -> By {
        By {
            user: Some("gm".to_string()),
            integration: Some(self.integration.clone()),
        }
    }

    /// `restricted` or `all` for a node: a shelf's readers, or a page's
    /// own audience over its parent's readers.
    fn readers_of(&self, id: &str) -> String {
        if let Some(shelf) = self.shelves.iter().find(|shelf| shelf.id == id) {
            return if shelf.readers.is_empty() {
                "all".to_string()
            } else {
                shelf.readers.clone()
            };
        }
        let mut current = id;
        for _ in 0..64 {
            let Some(page) = self.pages.get(current) else {
                return "all".to_string();
            };
            if page.entry.audience == "restricted" {
                return "restricted".to_string();
            }
            if let Some(shelf) = self
                .shelves
                .iter()
                .find(|shelf| shelf.id == page.entry.parent)
            {
                return if shelf.readers.is_empty() {
                    "all".to_string()
                } else {
                    shelf.readers.clone()
                };
            }
            current = &page.entry.parent;
        }
        "restricted".to_string()
    }

    fn reads(&self, id: &str) -> bool {
        self.restricted() || self.readers_of(id) == "all"
    }

    fn exists(&self, id: &str) -> bool {
        self.pages.contains_key(id) || self.shelves.iter().any(|shelf| shelf.id == id)
    }

    fn shelf_of(&self, parent: &str) -> Option<String> {
        if let Some(shelf) = self.shelves.iter().find(|shelf| shelf.id == parent) {
            return Some(shelf.role.clone());
        }
        self.pages
            .get(parent)
            .and_then(|page| page.entry.shelf.clone())
    }

    /// Re-derives the readers of every page (after a move, an audience
    /// change, or a replace).
    fn refresh_readers(&mut self) {
        let ids = self.pages.keys().cloned().collect::<Vec<_>>();
        for id in ids {
            let readers = self.readers_of(&id);
            if let Some(page) = self.pages.get_mut(&id) {
                page.entry.readers = readers;
            }
        }
    }

    fn descendants(&self, id: &str) -> Vec<String> {
        let mut found = Vec::new();
        let mut queue = vec![id.to_string()];
        while let Some(current) = queue.pop() {
            for page in self.pages.values() {
                if page.entry.parent == current && !found.contains(&page.entry.id) {
                    found.push(page.entry.id.clone());
                    queue.push(page.entry.id.clone());
                }
            }
        }
        found
    }

    /// The model canonicaliser: LF, one trailing LF, redirects followed,
    /// forward and unopenable links cut, missing files reported.
    fn canonicalize(
        &self,
        markdown: &str,
        readers: &str,
        files: &[super::PageFile],
    ) -> (String, Vec<WriteDiagnostic>) {
        let mut diagnostics = Vec::new();
        let text = markdown.replace("\r\n", "\n").replace('\r', "\n");
        let text = text.trim_start_matches('\u{feff}');
        let mut out = String::with_capacity(text.len());
        let mut last = 0;
        for (start, end, shown, id, rest) in page_links(text) {
            out.push_str(&text[last..start]);
            let line = text[..start].matches('\n').count() as u64 + 1;
            let id = self.redirects.get(&id).cloned().unwrap_or(id);
            if !self.exists(&id) {
                diagnostics.push(WriteDiagnostic {
                    code: "link.forward".to_string(),
                    text: format!("a link to {id}, not made yet, was cut"),
                    line: Some(line),
                    fatal: false,
                });
                out.push_str(&shown);
            } else if readers == "all" && self.readers_of(&id) != "all" {
                diagnostics.push(WriteDiagnostic {
                    code: "link.cut".to_string(),
                    text: "a link its readers could not open was cut".to_string(),
                    line: Some(line),
                    fatal: false,
                });
                out.push_str(&shown);
            } else {
                let _ = write!(out, "[{shown}](rpg:page:{id}{rest})");
            }
            last = end;
        }
        out.push_str(&text[last..]);
        for (number, line) in out.lines().enumerate() {
            let mut rest = line;
            while let Some(start) = rest.find("![[") {
                let after = &rest[start + 3..];
                let Some(close) = after.find("]]") else {
                    break;
                };
                let name = after[..close].split('|').next().unwrap_or_default();
                if !files.iter().any(|file| file.name == name) {
                    diagnostics.push(WriteDiagnostic {
                        code: "file.missing".to_string(),
                        text: format!("`{name}` is not one of the page's files"),
                        line: Some(number as u64 + 1),
                        fatal: false,
                    });
                }
                rest = &after[close + 2..];
            }
        }
        let trimmed = out.trim_end_matches('\n');
        let canonical = if trimmed.is_empty() {
            String::new()
        } else {
            format!("{trimmed}\n")
        };
        (canonical, diagnostics)
    }

    /// The strict verdict: diagnostics whose codes are not allowed are
    /// fatal and refuse the write.
    fn strict_refusal(
        strict: bool,
        allow: &[String],
        diagnostics: &[WriteDiagnostic],
    ) -> Option<WriteResult> {
        if !strict {
            return None;
        }
        let marked = diagnostics
            .iter()
            .map(|diagnostic| WriteDiagnostic {
                fatal: !allow.contains(&diagnostic.code),
                ..diagnostic.clone()
            })
            .collect::<Vec<_>>();
        marked.iter().any(|diagnostic| diagnostic.fatal).then(|| {
            WriteResult::Refused(Box::new(Refusal {
                status: 422,
                code: "sync.diagnostics".to_string(),
                diagnostics: marked,
                ..Refusal::default()
            }))
        })
    }

    fn record_update(&mut self, id: &str, cause: Option<&str>, by: &By) {
        let Some(page) = self.pages.get(id) else {
            return;
        };
        let entry = page.entry.clone();
        self.events.push(FeedEvent {
            parts: vec!["body".to_string()],
            rev: Some(entry.rev.clone()),
            hash: Some(entry.hash.clone()),
            cause: cause.map(ToString::to_string),
            by: Some(by.clone()),
            entry: Some(entry),
            ..event("update", id)
        });
    }

    /// Re-canonicalises every page naming `old`, as a replace does, with an
    /// `update {cause: "replaced"}` for each whose text changed.
    fn follow_redirect(&mut self, old: &str, new: &str) {
        let linking = self
            .pages
            .values()
            .filter(|page| page.markdown.contains(&format!("rpg:page:{old}")))
            .map(|page| page.entry.id.clone())
            .collect::<Vec<_>>();
        for id in linking {
            let rev = self.rev();
            let by = self.by();
            if let Some(page) = self.pages.get_mut(&id) {
                page.markdown = page
                    .markdown
                    .replace(&format!("rpg:page:{old}"), &format!("rpg:page:{new}"));
                page.entry.hash = canonical_hash(&page.markdown);
                page.entry.rev = rev;
            }
            let Some(entry) = self.pages.get(&id).map(|page| page.entry.clone()) else {
                continue;
            };
            self.events.push(FeedEvent {
                parts: vec!["body".to_string()],
                rev: Some(entry.rev.clone()),
                hash: Some(entry.hash.clone()),
                cause: Some("replaced".to_string()),
                replaced: Some(old.to_string()),
                replaced_by: Some(new.to_string()),
                by: Some(by),
                entry: Some(entry),
                ..event("update", &id)
            });
        }
    }

    /// The answer for a page id the token names: 404 for one it cannot
    /// read or that is gone, 410 for a replaced one.
    fn not_there(&self, id: &str) -> WriteResult {
        match self.redirects.get(id) {
            Some(new) => WriteResult::Refused(Box::new(Refusal {
                status: 410,
                code: "sync.replaced".to_string(),
                replaced_by: Some(new.clone()),
                ..Refusal::default()
            })),
            None => refusal(404, "notFound"),
        }
    }

    fn written(&self, id: &str, diagnostics: Vec<WriteDiagnostic>, replayed: bool) -> WriteResult {
        let page = &self.pages[id];
        WriteResult::Written(Box::new(Written {
            page: page.entry.clone(),
            markdown: page.markdown.clone(),
            diagnostics,
            replayed,
        }))
    }

    /// Checks a write may touch `id`: bound to this integration in Vault
    /// mode.
    fn writable(&self, id: &str) -> Option<WriteResult> {
        if self.detached.contains(id) {
            return Some(refusal(409, "sync.detached"));
        }
        let entry = &self.pages[id].entry;
        match (&entry.integration, entry.mode.as_deref()) {
            (Some(integration), _) if *integration != self.integration => {
                Some(refusal(409, "sync.otherIntegration"))
            }
            (Some(_), Some("vault")) => None,
            _ => Some(refusal(409, "sync.appLeads")),
        }
    }

    #[allow(clippy::too_many_lines)]
    fn create(&mut self, request: &CreatePage, dry_run: bool) -> WriteResult {
        if request.audience != "inherit" && request.audience != "restricted" {
            return refusal(422, "sync.audienceRequired");
        }
        if request.audience == "restricted" && !self.restricted() {
            return refusal(403, "sync.audience");
        }
        if let Some(new) = self.redirects.get(&request.parent) {
            return WriteResult::Refused(Box::new(Refusal {
                status: 410,
                code: "sync.replaced".to_string(),
                replaced_by: Some(new.clone()),
                ..Refusal::default()
            }));
        }
        if !self.exists(&request.parent) || !self.reads(&request.parent) {
            return refusal(404, "notFound");
        }
        if let Some(existing) = self.pages.get(&request.id) {
            if existing.entry.parent == request.parent
                && existing.entry.integration.as_deref() == Some(self.integration.as_str())
            {
                return self.written(&request.id, Vec::new(), true);
            }
            return refusal(409, "taken");
        }
        if self.trash.contains_key(&request.id) || self.redirects.contains_key(&request.id) {
            return refusal(409, "taken");
        }
        let readers = if request.audience == "restricted" {
            "restricted".to_string()
        } else {
            self.readers_of(&request.parent)
        };
        if let Some(old) = &request.replaces {
            if let Some(existing) = self.redirects.get(old) {
                return if *existing == request.id {
                    self.written(&request.id, Vec::new(), true)
                } else {
                    WriteResult::Refused(Box::new(Refusal {
                        status: 409,
                        code: "sync.replaced".to_string(),
                        replaced_by: Some(existing.clone()),
                        ..Refusal::default()
                    }))
                };
            }
            let Some(old_page) = self.pages.get(old) else {
                return refusal(404, "notFound");
            };
            let ours = old_page.entry.integration.as_deref() == Some(self.integration.as_str())
                && old_page.entry.mode.as_deref() == Some("vault");
            let narrower = self.readers_of(old) == "restricted" && readers == "all";
            if !ours || !narrower {
                return refusal(409, "sync.widen");
            }
            // Children whose readers would grow under the new page.
            let widening = self
                .descendants(old)
                .into_iter()
                .filter(|child| {
                    self.readers_of(child) == "restricted" && {
                        // Readers under the new parent: restricted only by
                        // its own audience or a restricted page between.
                        let mut current = child.clone();
                        let mut restricted = false;
                        while current != *old {
                            let entry = &self.pages[&current].entry;
                            if entry.audience == "restricted" {
                                restricted = true;
                                break;
                            }
                            current.clone_from(&entry.parent);
                        }
                        !restricted
                    }
                })
                .collect::<Vec<_>>();
            if !widening.is_empty() {
                return WriteResult::Refused(Box::new(Refusal {
                    status: 409,
                    code: "sync.widen.children".to_string(),
                    pages: widening,
                    ..Refusal::default()
                }));
            }
        }
        let (markdown, diagnostics) =
            self.canonicalize(&request.markdown, &readers, &request.files);
        if let Some(refused) = Self::strict_refusal(request.strict, &request.allow, &diagnostics) {
            return refused;
        }
        let entry = PageEntry {
            id: request.id.clone(),
            parent: request.parent.clone(),
            shelf: self.shelf_of(&request.parent),
            title: request.title.clone(),
            page_type: request
                .page_type
                .clone()
                .unwrap_or_else(|| "article".to_string()),
            order: None,
            audience: request.audience.clone(),
            readers,
            rev: String::new(),
            hash: canonical_hash(&markdown),
            mode: Some(request.mode.clone()),
            integration: Some(self.integration.clone()),
            modified: None,
            by: Some(self.by()),
            files: request.files.clone(),
            files_missing: request.files.len() as u64,
            declined: None,
            state: None,
        };
        if dry_run {
            return WriteResult::Written(Box::new(Written {
                page: entry,
                markdown,
                diagnostics,
                replayed: false,
            }));
        }
        let rev = self.rev();
        let id = request.id.clone();
        self.pages.insert(
            id.clone(),
            Page {
                entry: PageEntry { rev, ..entry },
                markdown,
            },
        );
        let created = self.pages[&id].entry.clone();
        self.events.push(FeedEvent {
            rev: Some(created.rev.clone()),
            hash: Some(created.hash.clone()),
            by: Some(self.by()),
            entry: Some(created),
            ..event("create", &id)
        });
        if let Some(old) = request.replaces.clone() {
            for child in self
                .pages
                .values_mut()
                .filter(|page| page.entry.parent == old)
            {
                child.entry.parent.clone_from(&id);
            }
            if let Some(old_page) = self.pages.remove(&old) {
                self.trash.insert(old.clone(), old_page);
            }
            self.redirects.insert(old.clone(), id.clone());
            self.refresh_readers();
            self.events.push(FeedEvent {
                replaced_by: Some(id.clone()),
                by: Some(self.by()),
                ..event("delete", &old)
            });
            self.follow_redirect(&old, &id);
        }
        self.written(&id, diagnostics, false)
    }

    #[allow(clippy::too_many_lines)]
    fn update(
        &mut self,
        id: &str,
        if_match: &str,
        update: &UpdatePage,
        dry_run: bool,
    ) -> WriteResult {
        if !self.pages.contains_key(id) || !self.reads(id) {
            return self.not_there(id);
        }
        if update.audience.as_deref() == Some("restricted") && !self.restricted() {
            return refusal(403, "sync.audience");
        }
        if let Some(parent) = &update.parent {
            if !self.exists(parent) || !self.reads(parent) {
                return self.not_there(parent);
            }
        }
        if let Some(refused) = self.writable(id) {
            return refused;
        }
        let current = self.pages[id].clone();
        if current.entry.rev != if_match {
            if update.markdown.is_some() {
                self.events.push(FeedEvent {
                    rev: Some(current.entry.rev.clone()),
                    by: Some(self.by()),
                    ..event("conflict", id)
                });
            }
            return WriteResult::Stale {
                rev: current.entry.rev,
                hash: current.entry.hash,
                modified: current.entry.modified,
                by: current.entry.by,
            };
        }
        // Widening, judged by computed readers, for the page and below it.
        let before = self
            .descendants(id)
            .into_iter()
            .chain(std::iter::once(id.to_string()))
            .map(|page| (page.clone(), self.readers_of(&page)))
            .collect::<BTreeMap<_, _>>();
        let mut trial = self.pages.clone();
        if let Some(page) = trial.get_mut(id) {
            if let Some(parent) = &update.parent {
                page.entry.parent.clone_from(parent);
            }
            if let Some(audience) = &update.audience {
                page.entry.audience.clone_from(audience);
            }
        }
        let saved = std::mem::replace(&mut self.pages, trial);
        let widened = before
            .iter()
            .filter(|(page, readers)| *readers == "restricted" && self.readers_of(page) == "all")
            .map(|(page, _)| page.clone())
            .collect::<Vec<_>>();
        let readers_after = self.readers_of(id);
        self.pages = saved;
        if !widened.is_empty() {
            return WriteResult::Refused(Box::new(Refusal {
                status: 409,
                code: "sync.widen".to_string(),
                pages: widened,
                ..Refusal::default()
            }));
        }
        let files = update
            .files
            .clone()
            .unwrap_or_else(|| current.entry.files.clone());
        let (markdown, diagnostics) = match &update.markdown {
            Some(markdown) => self.canonicalize(markdown, &readers_after, &files),
            None => (current.markdown.clone(), Vec::new()),
        };
        if let Some(refused) = Self::strict_refusal(update.strict, &update.allow, &diagnostics) {
            return refused;
        }
        let hash = canonical_hash(&markdown);
        if update.markdown.is_some() && current.entry.declined.as_deref() == Some(hash.as_str()) {
            return refusal(409, "sync.declined");
        }
        let mut entry = current.entry.clone();
        if let Some(title) = &update.title {
            entry.title.clone_from(title);
        }
        if let Some(page_type) = &update.page_type {
            entry.page_type.clone_from(page_type);
        }
        if let Some(parent) = &update.parent {
            entry.parent.clone_from(parent);
            entry.shelf = self.shelf_of(parent);
        }
        if let Some(audience) = &update.audience {
            entry.audience.clone_from(audience);
        }
        entry.files = files;
        entry.hash.clone_from(&hash);
        let changed = entry != current.entry || markdown != current.markdown;
        if dry_run {
            entry.readers = readers_after;
            return WriteResult::Written(Box::new(Written {
                page: entry,
                markdown,
                diagnostics,
                replayed: false,
            }));
        }
        if !changed {
            return self.written(id, diagnostics, true);
        }
        entry.rev = self.rev();
        entry.declined = None;
        let moved = update.parent.is_some() || update.audience.is_some();
        self.pages.insert(id.to_string(), Page { entry, markdown });
        if moved {
            self.refresh_readers();
        }
        let by = self.by();
        self.record_update(id, None, &by);
        self.written(id, diagnostics, false)
    }

    fn delete(&mut self, id: &str, if_match: &str) -> Option<WriteResult> {
        if !self.pages.contains_key(id) || !self.reads(id) {
            return Some(self.not_there(id));
        }
        if let Some(refused) = self.writable(id) {
            return Some(refused);
        }
        let current = self.pages[id].entry.clone();
        if current.rev != if_match {
            return Some(WriteResult::Stale {
                rev: current.rev,
                hash: current.hash,
                modified: current.modified,
                by: current.by,
            });
        }
        let parent = current.parent.clone();
        for child in self.descendants(id) {
            let ours = self.pages[&child].entry.integration.as_deref()
                == Some(self.integration.as_str())
                && self.pages[&child].entry.mode.as_deref() == Some("vault");
            if ours {
                if let Some(page) = self.pages.remove(&child) {
                    self.trash.insert(child.clone(), page);
                }
                self.events.push(FeedEvent {
                    by: Some(self.by()),
                    ..event("delete", &child)
                });
            } else if let Some(page) = self.pages.get_mut(&child) {
                if page.entry.parent == id {
                    page.entry.parent.clone_from(&parent);
                }
            }
        }
        if let Some(page) = self.pages.remove(id) {
            self.trash.insert(id.to_string(), page);
        }
        self.refresh_readers();
        self.events.push(FeedEvent {
            by: Some(self.by()),
            ..event("delete", id)
        });
        None
    }

    fn set_mode(&mut self, id: &str, if_match: &str, mode: &str) -> WriteResult {
        if !self.pages.contains_key(id) || !self.reads(id) {
            return self.not_there(id);
        }
        if self.detached.contains(id) {
            return refusal(409, "sync.detached");
        }
        let current = self.pages[id].entry.clone();
        if current
            .integration
            .as_ref()
            .is_some_and(|integration| *integration != self.integration)
        {
            return refusal(409, "sync.otherIntegration");
        }
        if current.rev != if_match {
            return WriteResult::Stale {
                rev: current.rev,
                hash: current.hash,
                modified: current.modified,
                by: current.by,
            };
        }
        let rev = self.rev();
        let integration = self.integration.clone();
        let by = self.by();
        let page = self.pages.get_mut(id).expect("checked above");
        page.entry.mode = Some(mode.to_string());
        page.entry.integration = Some(integration);
        page.entry.rev.clone_from(&rev);
        let hash = page.entry.hash.clone();
        self.events.push(FeedEvent {
            mode: Some(mode.to_string()),
            rev: Some(rev),
            hash: Some(hash),
            by: Some(by),
            ..event("mode", id)
        });
        let mut answer = self.written(id, Vec::new(), false);
        if let WriteResult::Written(written) = &mut answer {
            written.markdown.clear();
        }
        answer
    }

    fn detach(&mut self, id: &str, if_match: &str) -> WriteResult {
        if !self.pages.contains_key(id) || !self.reads(id) {
            return self.not_there(id);
        }
        if self.detached.contains(id) {
            return refusal(409, "sync.detached");
        }
        let current = self.pages[id].entry.clone();
        if current.integration.as_deref() != Some(self.integration.as_str()) {
            return refusal(409, "sync.otherIntegration");
        }
        if current.rev != if_match {
            return WriteResult::Stale {
                rev: current.rev,
                hash: current.hash,
                modified: current.modified,
                by: current.by,
            };
        }
        let rev = self.rev();
        let by = self.by();
        let page = self.pages.get_mut(id).expect("checked above");
        page.entry.mode = None;
        page.entry.integration = None;
        page.entry.rev.clone_from(&rev);
        let hash = page.entry.hash.clone();
        self.detached.insert(id.to_string());
        self.events.push(FeedEvent {
            rev: Some(rev),
            hash: Some(hash),
            by: Some(by),
            ..event("detach", id)
        });
        let mut answer = self.written(id, Vec::new(), false);
        if let WriteResult::Written(written) = &mut answer {
            written.markdown.clear();
        }
        answer
    }

    fn take_injected(&mut self) -> Option<WriteResult> {
        if self.injected.is_empty() {
            None
        } else {
            Some(WriteResult::Refused(Box::new(self.injected.remove(0))))
        }
    }
}

impl RpgEngineApi for MemoryRpgEngine {
    fn capabilities(&self) -> Result<Capabilities, RpgError> {
        let inner = self.inner.borrow();
        Ok(Capabilities {
            api: API_NAME.to_string(),
            version: inner.api_version,
            server: Some(ServerInfo {
                revision: Some("memory".to_string()),
                protocol: Some(18),
            }),
            features: inner.features.clone(),
            limits: Limits {
                reads_per_minute: Some(600),
                list_max: Some(500),
                feed_max: Some(1000),
                feed_days: Some(90),
                writes_per_minute: Some(120),
                campaign_writes_per_minute: Some(120),
                markdown_chars: Some(200_000),
                request_bytes: Some(524_288),
                file_bytes: Some(52_428_800),
                write_burst: Some(10),
                ..Limits::default()
            },
            token: Some(if inner.api_version == API_VERSION_2 {
                TokenInfo {
                    integration: inner.integration.clone(),
                    name: "memory".to_string(),
                    wiki: String::new(),
                    read: false,
                    write: true,
                    audiences: Vec::new(),
                    class: Some(if inner.restricted() { "gm" } else { "readers" }.to_string()),
                    wikis: vec![TokenWiki {
                        id: inner.wiki.clone(),
                        status: "ok".to_string(),
                    }],
                }
            } else {
                TokenInfo {
                    integration: inner.integration.clone(),
                    name: "memory".to_string(),
                    wiki: inner.wiki.clone(),
                    read: true,
                    write: true,
                    audiences: inner.audiences.clone(),
                    class: None,
                    wikis: Vec::new(),
                }
            }),
        })
    }

    fn wiki(&self, wiki: &str) -> Result<Wiki, RpgError> {
        let inner = self.inner.borrow();
        if wiki != inner.wiki {
            return Err(RpgError::NotFound);
        }
        Ok(Wiki {
            id: inner.wiki.clone(),
            name: "Memory wiki".to_string(),
            shelves: inner
                .shelves
                .iter()
                .filter(|shelf| inner.restricted() || shelf.readers != "restricted")
                .cloned()
                .collect(),
            cursor: inner.cursor_at(inner.events.len()),
        })
    }

    fn list_pages(&self, wiki: &str, after: Option<&str>, limit: u32) -> Result<Listing, RpgError> {
        let mut inner = self.inner.borrow_mut();
        if wiki != inner.wiki {
            return Err(RpgError::NotFound);
        }
        inner.list_reads += 1;
        let limit = limit.min(inner.list_limit).max(1) as usize;
        let rest = inner
            .pages
            .values()
            .filter(|page| after.is_none_or(|after| page.entry.id.as_str() > after))
            .filter(|page| inner.restricted() || page.entry.readers != "restricted")
            .map(|page| page.entry.clone())
            .collect::<Vec<PageEntry>>();
        let pages = rest.iter().take(limit).cloned().collect::<Vec<_>>();
        let next = (rest.len() > limit).then(|| pages.last().map(|page| page.id.clone()));
        Ok(Listing {
            pages,
            next: next.flatten(),
            cursor: inner.cursor_at(inner.events.len()),
        })
    }

    fn page(&self, wiki: &str, id: &str) -> Result<PageResult, RpgError> {
        let mut inner = self.inner.borrow_mut();
        if wiki != inner.wiki {
            return Err(RpgError::NotFound);
        }
        inner.page_reads += 1;
        if let Some(new) = inner.redirects.get(id) {
            return Ok(PageResult::Replaced {
                replaced_by: new.clone(),
            });
        }
        Ok(inner
            .pages
            .get(id)
            .filter(|page| inner.restricted() || page.entry.readers != "restricted")
            .cloned()
            .map_or(PageResult::Missing, |page| {
                PageResult::Found(Box::new(page))
            }))
    }

    fn changes(&self, wiki: &str, cursor: &str, limit: u32) -> Result<FeedResult, RpgError> {
        let inner = self.inner.borrow();
        if wiki != inner.wiki {
            return Err(RpgError::NotFound);
        }
        let mark = if inner.api_version == API_VERSION_2 {
            'v'
        } else {
            'c'
        };
        let index = cursor
            .strip_prefix(mark)
            .and_then(|index| index.parse::<usize>().ok())
            .ok_or(RpgError::InvalidCursor)?;
        if index < inner.floor || index > inner.events.len() {
            return Ok(FeedResult::Resync);
        }
        let end = (index + limit.max(1) as usize).min(inner.events.len());
        Ok(FeedResult::Events(FeedPage {
            events: inner.events[index..end].to_vec(),
            cursor: inner.cursor_at(end),
            more: end < inner.events.len(),
        }))
    }

    fn create_page(
        &self,
        wiki: &str,
        page: &CreatePage,
        dry_run: bool,
    ) -> Result<WriteResult, RpgError> {
        let mut inner = self.inner.borrow_mut();
        if wiki != inner.wiki {
            return Err(RpgError::NotFound);
        }
        inner.writes += 1;
        if let Some(injected) = inner.take_injected() {
            return Ok(injected);
        }
        Ok(inner.create(page, dry_run))
    }

    fn update_page(
        &self,
        wiki: &str,
        id: &str,
        if_match: &str,
        update: &UpdatePage,
        dry_run: bool,
    ) -> Result<WriteResult, RpgError> {
        let mut inner = self.inner.borrow_mut();
        if wiki != inner.wiki {
            return Err(RpgError::NotFound);
        }
        inner.writes += 1;
        if let Some(injected) = inner.take_injected() {
            return Ok(injected);
        }
        Ok(inner.update(id, if_match, update, dry_run))
    }

    fn delete_page(
        &self,
        wiki: &str,
        id: &str,
        if_match: &str,
    ) -> Result<Option<WriteResult>, RpgError> {
        let mut inner = self.inner.borrow_mut();
        if wiki != inner.wiki {
            return Err(RpgError::NotFound);
        }
        inner.writes += 1;
        if let Some(injected) = inner.take_injected() {
            return Ok(Some(injected));
        }
        Ok(inner.delete(id, if_match))
    }

    fn set_mode(
        &self,
        wiki: &str,
        id: &str,
        if_match: &str,
        mode: &str,
    ) -> Result<WriteResult, RpgError> {
        let mut inner = self.inner.borrow_mut();
        if wiki != inner.wiki {
            return Err(RpgError::NotFound);
        }
        inner.writes += 1;
        if let Some(injected) = inner.take_injected() {
            return Ok(injected);
        }
        Ok(inner.set_mode(id, if_match, mode))
    }

    fn detach(&self, wiki: &str, id: &str, if_match: &str) -> Result<WriteResult, RpgError> {
        let mut inner = self.inner.borrow_mut();
        if wiki != inner.wiki {
            return Err(RpgError::NotFound);
        }
        inner.writes += 1;
        if let Some(injected) = inner.take_injected() {
            return Ok(injected);
        }
        Ok(inner.detach(id, if_match))
    }

    fn canonical(
        &self,
        wiki: &str,
        markdown: &str,
        parent: Option<&str>,
        audience: Option<&str>,
    ) -> Result<Canonical, RpgError> {
        let inner = self.inner.borrow();
        if wiki != inner.wiki {
            return Err(RpgError::NotFound);
        }
        let readers = if audience == Some("restricted") {
            "restricted".to_string()
        } else {
            parent.map_or_else(|| "all".to_string(), |parent| inner.readers_of(parent))
        };
        let (markdown, diagnostics) = inner.canonicalize(markdown, &readers, &[]);
        Ok(Canonical {
            hash: canonical_hash(&markdown),
            markdown,
            diagnostics,
        })
    }

    fn files_missing(
        &self,
        wiki: &str,
        id: &str,
        hashes: &[String],
    ) -> Result<Vec<String>, RpgError> {
        let inner = self.inner.borrow();
        if wiki != inner.wiki || !inner.pages.contains_key(id) {
            return Err(RpgError::NotFound);
        }
        Ok(hashes
            .iter()
            .filter(|hash| !inner.files.contains_key(&(id.to_string(), (*hash).clone())))
            .cloned()
            .collect())
    }

    fn put_file(&self, wiki: &str, id: &str, hash: &str, bytes: &[u8]) -> Result<(), RpgError> {
        let mut inner = self.inner.borrow_mut();
        if wiki != inner.wiki {
            return Err(RpgError::NotFound);
        }
        inner.writes += 1;
        let Some(page) = inner.pages.get(id) else {
            return Err(RpgError::NotFound);
        };
        if !page.entry.files.iter().any(|file| file.hash == hash) {
            return Err(RpgError::Protocol(format!(
                "rpg-engine refused the upload of `{hash}`: file.unnamed"
            )));
        }
        if file_hash(bytes) != hash {
            return Err(RpgError::Protocol(format!(
                "rpg-engine refused the upload of `{hash}`: file.hash"
            )));
        }
        inner
            .files
            .insert((id.to_string(), hash.to_string()), bytes.to_vec());
        let missing = {
            let named = inner.pages[id]
                .entry
                .files
                .iter()
                .map(|file| file.hash.clone())
                .collect::<Vec<_>>();
            named
                .iter()
                .filter(|hash| !inner.files.contains_key(&(id.to_string(), (*hash).clone())))
                .count() as u64
        };
        if let Some(page) = inner.pages.get_mut(id) {
            page.entry.files_missing = missing;
        }
        Ok(())
    }

    fn get_file(&self, wiki: &str, id: &str, hash: &str) -> Result<Option<Vec<u8>>, RpgError> {
        let inner = self.inner.borrow();
        if wiki != inner.wiki {
            return Err(RpgError::NotFound);
        }
        Ok(inner
            .files
            .get(&(id.to_string(), hash.to_string()))
            .cloned())
    }
}
