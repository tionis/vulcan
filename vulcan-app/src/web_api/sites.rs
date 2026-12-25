//! Sites as the web app's navigation scope (`docs/specs/wiki-shell.md`
//! §2.2 and §10, slice 2).
//!
//! A request names a site with `?site=` (the vault's default site when
//! absent). Listings (notes, search, graph, tags, properties) and live
//! events cover the site's pages only, enforced here; single-note reads
//! (note, preview, history, files) stay bounded by the reader's universe
//! and say whether the note lies outside the site. A site is navigation
//! scope, never authority: its pages are always within the universe.
//!
//! Everything is computed lazily and kept in a [`SiteCache`] where the
//! host has one, per vault, profile and store clock. Rendered pages are
//! kept there too, per vault ([`WikiRenders`]).

use std::cell::OnceCell;
use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use serde_json::{json, Value};
use vulcan_core::config::SiteDefinition;
use vulcan_core::note_session::NoteStoreSession;
use vulcan_core::search::grouped::RankedSearch;
use vulcan_core::sites::{
    list_sites, resolve_site, site_home, site_pages, ResolvedSite, UnknownSite,
};
use vulcan_core::{
    load_vault_config, HtmlRenderResult, PermissionFilter, PermissionGuard as _,
    ProfilePermissionGuard, ResolvedPermissionProfile, VaultPaths,
};

use crate::routed::render::{RenderCache, RetainedJsUniverses};

use super::universe::{readable_notes, universe_filter};
use super::WebApiResponse;

/// A set of note paths shared between requests.
pub type NoteSet = Arc<BTreeSet<String>>;

/// Why a site's pages are unknown, kept for the log: readers get a
/// generic answer, since the detail can name notes they cannot read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SiteFailure(pub String);

impl SiteFailure {
    /// The answer a listing gives instead, with the detail for the log.
    #[must_use]
    pub fn response(&self, site: &str) -> WebApiResponse {
        let mut response = WebApiResponse::error(
            500,
            "site_selection_failed",
            format!(
                "the pages of site `{site}` could not be worked out; `vulcan doctor` on the vault says why"
            ),
        );
        response.log = Some(format!("site `{site}`: {}", self.0));
        response
    }
}

/// One reader of one vault through one site, computing what it needs on
/// first use.
pub struct SiteReader<'a> {
    paths: &'a VaultPaths,
    guard: &'a ProfilePermissionGuard,
    pub site: ResolvedSite,
    cache: Option<&'a SiteCache>,
    universe: OnceCell<Result<Option<NoteSet>, SiteFailure>>,
    pages: OnceCell<Result<Option<NoteSet>, SiteFailure>>,
}

impl<'a> SiteReader<'a> {
    /// The reader of the site `requested` names (the vault's default when
    /// `None`), keeping what it computes in `cache` when there is one.
    ///
    /// # Errors
    ///
    /// When `requested` names no site.
    pub fn new(
        paths: &'a VaultPaths,
        guard: &'a ProfilePermissionGuard,
        requested: Option<&str>,
        cache: Option<&'a SiteCache>,
    ) -> Result<Self, UnknownSite> {
        let config = load_vault_config(paths).config;
        let site = resolve_site(&config.sites, requested)?;
        Ok(Self::for_site(paths, guard, site, cache))
    }

    /// The reader of `site`.
    #[must_use]
    pub fn for_site(
        paths: &'a VaultPaths,
        guard: &'a ProfilePermissionGuard,
        site: ResolvedSite,
        cache: Option<&'a SiteCache>,
    ) -> Self {
        Self {
            paths,
            guard,
            site,
            cache,
            universe: OnceCell::new(),
            pages: OnceCell::new(),
        }
    }

    /// The notes the reader may read; `None` when it reads every note.
    ///
    /// # Errors
    ///
    /// When the index cannot be read.
    pub fn universe(&self) -> Result<Option<NoteSet>, SiteFailure> {
        self.universe
            .get_or_init(|| match self.cache {
                Some(cache) => cache.universe(self.paths, self.guard),
                None => compute_universe(self.paths, self.guard),
            })
            .clone()
    }

    /// The filter every read of this reader goes through: its universe;
    /// `None` when it restricts nothing.
    ///
    /// # Errors
    ///
    /// When the index cannot be read.
    pub fn filter(&self) -> Result<Option<PermissionFilter>, SiteFailure> {
        Ok(universe_filter(self.guard, self.universe()?.as_ref()))
    }

