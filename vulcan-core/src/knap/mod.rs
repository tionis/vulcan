//! Knap, the template language that renders structured data into Markdown
//! (roadmap track KNP, semantics in `docs/design/knap.md`).
//!
//! KNP.1 pins the upstream language and its portable rendering fixtures;
//! the renderer itself lands in KNP.2 and the filters in KNP.3. Until then
//! this module holds the pin and, in [`conformance`], the harness that runs
//! upstream's fixtures (see `fixtures/PROVENANCE.md`) with an explicit skip
//! list.

#[cfg(test)]
mod conformance;

/// The upstream repository these semantics are reviewed against.
pub const UPSTREAM_REPOSITORY: &str = "https://github.com/obsidianmd/knap";
/// The reviewed upstream commit: package version 0.6.0 plus the portable
/// fixture commits that followed the tag.
pub const REVIEWED_COMMIT: &str = "0160089887642f27579de868ee75eb43fdf40cc8";
/// The npm package version at [`REVIEWED_COMMIT`].
pub const REVIEWED_VERSION: &str = "0.6.0";
/// The portable fixture format version Vulcan reads.
pub const FIXTURE_FORMAT_VERSION: u64 = 1;
