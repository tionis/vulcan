//! The ordered content transforms between SilverBullet pages and vault
//! notes. Inbound, admonitions (`> **note** Title`) become callouts
//! (`> [!note] Title`); outbound, the reverse. Both keep the type's letter
//! case, so a page that goes out and comes back is unchanged. Space Lua,
//! Space Style, `${…}` expressions, and baked sections are kept byte for
//! byte and reported, never run.

use super::SpaceDiagnostic;
use std::collections::BTreeSet;

/// The admonition types SilverBullet 3.0 styles and Obsidian knows as
/// callouts, compared without regard to case.
const ADMONITION_TYPES: &[&str] = &[
    "note",
    "warning",
    "danger",
    "success",
    "info",
    "tip",
    "question",
    "example",
    "quote",
    "abstract",
    "todo",
    "failure",
    "bug",
    "important",
    "caution",
];

fn is_admonition_type(kind: &str) -> bool {
    ADMONITION_TYPES
        .iter()
        .any(|known| known.eq_ignore_ascii_case(kind))
}

/// Calls `convert` on the first line of each block quote outside fenced
/// code, and `observe` on every other line outside fences (and on fence
/// openers' info strings), keeping fenced code untouched.
fn rewrite_quote_openers(
    text: &str,
    mut convert: impl FnMut(&str) -> Option<String>,
    mut observe: impl FnMut(&str, Option<&str>),
) -> String {
    let mut output = String::with_capacity(text.len());
    let mut fence: Option<String> = None;
    let mut previous_quoted = false;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim_start();
        if let Some(open) = &fence {
            if trimmed.starts_with(open.as_str()) {
                fence = None;
            }
            output.push_str(line);
            previous_quoted = false;
            continue;
        }
        if let Some(marker) = ["```", "~~~"]
            .into_iter()
            .find(|marker| trimmed.starts_with(marker))
        {
            observe(line, trimmed[marker.len()..].split_whitespace().next());
            fence = Some(
                trimmed
                    .chars()
                    .take_while(|character| *character == '`' || *character == '~')
                    .collect(),
            );
            output.push_str(line);
            previous_quoted = false;
            continue;
        }
        observe(line, None);
        let quoted = trimmed.starts_with('>');
        if quoted && !previous_quoted {
            if let Some(converted) = convert(line) {
                output.push_str(&converted);
                previous_quoted = true;
                continue;
            }
        }
        previous_quoted = quoted;
        output.push_str(line);
    }
    output
}

/// The inbound transforms, reporting what they converted or kept.
pub(super) fn transform_inbound(
    remote_path: &str,
    text: &str,
    diagnostics: &mut Vec<SpaceDiagnostic>,
) -> String {
    let mut converted = 0;
    let mut kinds = BTreeSet::new();
    let output = rewrite_quote_openers(
        text,
        |line| {
            let callout = admonition_to_callout(line);
            converted += usize::from(callout.is_some());
            callout
        },
        |line, fence_info| match fence_info {
            Some("space-lua") => {
                kinds.insert("space-lua");
            }
            Some("space-style") => {
                kinds.insert("space-style");
            }
            Some(_) => {}
            None => {
                if line.contains("${") {
                    kinds.insert("expression");
                }
                if line.trim_start().starts_with("<!--#") {
                    kinds.insert("baked-section");
                }
            }
        },
    );
    if converted > 0 {
        diagnostics.push(SpaceDiagnostic {
            path: remote_path.to_string(),
            kind: "admonition".to_string(),
            message: format!("converted {converted} SilverBullet admonition(s) to callouts"),
        });
    }
    for kind in kinds {
        let what = match kind {
            "space-lua" => "Space Lua blocks",
            "space-style" => "Space Style blocks",
            "expression" => "`${…}` expressions",
            _ => "baked sections",
        };
        diagnostics.push(SpaceDiagnostic {
            path: remote_path.to_string(),
            kind: kind.to_string(),
            message: format!("kept {what} as text; Vulcan never runs them"),
        });
    }
    output
}

/// The outbound transforms: callouts of the shared types become
/// admonitions. Folding callouts (`[!note]+`) and other types stay as they
/// are, and are reported, since SilverBullet shows them as plain quotes.
pub(super) fn transform_outbound(
    local_path: &str,
    text: &str,
    diagnostics: &mut Vec<SpaceDiagnostic>,
) -> String {
    let mut converted = 0;
    let mut kept = 0;
    let output = rewrite_quote_openers(
        text,
        |line| {
            let admonition = callout_to_admonition(line);
            converted += usize::from(admonition.is_some());
            kept += usize::from(admonition.is_none() && line.trim_start().starts_with("> [!"));
            admonition
        },
        |_, _| {},
    );
    if converted > 0 {
        diagnostics.push(SpaceDiagnostic {
            path: local_path.to_string(),
            kind: "callout".to_string(),
            message: format!("converted {converted} callout(s) to SilverBullet admonitions"),
        });
    }
    if kept > 0 {
        diagnostics.push(SpaceDiagnostic {
            path: local_path.to_string(),
            kind: "callout-kept".to_string(),
            message: format!(
                "kept {kept} folding or custom callout(s) as written; SilverBullet shows them as quotes"
            ),
        });
    }
    output
}

