//! Link diagnostics: why a link does not reach what it names.
//!
//! One classification for `vulcan doctor`, `note ... --check`, and the
//! editor: a missing note, a link leaving the vault, an ambiguous target, a
//! missing heading, a missing block, or a malformed subpath. Each carries a
//! stable code, the link's byte range, and repair suggestions that are only
//! reported, never applied.
//!
//! Headings match the way Obsidian matches them: case-insensitively, with
//! punctuation such as `:`, `#`, or `-` read as a space (Obsidian writes
//! `[[Note#Part one]]` for `# Part: one`), and nested subpaths
//! (`[[Note#Parent#Child]]`) find each segment inside the previous one's
//! section. Markdown links percent-decode their fragment and may also name a
//! heading by its GitHub-style slug (`#part-one`, `#part-one-1` for the
//! second such heading), which MkDocs-style vaults use. Block ids match
//! case-insensitively, as Obsidian keys them in lowercase.
//!
//! Links in SilverBullet space folders are checked by SilverBullet's rules
//! instead ([`diagnose_silverbullet_subpath`]): a header must match exactly,
//! a `Page$name` anchor must be declared in that page (a bare `[[$name]]`
//! that finds no page is a `missing-anchor` unresolved link), and `@offset`
//! and `@L<line>C<col>` must fall inside the page.

use crate::parser::{LinkKind, ParsedDocument, RawLink};
use serde::Serialize;
use std::ops::Range;

/// The stable code of a link diagnostic, shared by doctor, note checks, and
/// the editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum LinkDiagnosticCode {
    /// No note or file matches the target.
    UnresolvedLink,
    /// A relative target climbs above the vault root.
    OutsideVaultLink,
    /// Several notes match the target.
    AmbiguousLink,
    /// The target note exists but has no such heading.
    MissingHeading,
    /// The target note exists but has no such block id.
    MissingBlock,
    /// The subpath cannot name anything: empty, an invalid block id, a block
    /// marker after a heading, or broken percent-encoding.
    MalformedSubpath,
    /// A SilverBullet `$name` anchor that the target page (or, for a bare
    /// `[[$name]]`, the space) does not declare.
    MissingAnchor,
    /// A SilverBullet `@offset` or `@L<line>C<col>` past the end of the
    /// target page, which SilverBullet clamps to the nearest place.
    PositionOutOfRange,
}

impl LinkDiagnosticCode {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::UnresolvedLink => "unresolved-link",
            Self::OutsideVaultLink => "outside-vault-link",
            Self::AmbiguousLink => "ambiguous-link",
            Self::MissingHeading => "missing-heading",
            Self::MissingBlock => "missing-block",
            Self::MalformedSubpath => "malformed-subpath",
            Self::MissingAnchor => "missing-anchor",
            Self::PositionOutOfRange => "position-out-of-range",
        }
    }

    /// Whether the code is about the subpath rather than the note.
    #[must_use]
    pub fn is_subpath(self) -> bool {
        matches!(
            self,
            Self::MissingHeading
                | Self::MissingBlock
                | Self::MalformedSubpath
                | Self::MissingAnchor
                | Self::PositionOutOfRange
        )
    }
}

/// What a repair suggestion would do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum LinkRepairKind {
    /// Create the missing note at `path`.
    CreateNote,
    /// Point an ambiguous link at one of its matches.
    ChooseTarget,
    /// Drop the subpath and link to the note itself.
    RemoveSubpath,
    /// Point the subpath at an existing heading.
    RewriteSubpath,
}

/// A repair Vulcan proposes but never applies on its own: accepted changes
/// go through the ordinary note and refactor commands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LinkRepairSuggestion {
    pub kind: LinkRepairKind,
    pub description: String,
    /// The link text that would replace the link's byte range.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub replacement: Option<String>,
    /// The note `create-note` would create, relative to the vault root.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

/// One link that does not reach what it names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LinkDiagnostic {
    pub code: LinkDiagnosticCode,
    pub message: String,
    /// The link's bytes in its note.
    pub byte_range: Range<usize>,
    /// The link as written.
    pub raw_text: String,
    /// The note part of the target, when the link names one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// The note the link resolved to, for subpath problems.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolved_path: Option<String>,
    /// The subpath as written: `Heading`, `Parent#Child`, or `^block`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subpath: Option<String>,
    /// The notes an ambiguous link matched.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub matches: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub suggestions: Vec<LinkRepairSuggestion>,
}

/// The headings and block ids of a link target, in document order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TargetAnchors {
    pub headings: Vec<(u8, String)>,
    pub blocks: Vec<String>,
}

