//! Resolving the links of notes inside SilverBullet scopes, and comparing
//! the answer with Obsidian resolution.
//!
//! Works on strings (paths, link targets, raw text), so the scan's index
//! rows and the document tree can share it.

use super::refs::{
    decode_uri, is_local_url, parse_ref, resolve_markdown_link, RefDetail, SilverBulletRef,
};
use super::resolve::{rank_candidates, resolve_space_path, SpaceIndex};
use super::scope::{SpaceScope, SpaceScopes};
use crate::parser::LinkKind;
use crate::resolver::{LinkResolutionProblem, LinkResolutionResult};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// A document a scope may hold.
#[derive(Debug, Clone, Copy)]
pub struct SpaceDocument<'a> {
    pub id: &'a str,
    pub path: &'a str,
}

/// A link as the index stores it.
#[derive(Debug, Clone, Copy)]
pub struct SpaceLinkInput<'a> {
    pub source_path: &'a str,
    pub link_kind: LinkKind,
    /// The link as written, which tells `[[…]]` from `[…](…)`.
    pub raw_text: &'a str,
    pub target: Option<&'a str>,
    pub heading: Option<&'a str>,
    pub block: Option<&'a str>,
}

/// Where SilverBullet takes a link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpaceTarget {
    /// SilverBullet reads the link as text: its reference does not parse,
    /// or its Markdown destination cannot be decoded.
    Text,
    /// A URL with a scheme, which leaves the space.
    External,
    /// The file the link reaches. `candidates` lists every match, best
    /// first, when there were several (SilverBullet still follows the first
    /// and flags the link).
    Resolved {
        id: String,
        vault_path: String,
        space_path: String,
        candidates: Vec<String>,
    },
    /// Nothing in the scope matches. For a bare `[[$name]]` the space path
    /// is empty and the anchor is what is missing.
    Missing { space_path: String },
}

/// One link of a note inside a SilverBullet scope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpaceLinkResolution {
    /// The vault folder of the scope.
    pub scope_folder: String,
    /// The text SilverBullet parses: the wiki link target, or the decoded
    /// and resolved Markdown destination.
    pub reference_text: String,
    pub reference: Option<SilverBulletRef>,
    pub target: SpaceTarget,
}

impl SpaceLinkResolution {
    /// The resolved document, if any.
    #[must_use]
    pub fn resolved_id(&self) -> Option<&str> {
        match &self.target {
            SpaceTarget::Resolved { id, .. } => Some(id),
            _ => None,
        }
    }

    /// The vault path of the resolved file, if any.
    #[must_use]
    pub fn resolved_vault_path(&self) -> Option<&str> {
        match &self.target {
            SpaceTarget::Resolved { vault_path, .. } => Some(vault_path),
            _ => None,
        }
    }

    /// Whether the link names SilverBullet's own meta pages (`[[^Library/…]]`).
    #[must_use]
    pub fn is_meta(&self) -> bool {
        self.reference
            .as_ref()
            .is_some_and(|reference| reference.meta)
    }
}

#[derive(Debug)]
struct ScopeIndex {
    scope: SpaceScope,
    index: SpaceIndex,
    /// Space path to document id and vault path.
    documents: HashMap<String, (String, String)>,
    /// Anchor name to the space paths declaring it.
    anchors: HashMap<String, Vec<String>>,
}

/// The documents and anchors of every SilverBullet scope of a vault.
#[derive(Debug)]
pub struct SpaceLinks {
    scopes: SpaceScopes,
    indexes: Vec<ScopeIndex>,
}

