//! Turning an rpg-engine page into a vault note: file names from titles,
//! links by id into wikilinks, and the frontmatter a pulled note carries.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use unicode_normalization::UnicodeNormalization;

/// A heading's slug as rpg-engine makes it (`headingSlug` in its
/// `richtext.ts`): trimmed, lower case, whitespace as `-`, only letters,
/// digits, marks, `_` and `-` kept, at most 100 characters.
#[must_use]
pub fn heading_slug(text: &str) -> String {
    text.trim()
        .to_lowercase()
        .chars()
        .map(|character| {
            if character.is_whitespace() {
                '-'
            } else {
                character
            }
        })
        .filter(|character| {
            character.is_alphanumeric()
                || *character == '_'
                || *character == '-'
                || is_combining_mark(*character)
        })
        .take(100)
        .collect()
}

fn is_combining_mark(character: char) -> bool {
    matches!(
        u32::from(character),
        0x0300..=0x036F | 0x1AB0..=0x1AFF | 0x1DC0..=0x1DFF | 0x20D0..=0x20FF | 0xFE20..=0xFE2F
    )
}

/// A file or folder name for a page or shelf title: NFC, characters that
/// file systems or wikilinks cannot carry replaced by `_`, no leading or
/// trailing dots and spaces, at most 120 characters; `Untitled` when nothing
/// is left.
#[must_use]
pub(super) fn path_segment(title: &str) -> String {
    let cleaned = title
        .nfc()
        .map(|character| match character {
            '/' | '\\' | '<' | '>' | ':' | '"' | '|' | '?' | '*' | '#' | '^' | '[' | ']' => '_',
            character if character.is_control() => '_',
            character => character,
        })
        .take(120)
        .collect::<String>();
    let trimmed =
        cleaned.trim_matches(|character: char| character == '.' || character.is_whitespace());
    if trimmed.is_empty() {
        "Untitled".to_string()
    } else {
        trimmed.to_string()
    }
}

/// What a link needs to know about a page pulled in the same route.
#[derive(Debug, Clone)]
pub(super) struct LinkTarget {
    /// The vault path, with `.md`.
    pub(super) path: String,
    /// Heading texts by slug, from the page's canonical Markdown.
    pub(super) headings: BTreeMap<String, String>,
}

impl LinkTarget {
    fn stem(&self) -> &str {
        let name = self.path.rsplit('/').next().unwrap_or(&self.path);
        name.strip_suffix(".md").unwrap_or(name)
    }
}

/// The headings of `markdown` by slug, outside fenced code. The first of
/// several headings with one slug wins, as in a browser.
pub(super) fn headings_by_slug(markdown: &str) -> BTreeMap<String, String> {
    let mut headings = BTreeMap::new();
    let mut fence: Option<String> = None;
    for line in markdown.lines() {
        if let Some(marker) = fence_marker(line) {
            match &fence {
                Some(open) if marker.starts_with(open.as_str()) => fence = None,
                Some(_) => {}
                None => fence = Some(marker),
            }
            continue;
        }
        if fence.is_some() {
            continue;
        }
        let hashes = line.bytes().take_while(|byte| *byte == b'#').count();
        if (1..=6).contains(&hashes) && line[hashes..].starts_with(' ') {
            let text = line[hashes..]
                .trim()
                .trim_end_matches('#')
                .trim()
                .to_string();
            let slug = heading_slug(&text);
            if !slug.is_empty() {
                headings.entry(slug).or_insert(text);
            }
        }
    }
    headings
}

/// The fence a line opens or closes (its run of backticks or tildes).
fn fence_marker(line: &str) -> Option<String> {
    let trimmed = line.trim_start();
    let character = trimmed.chars().next().filter(|c| *c == '`' || *c == '~')?;
    let run = trimmed.chars().take_while(|c| *c == character).count();
    (run >= 3).then(|| character.to_string().repeat(run))
}