fn indent_of(line: &str) -> &str {
    &line[..line.len() - line.trim_start().len()]
}

fn admonition_to_callout(line: &str) -> Option<String> {
    let rest = line.trim_start().strip_prefix('>')?;
    let rest = rest.strip_prefix(' ').unwrap_or(rest);
    let (kind, after) = rest.strip_prefix("**")?.split_once("**")?;
    if !is_admonition_type(kind) {
        return None;
    }
    let after = after.strip_prefix(' ').unwrap_or(after);
    let separator = if after.trim().is_empty() { "" } else { " " };
    Some(format!("{}> [!{kind}]{separator}{after}", indent_of(line)))
}

fn callout_to_admonition(line: &str) -> Option<String> {
    let rest = line.trim_start().strip_prefix("> [!")?;
    let (kind, after) = rest.split_once(']')?;
    if !is_admonition_type(kind) || after.starts_with(['+', '-']) {
        return None;
    }
    let after = after.strip_prefix(' ').unwrap_or(after);
    let separator = if after.trim().is_empty() { "" } else { " " };
    Some(format!("{}> **{kind}**{separator}{after}", indent_of(line)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inbound_transforms_convert_admonitions_and_keep_runtime_text() {
        let mut diagnostics = Vec::new();
        let text = "> **note** Heads up\n> body\n\n```space-lua\n> **note** not this\n```\n\
            Value: ${1 + 1}\n<!--#lua query-->\nbaked\n<!--/lua-->\n> **custom** stays\n";
        let output = transform_inbound("p.md", text, &mut diagnostics);
        assert!(output.starts_with("> [!note] Heads up\n> body\n"));
        assert!(output.contains("```space-lua\n> **note** not this\n```"));
        assert!(output.contains("${1 + 1}") && output.contains("<!--#lua query-->"));
        assert!(output.contains("> **custom** stays"));
        let kinds = diagnostics
            .iter()
            .map(|diagnostic| diagnostic.kind.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            kinds,
            ["admonition", "baked-section", "expression", "space-lua"]
        );
        assert_eq!(admonition_to_callout("> **tip**\n").unwrap(), "> [!tip]\n");
        assert_eq!(
            admonition_to_callout("> **Warning** x\n").unwrap(),
            "> [!Warning] x\n"
        );
    }

    #[test]
    fn outbound_transforms_invert_the_inbound_ones() {
        let mut diagnostics = Vec::new();
        let note = "> [!note] Heads up\n> body\n\n> [!WARNING]\n> careful\n\n\
            > [!tip]+ folded\n> [!custom] mine\n```md\n> [!note] code\n```\n";
        let page = transform_outbound("n.md", note, &mut diagnostics);
        assert!(page.starts_with("> **note** Heads up\n> body\n\n> **WARNING**\n"));
        assert!(page.contains("> [!tip]+ folded") && page.contains("> [!custom] mine"));
        assert!(page.contains("```md\n> [!note] code\n```"));
        assert_eq!(
            diagnostics
                .iter()
                .map(|diagnostic| diagnostic.kind.as_str())
                .collect::<Vec<_>>(),
            ["callout", "callout-kept"]
        );
        // What goes out comes back unchanged.
        let back = transform_inbound("n.md", &page, &mut Vec::new());
        assert_eq!(back, note);
    }

    #[test]
    fn share_frontmatter_passes_through_both_directions_untouched() {
        // SilverBullet's sharing keys (and `share.hash`, which 3.0.0 still
        // writes despite its changelog) are its own; Vulcan neither edits nor
        // reads them.
        let frontmatter = "---\nshare.uri: https://example.org/page.md\nshare.mode: push\nshare.hash: 7a1c\nshare:\n  transform: none\n---\n";
        let remote = format!("{frontmatter}> **note** Hi\n");
        let local = transform_inbound("A.md", &remote, &mut Vec::new());
        assert!(local.starts_with(frontmatter), "{local}");
        assert_eq!(transform_outbound("A.md", &local, &mut Vec::new()), remote);
    }
}