impl SpaceLinks {
    /// Indexes the documents (notes and attachments) and anchor
    /// declarations (`(vault path, name)`) that lie in `scopes`.
    #[must_use]
    pub fn build<'a>(
        scopes: SpaceScopes,
        documents: impl IntoIterator<Item = SpaceDocument<'a>>,
        anchors: impl IntoIterator<Item = (&'a str, &'a str)>,
    ) -> Self {
        let mut indexes = scopes
            .scopes()
            .iter()
            .map(|scope| ScopeIndex {
                scope: scope.clone(),
                index: SpaceIndex::default(),
                documents: HashMap::new(),
                anchors: HashMap::new(),
            })
            .collect::<Vec<_>>();
        let position = |path: &str| {
            scopes
                .scopes()
                .iter()
                .position(|scope| scope.contains(path))
        };
        for document in documents {
            let Some(at) = position(document.path) else {
                continue;
            };
            let scope = &mut indexes[at];
            let space_path = scope.scope.space_path(document.path);
            scope.index.insert(space_path.clone());
            scope.documents.insert(
                space_path,
                (document.id.to_string(), document.path.to_string()),
            );
        }
        for (path, name) in anchors {
            let Some(at) = position(path) else {
                continue;
            };
            let scope = &mut indexes[at];
            let space_path = scope.scope.space_path(path);
            scope
                .anchors
                .entry(name.to_string())
                .or_default()
                .push(space_path);
        }
        Self { scopes, indexes }
    }

    #[must_use]
    pub fn scopes(&self) -> &SpaceScopes {
        &self.scopes
    }

    /// Resolves a link the way SilverBullet does, or `None` when its note
    /// lies outside every scope, or the link is external or a canvas
    /// reference, which keep their ordinary resolution.
    #[must_use]
    pub fn resolve(&self, link: &SpaceLinkInput<'_>) -> Option<SpaceLinkResolution> {
        if matches!(link.link_kind, LinkKind::External | LinkKind::CanvasFileRef) {
            return None;
        }
        let at = self
            .scopes
            .scopes()
            .iter()
            .position(|scope| scope.contains(link.source_path))?;
        let scope = &self.indexes[at];
        let from = scope.scope.space_path(link.source_path);
        let written = written_target(link);
        let resolution = |reference_text: String, reference, target| SpaceLinkResolution {
            scope_folder: scope.scope.folder.clone(),
            reference_text,
            reference,
            target,
        };
        if !is_wiki_syntax(link.raw_text) {
            if !is_local_url(&written) {
                return Some(resolution(written, None, SpaceTarget::External));
            }
            let Some(decoded) = decode_uri(&written) else {
                return Some(resolution(written, None, SpaceTarget::Text));
            };
            let text = resolve_markdown_link(&from, &decoded);
            let Some(reference) = parse_ref(&text) else {
                return Some(resolution(text, None, SpaceTarget::Text));
            };
            // Markdown links are followed as written, without a name lookup.
            let target = if reference.path.is_empty() {
                scope.found(&from, &[])
            } else if scope.index.contains(&reference.path) {
                scope.found(&reference.path, &[])
            } else {
                SpaceTarget::Missing {
                    space_path: reference.path.clone(),
                }
            };
            return Some(resolution(text, Some(reference), target));
        }
        let Some(reference) = parse_ref(&written) else {
            return Some(resolution(written, None, SpaceTarget::Text));
        };
        let target = match (&reference.path, &reference.detail) {
            (path, Some(RefDetail::Anchor(name))) if path.is_empty() => {
                scope.anchor_target(name, &from)
            }
            (path, _) if path.is_empty() => scope.found(&from, &[]),
            (path, _) => {
                let found = resolve_space_path(path, &from, &scope.index);
                if found.exists {
                    scope.found(&found.path, &found.candidates)
                } else {
                    SpaceTarget::Missing {
                        space_path: found.path,
                    }
                }
            }
        };
        Some(resolution(written, Some(reference), target))
    }
}

impl SpaceLinks {
    /// [`Self::resolve`] for a parsed link written in `source_path`.
    #[must_use]
    pub fn resolve_raw(
        &self,
        source_path: &str,
        link: &crate::parser::RawLink,
    ) -> Option<SpaceLinkResolution> {
        self.resolve(&SpaceLinkInput {
            source_path,
            link_kind: link.link_kind,
            raw_text: &link.raw_text,
            target: link.target_path_candidate.as_deref(),
            heading: link.target_heading.as_deref(),
            block: link.target_block.as_deref(),
        })
    }

    /// A SilverBullet resolution as the ordinary resolver reports one, so
    /// callers that handle [`LinkResolutionResult`] need no second path.
    /// Links SilverBullet reads as text, external URLs, and caret
    /// `^Library/…` links that find no page have neither a target nor a
    /// problem. An ambiguous link keeps the target SilverBullet follows and
    /// lists every candidate id in the problem.
    #[must_use]
    pub fn link_resolution(&self, resolution: &SpaceLinkResolution) -> LinkResolutionResult {
        let none = LinkResolutionResult {
            resolved_target_id: None,
            problem: None,
        };
        match &resolution.target {
            SpaceTarget::Text | SpaceTarget::External => none,
            SpaceTarget::Missing { .. } if resolution.is_meta() => none,
            SpaceTarget::Missing { .. } => LinkResolutionResult {
                resolved_target_id: None,
                problem: Some(LinkResolutionProblem::Unresolved),
            },
            SpaceTarget::Resolved { id, candidates, .. } => {
                let problem = (candidates.len() > 1).then(|| {
                    LinkResolutionProblem::Ambiguous(
                        candidates
                            .iter()
                            .filter_map(|vault_path| self.document_id(vault_path))
                            .map(ToString::to_string)
                            .collect(),
                    )
                });
                LinkResolutionResult {
                    resolved_target_id: Some(id.clone()),
                    problem,
                }
            }
        }
    }