/// Rewrites `[text](rpg:page:<id>#slug)` links to pages in `targets` into
/// wikilinks (`[[path#Heading|text]]`), outside code. Links to pages the
/// route does not pull stay as they are, so nothing is lost. Returns the
/// text and the ids of the links kept.
pub(super) fn links_to_wikilinks(
    markdown: &str,
    targets: &BTreeMap<String, LinkTarget>,
) -> (String, Vec<String>) {
    let mut out = String::with_capacity(markdown.len());
    let mut kept = Vec::new();
    let mut fence: Option<String> = None;
    for line in markdown.split_inclusive('\n') {
        if let Some(marker) = fence_marker(line) {
            match &fence {
                Some(open) if marker.starts_with(open.as_str()) => fence = None,
                Some(_) => {}
                None => fence = Some(marker),
            }
            out.push_str(line);
            continue;
        }
        if fence.is_some() {
            out.push_str(line);
            continue;
        }
        rewrite_line(line, targets, &mut out, &mut kept);
    }
    (out, kept)
}

/// One line, with inline code spans left alone.
fn rewrite_line(
    line: &str,
    targets: &BTreeMap<String, LinkTarget>,
    out: &mut String,
    kept: &mut Vec<String>,
) {
    let bytes = line.as_bytes();
    let mut index = 0;
    let mut plain_start = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'\\' => index += 2,
            b'`' => {
                let run = bytes[index..]
                    .iter()
                    .take_while(|byte| **byte == b'`')
                    .count();
                let ticks = "`".repeat(run);
                match line[index + run..].find(&ticks) {
                    Some(close) => index = index + run + close + run,
                    None => index += run,
                }
            }
            b'[' => {
                if let Some((end, replacement, kept_id)) = link_at(line, index, targets) {
                    out.push_str(&line[plain_start..index]);
                    out.push_str(&replacement);
                    kept.extend(kept_id);
                    index = end;
                    plain_start = end;
                } else {
                    index += 1;
                }
            }
            _ => index += 1,
        }
    }
    out.push_str(&line[plain_start..line.len().min(bytes.len())]);
}

/// The `rpg:page:` link starting at `start`, if one does: where it ends and
/// what replaces it (itself, when its page is not pulled).
fn link_at(
    line: &str,
    start: usize,
    targets: &BTreeMap<String, LinkTarget>,
) -> Option<(usize, String, Option<String>)> {
    let bytes = line.as_bytes();
    // The link text: up to the first `]` not escaped.
    let mut index = start + 1;
    while index < bytes.len() && bytes[index] != b']' {
        index += if bytes[index] == b'\\' { 2 } else { 1 };
    }
    if index >= bytes.len() {
        return None;
    }
    let text = &line[start + 1..index];
    let rest = &line[index + 1..];
    let target = rest.strip_prefix("(rpg:page:")?;
    let close = target.find(')')?;
    let address = &target[..close];
    let (id, slug) = match address.split_once('#') {
        Some((id, slug)) => (id, Some(slug)),
        None => (address, None),
    };
    if !super::is_valid_id(id) {
        return None;
    }
    let end = index + 1 + "(rpg:page:".len() + close + 1;
    let Some(page) = targets.get(id) else {
        return Some((end, line[start..end].to_string(), Some(id.to_string())));
    };
    let heading = slug.map(|slug| {
        page.headings
            .get(slug)
            .cloned()
            .unwrap_or_else(|| slug.to_string())
    });
    let target_path = page.path.strip_suffix(".md").unwrap_or(&page.path);
    let shown = unescape_markdown(text);
    let wikilink_safe =
        |value: &str| !value.contains(['|', '[', ']', '#', '^']) && !value.contains('\n');
    let mut replacement = String::new();
    if wikilink_safe(&shown) && heading.as_deref().is_none_or(wikilink_safe) {
        replacement.push_str("[[");
        replacement.push_str(target_path);
        if let Some(heading) = &heading {
            let _ = write!(replacement, "#{heading}");
        }
        if heading.is_some() || shown != page.stem() {
            let _ = write!(replacement, "|{shown}");
        }
        replacement.push_str("]]");
    } else {
        // Text a wikilink cannot carry: a Markdown link to the note.
        let _ = write!(replacement, "[{text}](<{}", page.path);
        if let Some(slug) = slug {
            let _ = write!(replacement, "#{slug}");
        }
        replacement.push_str(">)");
    }
    Some((end, replacement, None))
}

