//! The read authority a site build renders with.

use std::collections::HashSet;

use vulcan_core::permissions::PermissionGrant;
use vulcan_core::{PermissionError, PermissionGuard, PermissionProfile, VaultHtmlRenderer};

/// The renderer of a site build's pages and the guard it was loaded with.
pub(super) struct SiteNoteRenderer<'a> {
    pub(super) html: VaultHtmlRenderer,
    pub(super) guard: &'a SitePublishedGuard<'a>,
}

/// Admits only the notes a site profile publishes, so a page's embeds,
/// links, and Dataview, Tasks, and Bases results cannot show the notes the
/// profile leaves out. Attachments and other files are left to the site's
/// asset rules.
pub(super) struct SitePublishedGuard<'a> {
    grant: PermissionGrant,
    published: &'a HashSet<String>,
}

impl<'a> SitePublishedGuard<'a> {
    pub(super) fn new(published: &'a HashSet<String>) -> Self {
        Self {
            grant: PermissionGrant::from_profile(&PermissionProfile::unrestricted()),
            published,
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
            Some(path) if action == "read" && is_note(path) && !self.published.contains(path) => {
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

fn is_note(path: &str) -> bool {
    std::path::Path::new(path)
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
}