    /// The id of the document at a vault path inside a scope.
    #[must_use]
    pub fn document_id(&self, vault_path: &str) -> Option<&str> {
        let at = self
            .scopes
            .scopes()
            .iter()
            .position(|scope| scope.contains(vault_path))?;
        let scope = &self.indexes[at];
        scope
            .documents
            .get(&scope.scope.space_path(vault_path))
            .map(|(id, _)| id.as_str())
    }

    /// Where following a link that finds nothing creates the page: the
    /// vault path of its space path, or `None` for other resolutions and
    /// for a bare `[[$name]]`, which names no page.
    #[must_use]
    pub fn missing_vault_path(&self, resolution: &SpaceLinkResolution) -> Option<String> {
        let SpaceTarget::Missing { space_path } = &resolution.target else {
            return None;
        };
        if space_path.is_empty() {
            return None;
        }
        self.scopes
            .scopes()
            .iter()
            .find(|scope| scope.folder == resolution.scope_folder)?
            .vault_path(space_path)
    }

    /// The scope index holding a vault path.
    fn scope_index(&self, vault_path: &str) -> Option<&ScopeIndex> {
        let at = self
            .scopes
            .scopes()
            .iter()
            .position(|scope| scope.contains(vault_path))?;
        Some(&self.indexes[at])
    }

    /// The space path of a vault path, when a scope holds it.
    #[must_use]
    pub fn space_path(&self, vault_path: &str) -> Option<String> {
        self.scope_index(vault_path)
            .map(|scope| scope.scope.space_path(vault_path))
    }

    /// The files (vault paths) in the same space as `source_path`, as
    /// `(vault path, space path)`, ordered by space path.
    #[must_use]
    pub fn files_beside(&self, source_path: &str) -> Vec<(String, String)> {
        let Some(scope) = self.scope_index(source_path) else {
            return Vec::new();
        };
        let mut files = scope
            .documents
            .iter()
            .map(|(space_path, (_, vault_path))| (vault_path.clone(), space_path.clone()))
            .collect::<Vec<_>>();
        files.sort_by(|left, right| left.1.cmp(&right.1));
        files
    }

    /// The wiki link target (`[[…]]` text without detail or alias) that
    /// takes a page at `source_path` to `target_path` in SilverBullet: the
    /// space path without `.md`, which an exact match always reaches, or,
    /// with `short`, the bare page name when SilverBullet resolves that to
    /// the same file without ambiguity. `None` when the two lie in
    /// different spaces, or outside every space.
    #[must_use]
    pub fn wiki_target(&self, source_path: &str, target_path: &str, short: bool) -> Option<String> {
        let scope = self.scope_index(source_path)?;
        if self.scope_index(target_path)?.scope.folder != scope.scope.folder {
            return None;
        }
        let from = scope.scope.space_path(source_path);
        let to = scope.scope.space_path(target_path);
        let encode = |path: &str| {
            SilverBulletRef {
                path: path.to_string(),
                meta: false,
                detail: None,
            }
            .encode_link_text()
        };
        if short {
            if let Some((_, name)) = to.rsplit_once('/') {
                let name_ref = parse_ref(&encode(name));
                if let Some(name_ref) = name_ref {
                    let found = resolve_space_path(&name_ref.path, &from, &scope.index);
                    if found.exists && !found.ambiguous && found.path == to {
                        return Some(encode(name));
                    }
                }
            }
        }
        Some(encode(&to))
    }

    /// The relative Markdown link destination that takes a page at
    /// `source_path` to `target_path` in SilverBullet, with the characters
    /// that would end or break a destination percent-encoded. `None` as for
    /// [`Self::wiki_target`].
    #[must_use]
    pub fn markdown_target(&self, source_path: &str, target_path: &str) -> Option<String> {
        self.wiki_target(source_path, target_path, false)?;
        let scope = self.scope_index(source_path)?;
        let from = scope.scope.space_path(source_path);
        let to = scope.scope.space_path(target_path);
        let from_dir = from.rsplit_once('/').map_or("", |(dir, _)| dir);
        let from_parts = from_dir
            .split('/')
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>();
        let to_parts = to.split('/').collect::<Vec<_>>();
        let shared = from_parts
            .iter()
            .zip(&to_parts)
            .take_while(|(left, right)| left == right)
            .count()
            .min(to_parts.len() - 1);
        let mut parts = vec![".."; from_parts.len() - shared];
        parts.extend(&to_parts[shared..]);
        Some(encode_destination(&parts.join("/")))
    }