/// Rewrites file embeds `![[<name>|<size>]]` naming one of `files` (file
/// name to vault path) to embed the vault path, outside code, so a pulled
/// file is found even when its name had to change.
pub(super) fn embeds_to_paths(markdown: &str, files: &BTreeMap<String, String>) -> String {
    if files.is_empty() {
        return markdown.to_string();
    }
    let mut out = String::with_capacity(markdown.len());
    let mut fence: Option<String> = None;
    for line in markdown.split_inclusive('\n') {
        if let Some(marker) = fence_marker(line) {
            match &fence {
                Some(open) if marker.starts_with(open.as_str()) => fence = None,
                Some(_) => {}
                None => fence = Some(marker),
            }
            out.push_str(line);
            continue;
        }
        if fence.is_some() {
            out.push_str(line);
            continue;
        }
        let bytes = line.as_bytes();
        let mut index = 0;
        let mut plain_start = 0;
        while index < bytes.len() {
            match bytes[index] {
                b'\\' => index += 2,
                b'`' => {
                    let run = bytes[index..]
                        .iter()
                        .take_while(|byte| **byte == b'`')
                        .count();
                    let ticks = "`".repeat(run);
                    match line[index + run..].find(&ticks) {
                        Some(close) => index = index + run + close + run,
                        None => index += run,
                    }
                }
                b'!' if line[index..].starts_with("![[") => {
                    let inner_start = index + 3;
                    let Some(close) = line[inner_start..].find("]]") else {
                        index += 1;
                        continue;
                    };
                    let inner = &line[inner_start..inner_start + close];
                    let (name, suffix) = match inner.split_once('|') {
                        Some((name, suffix)) => (name, Some(suffix)),
                        None => (inner, None),
                    };
                    let end = inner_start + close + 2;
                    match files.get(name) {
                        Some(path) if path != name => {
                            out.push_str(&line[plain_start..index]);
                            out.push_str("![[");
                            out.push_str(path);
                            if let Some(suffix) = suffix {
                                out.push('|');
                                out.push_str(suffix);
                            }
                            out.push_str("]]");
                            plain_start = end;
                        }
                        _ => {}
                    }
                    index = end;
                }
                _ => index += 1,
            }
        }
        out.push_str(&line[plain_start.min(line.len())..]);
    }
    out
}

/// Link text without Markdown's backslash escapes.
fn unescape_markdown(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut characters = text.chars().peekable();
    while let Some(character) = characters.next() {
        if character == '\\' {
            if let Some(next) = characters.peek().copied() {
                if next.is_ascii_punctuation() {
                    out.push(next);
                    characters.next();
                    continue;
                }
            }
        }
        out.push(character);
    }
    out
}

/// The audience tag a pulled note carries, from the page's computed readers:
/// only a page every reader of the wiki reads is the players'. A page for
/// GMs or for named members is the GMs', so it can never be published to
/// players by accident.
#[must_use]
pub(super) fn audience_tag(readers: &str) -> &'static str {
    if readers == "all" {
        "audience/players"
    } else {
        "audience/gm"
    }
}

/// The note for a page: frontmatter (`title` when the file name cannot
/// carry it, `kind` from the page type, the audience tag) and the body.
pub(super) fn render_note(
    title: &str,
    stem: &str,
    page_type: &str,
    readers: &str,
    body: &str,
) -> String {
    let mut frontmatter = yaml_serde::Mapping::new();
    if title != stem {
        frontmatter.insert("title".into(), title.into());
    }
    if !page_type.is_empty() {
        frontmatter.insert("kind".into(), page_type.into());
    }
    frontmatter.insert(
        "tags".into(),
        yaml_serde::Value::Sequence(vec![audience_tag(readers).into()]),
    );
    let yaml = vulcan_core::frontmatter_yaml::to_string(&frontmatter).unwrap_or_default();
    let mut note = format!("---\n{yaml}---\n");
    if !body.is_empty() {
        note.push('\n');
        note.push_str(body);
        if !body.ends_with('\n') {
            note.push('\n');
        }
    }
    note
}

