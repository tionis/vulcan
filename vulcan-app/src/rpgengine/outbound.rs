//! Turning a vault note into the Markdown a push sends: the body without
//! frontmatter or a leading H1 that repeats the title, links to pushed notes
//! as links by page id (`[text](rpg:page:<id>#slug)`), file embeds as
//! `![[name]]` with the files they name, and every link a page's readers
//! could not follow, or that names nothing the route pushes, reduced to its
//! text. The server cuts such links too; reducing them first keeps a strict
//! write from refusing them and keeps the text identical on both sides.

use super::transform::heading_slug;
use super::{file_hash, PageFile};
use crate::export::{ExportLinkRecord, LinkRedaction};
use crate::publication::PublicationAudience;
use crate::AppError;
use std::collections::BTreeMap;
use std::path::Path;
use vulcan_core::paths::secure_read;
use vulcan_core::VaultPaths;

/// A note the route pushes, as a link target.
#[derive(Debug, Clone)]
pub(super) struct LinkTarget {
    pub(super) id: String,
    /// The page's computed readers: `all` or `restricted`.
    pub(super) readers: String,
}

/// What a note's push sends besides its metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Projection {
    pub(super) markdown: String,
    /// The files it embeds, with the vault paths their bytes come from.
    pub(super) files: Vec<(PageFile, String)>,
    /// `(kind, message)` pairs for the report.
    pub(super) diagnostics: Vec<(String, String)>,
}

/// What the projection needs to know beside the note.
pub(super) struct ProjectionContext<'a> {
    pub(super) paths: &'a VaultPaths,
    pub(super) title: &'a str,
    /// The note's computed readers once pushed.
    pub(super) readers: &'a str,
    /// Notes the route pushes, by vault path.
    pub(super) targets: &'a BTreeMap<String, LinkTarget>,
    pub(super) audience: Option<&'a PublicationAudience>,
    pub(super) redaction: &'a LinkRedaction,
}

/// Where the body starts: after a leading YAML frontmatter block.
fn body_start(content: &str) -> usize {
    let Some(rest) = content
        .strip_prefix("---\n")
        .or_else(|| content.strip_prefix("---\r\n"))
    else {
        return 0;
    };
    let opening = content.len() - rest.len();
    let mut offset = opening;
    for line in rest.split_inclusive('\n') {
        offset += line.len();
        let trimmed = line.trim_end_matches(['\n', '\r']);
        if trimmed == "---" || trimmed == "..." {
            return offset;
        }
    }
    0
}

/// Whether a projected body still opens with a `---` line. rpg-engine's
/// v1 turns such a block into thematic breaks around a visible paragraph,
/// with no diagnostic (its sync-v1 evaluation, 2.2), so a body that still
/// starts this way after frontmatter is stripped is not pushed.
pub(super) fn opens_with_rule(markdown: &str) -> bool {
    markdown
        .trim_start_matches(['\n', '\r'])
        .lines()
        .next()
        .is_some_and(|line| line.trim_end() == "---")
}

/// The body without a leading `# <title>` and the blank lines after it.
fn strip_title_heading(body: &str, title: &str) -> String {
    let trimmed = body.trim_start_matches(['\n', '\r']);
    let first_line_end = trimmed.find('\n').unwrap_or(trimmed.len());
    let first = trimmed[..first_line_end].trim_end_matches('\r');
    let heading = first
        .strip_prefix("# ")
        .map(|text| text.trim().trim_end_matches('#').trim());
    if heading == Some(title.trim()) {
        trimmed[first_line_end..]
            .trim_start_matches(['\n', '\r'])
            .to_string()
    } else {
        body.to_string()
    }
}

fn stem(path: &str) -> &str {
    let name = path.rsplit('/').next().unwrap_or(path);
    match name.rfind('.') {
        Some(dot) if dot > 0 => &name[..dot],
        _ => name,
    }
}

fn basename(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// The text a link shows: its alias or label, else its target's name.
fn shown_text(link: &ExportLinkRecord) -> String {
    if let Some(text) = link
        .display_text
        .as_deref()
        .filter(|text| !text.trim().is_empty())
    {
        return text.to_string();
    }
    let raw = link.raw_text.trim_start_matches('!');
    if let Some(inner) = raw
        .strip_prefix("[[")
        .and_then(|rest| rest.strip_suffix("]]"))
    {
        let destination = inner.split('|').next().unwrap_or(inner);
        let page = destination.split('#').next().unwrap_or(destination);
        if !page.is_empty() {
            return stem(page).to_string();
        }
    }
    link.resolved_target_path
        .as_deref()
        .or(link.target_path_candidate.as_deref())
        .map_or_else(|| raw.to_string(), |path| stem(path).to_string())
}

/// Link text with the brackets a Markdown link cannot hold escaped.
fn escape_link_text(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        if matches!(character, '[' | ']' | '\\') {
            escaped.push('\\');
        }
        escaped.push(character);
    }
    escaped
}