impl TargetAnchors {
    #[must_use]
    pub fn from_parsed(parsed: &ParsedDocument) -> Self {
        Self {
            headings: parsed
                .headings
                .iter()
                .map(|heading| (heading.level, heading.text.clone()))
                .collect(),
            blocks: parsed
                .block_refs
                .iter()
                .map(|block| block.block_id_text.clone())
                .collect(),
        }
    }
}

/// What resolving a link's note part found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkOutcome<'a> {
    Unresolved,
    OutsideVault,
    /// The matching paths.
    Ambiguous(Vec<String>),
    /// The resolved path, with its anchors when it is a Markdown note.
    /// Subpaths into other files (`doc.pdf#page=3`) are not checked.
    Resolved {
        path: &'a str,
        anchors: Option<&'a TargetAnchors>,
    },
}

/// A subpath problem found without looking at the target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SubpathProblem {
    MissingHeading { heading: String },
    MissingBlock { block: String },
    Malformed { reason: &'static str },
}

/// Diagnose one link in the note at `source_path`, or `None` when it
/// reaches what it names. External links are never diagnosed.
#[must_use]
pub fn diagnose_link(
    source_path: &str,
    link: &RawLink,
    outcome: &LinkOutcome<'_>,
) -> Option<LinkDiagnostic> {
    if matches!(link.link_kind, LinkKind::External) {
        return None;
    }
    let base = |code, message| base_diagnostic(link, code, message);
    match outcome {
        LinkOutcome::Unresolved => {
            let mut diagnostic = base(
                LinkDiagnosticCode::UnresolvedLink,
                format!("Unresolved link target `{}`", link.raw_text),
            );
            if let Some(path) = new_note_path(source_path, link) {
                diagnostic.suggestions.push(LinkRepairSuggestion {
                    kind: LinkRepairKind::CreateNote,
                    description: format!("Create `{path}`"),
                    replacement: None,
                    path: Some(path),
                });
            }
            Some(diagnostic)
        }
        LinkOutcome::OutsideVault => Some(base(
            LinkDiagnosticCode::OutsideVaultLink,
            format!("Link target `{}` leaves the vault root", link.raw_text),
        )),
        LinkOutcome::Ambiguous(matches) => {
            let mut diagnostic = base(
                LinkDiagnosticCode::AmbiguousLink,
                format!(
                    "Ambiguous link target `{}` matched {}",
                    link.raw_text,
                    matches.join(", ")
                ),
            );
            diagnostic.matches.clone_from(matches);
            diagnostic.suggestions = matches
                .iter()
                .map(|path| {
                    let replacement = rewrite_link(link, Some(&link_path(link, path)), None);
                    LinkRepairSuggestion {
                        kind: LinkRepairKind::ChooseTarget,
                        description: format!("Link to `{path}`"),
                        replacement: Some(replacement),
                        path: None,
                    }
                })
                .collect();
            Some(diagnostic)
        }
        LinkOutcome::Resolved { path, anchors } => subpath_diagnostic(link, path, *anchors),
    }
}

fn base_diagnostic(link: &RawLink, code: LinkDiagnosticCode, message: String) -> LinkDiagnostic {
    LinkDiagnostic {
        code,
        message,
        byte_range: link.byte_offset..link.byte_offset + link.raw_text.len(),
        raw_text: link.raw_text.clone(),
        target: link.target_path_candidate.clone(),
        resolved_path: None,
        subpath: written_subpath(link),
        matches: Vec::new(),
        suggestions: Vec::new(),
    }
}

