//! Sites as the web app's navigation scope (`docs/specs/wiki-shell.md`
//! §2.2 and §10, slice 2).
//!
//! A request names a site with `?site=` (the vault's default site when
//! absent). Listings (notes, search, graph, tags, properties) and live
//! events cover the site's pages only, enforced here; single-note reads
//! (note, preview, history, files) stay bounded by the reader's profile
//! and say whether the note lies outside the site. A site is navigation
//! scope, never authority: its pages are always within what the profile
//! may read.

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use vulcan_core::note_session::NoteStoreSession;
use vulcan_core::sites::{list_sites, resolve_site, site_home, site_pages, ResolvedSite};
use vulcan_core::{
    load_vault_config, PermissionFilter, PermissionGuard as _, ProfilePermissionGuard,
    ResolvedPermissionProfile, SelectionError, VaultConfig, VaultPaths,
};

use super::WebApiResponse;
use crate::routed::render::RetainedRenders;

/// The site a request reads and, unless it is `all`, its pages.
#[derive(Debug, Clone)]
pub struct SiteScope {
    pub site: ResolvedSite,
    /// `None` for `all`: every note the reader may read.
    pub pages: Option<Arc<BTreeSet<String>>>,
}

impl SiteScope {
    /// The site `requested` names (the vault's default when `None`) with
    /// its pages for the reader `guard` bounds, kept in `renders` when the
    /// host has one for this vault.
    ///
    /// # Errors
    ///
    /// The answer to send instead: an unknown site, or a selection that
    /// cannot be evaluated.
    pub fn resolve(
        paths: &VaultPaths,
        guard: &ProfilePermissionGuard,
        requested: Option<&str>,
        renders: Option<&RetainedRenders>,
    ) -> Result<Self, WebApiResponse> {
        let config = load_vault_config(paths).config;
        let site = resolve_site(&config.sites, requested)
            .map_err(|error| WebApiResponse::error(404, "not_found", error.to_string()))?;
        if site.is_all() {
            return Ok(Self { site, pages: None });
        }
        let cached = renders.and_then(|renders| renders.site_pages(paths));
        let pages = match cached {
            Some((cache, session)) => cache.pages(session, paths, &site, guard, config),
            None => compute_pages(paths, &site, guard),
        }
        .map_err(|error| {
            WebApiResponse::error(
                500,
                "site_selection_failed",
                format!("the selection of site `{}` failed: {error}", site.name),
            )
        })?;
        Ok(Self {
            site,
            pages: Some(pages),
        })
    }

    /// The implicit site of the whole vault.
    #[must_use]
    pub fn all() -> Self {
        Self {
            site: ResolvedSite::all(),
            pages: None,
        }
    }

    /// Whether `path` is one of the site's pages.
    #[must_use]
    pub fn contains(&self, path: &str) -> bool {
        self.pages.as_ref().is_none_or(|pages| pages.contains(path))
    }

    /// The filter listings use: the reader's read filter, narrowed to the
    /// site's pages; `None` when it restricts nothing.
    /// `None` for `all`, whose listings the reader's universe bounds.
    #[must_use]
    pub fn listing_filter(&self, guard: &ProfilePermissionGuard) -> Option<PermissionFilter> {
        self.pages.as_ref().map(|pages| {
            guard
                .read_filter()
                .with_readable_note_set(Arc::clone(pages))
        })
    }

    /// The site as the app shows it, with its home among `notes` (the
    /// notes it may open on).
    #[must_use]
    pub fn summary<'a>(&self, notes: impl IntoIterator<Item = &'a str>) -> Value {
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

/// The vault's sites for `me`: each with its title, root, home (among the
/// notes the reader may read) and property display, `all` first, and the
/// site the app opens.
#[must_use]
pub fn web_sites(paths: &VaultPaths, guard: &ProfilePermissionGuard) -> Value {
    let config = load_vault_config(paths).config;
    let universe = super::universe::readable_notes(paths, guard).ok().flatten();
    let filter = super::universe::universe_filter(guard, universe.as_ref());
    let readable = vulcan_core::list_note_identities_with_filter(paths, filter.as_ref())
        .map_or_else(
            |_| Vec::new(),
            |notes| notes.into_iter().map(|note| note.path).collect::<Vec<_>>(),
        );
    let sites = list_sites(&config.sites)
        .iter()
        .map(|site| site_summary(site, readable.iter().map(String::as_str)))
        .collect::<Vec<_>>();
    json!({ "default_site": config.sites.default_site(), "sites": sites })
}

fn compute_pages(
    paths: &VaultPaths,
    site: &ResolvedSite,
    guard: &ProfilePermissionGuard,
) -> Result<Arc<BTreeSet<String>>, SelectionError> {
    let filter = guard.read_filter();
    site_pages(paths, site, Some(&filter)).map(|pages| Arc::new(pages.unwrap_or_default()))
}

/// How many (site, profile) page sets a host keeps.
const SITE_PAGES_CAPACITY: usize = 32;

/// One site's pages for one profile and what they were computed under.
struct RetainedPages {
    /// The cache state (`NoteStoreSnapshot::state_key`) read before the
    /// pages were computed, so a racing write only causes a recompute.
    state: (String, i64),
    /// The effective configuration: site definitions and profiles.
    config: VaultConfig,
    profile: ResolvedPermissionProfile,
    pages: Arc<BTreeSet<String>>,
}

/// Site pages a long-lived host reuses per (site, audience, store clock):
/// any cache write advances the clock, so the next request recomputes.
#[derive(Default)]
pub struct SitePagesCache {
    slots: Mutex<HashMap<(String, String), RetainedPages>>,
}

impl SitePagesCache {
    /// `site`'s pages for the reader `guard` bounds, from the cache while
    /// the store clock, configuration and profile are unchanged. A profile
    /// with a policy hook is never cached: its decisions can change without
    /// the cache changing.
    ///
    /// # Errors
    ///
    /// When the selection cannot be evaluated.
    pub fn pages(
        &self,
        session: &NoteStoreSession,
        paths: &VaultPaths,
        site: &ResolvedSite,
        guard: &ProfilePermissionGuard,
        config: VaultConfig,
    ) -> Result<Arc<BTreeSet<String>>, SelectionError> {
        if guard.has_policy_hook() {
            return compute_pages(paths, site, guard);
        }
        let Some(state) = session.snapshot().map(|snapshot| snapshot.state_key()) else {
            return compute_pages(paths, site, guard);
        };
        let key = (site.name.clone(), guard.selection().name.clone());
        let profile = guard.selection().clone();
        {
            let slots = self
                .slots
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(retained) = slots.get(&key).filter(|retained| {
                retained.state == state && retained.config == config && retained.profile == profile
            }) {
                return Ok(Arc::clone(&retained.pages));
            }
        }
        let pages = compute_pages(paths, site, guard)?;
        let mut slots = self
            .slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if slots.len() >= SITE_PAGES_CAPACITY && !slots.contains_key(&key) {
            slots.clear();
        }
        slots.insert(
            key,
            RetainedPages {
                state,
                config,
                profile,
                pages: Arc::clone(&pages),
            },
        );
        Ok(pages)
    }

    /// How many page sets are kept (tests).
    #[must_use]
    pub fn len(&self) -> usize {
        self.slots
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl std::fmt::Debug for SitePagesCache {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SitePagesCache")
            .field("len", &self.len())
            .finish()
    }
}