    /// The link text that takes `link`, written in the page at
    /// `source_path`, to `target_path` after a move, keeping its detail
    /// (`#header`, `$name`, `@position`), caret, alias, and syntax: a wiki
    /// link gets [`Self::wiki_target`] (the bare name when the original
    /// had no folder and the name stays unambiguous), a Markdown link
    /// [`Self::markdown_target`]. A link that already reaches
    /// `target_path` (by these links' state, that is, after the move), a
    /// link SilverBullet reads as text, and a reference to the page itself
    /// or to a space-wide `$name` come back unchanged. `None` when the page
    /// lies outside every space or the target outside its space, where the
    /// caller's ordinary rewrite applies.
    #[must_use]
    pub fn rewrite_link(
        &self,
        link: &crate::parser::RawLink,
        source_path: &str,
        target_path: &str,
    ) -> Option<String> {
        let resolution = self.resolve_raw(source_path, link)?;
        let unchanged = Some(link.raw_text.clone());
        let Some(reference) = resolution.reference.as_ref() else {
            return unchanged;
        };
        if reference.path.is_empty() || resolution.resolved_vault_path() == Some(target_path) {
            return unchanged;
        }
        // The detail is kept as written (`@L3C1` stays, though SilverBullet
        // would write `@L3`), so a move there and back restores the text.
        let written_detail = written_detail(&resolution.reference_text);
        if is_wiki_syntax(&link.raw_text) {
            let short = !reference.path.contains('/');
            let mut rewritten = parse_ref(&self.wiki_target(source_path, target_path, short)?)?;
            rewritten.meta = reference.meta;
            rewritten.detail = None;
            let prefix = if link.raw_text.starts_with('!') {
                "![["
            } else {
                "[["
            };
            let inner = link
                .raw_text
                .strip_prefix(prefix)?
                .strip_suffix("]]")
                .unwrap_or_default();
            let alias = inner.find('|').map_or("", |at| &inner[at..]);
            return Some(format!(
                "{prefix}{}{written_detail}{alias}]]",
                rewritten.encode_link_text()
            ));
        }
        let mut destination = self.markdown_target(source_path, target_path)?;
        destination.push_str(&encode_destination(written_detail));
        let raw = &link.raw_text;
        let open = raw.rfind("](")? + 2;
        let rest = raw.get(open..raw.len().checked_sub(1)?)?;
        let written_end = if rest.starts_with('<') {
            rest.find('>').map_or(rest.len(), |at| at + 1)
        } else {
            rest.find(char::is_whitespace).unwrap_or(rest.len())
        };
        Some(format!(
            "{}{destination}{})",
            &raw[..open],
            &rest[written_end..]
        ))
    }

    /// Whether the vault path lies in a SilverBullet scope.
    #[must_use]
    pub fn covers(&self, vault_path: &str) -> bool {
        self.scopes.scope_of(vault_path).is_some()
    }
}

impl ScopeIndex {
    fn found(&self, space_path: &str, candidates: &[String]) -> SpaceTarget {
        match self.documents.get(space_path) {
            Some((id, vault_path)) => SpaceTarget::Resolved {
                id: id.clone(),
                vault_path: vault_path.clone(),
                space_path: space_path.to_string(),
                candidates: candidates
                    .iter()
                    .filter_map(|candidate| self.documents.get(candidate))
                    .map(|(_, vault_path)| vault_path.clone())
                    .collect(),
            },
            None => SpaceTarget::Missing {
                space_path: space_path.to_string(),
            },
        }
    }

    /// A bare `[[$name]]`: the page declaring the anchor. Anchors should be
    /// unique; duplicates are ranked like same-name pages.
    fn anchor_target(&self, name: &str, from: &str) -> SpaceTarget {
        let Some(paths) = self.anchors.get(name) else {
            return SpaceTarget::Missing {
                space_path: String::new(),
            };
        };
        let mut unique = paths.iter().map(String::as_str).collect::<Vec<_>>();
        unique.sort_unstable();
        unique.dedup();
        let ranked = rank_candidates(&unique, from);
        let candidates = if ranked.len() > 1 {
            ranked.clone()
        } else {
            Vec::new()
        };
        self.found(&ranked[0], &candidates)
    }
}

/// The detail of a reference as written: from the first `@`, `#`, or `$`
/// after its path (and caret), or empty.
fn written_detail(reference_text: &str) -> &str {
    let path = reference_text.strip_prefix('^').unwrap_or(reference_text);
    path.find(['@', '#', '$']).map_or("", |at| &path[at..])
}