/// A wikilink embed's size or other suffix after `|` (`300`, `300x200`).
fn embed_size(raw: &str) -> Option<&str> {
    let inner = raw.strip_prefix("![[")?.strip_suffix("]]")?;
    let (_, suffix) = inner.split_once('|')?;
    let suffix = suffix.trim();
    (!suffix.is_empty() && suffix.chars().all(|c| c.is_ascii_digit() || c == 'x')).then_some(suffix)
}

fn content_type(path: &str) -> &'static str {
    let extension = Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase);
    match extension.as_deref() {
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("svg") => "image/svg+xml",
        Some("avif") => "image/avif",
        Some("pdf") => "application/pdf",
        Some("mp3") => "audio/mpeg",
        Some("ogg") => "audio/ogg",
        Some("mp4") => "video/mp4",
        _ => "application/octet-stream",
    }
}

/// The Markdown and files a note's push sends.
///
/// # Errors
///
/// When a link no longer sits where the index says (the note changed since
/// it was indexed) or an embedded file cannot be read.
#[allow(clippy::too_many_lines)]
pub(super) fn project(
    content: &str,
    links: &[&ExportLinkRecord],
    ctx: &ProjectionContext<'_>,
) -> Result<Projection, AppError> {
    let start = body_start(content);
    let mut replacements = Vec::new();
    let mut files: Vec<(PageFile, String)> = Vec::new();
    let mut diagnostics = Vec::new();
    let mut note = |kind: &str, message: String| {
        diagnostics.push((kind.to_string(), message));
    };
    for link in links {
        let Ok(offset) = usize::try_from(link.byte_offset) else {
            continue;
        };
        if offset < start {
            continue;
        }
        let raw = link.raw_text.as_str();
        let embed = raw.starts_with('!');
        let wikilink = raw.trim_start_matches('!').starts_with("[[");
        let text = shown_text(link);
        let replacement = match link.resolved_target_path.as_deref() {
            None if wikilink => {
                note(
                    "link-unresolved",
                    format!("`{raw}` names no note; sent as its text"),
                );
                text
            }
            None => continue,
            Some(target)
                if ctx
                    .audience
                    .is_some_and(|audience| !audience.can_read(target)) =>
            {
                note(
                    "link-redacted",
                    format!("`{raw}` names a note the audience cannot read; sent as its text"),
                );
                ctx.redaction.replacement(link, str::to_string)
            }
            Some(target) if target.to_ascii_lowercase().ends_with(".md") => {
                match ctx.targets.get(target) {
                    Some(page) if ctx.readers == "all" && page.readers != "all" => {
                        note(
                            "link-redacted",
                            format!("`{raw}` names a GMs' page this page's readers cannot open; sent as its text"),
                        );
                        text
                    }
                    Some(page) => {
                        if embed {
                            note(
                                "embed-linked",
                                format!("`{raw}` embeds a note; rpg-engine pages cannot, so it is sent as a link"),
                            );
                        }
                        let anchor = link
                            .target_heading
                            .as_deref()
                            .map(heading_slug)
                            .filter(|slug| !slug.is_empty())
                            .map_or_else(String::new, |slug| format!("#{slug}"));
                        format!(
                            "[{}](rpg:page:{}{anchor})",
                            escape_link_text(&text),
                            page.id
                        )
                    }
                    None => {
                        note(
                            "link-dropped",
                            format!(
                                "`{raw}` names a note this route does not push; sent as its text"
                            ),
                        );
                        text
                    }
                }
            }
            Some(target) if embed => {
                let bytes =
                    secure_read(ctx.paths.vault_root(), Path::new(target)).map_err(|error| {
                        AppError::operation(format!("failed to read `{target}`: {error}"))
                    })?;
                let hash = file_hash(&bytes);
                let name = basename(target).to_string();
                let clash = files
                    .iter()
                    .any(|(file, _)| file.name == name && file.hash != hash);
                if clash {
                    note(
                        "file-name-taken",
                        format!("`{target}` has the same name as another file of this page; sent as its text"),
                    );
                    text
                } else {
                    if !files.iter().any(|(file, _)| file.hash == hash) {
                        files.push((
                            PageFile {
                                hash,
                                name: name.clone(),
                                content_type: content_type(target).to_string(),
                                size: bytes.len() as u64,
                            },
                            target.to_string(),
                        ));
                    }
                    match embed_size(raw) {
                        Some(size) => format!("![[{name}|{size}]]"),
                        None => format!("![[{name}]]"),
                    }
                }
            }
            Some(target) => {
                note(
                    "file-link-dropped",
                    format!("`{raw}` links a file without embedding it; sent as its text"),
                );
                let _ = target;
                text
            }
        };
        let end = offset.saturating_add(raw.len());
        if content.get(offset..end) != Some(raw) {
            return Err(AppError::operation(format!(
                "cannot rewrite a link in `{}` at byte {offset}: the note changed since it was indexed; run `vulcan scan` and push again",
                link.source_document_path
            )));
        }
        replacements.push((offset, end, replacement));
    }
    replacements.sort_by_key(|(offset, _, _)| std::cmp::Reverse(*offset));
    replacements.dedup_by_key(|(offset, _, _)| *offset);
    let mut rewritten = content.to_string();
    for (offset, end, replacement) in replacements {
        rewritten.replace_range(offset..end, &replacement);
    }
    let body = strip_title_heading(&rewritten[start..], ctx.title);
    Ok(Projection {
        markdown: body,
        files,
        diagnostics,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(raw: &str, offset: usize, target: Option<&str>) -> ExportLinkRecord {
        ExportLinkRecord {
            source_document_path: "Lore/Source.md".to_string(),
            raw_text: raw.to_string(),
            link_kind: if raw.starts_with('!') {
                "embed"
            } else {
                "wikilink"
            }
            .to_string(),
            display_text: None,
            target_path_candidate: None,
            target_heading: None,
            target_block: None,
            resolved_target_path: target.map(ToString::to_string),
            origin_context: "body".to_string(),
            byte_offset: i64::try_from(offset).expect("offset"),
            resolved_target_extension: None,
        }
    }

    #[test]
    fn frontmatter_and_a_title_heading_are_dropped() {
        assert_eq!(body_start("---\ntitle: x\n---\nBody\n"), 17);
        assert_eq!(body_start("No frontmatter\n"), 0);
        assert_eq!(body_start("---\nunclosed\n"), 0);
        assert_eq!(
            strip_title_heading("\n# Ganger\n\nText.\n", "Ganger"),
            "Text.\n"
        );
        assert_eq!(
            strip_title_heading("# Other\n\nText.\n", "Ganger"),
            "# Other\n\nText.\n"
        );
    }

    #[test]
    fn links_become_id_links_text_or_file_embeds() {
        let dir = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(dir.path());
        std::fs::create_dir_all(dir.path().join("Lore/Assets")).unwrap();
        std::fs::write(dir.path().join("Lore/Assets/map.jpg"), b"map").unwrap();
        let content = "---\ntags: [audience/players]\n---\n# Source\n\nSee [[Barrens#Gang Turf|the turf]], [[Secret]], [[Elsewhere]] and [[Nowhere]].\n\n![[Assets/map.jpg|300]]\n";
        let offset = |needle: &str| content.find(needle).unwrap();
        let mut turf = link(
            "[[Barrens#Gang Turf|the turf]]",
            offset("[[Barrens"),
            Some("Lore/Barrens.md"),
        );
        turf.display_text = Some("the turf".to_string());
        turf.target_heading = Some("Gang Turf".to_string());
        let links = [
            turf,
            link("[[Secret]]", offset("[[Secret]]"), Some("Lore/Secret.md")),
            link(
                "[[Elsewhere]]",
                offset("[[Elsewhere]]"),
                Some("Other/Elsewhere.md"),
            ),
            link("[[Nowhere]]", offset("[[Nowhere]]"), None),
            link(
                "![[Assets/map.jpg|300]]",
                offset("![[Assets"),
                Some("Lore/Assets/map.jpg"),
            ),
        ];
        let mut targets = BTreeMap::new();
        targets.insert(
            "Lore/Barrens.md".to_string(),
            LinkTarget {
                id: "p-barrens".to_string(),
                readers: "all".to_string(),
            },
        );
        targets.insert(
            "Lore/Secret.md".to_string(),
            LinkTarget {
                id: "p-secret".to_string(),
                readers: "restricted".to_string(),
            },
        );
        let redaction = LinkRedaction::new(None, None);
        let refs = links.iter().collect::<Vec<_>>();
        let projection = project(
            content,
            &refs,
            &ProjectionContext {
                paths: &paths,
                title: "Source",
                readers: "all",
                targets: &targets,
                audience: None,
                redaction: &redaction,
            },
        )
        .unwrap();
        assert_eq!(
            projection.markdown,
            "See [the turf](rpg:page:p-barrens#gang-turf), Secret, Elsewhere and Nowhere.\n\n![[map.jpg|300]]\n"
        );
        assert_eq!(projection.files.len(), 1);
        assert_eq!(projection.files[0].0.name, "map.jpg");
        assert_eq!(projection.files[0].0.hash, file_hash(b"map"));
        assert_eq!(projection.files[0].0.content_type, "image/jpeg");
        let kinds = projection
            .diagnostics
            .iter()
            .map(|(kind, _)| kind.as_str())
            .collect::<Vec<_>>();
        assert_eq!(kinds, ["link-redacted", "link-dropped", "link-unresolved"]);

        // A GMs' page may link the GMs' page.
        let projection = project(
            content,
            &refs,
            &ProjectionContext {
                paths: &paths,
                title: "Source",
                readers: "restricted",
                targets: &targets,
                audience: None,
                redaction: &redaction,
            },
        )
        .unwrap();
        assert!(projection.markdown.contains("[Secret](rpg:page:p-secret)"));
    }

    #[test]
    fn link_text_escapes_brackets() {
        assert_eq!(escape_link_text("a [b] \\c"), "a \\[b\\] \\\\c");
        assert_eq!(embed_size("![[x.png|300x200]]"), Some("300x200"));
        assert_eq!(embed_size("![[x.png|caption]]"), None);
    }
}