/// The subpath problem of a link that resolved to `path`.
fn subpath_diagnostic(
    link: &RawLink,
    path: &str,
    anchors: Option<&TargetAnchors>,
) -> Option<LinkDiagnostic> {
    let base = |code, message| base_diagnostic(link, code, message);
    let problem = malformed_subpath(link)
        .or_else(|| anchors.and_then(|anchors| missing_subpath(link, anchors)))?;
    let remove = LinkRepairSuggestion {
        kind: LinkRepairKind::RemoveSubpath,
        description: format!("Link to `{path}` without the subpath"),
        replacement: Some(rewrite_link(link, None, Some(""))),
        path: None,
    };
    let mut diagnostic = match problem {
        SubpathProblem::MissingHeading { heading } => {
            let mut diagnostic = base(
                LinkDiagnosticCode::MissingHeading,
                format!(
                    "Broken heading link `{}`: heading `{heading}` was not found in {path}",
                    link.raw_text
                ),
            );
            if let Some(closest) = anchors.and_then(|anchors| closest_heading(&heading, anchors)) {
                let subpath = if is_wikilink_syntax(link) {
                    closest.clone()
                } else {
                    encode_fragment(&closest)
                };
                diagnostic.suggestions.push(LinkRepairSuggestion {
                    kind: LinkRepairKind::RewriteSubpath,
                    description: format!("Link to the heading `{closest}`"),
                    replacement: Some(rewrite_link(link, None, Some(&format!("#{subpath}")))),
                    path: None,
                });
            }
            diagnostic
        }
        SubpathProblem::MissingBlock { block } => base(
            LinkDiagnosticCode::MissingBlock,
            format!(
                "Broken block link `{}`: block `^{block}` was not found in {path}",
                link.raw_text
            ),
        ),
        SubpathProblem::Malformed { reason } => base(
            LinkDiagnosticCode::MalformedSubpath,
            format!("Malformed subpath in `{}`: {reason}", link.raw_text),
        ),
    };
    diagnostic.resolved_path = Some(path.to_string());
    diagnostic.suggestions.push(remove);
    Some(diagnostic)
}

/// What a page in a SilverBullet space offers references, for
/// [`diagnose_silverbullet_subpath`].
#[derive(Debug, Clone, Copy, Default)]
pub struct SilverBulletPage<'a> {
    /// ATX header texts as SilverBullet compares them.
    pub headers: &'a [String],
    /// The `$name` anchors the page declares.
    pub anchors: &'a [String],
    /// The page's text, needed to check positions; positions go unchecked
    /// without it.
    pub source: Option<&'a str>,
}

/// The problem with a SilverBullet reference's detail (`#header`, `$name`,
/// `@offset`, `@L<line>C<col>`) in the page it reached, or `None`.
/// `raw_text` is the link as written and `reference_text` the reference in
/// it, so a wiki link can be rewritten without the detail.
#[must_use]
pub fn diagnose_silverbullet_subpath(
    raw_text: &str,
    byte_offset: usize,
    reference_text: &str,
    reference: &crate::silverbullet::SilverBulletRef,
    resolved_path: &str,
    page: &SilverBulletPage<'_>,
) -> Option<LinkDiagnostic> {
    use crate::silverbullet::RefDetail;
    let detail = reference.detail.as_ref()?;
    let written = crate::silverbullet::encode_ref(&crate::silverbullet::SilverBulletRef {
        path: String::new(),
        meta: false,
        detail: Some(detail.clone()),
    });
    let (code, message) = match detail {
        RefDetail::Header(header) => {
            let wanted = header.trim();
            if page.headers.iter().any(|candidate| candidate == wanted) {
                return None;
            }
            (
                LinkDiagnosticCode::MissingHeading,
                format!(
                    "Broken header link `{raw_text}`: SilverBullet finds no header `{wanted}` in {resolved_path} (headers match exactly)"
                ),
            )
        }
        RefDetail::Anchor(name) => {
            if page.anchors.iter().any(|candidate| candidate == name) {
                return None;
            }
            (
                LinkDiagnosticCode::MissingAnchor,
                format!(
                    "Broken anchor link `{raw_text}`: `${name}` is not declared in {resolved_path}"
                ),
            )
        }
        RefDetail::Position(_) | RefDetail::LineColumn { .. } => {
            let source = page.source?;
            if crate::silverbullet::position_in_page(source, detail) {
                return None;
            }
            (
                LinkDiagnosticCode::PositionOutOfRange,
                format!(
                    "Position `{written}` in `{raw_text}` lies past the end of {resolved_path}"
                ),
            )
        }
    };
    let mut suggestions = Vec::new();
    if crate::silverbullet::is_wiki_syntax(raw_text) && raw_text.contains(reference_text) {
        let bare = crate::silverbullet::SilverBulletRef {
            path: reference.path.clone(),
            meta: reference.meta,
            detail: None,
        }
        .encode_link_text();
        // A bare `[[$name]]` has no page to fall back to.
        if !bare.is_empty() {
            suggestions.push(LinkRepairSuggestion {
                kind: LinkRepairKind::RemoveSubpath,
                description: format!("Link to `{resolved_path}` without `{written}`"),
                replacement: Some(raw_text.replacen(reference_text, &bare, 1)),
                path: None,
            });
        }
    }
    Some(LinkDiagnostic {
        code,
        message,
        byte_range: byte_offset..byte_offset + raw_text.len(),
        raw_text: raw_text.to_string(),
        target: Some(reference_text.to_string()),
        resolved_path: Some(resolved_path.to_string()),
        subpath: Some(written),
        matches: Vec::new(),
        suggestions,
    })
}

