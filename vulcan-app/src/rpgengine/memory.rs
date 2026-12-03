//! An in-memory rpg-engine wiki for tests: pages, a feed with cursors, the
//! listing's keyset pages, and the answers the server gives (410 resync for
//! a cursor below the floor, 404 for an unreadable page).

use super::{
    Capabilities, FeedEvent, FeedPage, FeedResult, Limits, Listing, Page, PageEntry, PageResult,
    RpgEngineApi, RpgError, ServerInfo, Shelf, TokenInfo, Wiki, API_NAME, API_VERSION,
    REQUIRED_FEATURES,
};
use std::cell::RefCell;
use std::collections::BTreeMap;

/// A wiki held in memory. Mutate it with [`MemoryRpgEngine::put`],
/// [`MemoryRpgEngine::remove`], and [`MemoryRpgEngine::push_event`]; reads
/// count requests so tests can check what a run fetched.
#[derive(Debug)]
pub struct MemoryRpgEngine {
    inner: RefCell<Inner>,
}

#[derive(Debug)]
struct Inner {
    wiki: String,
    integration: String,
    features: Vec<String>,
    shelves: Vec<Shelf>,
    pages: BTreeMap<String, Page>,
    events: Vec<FeedEvent>,
    /// Events before this index are gone: a cursor below it is 410.
    floor: usize,
    page_reads: usize,
    list_reads: usize,
    list_limit: u32,
}

impl MemoryRpgEngine {
    /// An empty wiki `wiki` with the given shelves, read by integration
    /// `integration`.
    #[must_use]
    pub fn new(wiki: &str, integration: &str, shelves: Vec<Shelf>) -> Self {
        Self {
            inner: RefCell::new(Inner {
                wiki: wiki.to_string(),
                integration: integration.to_string(),
                features: REQUIRED_FEATURES.iter().map(ToString::to_string).collect(),
                shelves,
                pages: BTreeMap::new(),
                events: Vec::new(),
                floor: 0,
                page_reads: 0,
                list_reads: 0,
                list_limit: 500,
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

    /// Announces only `features`.
    pub fn set_features(&self, features: &[&str]) {
        self.inner.borrow_mut().features = features.iter().map(ToString::to_string).collect();
    }

    /// Lists at most `limit` pages per listing request.
    pub fn set_list_limit(&self, limit: u32) {
        self.inner.borrow_mut().list_limit = limit;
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

    fn cursor_at(index: usize) -> String {
        format!("c{index}")
    }
}

impl RpgEngineApi for MemoryRpgEngine {
    fn capabilities(&self) -> Result<Capabilities, RpgError> {
        let inner = self.inner.borrow();
        Ok(Capabilities {
            api: API_NAME.to_string(),
            version: API_VERSION,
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
            },
            token: Some(TokenInfo {
                integration: inner.integration.clone(),
                name: "memory".to_string(),
                wiki: inner.wiki.clone(),
                read: true,
                write: false,
                audiences: vec!["all".to_string(), "restricted".to_string()],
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
            shelves: inner.shelves.clone(),
            cursor: Self::cursor_at(inner.events.len()),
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
            .map(|page| page.entry.clone())
            .collect::<Vec<PageEntry>>();
        let pages = rest.iter().take(limit).cloned().collect::<Vec<_>>();
        let next = (rest.len() > limit).then(|| pages.last().map(|page| page.id.clone()));
        Ok(Listing {
            pages,
            next: next.flatten(),
            cursor: Self::cursor_at(inner.events.len()),
        })
    }

    fn page(&self, wiki: &str, id: &str) -> Result<PageResult, RpgError> {
        let mut inner = self.inner.borrow_mut();
        if wiki != inner.wiki {
            return Err(RpgError::NotFound);
        }
        inner.page_reads += 1;
        Ok(inner
            .pages
            .get(id)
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
        let index = cursor
            .strip_prefix('c')
            .and_then(|index| index.parse::<usize>().ok())
            .ok_or(RpgError::InvalidCursor)?;
        if index < inner.floor || index > inner.events.len() {
            return Ok(FeedResult::Resync);
        }
        let end = (index + limit.max(1) as usize).min(inner.events.len());
        Ok(FeedResult::Events(FeedPage {
            events: inner.events[index..end].to_vec(),
            cursor: Self::cursor_at(end),
            more: end < inner.events.len(),
        }))
    }
}