/// The top-level `kind` of a note's frontmatter when it is a plain value on
/// one line: the line's byte range, without its line ending, and the value.
fn kind_line(note: &str) -> Option<(std::ops::Range<usize>, String)> {
    let mut lines = note.split_inclusive('\n');
    let mut offset = lines
        .next()
        .filter(|line| line.trim_end() == "---")
        .map(str::len)?;
    let mut found = None;
    for line in lines {
        let text = line.trim_end_matches(['\r', '\n']);
        if text.trim_end() == "---" {
            return found;
        }
        if text.starts_with("kind:") {
            let value = yaml_serde::from_str::<BTreeMap<String, String>>(text)
                .ok()
                .and_then(|mut map| map.remove("kind"))?;
            found = Some((offset..offset + text.len(), value));
        }
        offset += line.len();
    }
    None
}

/// Takes a changed page type into both sides of a merge, so it is set on its
/// own and never overlaps local edits on the lines beside it. `base` and
/// `rendered` are the note as last pulled and as it is now. Returns the local
/// note and the base to merge, or `None` when the type is the same or the
/// local note changed or dropped `kind` itself, which the merge settles.
pub(super) fn take_page_type(local: &str, base: &str, rendered: &str) -> Option<(String, String)> {
    let retyped_base = retyped(base, rendered)?;
    let (_, old) = kind_line(base)?;
    let (_, new) = kind_line(rendered)?;
    let (range, held) = kind_line(local)?;
    if held == new {
        return Some((local.to_string(), retyped_base));
    }
    if held != old {
        return None;
    }
    // Keeps the line's own quoting and comment where that reads back right.
    let line = &local[range.clone()];
    let (key, value) = line.split_at("kind:".len());
    let mut replaced = format!("{key}{}", value.replacen(&old, &new, 1));
    if kind_line(&format!("---\n{replaced}\n---\n")).map(|(_, kind)| kind) != Some(new) {
        replaced = rendered[kind_line(rendered)?.0].to_string();
    }
    let mut local = local.to_string();
    local.replace_range(range, &replaced);
    Some((local, retyped_base))
}

/// Whether the page's type is all that changed between two renderings.
pub(super) fn only_page_type_changed(base: &str, rendered: &str) -> bool {
    retyped(base, rendered).is_some_and(|base| base == rendered)
}