    /// The site's pages; `None` for `all`, whose pages are the universe.
    ///
    /// # Errors
    ///
    /// When the site's selection cannot be evaluated.
    pub fn pages(&self) -> Result<Option<NoteSet>, SiteFailure> {
        self.pages
            .get_or_init(|| {
                if self.site.is_all() {
                    return Ok(None);
                }
                let universe = self.universe()?;
                match self.cache {
                    Some(cache) => {
                        cache.pages(self.paths, &self.site, self.guard, universe.as_ref())
                    }
                    None => compute_pages(self.paths, &self.site, self.guard, universe.as_ref()),
                }
                .map(Some)
            })
            .clone()
    }

    /// The filter listings use: the site's pages, else the universe.
    ///
    /// # Errors
    ///
    /// When either cannot be worked out.
    pub fn listing(&self) -> Result<Option<PermissionFilter>, SiteFailure> {
        match self.pages()? {
            Some(pages) => Ok(Some(self.guard.read_filter().with_readable_note_set(pages))),
            None => self.filter(),
        }
    }

    /// Whether `path` lies outside the site: `None` when its pages cannot
    /// be worked out, which a single-note read survives.
    #[must_use]
    pub fn outside(&self, path: &str) -> Option<bool> {
        match self.pages() {
            Ok(None) => Some(false),
            Ok(Some(pages)) => Some(!pages.contains(path)),
            Err(_) => None,
        }
    }

    /// The host's cache, when it keeps one.
    #[must_use]
    pub fn cache(&self) -> Option<&'a SiteCache> {
        self.cache
    }

    /// The site as the app shows it, with its home among `notes` (the
    /// notes it may open on).
    #[must_use]
    pub fn summary<'n>(&self, notes: impl IntoIterator<Item = &'n str>) -> Value {
        site_summary(&self.site, notes)
    }
}

/// A site as `me` and `notes` describe it.
fn site_summary<'a>(site: &ResolvedSite, notes: impl IntoIterator<Item = &'a str>) -> Value {
    json!({
        "name": site.name,
        "title": site.title(),
        "root": site.definition.root,
        "home": site_home(site, notes),
        "properties": {
            "show": site.definition.properties.show,
            "hide": site.definition.properties.hide,
        },
    })
}

/// The vault's sites for `me`, as the reader `guard` bounds sees them:
/// `all` first, then each site that has a page this reader may read, with
/// its home among those pages, and the site the app opens. A site whose
/// pages cannot be worked out is listed without a home, so opening it
/// shows why.
#[must_use]
pub fn web_sites(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
    cache: Option<&SiteCache>,
) -> Value {
    let config = load_vault_config(paths).config;
    let mut sites = Vec::new();
    for site in list_sites(&config.sites) {
        let reader = SiteReader::for_site(paths, guard, site, cache);
        let listed = match reader.pages() {
            // `all`: the home among every readable note.
            Ok(None) => {
                let notes = reader.filter().ok().and_then(|filter| {
                    vulcan_core::list_note_identities_with_filter(paths, filter.as_ref()).ok()
                });
                let notes = notes.unwrap_or_default();
                Some(reader.summary(notes.iter().map(|note| note.path.as_str())))
            }
            Ok(Some(pages)) if pages.is_empty() => None,
            Ok(Some(pages)) => Some(reader.summary(pages.iter().map(String::as_str))),
            Err(_) => Some(reader.summary(std::iter::empty())),
        };
        sites.extend(listed);
    }
    json!({ "default_site": config.sites.default_site(), "sites": sites })
}

fn compute_universe(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
) -> Result<Option<NoteSet>, SiteFailure> {
    readable_notes(paths, guard).map_err(|error| SiteFailure(error.to_string()))
}

/// `site`'s pages within `universe` (`None`: every note).
pub(super) fn compute_pages(
    paths: &VaultPaths,
    site: &ResolvedSite,
    guard: &ProfilePermissionGuard,
    universe: Option<&NoteSet>,
) -> Result<NoteSet, SiteFailure> {
    let filter = universe_filter(guard, universe);
    site_pages(paths, site, filter.as_ref())
        .map(|pages| Arc::new(pages.unwrap_or_default()))
        .map_err(|error| SiteFailure(error.to_string()))
}

/// How many universes and page sets a host keeps.
const SITE_CACHE_CAPACITY: usize = 64;

/// A value computed at one store clock for one profile (and site).
struct Retained {
    /// The cache state (`NoteStoreSnapshot::state_key`) read before the
    /// value was computed, so a racing write only causes a recompute.
    state: (String, i64),
    profile: ResolvedPermissionProfile,
    /// The site's definition, for page sets.
    site: Option<SiteDefinition>,
    value: Option<NoteSet>,
}

