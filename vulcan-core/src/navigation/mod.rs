//! Generated navigation: tables of contents that folder notes carry as owned
//! regions, regenerated from the folder tree (`docs/guide/navigation.md`).
//!
//! The native model is format-neutral; Waypoint's `%% Waypoint %%` and
//! `%% Landmark %%` triggers with their `%% Begin … %%`/`%% End … %%` regions
//! are the persisted format it reads and writes.

mod markers;
mod planner;

pub use markers::{
    parse_navigation_markers, MarkerForm, MarkerIssue, MarkerIssueKind, NavigationKind,
    NavigationMarker, NavigationMarkers,
};
pub use planner::{
    natural_cmp, navigation_folder, plan_navigation_tree, plan_note_navigation, NavigationNoteMeta,
    NavigationPlanError, NavigationProblem, NavigationSnapshot, NavigationStatus,
    NoteNavigationPlan,
};

use regex::Regex;
use serde::{Deserialize, Serialize};

pub const DEFAULT_WAYPOINT_MARKER: &str = "%% Waypoint %%";
pub const DEFAULT_LANDMARK_MARKER: &str = "%% Landmark %%";

/// Where a generated tree stops descending into a subfolder that has a
/// folder note.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NavigationStopAt {
    /// Link a subfolder's folder note and stop only when that note carries a
    /// waypoint of its own; landmarks are passed through.
    #[default]
    Waypoints,
    /// Link the nearest folder note and stop there, whatever it contains.
    FolderNotes,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NavigationLinkStyle {
    #[default]
    Wikilink,
    Markdown,
}

/// The text a generated link shows.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NavigationLabel {
    /// The file name without its extension.
    #[default]
    FileName,
    /// The `title` property when it is a string, else the file name.
    Title,
    /// The first alias, else the `title` property, else the file name.
    Alias,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NavigationIndent {
    #[default]
    Tab,
    Spaces,
}

/// What mutating commands and the daemon do when a change leaves generated
/// regions stale.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NavigationOnChange {
    /// Report the stale regions; `vulcan navigation reconcile` updates them.
    #[default]
    Report,
    /// Regenerate the stale regions in the same operation.
    Reconcile,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[allow(clippy::struct_excessive_bools)]
pub struct NavigationConfig {
    pub waypoint_marker: String,
    pub landmark_marker: String,
    pub stop_at: NavigationStopAt,
    pub include_folder_notes: bool,
    pub include_attachments: bool,
    pub folders_first: bool,
    pub show_enclosing_note: bool,
    pub link_style: NavigationLinkStyle,
    pub label: NavigationLabel,
    /// Regular expressions matched against vault-relative paths.
    pub exclude: Vec<String>,
    pub indent: NavigationIndent,
    pub indent_width: usize,
    pub on_change: NavigationOnChange,
}

impl Default for NavigationConfig {
    fn default() -> Self {
        Self {
            waypoint_marker: DEFAULT_WAYPOINT_MARKER.to_string(),
            landmark_marker: DEFAULT_LANDMARK_MARKER.to_string(),
            stop_at: NavigationStopAt::default(),
            include_folder_notes: false,
            include_attachments: false,
            folders_first: true,
            show_enclosing_note: false,
            link_style: NavigationLinkStyle::default(),
            label: NavigationLabel::default(),
            exclude: Vec::new(),
            indent: NavigationIndent::default(),
            indent_width: 2,
            on_change: NavigationOnChange::default(),
        }
    }
}

impl NavigationConfig {
    pub fn validate(&self) -> Result<(), String> {
        validate_marker("navigation.waypoint_marker", &self.waypoint_marker)?;
        validate_marker("navigation.landmark_marker", &self.landmark_marker)?;
        if self.waypoint_marker.trim() == self.landmark_marker.trim() {
            return Err(
                "navigation.waypoint_marker and navigation.landmark_marker must differ".to_string(),
            );
        }
        for pattern in &self.exclude {
            Regex::new(pattern).map_err(|error| {
                format!("navigation.exclude pattern `{pattern}` is not a valid regex: {error}")
            })?;
        }
        if !(1..=16).contains(&self.indent_width) {
            return Err("navigation.indent_width must be between 1 and 16".to_string());
        }
        Ok(())
    }

    /// The compiled exclusion patterns; invalid ones are skipped, since
    /// [`Self::validate`] rejects them at load time.
    #[must_use]
    pub fn exclude_patterns(&self) -> Vec<Regex> {
        self.exclude
            .iter()
            .filter(|pattern| !pattern.is_empty())
            .filter_map(|pattern| Regex::new(pattern).ok())
            .collect()
    }
}

/// A trigger must be an Obsidian comment (`%%…%%`) with text inside, as
/// Waypoint requires, and must not be mistaken for a region boundary.
pub fn validate_marker(key: &str, marker: &str) -> Result<(), String> {
    let marker = marker.trim();
    if marker.len() <= 4 || !marker.starts_with("%%") || !marker.ends_with("%%") {
        return Err(format!(
            "{key} must be text surrounded by double percent signs, like `%% Waypoint %%`"
        ));
    }
    if marker.contains('\n') || marker.contains('\r') {
        return Err(format!("{key} must be a single line"));
    }
    let inner = marker.trim_matches('%').trim();
    if inner.is_empty() {
        return Err(format!("{key} must have text between the percent signs"));
    }
    if inner.starts_with("Begin ") || inner.starts_with("End ") {
        return Err(format!(
            "{key} must not start with `Begin` or `End`, which mark generated regions"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_matches_waypoint_defaults_and_validates() {
        let config = NavigationConfig::default();
        assert_eq!(config.waypoint_marker, "%% Waypoint %%");
        assert_eq!(config.landmark_marker, "%% Landmark %%");
        assert!(config.folders_first);
        assert_eq!(config.stop_at, NavigationStopAt::Waypoints);
        assert!(config.validate().is_ok());
    }

    #[test]
    fn invalid_markers_patterns_and_widths_are_rejected() {
        for marker in [
            "Waypoint",
            "%%%%",
            "%% %%",
            "%%Waypoint",
            "%% Begin Waypoint %%",
            "%% End TOC %%",
        ] {
            let config = NavigationConfig {
                waypoint_marker: marker.to_string(),
                ..NavigationConfig::default()
            };
            assert!(config.validate().is_err(), "{marker}");
        }
        let same = NavigationConfig {
            landmark_marker: "%% Waypoint %%".to_string(),
            ..NavigationConfig::default()
        };
        assert!(same.validate().is_err());
        let pattern = NavigationConfig {
            exclude: vec!["(".to_string()],
            ..NavigationConfig::default()
        };
        assert!(pattern.validate().is_err());
        let width = NavigationConfig {
            indent_width: 0,
            ..NavigationConfig::default()
        };
        assert!(width.validate().is_err());
        let custom = NavigationConfig {
            waypoint_marker: "%% TOC %%".to_string(),
            exclude: vec!["_attachments".to_string(), String::new()],
            ..NavigationConfig::default()
        };
        assert!(custom.validate().is_ok());
        assert_eq!(custom.exclude_patterns().len(), 1);
    }
}
