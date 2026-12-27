//! Web archival: which external URLs a note links to, which archive
//! snapshots already annotate them, and the Markdown that records a new
//! snapshot (OBS.7).
//!
//! This module only reads and rewrites Markdown; looking snapshots up and
//! submitting captures is the caller's (`vulcan-app` over its archive
//! providers). Scanning is deterministic: candidates come in source order
//! with the byte spans an annotation is inserted after or a destination
//! replaced in, so everything else in a note stays as written.
//!
//! The persisted forms match what the Wayback Archiver plugin writes: an
//! annotation link right after the original (` [(Archived on 2026-01-02)](https://web.archive.org/web/…)`,
//! or an `<a>` element after an HTML link), the destination swapped for the
//! snapshot in replace mode, and `archive_<key>` frontmatter properties for
//! URLs held in properties.

mod config;
mod scan;
mod snapshot;

pub use config::{
    ArchiveMode, ArchiveProfile, ArchiveProviderId, ArchiveProvidersConfig, ArchiveRecord,
    ArchiveSubstitution, ArchiveTodayProviderConfig, WaybackProviderConfig, WebArchiveConfig,
    DEFAULT_ARCHIVE_PROFILE,
};
pub use scan::{
    annotation_text, apply_archive_edits, find_archive_candidates, frontmatter_snapshots,
    markdown_destination, ArchiveCandidate, ArchiveLinkKind, ArchiveScan, ArchiveSkip,
    ArchiveSkipReason, ExistingAnnotation,
};
pub use snapshot::{
    is_archive_url, normalize_url_for_comparison, parse_snapshot_url, snapshot_is_fresh,
    snapshot_matches, ArchiveSnapshot, WAYBACK_PUBLIC_BASE,
};