/// `base` with the `kind` line of `rendered`, where the types differ.
fn retyped(base: &str, rendered: &str) -> Option<String> {
    let (old, before) = kind_line(base)?;
    let (new, now) = kind_line(rendered)?;
    if before == now {
        return None;
    }
    let mut changed = base.to_string();
    changed.replace_range(old, &rendered[new]);
    Some(changed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_type_is_taken_alone_unless_the_note_changed_it() {
        let note = |kind: &str| format!("---\nkind: {kind}\ntags:\n- audience/gm\n---\n\nText.\n");
        let (base, rendered) = (note("article"), note("links"));
        assert!(only_page_type_changed(&base, &rendered));
        assert!(!only_page_type_changed(&base, &base));
        assert!(!only_page_type_changed(
            &base,
            &rendered.replace("Text", "Other")
        ));
        for (local, expected) in [
            ("article\nmine: 1", "links\nmine: 1"),
            ("\"article\" # mine", "\"links\" # mine"),
            ("'links'", "'links'"),
        ] {
            assert_eq!(
                take_page_type(&note(local), &base, &rendered),
                Some((note(expected), rendered.clone())),
                "{local}"
            );
        }
        // Changed or dropped here, or nothing to take.
        assert_eq!(take_page_type(&note("place"), &base, &rendered), None);
        assert_eq!(take_page_type("Text.\n", &base, &rendered), None);
        assert_eq!(
            take_page_type("---\nkind: article\n", &base, &rendered),
            None
        );
        assert_eq!(take_page_type(&note("article"), &base, &base), None);
        // A `kind:` in the body is text.
        assert_eq!(
            take_page_type("---\na: 1\n---\nkind: article\n", &base, &rendered),
            None
        );
    }

    #[test]
    fn file_embeds_point_at_the_pulled_files_outside_code() {
        let files = BTreeMap::from([("map.jpg".to_string(), "Review/_files/map.jpg".to_string())]);
        let markdown = "![[map.jpg|300]] and ![[other.png]]\n`![[map.jpg]]`\n```\n![[map.jpg]]\n```\n![[map.jpg]]\n";
        assert_eq!(
            embeds_to_paths(markdown, &files),
            "![[Review/_files/map.jpg|300]] and ![[other.png]]\n`![[map.jpg]]`\n```\n![[map.jpg]]\n```\n![[Review/_files/map.jpg]]\n"
        );
        assert_eq!(embeds_to_paths(markdown, &BTreeMap::new()), markdown);
    }

    fn targets() -> BTreeMap<String, LinkTarget> {
        let mut targets = BTreeMap::new();
        targets.insert(
            "p1".to_string(),
            LinkTarget {
                path: "Review/People & places/Redmond Barrens.md".to_string(),
                headings: headings_by_slug("## Gangs\n\nText.\n\n### Die Straße\n"),
            },
        );
        targets
    }

    #[test]
    fn slugs_match_rpg_engines_heading_slug() {
        assert_eq!(heading_slug("  Gangs "), "gangs");
        assert_eq!(heading_slug("Die Straße ist groß!"), "die-straße-ist-groß");
        assert_eq!(heading_slug("A/B: c_d-e"), "ab-c_d-e");
        assert_eq!(heading_slug(&"x".repeat(150)).len(), 100);
    }

    #[test]
    fn titles_become_portable_names() {
        assert_eq!(path_segment("People & places"), "People & places");
        assert_eq!(path_segment("A/B: c?"), "A_B_ c_");
        assert_eq!(path_segment("[[x]] #tag ^id"), "__x__ _tag _id");
        assert_eq!(path_segment(" .hidden. "), "hidden");
        assert_eq!(path_segment("..."), "Untitled");
    }

    #[test]
    fn links_to_pulled_pages_become_wikilinks_with_headings() {
        let (text, kept) = links_to_wikilinks(
            "See [Redmond Barrens](rpg:page:p1) and its [gangs](rpg:page:p1#gangs).\n\
             Also [the street](rpg:page:p1#die-straße) and [Other](rpg:page:p9#x).\n",
            &targets(),
        );
        assert_eq!(
            text,
            "See [[Review/People & places/Redmond Barrens]] and its \
             [[Review/People & places/Redmond Barrens#Gangs|gangs]].\n\
             Also [[Review/People & places/Redmond Barrens#Die Straße|the street]] and \
             [Other](rpg:page:p9#x).\n"
        );
        assert_eq!(kept, vec!["p9".to_string()]);
    }

    #[test]
    fn renamed_text_gets_an_alias_and_unsafe_text_a_markdown_link() {
        let (text, _) = links_to_wikilinks(
            "[the Barrens](rpg:page:p1) [a \\| b](rpg:page:p1) [x](rpg:page:p1#unknown-heading)\n",
            &targets(),
        );
        assert_eq!(
            text,
            "[[Review/People & places/Redmond Barrens|the Barrens]] \
             [a \\| b](<Review/People & places/Redmond Barrens.md>) \
             [[Review/People & places/Redmond Barrens#unknown-heading|x]]\n"
        );
    }

    #[test]
    fn code_and_other_links_are_left_alone() {
        let source = "`[x](rpg:page:p1)` [rule](rpg:rule:sr5:weapon/x) [web](https://x)\n\
                      ```\n[x](rpg:page:p1)\n```\n";
        let (text, kept) = links_to_wikilinks(source, &targets());
        assert_eq!(text, source);
        assert!(kept.is_empty());
    }

    #[test]
    fn notes_carry_title_kind_and_a_safe_audience_tag() {
        let note = render_note("A/B", "A_B", "recap", "all", "Body.\n");
        assert_eq!(
            note,
            "---\ntitle: A/B\nkind: recap\ntags:\n  - audience/players\n---\n\nBody.\n"
        );
        let gm = render_note("Secret", "Secret", "article", "restricted", "");
        assert_eq!(gm, "---\nkind: article\ntags:\n  - audience/gm\n---\n");
        assert_eq!(audience_tag("some"), "audience/gm");
    }
}

/// The tags written in Markdown outside code, with their 1-based lines,
/// each once: what rpg-engine reports as `literal.tag`.
pub(super) fn literal_tags(markdown: &str) -> Vec<(u64, String)> {
    static TAG: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?:^|\s)#([\p{L}\p{N}_/-]*[\p{L}_/-][\p{L}\p{N}_/-]*)")
            .expect("pattern is valid")
    });
    let mut tags: Vec<(u64, String)> = Vec::new();
    let mut fence: Option<&str> = None;
    for (number, line) in markdown.lines().enumerate() {
        let trimmed = line.trim_start();
        let marker = ["```", "~~~"]
            .into_iter()
            .find(|marker| trimmed.starts_with(marker));
        match (fence, marker) {
            (None, Some(marker)) => fence = Some(marker),
            (Some(open), Some(marker)) if open == marker => fence = None,
            (None, None) => {
                // Inline code spans are not tags.
                let text = line.split('`').step_by(2).collect::<Vec<_>>().join(" ");
                for captures in TAG.captures_iter(&text) {
                    let tag = captures[1].trim_end_matches('/').to_string();
                    if !tags.iter().any(|(_, seen)| *seen == tag) {
                        tags.push((number as u64 + 1, tag));
                    }
                }
            }
            _ => {}
        }
    }
    tags
}