/// Diagnoses one link of a note in a SilverBullet space folder from its
/// SilverBullet resolution, or `None` when it reaches what it names. `page`
/// returns the text of a resolved vault path, needed only to check a
/// `#header`, `$name`, or position detail. Links SilverBullet reads as text
/// and caret `^Library/…` links are never diagnosed; an ambiguous link is
/// reported with every candidate, though SilverBullet follows the first.
pub fn diagnose_space_link(
    space: &crate::silverbullet::SpaceLinks,
    link: &RawLink,
    resolution: &crate::silverbullet::SpaceLinkResolution,
    page: &mut dyn FnMut(&str) -> Option<String>,
) -> Option<LinkDiagnostic> {
    use crate::silverbullet::{RefDetail, SpaceTarget};
    let reference = resolution.reference.as_ref();
    match &resolution.target {
        SpaceTarget::Text | SpaceTarget::External => None,
        SpaceTarget::Missing { .. } if resolution.is_meta() => None,
        SpaceTarget::Missing { space_path } => {
            if space_path.is_empty() {
                let name = match reference.and_then(|reference| reference.detail.as_ref()) {
                    Some(RefDetail::Anchor(name)) => name.as_str(),
                    _ => "",
                };
                return Some(base_diagnostic(
                    link,
                    LinkDiagnosticCode::MissingAnchor,
                    format!("No `${name}` anchor in the SilverBullet space"),
                ));
            }
            let mut diagnostic = base_diagnostic(
                link,
                LinkDiagnosticCode::UnresolvedLink,
                format!("Unresolved link target `{}`", link.raw_text),
            );
            if let Some(path) = space.missing_vault_path(resolution) {
                diagnostic.suggestions.push(LinkRepairSuggestion {
                    kind: LinkRepairKind::CreateNote,
                    description: format!("Create `{path}`"),
                    replacement: None,
                    path: Some(path),
                });
            }
            Some(diagnostic)
        }
        SpaceTarget::Resolved {
            vault_path,
            candidates,
            ..
        } => {
            if candidates.len() > 1 {
                let mut diagnostic = base_diagnostic(
                    link,
                    LinkDiagnosticCode::AmbiguousLink,
                    format!(
                        "Ambiguous link target `{}` matched {} (SilverBullet follows {vault_path})",
                        link.raw_text,
                        candidates.join(", ")
                    ),
                );
                diagnostic.matches.clone_from(candidates);
                return Some(diagnostic);
            }
            let reference = reference?;
            reference.detail.as_ref()?;
            let source = page(vault_path)?;
            let targets = crate::silverbullet::page_targets(&source);
            let headers = targets
                .headers
                .iter()
                .map(|header| header.text.clone())
                .collect::<Vec<_>>();
            let anchors = targets
                .anchors
                .iter()
                .map(|anchor| anchor.name.clone())
                .collect::<Vec<_>>();
            diagnose_silverbullet_subpath(
                &link.raw_text,
                link.byte_offset,
                &resolution.reference_text,
                reference,
                vault_path,
                &SilverBulletPage {
                    headers: &headers,
                    anchors: &anchors,
                    source: Some(&source),
                },
            )
        }
    }
}

/// Why a link's subpath cannot name anything, whatever the target holds.
#[must_use]
pub fn malformed_subpath(link: &RawLink) -> Option<SubpathProblem> {
    let malformed = |reason| Some(SubpathProblem::Malformed { reason });
    if let Some(block) = link.target_block.as_deref() {
        let Some(block) = decoded(link, block) else {
            return malformed("invalid percent-encoding");
        };
        if block.is_empty() {
            return malformed("empty block id");
        }
        if !block
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || character == '-')
        {
            return malformed("block ids contain only letters, digits, and dashes");
        }
    }
    if let Some(heading) = link.target_heading.as_deref() {
        let Some(heading) = decoded(link, heading) else {
            return malformed("invalid percent-encoding");
        };
        if heading.trim().is_empty() {
            return malformed("empty heading");
        }
        if heading.split('#').any(|segment| segment.trim().is_empty()) {
            return malformed("empty heading segment");
        }
        if heading
            .split('#')
            .skip(1)
            .any(|segment| segment.starts_with('^'))
        {
            return malformed("a block reference must follow the note directly");
        }
    }
    None
}

