//! SilverBullet 3.0 link semantics, for vault folders read as SilverBullet
//! spaces (`[silverbullet]` in the vault config, design document §SB.2).
//!
//! Pure functions over strings and space paths, so the scan's index rows,
//! the document tree and emitter, doctor, and connectors all resolve links
//! the same way:
//!
//! - [`refs`]: the reference grammar of `[[…]]` targets (`Page`,
//!   `Page#Header`, `Page@123`, `Page@L4C2`, `Page$anchor`, `$anchor`, and
//!   caret `^Library/…` links) and of relative Markdown links;
//! - [`resolve`]: link resolution (an exact path from the space root, then
//!   a case-insensitive path-suffix lookup ranked by proximity);
//! - [`anchors`]: the `$anchor` names, ATX headers, and positions a page
//!   offers references;
//! - [`scope`]: which vault folders are spaces, and how vault paths map
//!   onto space paths;
//! - [`links`]: resolving the links of notes in those folders, and how the
//!   answer differs from Obsidian resolution;
//! - [`constructs`]: the directives, baked sections, mentions, attributes,
//!   task states, admonitions, and fenced blocks a page holds, read inertly;
//! - [`compat`]: the `vulcan doctor --compat silverbullet` report;
//! - [`cache`]: building [`SpaceLinks`] over the cache's documents and
//!   anchors, for the surfaces that resolve links outside the scan.
//!
//! Each is a port of upstream TypeScript, reviewed against SilverBullet
//! [`REVIEWED_VERSION`] at [`REVIEWED_COMMIT`] (MIT); the upstream source
//! files are named in each module. Upstream's own resolution fixture runs
//! against [`resolve`] (see `fixtures/PROVENANCE.md`), and the conformance
//! job (`scripts/silverbullet-conformance.sh`) pins the same release.

pub mod anchors;
pub mod cache;
pub mod compat;
pub mod constructs;
pub mod links;
pub mod refs;
pub mod resolve;
pub mod scope;

pub use anchors::{
    detail_offset, is_valid_anchor_name, page_targets, position_in_page, AnchorDefinition,
    AnchorHost, HeaderTarget, PageTargets,
};
pub use cache::{load_space_anchors, replace_anchors, space_links, space_links_from_cache};
pub use constructs::{page_constructs, PageConstructs};
pub use links::{
    compare_with_obsidian, is_wiki_syntax, DisagreementKind, LinkDisagreement, SpaceDocument,
    SpaceLinkInput, SpaceLinkResolution, SpaceLinks, SpaceTarget,
};
pub use refs::{
    decode_uri, encode_ref, is_local_url, normalize_path, parse_ref, resolve_markdown_link,
    RefDetail, SilverBulletRef,
};
pub use resolve::{rank_candidates, resolve_space_path, SpaceIndex, SpaceResolution};
pub use scope::{SpaceScope, SpaceScopes};

/// The SilverBullet release these semantics were checked against.
pub const REVIEWED_VERSION: &str = "3.0.1";
/// The upstream commit of [`REVIEWED_VERSION`].
pub const REVIEWED_COMMIT: &str = "1a4e3ad61b2ae696cdb33790a7282b5a30a5e63d";