/// A Markdown link destination with the characters that would end or
/// break it percent-encoded; SilverBullet's `decodeURI` restores them.
fn encode_destination(text: &str) -> String {
    let mut encoded = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            ' ' => encoded.push_str("%20"),
            '(' => encoded.push_str("%28"),
            ')' => encoded.push_str("%29"),
            '%' => encoded.push_str("%25"),
            '<' => encoded.push_str("%3C"),
            '>' => encoded.push_str("%3E"),
            other => encoded.push(other),
        }
    }
    encoded
}

/// Whether a link is written `[[…]]` or `![[…]]` rather than `[…](…)`.
#[must_use]
pub fn is_wiki_syntax(raw_text: &str) -> bool {
    raw_text.starts_with("[[") || raw_text.starts_with("![[")
}

/// The target as written, rebuilt from the parser's split at the first
/// `#`: `Page#^block` is a header reference to SilverBullet.
fn written_target(link: &SpaceLinkInput<'_>) -> String {
    let mut text = link.target.unwrap_or_default().to_string();
    if let Some(heading) = link.heading {
        text.push('#');
        text.push_str(heading);
    } else if let Some(block) = link.block {
        text.push_str("#^");
        text.push_str(block);
    }
    text
}

/// How SilverBullet and Obsidian resolution disagree about one link.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DisagreementKind {
    /// Both resolve, to different files.
    DifferentTarget,
    /// Only SilverBullet resolves it (Obsidian finds nothing, or several
    /// notes it will not choose between).
    #[serde(rename = "silverbullet-only")]
    SilverBulletOnly,
    /// Only Obsidian resolves it, for example to a note outside the space.
    ObsidianOnly,
    /// SilverBullet reads the link as text.
    #[serde(rename = "silverbullet-text")]
    SilverBulletText,
    /// Both reach the same file, but SilverBullet chose it among several
    /// matches and flags the link as ambiguous.
    #[serde(rename = "silverbullet-ambiguous")]
    SilverBulletAmbiguous,
}

impl DisagreementKind {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::DifferentTarget => "different-target",
            Self::SilverBulletOnly => "silverbullet-only",
            Self::ObsidianOnly => "obsidian-only",
            Self::SilverBulletText => "silverbullet-text",
            Self::SilverBulletAmbiguous => "silverbullet-ambiguous",
        }
    }

    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        [
            Self::DifferentTarget,
            Self::SilverBulletOnly,
            Self::ObsidianOnly,
            Self::SilverBulletText,
            Self::SilverBulletAmbiguous,
        ]
        .into_iter()
        .find(|kind| kind.as_str() == value)
    }
}

/// A link SilverBullet and Obsidian resolve differently, for route
/// transforms to rewrite only the links that need it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkDisagreement {
    pub kind: DisagreementKind,
    /// The vault path SilverBullet reaches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub silverbullet: Option<String>,
    /// The vault path Obsidian reaches.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub obsidian: Option<String>,
    /// SilverBullet's matches when it chose among several.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub candidates: Vec<String>,
    /// SilverBullet matched the file without the written letter case.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub case_mismatch: bool,
}

impl LinkDisagreement {
    /// A one-line explanation.
    #[must_use]
    pub fn message(&self, raw_text: &str) -> String {
        let silverbullet = self.silverbullet.as_deref().unwrap_or("nothing");
        let obsidian = self.obsidian.as_deref().unwrap_or("nothing");
        match self.kind {
            DisagreementKind::DifferentTarget => format!(
                "`{raw_text}` reaches {silverbullet} in SilverBullet but {obsidian} in Obsidian"
            ),
            DisagreementKind::SilverBulletOnly => format!(
                "`{raw_text}` reaches {silverbullet} in SilverBullet but nothing unique in Obsidian"
            ),
            DisagreementKind::ObsidianOnly => format!(
                "`{raw_text}` reaches {obsidian} in Obsidian but nothing in the SilverBullet space"
            ),
            DisagreementKind::SilverBulletText => {
                format!("SilverBullet reads `{raw_text}` as text, not as a link")
            }
            DisagreementKind::SilverBulletAmbiguous => format!(
                "`{raw_text}` matches {} pages in SilverBullet, which picks {silverbullet}",
                self.candidates.len()
            ),
        }
    }
}