/// The heading or block a well-formed subpath names that `anchors` lacks.
#[must_use]
pub fn missing_subpath(link: &RawLink, anchors: &TargetAnchors) -> Option<SubpathProblem> {
    if let Some(block) = link.target_block.as_deref() {
        let block = decoded(link, block)?;
        if !anchors
            .blocks
            .iter()
            .any(|candidate| candidate.eq_ignore_ascii_case(&block))
        {
            return Some(SubpathProblem::MissingBlock { block });
        }
    }
    if let Some(heading) = link.target_heading.as_deref() {
        let heading = decoded(link, heading)?;
        if !heading_exists(&heading, anchors, !is_wikilink_syntax(link)) {
            return Some(SubpathProblem::MissingHeading { heading });
        }
    }
    None
}

/// Whether `subpath` (`Heading` or `Parent#Child`) names a heading of
/// `anchors`. `slugs` also accepts GitHub-style slugs, for Markdown links.
#[must_use]
pub fn heading_exists(subpath: &str, anchors: &TargetAnchors, slugs: bool) -> bool {
    let segments = subpath
        .split('#')
        .map(normalize_heading)
        .collect::<Vec<_>>();
    if nested_match(&segments, &anchors.headings, 0) {
        return true;
    }
    slugs && !subpath.contains('#') && slug_matches(subpath, &anchors.headings)
}