type UniverseKey = (PathBuf, String);
type PagesKey = (PathBuf, String, String);

/// Universes and site pages a long-lived host reuses, per vault, profile
/// (and site) and store clock: any cache write advances the clock, so the
/// next request recomputes. Profiles with a policy hook are never kept:
/// their decisions can change without the cache changing.
#[derive(Default)]
pub struct SiteCache {
    renders: Mutex<HashMap<PathBuf, Arc<WikiRenders>>>,
    universes: Mutex<HashMap<UniverseKey, Retained>>,
    pages: Mutex<HashMap<PagesKey, Retained>>,
    titles: Mutex<HashMap<PagesKey, RetainedValue<Arc<Value>>>>,
    ranked: Mutex<HashMap<RankedKey, RetainedValue<Arc<RankedSearch>>>>,
}

/// A ranked search's key: the pages key and the request's search terms.
type RankedKey = (PathBuf, String, String, String);

/// An answer computed at one store clock for one profile and site.
struct RetainedValue<T> {
    state: (String, i64),
    profile: ResolvedPermissionProfile,
    site: SiteDefinition,
    value: T,
}

/// What a host keeps for rendering one vault's pages, as the daemon's
/// `note_get` and an editor session keep theirs: a note-store session whose
/// snapshot renders read through and whose clock keys everything here, the
/// `DataviewJS` universes, and rendered pages, returned while the store
/// clock, the configuration, the profile, the request (the note's text
/// among it), and every file a render read are unchanged.
pub struct WikiRenders {
    pub session: NoteStoreSession,
    pub universes: RetainedJsUniverses,
    pub pages: RenderCache<HtmlRenderResult>,
}

impl SiteCache {
    /// What the host keeps for rendering `paths`' pages.
    #[must_use]
    pub fn renders(&self, paths: &VaultPaths) -> Arc<WikiRenders> {
        let mut renders = self.renders.lock().unwrap_or_else(PoisonError::into_inner);
        if renders.len() >= SITE_CACHE_CAPACITY && !renders.contains_key(paths.vault_root()) {
            renders.clear();
        }
        Arc::clone(
            renders
                .entry(paths.vault_root().to_path_buf())
                .or_insert_with(|| {
                    Arc::new(WikiRenders {
                        session: NoteStoreSession::new(paths.clone()),
                        universes: RetainedJsUniverses::default(),
                        pages: RenderCache::default(),
                    })
                }),
        )
    }

    /// The vault's store clock now; `None` without an index.
    fn state(&self, paths: &VaultPaths) -> Option<(String, i64)> {
        let renders = self.renders(paths);
        let state = renders
            .session
            .snapshot()
            .map(|snapshot| snapshot.state_key());
        state
    }

    /// The reader's universe, from the cache while it holds.
    ///
    /// # Errors
    ///
    /// When the index cannot be read.
    pub fn universe(
        &self,
        paths: &VaultPaths,
        guard: &ProfilePermissionGuard,
    ) -> Result<Option<NoteSet>, SiteFailure> {
        let state = match self.state(paths) {
            Some(state) if !guard.has_policy_hook() => state,
            _ => return compute_universe(paths, guard),
        };
        let key = (
            paths.vault_root().to_path_buf(),
            guard.selection().name.clone(),
        );
        if let Some(Hit(value)) = lookup(&self.universes, &key, &state, guard, None) {
            return Ok(value);
        }
        let value = compute_universe(paths, guard)?;
        store(&self.universes, key, state, guard, None, value.clone());
        Ok(value)
    }

    /// `site`'s pages for the reader whose universe is `universe`, from the
    /// cache while it holds.
    ///
    /// # Errors
    ///
    /// When the selection cannot be evaluated.
    pub fn pages(
        &self,
        paths: &VaultPaths,
        site: &ResolvedSite,
        guard: &ProfilePermissionGuard,
        universe: Option<&NoteSet>,
    ) -> Result<NoteSet, SiteFailure> {
        let state = match self.state(paths) {
            Some(state) if !guard.has_policy_hook() => state,
            _ => return compute_pages(paths, site, guard, universe),
        };
        let key = (
            paths.vault_root().to_path_buf(),
            site.name.clone(),
            guard.selection().name.clone(),
        );
        let definition = Some(&site.definition);
        if let Some(Hit(Some(pages))) = lookup(&self.pages, &key, &state, guard, definition) {
            return Ok(pages);
        }
        let pages = compute_pages(paths, site, guard, universe)?;
        store(
            &self.pages,
            key,
            state,
            guard,
            definition,
            Some(Arc::clone(&pages)),
        );
        Ok(pages)
    }