/// `markdown` with its tags outside code escaped (`\#tag`): how
/// rpg-engine's canonical form keeps a literal tag.
pub(super) fn escape_literal_tags(markdown: &str) -> String {
    static TAG: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(^|\s)#([\p{L}\p{N}_/-]*[\p{L}_/-][\p{L}\p{N}_/-]*)")
            .expect("pattern is valid")
    });
    let mut out = String::with_capacity(markdown.len());
    let mut fence: Option<&str> = None;
    for line in markdown.split_inclusive('\n') {
        let trimmed = line.trim_start();
        let marker = ["```", "~~~"]
            .into_iter()
            .find(|marker| trimmed.starts_with(marker));
        match (fence, marker) {
            (None, Some(marker)) => {
                fence = Some(marker);
                out.push_str(line);
            }
            (Some(open), Some(marker)) if open == marker => {
                fence = None;
                out.push_str(line);
            }
            (None, None) => {
                let escaped = line
                    .split('`')
                    .enumerate()
                    .map(|(index, part)| {
                        if index % 2 == 0 {
                            TAG.replace_all(part, "${1}\\#${2}").into_owned()
                        } else {
                            part.to_string()
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("`");
                out.push_str(&escaped);
            }
            _ => out.push_str(line),
        }
    }
    out
}

#[cfg(test)]
mod literal_tag_tests {
    #[test]
    fn literal_tags_are_escaped_outside_code() {
        assert_eq!(
            escape_literal_tags("Next #audience/gm, `#code` #2\n```\n#x\n```\n"),
            "Next \\#audience/gm, `#code` #2\n```\n#x\n```\n"
        );
    }

    use super::{escape_literal_tags, literal_tags};

    #[test]
    fn tags_outside_code_are_found_once_with_their_line() {
        let markdown = "# Heading\n\nA #lorebook/x and #audience/gm, #2 and #lorebook/x.\n`#code` here\n```\n#fenced\n```\nissue#5 #end\n";
        assert_eq!(
            literal_tags(markdown),
            vec![
                (3, "lorebook/x".to_string()),
                (3, "audience/gm".to_string()),
                (8, "end".to_string()),
            ]
        );
    }
}
