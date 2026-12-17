//! The read authority a site build renders with.

use std::collections::{HashMap, HashSet};

use vulcan_core::permissions::PermissionGrant;
use vulcan_core::{
    PermissionError, PermissionFilter, PermissionGuard, PermissionProfile, VaultHtmlRenderer,
};

/// The renderer of a site build's pages and the guard it was loaded with.
pub(super) struct SiteNoteRenderer<'a> {
    pub(super) html: VaultHtmlRenderer,
    pub(super) guard: &'a SitePublishedGuard<'a>,
}

/// Admits only what a site publishes: its notes and the assets its notes
/// link, within the build's read filter. A page's embeds, links, and
/// Dataview, Tasks, and Bases results therefore cannot show a note the
/// profile leaves out or a file the reader may not read.
pub(super) struct SitePublishedGuard<'a> {
    grant: PermissionGrant,
    published: &'a HashSet<String>,
    assets: &'a HashMap<String, String>,
}

impl<'a> SitePublishedGuard<'a> {
    pub(super) fn new(
        published: &'a HashSet<String>,
        assets: &'a HashMap<String, String>,
        read_filter: Option<&PermissionFilter>,
    ) -> Self {
        let mut grant = PermissionGrant::from_profile(&PermissionProfile::unrestricted());
        if let Some(filter) = read_filter {
            grant.read = filter.path_permission().clone();
        }
        Self {
            grant,
            published,
            assets,
        }
    }
}

impl PermissionGuard for SitePublishedGuard<'_> {
    fn profile_name(&self) -> &'static str {
        "site"
    }

    fn grant(&self) -> &PermissionGrant {
        &self.grant
    }

    fn has_policy_hook(&self) -> bool {
        true
    }

    fn check_policy_decision(
        &self,
        action: &'static str,
        resource: Option<&str>,
    ) -> Result<(), PermissionError> {
        match resource {
            Some(path)
                if action == "read"
                    && !self.published.contains(path)
                    && !self.assets.contains_key(path) =>
            {
                Err(PermissionError::PathDenied {
                    profile: "site".to_string(),
                    action,
                    path: path.to_string(),
                })
            }
            _ => Ok(()),
        }
    }
}
