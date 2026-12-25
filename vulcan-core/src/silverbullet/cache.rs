//! SilverBullet resolution over the cache: the indexed documents and the
//! `$anchor` declarations the scan stored in `silverbullet_targets`.
//!
//! Callers that hold unsaved text (note checks, editor buffers) replace the
//! anchors of those notes with [`replace_anchors`] before building
//! [`SpaceLinks`].

use super::links::{SpaceDocument, SpaceLinks};
use super::scope::SpaceScopes;
use crate::resolver::ResolverDocument;
use rusqlite::Connection;

/// The anchors notes in space folders declare, as `(vault path, name)`.
/// Empty for a cache from before schema v46's tables existed.
pub fn load_space_anchors(connection: &Connection) -> rusqlite::Result<Vec<(String, String)>> {
    let mut statement = connection.prepare(
        "SELECT d.path, t.name FROM silverbullet_targets t
         JOIN documents d ON d.id = t.document_id
         WHERE t.kind = 'anchor'
         ORDER BY d.path, t.byte_offset",
    )?;
    let anchors = statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect();
    anchors
}

/// Replaces the anchors stored for `vault_path` with those its current
/// `source` declares.
pub fn replace_anchors(anchors: &mut Vec<(String, String)>, vault_path: &str, source: &str) {
    anchors.retain(|(path, _)| path != vault_path);
    anchors.extend(
        super::page_targets(source)
            .anchors
            .into_iter()
            .map(|anchor| (vault_path.to_string(), anchor.name)),
    );
}

/// [`SpaceLinks`] over `documents` and `anchors`, or `None` when the vault
/// declares no SilverBullet scope, so other vaults pay nothing.
#[must_use]
pub fn space_links(
    scopes: SpaceScopes,
    documents: &[ResolverDocument],
    anchors: &[(String, String)],
) -> Option<SpaceLinks> {
    if scopes.is_empty() {
        return None;
    }
    Some(SpaceLinks::build(
        scopes,
        documents.iter().map(|document| SpaceDocument {
            id: &document.id,
            path: &document.path,
        }),
        anchors
            .iter()
            .map(|(path, name)| (path.as_str(), name.as_str())),
    ))
}

/// [`space_links`] with the anchors stored in the cache.
pub fn space_links_from_cache(
    connection: &Connection,
    config: &crate::VaultConfig,
    documents: &[ResolverDocument],
) -> rusqlite::Result<Option<SpaceLinks>> {
    let scopes = SpaceScopes::from_config(config);
    if scopes.is_empty() {
        return Ok(None);
    }
    let anchors = load_space_anchors(connection)?;
    Ok(space_links(scopes, documents, &anchors))
}