/// A heading as Obsidian compares it: lowercase, with punctuation read as
/// whitespace and whitespace collapsed.
#[must_use]
pub fn normalize_heading(text: &str) -> String {
    text.chars()
        .map(|character| {
            if character.is_alphanumeric() {
                character
            } else {
                ' '
            }
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// The GitHub-style slug of a heading: lowercase, spaces as dashes, other
/// punctuation dropped.
#[must_use]
pub fn heading_slug(text: &str) -> String {
    text.trim()
        .to_lowercase()
        .chars()
        .filter_map(|character| {
            if character.is_alphanumeric() || character == '-' || character == '_' {
                Some(character)
            } else if character.is_whitespace() {
                Some('-')
            } else {
                None
            }
        })
        .collect()
}

/// Find `segments` in order, each inside the previous match's section.
fn nested_match(segments: &[String], headings: &[(u8, String)], parent_level: u8) -> bool {
    let Some((first, rest)) = segments.split_first() else {
        return true;
    };
    for (index, (level, text)) in headings.iter().enumerate() {
        if *level <= parent_level {
            // The parent's section ends here.
            break;
        }
        if normalize_heading(text) != *first {
            continue;
        }
        let section_end = headings[index + 1..]
            .iter()
            .position(|(next, _)| next <= level)
            .map_or(headings.len(), |offset| index + 1 + offset);
        if nested_match(rest, &headings[index + 1..section_end], *level) {
            return true;
        }
    }
    false
}

fn slug_matches(fragment: &str, headings: &[(u8, String)]) -> bool {
    let fragment = fragment.trim().to_lowercase();
    let mut seen = std::collections::HashMap::<String, usize>::new();
    headings.iter().any(|(_, text)| {
        let slug = heading_slug(text);
        let count = seen.entry(slug.clone()).or_insert(0);
        let candidate = if *count == 0 {
            slug
        } else {
            format!("{slug}-{count}")
        };
        *count += 1;
        candidate == fragment
    })
}

/// The existing heading closest to a missing one, when one is close enough
/// to be a likely rename or typo.
fn closest_heading(missing: &str, anchors: &TargetAnchors) -> Option<String> {
    let wanted = normalize_heading(missing.rsplit('#').next().unwrap_or(missing));
    let limit = (wanted.chars().count() / 3).max(2);
    anchors
        .headings
        .iter()
        .map(|(_, text)| (edit_distance(&wanted, &normalize_heading(text)), text))
        .filter(|(distance, _)| *distance <= limit)
        .min_by_key(|(distance, _)| *distance)
        .map(|(_, text)| text.clone())
}

fn edit_distance(left: &str, right: &str) -> usize {
    let right = right.chars().collect::<Vec<_>>();
    let mut previous = (0..=right.len()).collect::<Vec<_>>();
    for (row, left_char) in left.chars().enumerate() {
        let mut current = vec![row + 1; right.len() + 1];
        for (column, right_char) in right.iter().enumerate() {
            let substitution = previous[column] + usize::from(left_char != *right_char);
            current[column + 1] = substitution
                .min(previous[column + 1] + 1)
                .min(current[column] + 1);
        }
        previous = current;
    }
    previous[right.len()]
}

/// The subpath as written, `^`-prefixed for blocks.
fn written_subpath(link: &RawLink) -> Option<String> {
    link.target_block
        .as_ref()
        .map(|block| format!("^{block}"))
        .or_else(|| link.target_heading.clone())
}

/// A subpath value as its link means it: Markdown links percent-encode.
/// `None` for broken encoding.
fn decoded(link: &RawLink, value: &str) -> Option<String> {
    if is_wikilink_syntax(link) {
        Some(value.to_string())
    } else {
        percent_decode(value)
    }
}

pub(crate) fn percent_decode(value: &str) -> Option<String> {
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let hex = value.get(index + 1..index + 3)?;
            decoded.push(u8::from_str_radix(hex, 16).ok()?);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(decoded).ok()
}

pub(crate) fn encode_fragment(text: &str) -> String {
    text.replace('%', "%25").replace(' ', "%20")
}

/// Wikilinks, and canvas file nodes, whose subpath is plain text as well.
fn is_wikilink_syntax(link: &RawLink) -> bool {
    link.link_kind == LinkKind::CanvasFileRef
        || link.raw_text.starts_with("[[")
        || link.raw_text.starts_with("![[")
}

/// How the link would name `path`: wikilinks drop the `.md` extension,
/// Markdown links percent-encode spaces.
fn link_path(link: &RawLink, path: &str) -> String {
    if is_wikilink_syntax(link) {
        path.strip_suffix(".md").unwrap_or(path).to_string()
    } else {
        encode_fragment(path)
    }
}

/// The link with its note part and subpath replaced: `None` keeps the
/// written value, and `subpath` includes its leading `#` (empty removes it).
fn rewrite_link(link: &RawLink, path: Option<&str>, subpath: Option<&str>) -> String {
    // A canvas file node keeps its file in its own field: the replacement
    // is the node's new `subpath`.
    if link.link_kind == LinkKind::CanvasFileRef {
        return subpath.map_or_else(
            || written_subpath(link).map_or_default(|subpath| format!("#{subpath}")),
            ToOwned::to_owned,
        );
    }
    let path = path.map_or_else(
        || link.target_path_candidate.clone().unwrap_or_default(),
        ToOwned::to_owned,
    );
    let subpath = subpath.map_or_else(
        || written_subpath(link).map_or_default(|subpath| format!("#{subpath}")),
        ToOwned::to_owned,
    );
    let target = format!("{path}{subpath}");
    let raw = &link.raw_text;
    if is_wikilink_syntax(link) {
        let bang = if raw.starts_with('!') { "!" } else { "" };
        // Keep a written display text.
        let inner = raw
            .trim_start_matches('!')
            .strip_prefix("[[")
            .and_then(|inner| inner.strip_suffix("]]"))
            .unwrap_or_default();
        match inner.split_once('|') {
            Some((_, display)) => format!("{bang}[[{target}|{display}]]"),
            None => format!("{bang}[[{target}]]"),
        }
    } else if let Some(label_end) = raw.find("](") {
        format!("{}]({target})", &raw[..label_end])
    } else {
        raw.clone()
    }
}

/// Where a missing note would go: the target relative to the source's
/// folder for explicit relative and Markdown links, else from the vault
/// root, with `.md` when it names no extension. `None` for targets that are
/// not notes, such as a missing image.
fn new_note_path(source_path: &str, link: &RawLink) -> Option<String> {
    let target = link.target_path_candidate.as_deref()?;
    let wikilink = is_wikilink_syntax(link);
    let target = if wikilink {
        target.to_string()
    } else {
        percent_decode(target)?
    };
    let relative = target.starts_with("./")
        || target.starts_with("../")
        || (!wikilink && !target.starts_with('/'));
    let mut parts = Vec::<&str>::new();
    if let Some((folder, _)) = source_path.rsplit_once('/').filter(|_| relative) {
        parts.extend(folder.split('/'));
    }
    for part in target.trim_start_matches('/').split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            part => parts.push(part),
        }
    }
    let path = parts.join("/");
    let name = parts.last()?;
    match name.rsplit_once('.') {
        None => Some(format!("{path}.md")),
        Some((_, extension)) if extension.eq_ignore_ascii_case("md") => Some(path),
        // A dot inside a note name, as in `v1.2 notes`.
        Some((_, extension)) if extension.contains(' ') || extension.len() > 5 => {
            Some(format!("{path}.md"))
        }
        Some(_) => None,
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn silverbullet_subpaths_follow_silverbullet_rules() {
        let check = |raw: &str, reference_text: &str| {
            let reference = crate::silverbullet::parse_ref(reference_text).expect("parses");
            let headers = ["Plans".to_string()];
            let anchors = ["pete".to_string()];
            diagnose_silverbullet_subpath(
                raw,
                3,
                reference_text,
                &reference,
                "Space/Page.md",
                &SilverBulletPage {
                    headers: &headers,
                    anchors: &anchors,
                    source: Some("ab\ncd\n"),
                },
            )
        };
        assert_eq!(check("[[Page#Plans]]", "Page#Plans"), None);
        assert_eq!(check("[[Page$pete]]", "Page$pete"), None);
        assert_eq!(check("[[Page@L2C3]]", "Page@L2C3"), None);
        assert_eq!(check("[[Page@6]]", "Page@6"), None);

        let header = check("[[Page#plans|see]]", "Page#plans").expect("case differs");
        assert_eq!(header.code, LinkDiagnosticCode::MissingHeading);
        assert_eq!(header.subpath.as_deref(), Some("#plans"));
        assert_eq!(header.byte_range, 3..21);
        assert_eq!(
            header.suggestions[0].replacement.as_deref(),
            Some("[[Page|see]]")
        );
        let anchor = check("[[Page$paul]]", "Page$paul").expect("undeclared");
        assert_eq!(anchor.code, LinkDiagnosticCode::MissingAnchor);
        assert!(anchor.code.is_subpath());
        let position = check("[[^Page@L9]]", "^Page@L9").expect("past the end");
        assert_eq!(position.code, LinkDiagnosticCode::PositionOutOfRange);
        assert_eq!(position.code.as_str(), "position-out-of-range");
        assert_eq!(
            position.suggestions[0].replacement.as_deref(),
            Some("[[^Page]]")
        );
        assert_eq!(
            check("[[Page@7]]", "Page@7").map(|found| found.code),
            Some(LinkDiagnosticCode::PositionOutOfRange)
        );
    }

    use super::*;
    use crate::parser::parse_document;
    use crate::VaultConfig;

    fn link(text: &str) -> RawLink {
        parse_document(text, &VaultConfig::default())
            .links
            .into_iter()
            .next()
            .expect("a link")
    }

    fn anchors(text: &str) -> TargetAnchors {
        TargetAnchors::from_parsed(&parse_document(text, &VaultConfig::default()))
    }

    fn code(text: &str, target: &str) -> Option<LinkDiagnosticCode> {
        let anchors = anchors(target);
        diagnose_link(
            "Source.md",
            &link(text),
            &LinkOutcome::Resolved {
                path: "Target.md",
                anchors: Some(&anchors),
            },
        )
        .map(|diagnostic| diagnostic.code)
    }

    const TARGET: &str = "# Part: one\n\n## Child\n\ntext ^block-1\n\n# Other\n\n## Child\n\n# Grüße Welt\n\n# Same\n\n# Same\n";

    #[test]
    fn headings_match_like_obsidian() {
        for text in [
            "[[Target#Part: one]]",
            "[[Target#Part one]]",
            "[[Target#part ONE]]",
            "[[Target#Part one#Child]]",
            "[[Target#Other#Child]]",
            "[[Target#Child]]",
            "[[Target#grüße welt]]",
            "[[Target#Same]]",
            "![[Target#Part one]]",
            "[x](Target.md#Part%20one)",
            "[x](Target.md#part-one)",
            "[x](Target.md#same-1)",
            "[x](Target.md#gr%C3%BC%C3%9Fe-welt)",
        ] {
            assert_eq!(code(text, TARGET), None, "{text}");
        }
        for text in [
            "[[Target#Missing]]",
            "[[Target#Child#Part one]]",
            "[[Target#Part one#Other]]",
            "[x](Target.md#same-2)",
        ] {
            assert_eq!(
                code(text, TARGET),
                Some(LinkDiagnosticCode::MissingHeading),
                "{text}"
            );
        }
    }

    #[test]
    fn blocks_match_case_insensitively() {
        assert_eq!(code("[[Target#^block-1]]", TARGET), None);
        assert_eq!(code("[[Target#^BLOCK-1]]", TARGET), None);
        assert_eq!(code("![[Target#^block-1]]", TARGET), None);
        assert_eq!(
            code("[[Target#^gone]]", TARGET),
            Some(LinkDiagnosticCode::MissingBlock)
        );
    }

    #[test]
    fn malformed_subpaths_are_their_own_code() {
        for text in [
            "[[Target#^]]",
            "[[Target#^bad_id]]",
            "[[Target#Part one##Child]]",
            "[[Target#Part one#^block-1]]",
            "[x](Target.md#bad%zz)",
        ] {
            assert_eq!(
                code(text, TARGET),
                Some(LinkDiagnosticCode::MalformedSubpath),
                "{text}"
            );
        }
    }

    #[test]
    fn subpaths_into_other_files_are_not_checked() {
        let diagnostic = diagnose_link(
            "Source.md",
            &link("![[doc.pdf#page=3]]"),
            &LinkOutcome::Resolved {
                path: "doc.pdf",
                anchors: None,
            },
        );
        assert_eq!(diagnostic, None);
    }

    #[test]
    fn missing_headings_suggest_the_closest_heading_and_removal() {
        let anchors = anchors(TARGET);
        let diagnostic = diagnose_link(
            "Source.md",
            &link("See [[Target#Part on|alias]]"),
            &LinkOutcome::Resolved {
                path: "Target.md",
                anchors: Some(&anchors),
            },
        )
        .unwrap();
        assert_eq!(diagnostic.byte_range, 4..28);
        assert_eq!(diagnostic.subpath.as_deref(), Some("Part on"));
        assert_eq!(diagnostic.resolved_path.as_deref(), Some("Target.md"));
        let replacements = diagnostic
            .suggestions
            .iter()
            .map(|suggestion| (suggestion.kind, suggestion.replacement.as_deref()))
            .collect::<Vec<_>>();
        assert_eq!(
            replacements,
            [
                (
                    LinkRepairKind::RewriteSubpath,
                    Some("[[Target#Part: one|alias]]")
                ),
                (LinkRepairKind::RemoveSubpath, Some("[[Target|alias]]")),
            ]
        );

        let diagnostic = diagnose_link(
            "Source.md",
            &link("[x](Target.md#Othr)"),
            &LinkOutcome::Resolved {
                path: "Target.md",
                anchors: Some(&anchors),
            },
        )
        .unwrap();
        assert_eq!(
            diagnostic.suggestions[0].replacement.as_deref(),
            Some("[x](Target.md#Other)")
        );
        assert_eq!(
            diagnostic.suggestions[1].replacement.as_deref(),
            Some("[x](Target.md)")
        );
    }

    #[test]
    fn unresolved_and_ambiguous_links_suggest_creating_or_choosing() {
        let unresolved = diagnose_link(
            "notes/Source.md",
            &link("[[Missing note#Heading]]"),
            &LinkOutcome::Unresolved,
        )
        .unwrap();
        assert_eq!(unresolved.code, LinkDiagnosticCode::UnresolvedLink);
        assert_eq!(
            unresolved.suggestions[0].path.as_deref(),
            Some("Missing note.md")
        );
        let relative = diagnose_link(
            "notes/Source.md",
            &link("[x](../other/New%20one.md)"),
            &LinkOutcome::Unresolved,
        )
        .unwrap();
        assert_eq!(
            relative.suggestions[0].path.as_deref(),
            Some("other/New one.md")
        );
        let image = diagnose_link(
            "Source.md",
            &link("![[gone.png]]"),
            &LinkOutcome::Unresolved,
        )
        .unwrap();
        assert!(image.suggestions.is_empty());

        let ambiguous = diagnose_link(
            "Source.md",
            &link("[[Same#Part|shown]]"),
            &LinkOutcome::Ambiguous(vec!["a/Same.md".into(), "b/Same.md".into()]),
        )
        .unwrap();
        assert_eq!(ambiguous.code, LinkDiagnosticCode::AmbiguousLink);
        assert_eq!(
            ambiguous
                .suggestions
                .iter()
                .map(|suggestion| suggestion.replacement.as_deref().unwrap())
                .collect::<Vec<_>>(),
            ["[[a/Same#Part|shown]]", "[[b/Same#Part|shown]]"]
        );
    }

    #[test]
    fn external_links_and_self_links() {
        let text = "# Here\n[[#Here]] [[#Gone]]";
        let anchors = anchors(text);
        let codes = parse_document(text, &VaultConfig::default())
            .links
            .iter()
            .map(|link| {
                diagnose_link(
                    "Self.md",
                    link,
                    &LinkOutcome::Resolved {
                        path: "Self.md",
                        anchors: Some(&anchors),
                    },
                )
                .map(|diagnostic| diagnostic.code)
            })
            .collect::<Vec<_>>();
        assert_eq!(codes, [None, Some(LinkDiagnosticCode::MissingHeading)]);
        assert_eq!(
            diagnose_link(
                "Self.md",
                &link("[x](https://example.com#nothing)"),
                &LinkOutcome::Unresolved
            ),
            None
        );
    }
}