/// Compares SilverBullet's answer with Obsidian's (`obsidian` is the
/// vault path Obsidian resolution reached, if it reached one). `None` when
/// they agree. External links never disagree.
#[must_use]
pub fn compare_with_obsidian(
    resolution: &SpaceLinkResolution,
    obsidian: Option<&str>,
) -> Option<LinkDisagreement> {
    let disagreement = |kind, silverbullet: Option<&str>, candidates, case_mismatch| {
        Some(LinkDisagreement {
            kind,
            silverbullet: silverbullet.map(str::to_string),
            obsidian: obsidian.map(str::to_string),
            candidates,
            case_mismatch,
        })
    };
    match &resolution.target {
        SpaceTarget::External => None,
        SpaceTarget::Text => {
            disagreement(DisagreementKind::SilverBulletText, None, Vec::new(), false)
        }
        SpaceTarget::Missing { .. } => obsidian
            .and_then(|_| disagreement(DisagreementKind::ObsidianOnly, None, Vec::new(), false)),
        SpaceTarget::Resolved {
            vault_path,
            space_path,
            candidates,
            ..
        } => {
            let case_mismatch = resolution.reference.as_ref().is_some_and(|reference| {
                !reference.path.is_empty()
                    && !format!("/{space_path}").ends_with(&format!("/{}", reference.path))
            });
            match obsidian {
                Some(obsidian) if obsidian == vault_path => {
                    if candidates.len() > 1 {
                        disagreement(
                            DisagreementKind::SilverBulletAmbiguous,
                            Some(vault_path),
                            candidates.clone(),
                            case_mismatch,
                        )
                    } else {
                        None
                    }
                }
                Some(_) => disagreement(
                    DisagreementKind::DifferentTarget,
                    Some(vault_path),
                    candidates.clone(),
                    case_mismatch,
                ),
                None => disagreement(
                    DisagreementKind::SilverBulletOnly,
                    Some(vault_path),
                    candidates.clone(),
                    case_mismatch,
                ),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn links(scopes: Vec<SpaceScope>, files: &[&str], anchors: &[(&str, &str)]) -> SpaceLinks {
        SpaceLinks::build(
            SpaceScopes::new(scopes),
            files.iter().map(|path| SpaceDocument { id: path, path }),
            anchors.iter().copied(),
        )
    }

    fn whole() -> SpaceScope {
        SpaceScope {
            folder: String::new(),
            space_folder: String::new(),
            route: None,
        }
    }

    fn wiki<'a>(source: &'a str, raw: &'a str, target: Option<&'a str>) -> SpaceLinkInput<'a> {
        SpaceLinkInput {
            source_path: source,
            link_kind: LinkKind::Wikilink,
            raw_text: raw,
            target,
            heading: None,
            block: None,
        }
    }

    fn resolved_path(resolution: &SpaceLinkResolution) -> Option<&str> {
        match &resolution.target {
            SpaceTarget::Resolved { vault_path, .. } => Some(vault_path),
            _ => None,
        }
    }

    #[test]
    fn reports_space_resolutions_as_ordinary_results() {
        let space = links(
            vec![SpaceScope {
                folder: "Space".into(),
                space_folder: String::new(),
                route: None,
            }],
            &["Space/Notes.md", "Space/a/Notes.md", "Space/Page.md"],
            &[],
        );
        let result = |raw: &str, target: Option<&str>| {
            let resolution = space
                .resolve(&wiki("Space/Page.md", raw, target))
                .expect("in scope");
            (space.link_resolution(&resolution), resolution)
        };
        let (exact, _) = result("[[Notes]]", Some("Notes"));
        assert_eq!(exact.resolved_target_id.as_deref(), Some("Space/Notes.md"));
        assert_eq!(exact.problem, None);
        let (ambiguous, _) = result("[[notes]]", Some("notes"));
        assert_eq!(
            ambiguous.resolved_target_id.as_deref(),
            Some("Space/Notes.md")
        );
        assert_eq!(
            ambiguous.problem,
            Some(LinkResolutionProblem::Ambiguous(vec![
                "Space/Notes.md".into(),
                "Space/a/Notes.md".into()
            ]))
        );
        let (missing, resolution) = result("[[New]]", Some("New"));
        assert_eq!(missing.problem, Some(LinkResolutionProblem::Unresolved));
        assert_eq!(
            space.missing_vault_path(&resolution).as_deref(),
            Some("Space/New.md")
        );
        let (caret, _) = result("[[^Library/Std]]", Some("^Library/Std"));
        assert_eq!(caret.problem, None);
        let (anchor, resolution) = result("[[$gone]]", Some("$gone"));
        assert_eq!(anchor.problem, Some(LinkResolutionProblem::Unresolved));
        assert_eq!(space.missing_vault_path(&resolution), None);
        assert_eq!(
            space.document_id("Space/a/Notes.md"),
            Some("Space/a/Notes.md")
        );
        assert!(space.covers("Space/x.md") && !space.covers("Other.md"));
        assert!(space
            .resolve(&wiki("Other.md", "[[Notes]]", Some("Notes")))
            .is_none());
    }

    #[test]
    fn resolves_wiki_links_with_silverbullet_rules() {
        let space = links(
            vec![whole()],
            &["Notes.md", "docs/api/Notes.md", "docs/api/Auth.md"],
            &[],
        );
        // The exact root path wins even from a nearer folder.
        let resolution = space
            .resolve(&wiki("docs/api/Auth.md", "[[Notes]]", Some("Notes")))
            .expect("in scope");
        assert_eq!(resolved_path(&resolution), Some("Notes.md"));
        // A case-variant name has no exact match, so proximity ranks.
        let resolution = space
            .resolve(&wiki("docs/api/Auth.md", "[[notes]]", Some("notes")))
            .expect("in scope");
        assert_eq!(resolved_path(&resolution), Some("docs/api/Notes.md"));
        assert!(matches!(
            &resolution.target,
            SpaceTarget::Resolved { candidates, .. } if candidates.len() == 2
        ));
        // Position and line suffixes keep the page.
        for (raw, target) in [("[[Auth@12]]", "Auth@12"), ("[[Auth@L2C3]]", "Auth@L2C3")] {
            let resolution = space
                .resolve(&wiki("Notes.md", raw, Some(target)))
                .expect("in scope");
            assert_eq!(resolved_path(&resolution), Some("docs/api/Auth.md"));
        }
        let resolution = space
            .resolve(&wiki("Notes.md", "[[Gone]]", Some("Gone")))
            .expect("in scope");
        assert_eq!(
            resolution.target,
            SpaceTarget::Missing {
                space_path: "Gone.md".to_string()
            }
        );
        let resolution = space
            .resolve(&wiki("Notes.md", "[[a|b]]", Some("foo@bar")))
            .expect("in scope");
        assert_eq!(resolution.target, SpaceTarget::Text);
    }

    #[test]
    fn resolves_anchors_and_current_page_refs() {
        let space = links(
            vec![whole()],
            &["A.md", "B.md"],
            &[("B.md", "pete"), ("A.md", "dup"), ("B.md", "dup")],
        );
        let resolution = space
            .resolve(&wiki("A.md", "[[$pete]]", Some("$pete")))
            .expect("in scope");
        assert_eq!(resolved_path(&resolution), Some("B.md"));
        let resolution = space
            .resolve(&wiki("A.md", "[[$nobody]]", Some("$nobody")))
            .expect("in scope");
        assert_eq!(
            resolution.target,
            SpaceTarget::Missing {
                space_path: String::new()
            }
        );
        let resolution = space
            .resolve(&wiki("A.md", "[[$dup]]", Some("$dup")))
            .expect("in scope");
        assert!(matches!(
            &resolution.target,
            SpaceTarget::Resolved { candidates, .. } if candidates.len() == 2
        ));
        let mut header = wiki("B.md", "[[#Top]]", None);
        header.heading = Some("Top");
        let resolution = space.resolve(&header).expect("in scope");
        assert_eq!(resolved_path(&resolution), Some("B.md"));
        assert_eq!(
            resolution.reference.and_then(|reference| reference.detail),
            Some(RefDetail::Header("Top".to_string()))
        );
        let mut block = wiki("A.md", "[[B#^x]]", Some("B"));
        block.block = Some("x");
        let resolution = space.resolve(&block).expect("in scope");
        assert_eq!(resolution.reference_text, "B#^x");
    }

    #[test]
    fn markdown_links_are_relative_and_exact() {
        let space = links(
            vec![whole()],
            &["a/b.md", "a/c.md", "c.md", "img/x.png"],
            &[],
        );
        let markdown = |raw: &'static str, target: &'static str| SpaceLinkInput {
            source_path: "a/b.md",
            link_kind: LinkKind::Markdown,
            raw_text: raw,
            target: Some(target),
            heading: None,
            block: None,
        };
        let resolution = space.resolve(&markdown("[c](c)", "c")).expect("in scope");
        assert_eq!(resolved_path(&resolution), Some("a/c.md"));
        let resolution = space
            .resolve(&markdown("[c](/c.md)", "/c.md"))
            .expect("in scope");
        assert_eq!(resolved_path(&resolution), Some("c.md"));
        let resolution = space
            .resolve(&markdown("[x](../img/x.png)", "../img/x.png"))
            .expect("in scope");
        assert_eq!(resolved_path(&resolution), Some("img/x.png"));
        // No name lookup: `x.png` is not in `a/`.
        let resolution = space
            .resolve(&markdown("[x](x.png)", "x.png"))
            .expect("in scope");
        assert!(matches!(resolution.target, SpaceTarget::Missing { .. }));
        let resolution = space
            .resolve(&markdown("[s](https://x.org)", "https://x.org"))
            .expect("in scope");
        assert_eq!(resolution.target, SpaceTarget::External);
        let resolution = space
            .resolve(&markdown("[s](100%)", "100%"))
            .expect("in scope");
        assert_eq!(resolution.target, SpaceTarget::Text);
        let resolution = space
            .resolve(&markdown("[s](c%20d)", "c%20d"))
            .expect("in scope");
        assert_eq!(resolution.reference_text, "a/c d");
    }

    #[test]
    fn route_scopes_resolve_in_space_paths() {
        let garden = SpaceScope {
            folder: "Imported/Garden".to_string(),
            space_folder: "Garden".to_string(),
            route: Some("garden".to_string()),
        };
        let space = links(
            vec![garden],
            &[
                "Imported/Garden/Harbor.md",
                "Imported/Garden/Sub/Ship.md",
                "Notes/Harbor.md",
            ],
            &[],
        );
        let resolution = space
            .resolve(&wiki(
                "Imported/Garden/Sub/Ship.md",
                "[[Garden/Harbor]]",
                Some("Garden/Harbor"),
            ))
            .expect("in scope");
        assert_eq!(
            resolved_path(&resolution),
            Some("Imported/Garden/Harbor.md")
        );
        assert!(space
            .resolve(&wiki("Notes/Harbor.md", "[[Harbor]]", Some("Harbor")))
            .is_none());
    }

    #[test]
    fn disagreement_kinds_serialize_as_their_codes() {
        for kind in [
            DisagreementKind::DifferentTarget,
            DisagreementKind::SilverBulletOnly,
            DisagreementKind::ObsidianOnly,
            DisagreementKind::SilverBulletText,
            DisagreementKind::SilverBulletAmbiguous,
        ] {
            let json = serde_json::to_value(kind).expect("serializes");
            assert_eq!(json, kind.as_str());
            assert_eq!(DisagreementKind::parse(kind.as_str()), Some(kind));
            assert_eq!(
                serde_json::from_value::<DisagreementKind>(json).expect("deserializes"),
                kind
            );
        }
    }

    #[test]
    fn classifies_disagreements() {
        let space = links(
            vec![whole()],
            &[
                "Notes.md",
                "docs/Notes.md",
                "docs/Page.md",
                "a/Dup.md",
                "b/Dup.md",
            ],
            &[],
        );
        let resolve =
            |source, raw, target| space.resolve(&wiki(source, raw, Some(target))).unwrap();
        let root = resolve("docs/Page.md", "[[Notes]]", "Notes");
        assert_eq!(compare_with_obsidian(&root, Some("Notes.md")), None);
        let different = compare_with_obsidian(&root, Some("docs/Notes.md")).expect("differs");
        assert_eq!(different.kind, DisagreementKind::DifferentTarget);
        assert_eq!(
            different.message("[[Notes]]"),
            "`[[Notes]]` reaches Notes.md in SilverBullet but docs/Notes.md in Obsidian"
        );
        let ambiguous = resolve("Notes.md", "[[Dup]]", "Dup");
        assert_eq!(
            compare_with_obsidian(&ambiguous, None).map(|found| found.kind),
            Some(DisagreementKind::SilverBulletOnly)
        );
        assert_eq!(
            compare_with_obsidian(&ambiguous, Some("a/Dup.md")).map(|found| found.kind),
            Some(DisagreementKind::SilverBulletAmbiguous)
        );
        let missing = resolve("Notes.md", "[[Elsewhere]]", "Elsewhere");
        assert_eq!(compare_with_obsidian(&missing, None), None);
        assert_eq!(
            compare_with_obsidian(&missing, Some("Outside/Elsewhere.md")).map(|found| found.kind),
            Some(DisagreementKind::ObsidianOnly)
        );
        let case = resolve("Notes.md", "[[page]]", "page");
        let found = compare_with_obsidian(&case, None).expect("differs");
        assert!(found.case_mismatch);
        let text = resolve("Notes.md", "[[x@y]]", "x@y");
        assert_eq!(
            compare_with_obsidian(&text, None).map(|found| found.kind),
            Some(DisagreementKind::SilverBulletText)
        );
    }
}