    /// `site`'s title index for the reader, from the cache while it holds
    /// (per vault, site, profile and store clock), else built by `build`.
    ///
    /// # Errors
    ///
    /// When `build` fails.
    pub fn titles<E>(
        &self,
        paths: &VaultPaths,
        site: &ResolvedSite,
        guard: &ProfilePermissionGuard,
        build: impl FnOnce() -> Result<Arc<Value>, E>,
    ) -> Result<Arc<Value>, E> {
        let key = (
            paths.vault_root().to_path_buf(),
            site.name.clone(),
            guard.selection().name.clone(),
        );
        self.retained(&self.titles, paths, key, site, guard, build)
    }

    /// A search ranked over `site`'s pages for the reader, kept per vault,
    /// site, profile, `request` (the query and its options) and store
    /// clock, so later pages of the same search are cut from it.
    ///
    /// # Errors
    ///
    /// When `build` fails.
    pub fn ranked<E>(
        &self,
        paths: &VaultPaths,
        site: &ResolvedSite,
        guard: &ProfilePermissionGuard,
        request: String,
        build: impl FnOnce() -> Result<Arc<RankedSearch>, E>,
    ) -> Result<Arc<RankedSearch>, E> {
        let key = (
            paths.vault_root().to_path_buf(),
            site.name.clone(),
            guard.selection().name.clone(),
            request,
        );
        self.retained(&self.ranked, paths, key, site, guard, build)
    }

    fn retained<K: Clone + Eq + std::hash::Hash, T: Clone, E>(
        &self,
        slots: &Mutex<HashMap<K, RetainedValue<T>>>,
        paths: &VaultPaths,
        key: K,
        site: &ResolvedSite,
        guard: &ProfilePermissionGuard,
        build: impl FnOnce() -> Result<T, E>,
    ) -> Result<T, E> {
        let state = match self.state(paths) {
            Some(state) if !guard.has_policy_hook() => state,
            _ => return build(),
        };
        {
            let slots = slots.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(retained) = slots.get(&key).filter(|retained| {
                retained.state == state
                    && &retained.profile == guard.selection()
                    && retained.site == site.definition
            }) {
                return Ok(retained.value.clone());
            }
        }
        let value = build()?;
        let mut slots = slots.lock().unwrap_or_else(PoisonError::into_inner);
        if slots.len() >= SITE_CACHE_CAPACITY && !slots.contains_key(&key) {
            slots.clear();
        }
        slots.insert(
            key,
            RetainedValue {
                state,
                profile: guard.selection().clone(),
                site: site.definition.clone(),
                value: value.clone(),
            },
        );
        Ok(value)
    }

    /// How many ranked searches are kept (tests).
    #[must_use]
    pub fn ranked_len(&self) -> usize {
        self.ranked
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }

    /// How many title indexes are kept (tests).
    #[must_use]
    pub fn titles_len(&self) -> usize {
        self.titles
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }

    /// How many page sets are kept (tests).
    #[must_use]
    pub fn len(&self) -> usize {
        self.pages
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// A value found in the cache (which may be "every note").
struct Hit(Option<NoteSet>);

fn lookup<K: std::hash::Hash + Eq>(
    slots: &Mutex<HashMap<K, Retained>>,
    key: &K,
    state: &(String, i64),
    guard: &ProfilePermissionGuard,
    site: Option<&SiteDefinition>,
) -> Option<Hit> {
    let slots = slots.lock().unwrap_or_else(PoisonError::into_inner);
    slots
        .get(key)
        .filter(|retained| {
            &retained.state == state
                && &retained.profile == guard.selection()
                && retained.site.as_ref() == site
        })
        .map(|retained| Hit(retained.value.clone()))
}

fn store<K: std::hash::Hash + Eq>(
    slots: &Mutex<HashMap<K, Retained>>,
    key: K,
    state: (String, i64),
    guard: &ProfilePermissionGuard,
    site: Option<&SiteDefinition>,
    value: Option<NoteSet>,
) {
    let mut slots = slots.lock().unwrap_or_else(PoisonError::into_inner);
    if slots.len() >= SITE_CACHE_CAPACITY && !slots.contains_key(&key) {
        slots.clear();
    }
    slots.insert(
        key,
        Retained {
            state,
            profile: guard.selection().clone(),
            site: site.cloned(),
            value,
        },
    );
}

impl std::fmt::Debug for SiteCache {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SiteCache")
            .field("pages", &self.len())
            .finish_non_exhaustive()
    }
}
