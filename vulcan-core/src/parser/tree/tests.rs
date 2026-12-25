//! Golden cases for the document tree: each source against a dump of its
//! tree, ranges as `start..end` of the original source.

use std::fmt::Write as _;

use super::*;

fn dump(tree: &DocumentTree) -> String {
    let mut out = String::new();
    if let Some(range) = &tree.frontmatter {
        writeln!(out, "frontmatter {range:?}").unwrap();
    }
    for comment in &tree.comments {
        writeln!(out, "comment {comment:?}").unwrap();
    }
    for block in &tree.blocks {
        dump_block(block, 0, &mut out);
    }
    for footnote in &tree.footnotes {
        writeln!(out, "footnote {:?} {:?}", footnote.label, footnote.range).unwrap();
        for block in &footnote.blocks {
            dump_block(block, 1, &mut out);
        }
    }
    out
}

fn dump_block(block: &Block, depth: usize, out: &mut String) {
    let pad = "  ".repeat(depth);
    let anchor = block
        .anchor
        .as_ref()
        .map_or_else(String::new, |anchor| format!(" ^{anchor}"));
    let range = &block.range;
    match &block.kind {
        BlockKind::Paragraph(inlines) => {
            writeln!(out, "{pad}paragraph {range:?}{anchor}").unwrap();
            dump_inlines(inlines, depth + 1, out);
        }
        BlockKind::Plain(inlines) => {
            writeln!(out, "{pad}plain {range:?}{anchor}").unwrap();
            dump_inlines(inlines, depth + 1, out);
        }
        BlockKind::Heading { level, content } => {
            writeln!(out, "{pad}heading {level} {range:?}{anchor}").unwrap();
            dump_inlines(content, depth + 1, out);
        }
        BlockKind::Quote(blocks) => {
            writeln!(out, "{pad}quote {range:?}{anchor}").unwrap();
            for block in blocks {
                dump_block(block, depth + 1, out);
            }
        }
        BlockKind::Callout(callout) => {
            writeln!(
                out,
                "{pad}callout {} {:?} {range:?}{anchor}",
                callout.kind, callout.fold
            )
            .unwrap();
            writeln!(out, "{pad}  title").unwrap();
            dump_inlines(&callout.title, depth + 2, out);
            for block in &callout.body {
                dump_block(block, depth + 1, out);
            }
        }
        BlockKind::Code { info, text } => {
            writeln!(out, "{pad}code {info:?} {text:?} {range:?}{anchor}").unwrap();
        }
        BlockKind::Html(html) => writeln!(out, "{pad}html {html:?} {range:?}").unwrap(),
        BlockKind::List { start, items } => {
            writeln!(out, "{pad}list {start:?} {range:?}{anchor}").unwrap();
            for item in items {
                let anchor = item
                    .anchor
                    .as_ref()
                    .map_or_else(String::new, |anchor| format!(" ^{anchor}"));
                writeln!(out, "{pad}  item {:?} {:?}{anchor}", item.task, item.range).unwrap();
                for block in &item.blocks {
                    dump_block(block, depth + 2, out);
                }
            }
        }
        BlockKind::Table { head, rows, .. } => {
            writeln!(out, "{pad}table {range:?}{anchor}").unwrap();
            for (index, row) in std::iter::once(head).chain(rows).enumerate() {
                writeln!(out, "{pad}  row {index}").unwrap();
                for cell in row {
                    writeln!(out, "{pad}    cell {:?}", cell.range).unwrap();
                    dump_inlines(&cell.content, depth + 3, out);
                }
            }
        }
        BlockKind::Rule => writeln!(out, "{pad}rule {range:?}").unwrap(),
        BlockKind::Rendered(index) => writeln!(out, "{pad}rendered {index} {range:?}").unwrap(),
        BlockKind::Embed(embed) => {
            writeln!(out, "{pad}embed {embed:?} {range:?}{anchor}").unwrap();
        }
    }
}

fn dump_inlines(inlines: &[Inline], depth: usize, out: &mut String) {
    let pad = "  ".repeat(depth);
    for inline in inlines {
        let range = &inline.range;
        match &inline.kind {
            InlineKind::Text(text) => writeln!(out, "{pad}text {text:?} {range:?}").unwrap(),
            InlineKind::Code(code) => writeln!(out, "{pad}code {code:?} {range:?}").unwrap(),
            InlineKind::Math { display, tex } => {
                writeln!(out, "{pad}math {display} {tex:?} {range:?}").unwrap();
            }
            InlineKind::Html(html) => writeln!(out, "{pad}html {html:?} {range:?}").unwrap(),
            InlineKind::SoftBreak => writeln!(out, "{pad}softbreak {range:?}").unwrap(),
            InlineKind::HardBreak => writeln!(out, "{pad}hardbreak {range:?}").unwrap(),
            InlineKind::Emphasis(children)
            | InlineKind::Strong(children)
            | InlineKind::Strikethrough(children)
            | InlineKind::Highlight(children) => {
                let name = match &inline.kind {
                    InlineKind::Emphasis(_) => "emphasis",
                    InlineKind::Strong(_) => "strong",
                    InlineKind::Strikethrough(_) => "strikethrough",
                    _ => "highlight",
                };
                writeln!(out, "{pad}{name} {range:?}").unwrap();
                dump_inlines(children, depth + 1, out);
            }
            InlineKind::Link(link) => {
                writeln!(
                    out,
                    "{pad}link {:?} {:?} display={} {range:?}",
                    link.syntax, link.destination, link.has_display
                )
                .unwrap();
                dump_inlines(&link.content, depth + 1, out);
            }
            InlineKind::Image(image) => writeln!(out, "{pad}image {image:?} {range:?}").unwrap(),
            InlineKind::Embed(embed) => writeln!(out, "{pad}embed {embed:?} {range:?}").unwrap(),
            InlineKind::Tag(tag) => writeln!(out, "{pad}tag {tag:?} {range:?}").unwrap(),
            InlineKind::Rendered(index) => {
                writeln!(out, "{pad}rendered {index} {range:?}").unwrap();
            }
            InlineKind::FootnoteReference(label) => {
                writeln!(out, "{pad}footnote-ref {label:?} {range:?}").unwrap();
            }
        }
    }
}

#[track_caller]
fn golden(source: &str, expected: &str) {
    let actual = dump(&parse_tree(source));
    assert_eq!(
        actual.trim_end(),
        expected.trim(),
        "\nsource: {source:?}\nactual:\n{actual}"
    );
}

#[test]
fn comments_are_removed_with_original_offsets() {
    golden(
        "a %%hidden%% b\n\n%%\nblock\n%%\nc",
        r#"
comment 2..12
comment 16..27
paragraph 0..15
  text "a  b" 0..14
paragraph 28..29
  text "c" 28..29
"#,
    );
}

#[test]
fn an_unclosed_comment_hides_the_rest() {
    golden(
        "visible\n\n%% open\n\nsecret [[Link]]",
        r#"
comment 9..33
paragraph 0..8
  text "visible" 0..7
"#,
    );
}

#[test]
fn markers_in_code_math_and_urls_are_not_comments() {
    golden(
        "`50%%` $a %% b$ [x](https://e.org/%%20)",
        r#"
paragraph 0..39
  code "50%%" 0..6
  text " " 6..7
  math false "a %% b" 7..15
  text " " 15..16
  link Markdown "https://e.org/%%20" display=true 16..39
    text "x" 17..18
"#,
    );
}

#[test]
fn callouts_with_fold_state_titles_and_nesting() {
    golden(
        "> [!Note]- Title **b**\n> body\n>\n> > [!tip]\n> > inner",
        r#"
callout note Closed 0..52
  title
    text "Title " 11..17
    strong 17..22
      text "b" 19..20
  paragraph 25..30
    text "body" 25..29
  callout tip None 34..52
    title
    paragraph 47..52
      text "inner" 47..52
"#,
    );
}

#[test]
fn callouts_in_lists_and_with_lazy_continuation() {
    golden(
        "- item\n  > [!warning] Careful\n  > one\n  two",
        r#"
list None 0..43
  item None 0..43
    plain 2..6
      text "item" 2..6
    callout warning None 9..43
      title
        text "Careful" 22..29
      paragraph 34..43
        text "one" 34..37
        softbreak 37..38
        text "two" 40..43
"#,
    );
}

#[test]
fn a_quote_without_marker_stays_a_quote() {
    golden(
        "> [!not a callout]\n> text",
        r#"
quote 0..25
  paragraph 2..25
    text "[" 2..3
    text "!not a callout" 3..17
    text "]" 17..18
    softbreak 18..19
    text "text" 21..25
"#,
    );
}

#[test]
fn block_anchors_on_paragraphs_items_and_after_tables() {
    golden(
        "para ^p1\n\n- item ^i1\n\n| t |\n|---|\n| 1 |\n\n^tbl\n\n> quote ^q1",
        r#"
paragraph 0..9 ^p1
  text "para" 0..4
list None 10..22
  item None 10..22 ^i1
    plain 12..20
      text "item" 12..16
table 22..40 ^tbl
  row 0
    cell 23..26
      text "t" 24..25
  row 1
    cell 35..38
      text "1" 36..37
quote 47..58 ^q1
  paragraph 49..58
    text "quote" 49..54
"#,
    );
}

#[test]
fn an_anchor_needs_content_before_it_on_its_line() {
    golden(
        "line\n^id\n\n^lonely",
        r#"
paragraph 0..9 ^lonely
  text "line" 0..4
  softbreak 4..5
  text "^id" 5..8
"#,
    );
}

#[test]
fn highlights_pair_across_siblings_but_not_in_code() {
    golden(
        "==hi **there**== x `==no==` == open",
        r#"
paragraph 0..35
  highlight 0..16
    text "hi " 2..5
    strong 5..14
      text "there" 7..12
  text " x " 16..19
  code "==no==" 19..27
  text " == open" 27..35
"#,
    );
}

#[test]
fn embeds_are_hoisted_and_images_stay_inline() {
    golden(
        "see ![[Note#Head]] and ![[img.png|100x80]] ![[a.png|alt|50]]",
        r#"
paragraph 0..4
  text "see " 0..4
embed Embed { syntax: Wiki, destination: "Note#Head", display: None, size: None } 4..18
paragraph 18..60
  text " and " 18..23
  embed Embed { syntax: Wiki, destination: "img.png", display: None, size: Some(ImageSize { width: 100, height: Some(80) }) } 23..42
  text " " 42..43
  embed Embed { syntax: Wiki, destination: "a.png", display: Some("alt"), size: Some(ImageSize { width: 50, height: None }) } 43..60
"#,
    );
}

#[test]
fn markdown_images_naming_notes_are_embeds() {
    golden(
        "![x](Other.md) ![pic|20](p.png)",
        r#"
embed Embed { syntax: Markdown, destination: "Other.md", display: Some("x"), size: None } 0..14
paragraph 15..31
  image Image { destination: "p.png", title: "", alt: "pic", size: Some(ImageSize { width: 20, height: None }) } 15..31
"#,
    );
}

#[test]
fn wikilinks_in_tables_headings_and_pipes() {
    golden(
        "## See [[Note|alias]]\n\n| a |\n|---|\n| [[x\\|y]] |\n\n[[a|b|c]] and $5 and $10",
        r#"
heading 2 0..22
  text "See " 3..7
  link Wiki "Note" display=true 7..21
    text "alias" 14..19
table 23..48
  row 0
    cell 24..27
      text "a" 25..26
  row 1
    cell 36..46
      link Wiki "x" display=true 37..45
        text "y" 42..43
paragraph 49..73
  link Wiki "a" display=true 49..58
    text "b|c" 53..56
  text " and " 58..63
  text "$" 63..64
  text "5 and " 64..70
  text "$" 70..71
  text "10" 71..73
"#,
    );
}

#[test]
fn tags_become_nodes_except_when_escaped_or_in_links() {
    golden(
        "a #tag/sub and \\#no [[#Head]] [#x](y)",
        r##"
paragraph 0..37
  text "a " 0..2
  tag "tag/sub" 2..10
  text " and " 10..15
  text "#no " 16..20
  link Wiki "#Head" display=false 20..29
    text "#Head" 22..27
  text " " 29..30
  link Markdown "y" display=true 30..37
    text "#x" 31..33
"##,
    );
}

#[test]
fn custom_task_statuses() {
    golden(
        "- [/] doing\n- [x] done\n- [ ] todo\n- [-]\n- [ab] not",
        r#"
list None 0..50
  item Some('/') 0..12
    plain 6..11
      text "doing" 6..11
  item Some('x') 12..23
    plain 18..22
      text "done" 18..22
  item Some(' ') 23..34
    plain 29..33
      text "todo" 29..33
  item Some('-') 34..40
    plain 39..39
  item None 40..50
    plain 42..50
      text "[" 42..43
      text "ab" 43..45
      text "]" 45..46
      text " not" 46..50
"#,
    );
}

#[test]
fn frontmatter_and_a_later_metadata_block() {
    golden(
        "---\ntags: [a]\n---\npara\n\n---\nkey: v\n---\n",
        r#"
frontmatter 0..17
paragraph 18..23
  text "para" 18..22
rule 24..28
heading 2 28..38
  text "key: v" 28..34
"#,
    );
}

#[test]
fn footnotes_are_collected() {
    golden(
        "x[^1]\n\n[^1]: the *note*",
        r#"
paragraph 0..6
  text "x" 0..1
  footnote-ref "1" 1..5
footnote "1" 7..23
  paragraph 13..23
    text "the " 13..17
    emphasis 17..23
      text "note" 18..22
"#,
    );
}

fn walk(blocks: &[Block], depth: &mut usize, deepest: &mut usize) {
    *depth += 1;
    *deepest = (*deepest).max(*depth);
    for block in blocks {
        match &block.kind {
            BlockKind::Quote(children) => walk(children, depth, deepest),
            BlockKind::List { items, .. } => {
                for item in items {
                    walk(&item.blocks, depth, deepest);
                }
            }
            _ => {}
        }
    }
    *depth -= 1;
}

#[test]
fn pathological_nesting_is_flattened_instead_of_exhausting_the_stack() {
    for source in [
        ">".repeat(50_000) + " deep",
        "*".repeat(30_000) + "x" + &"*".repeat(30_000),
        (0..5_000).fold(String::new(), |mut list, depth| {
            list.push_str(&"  ".repeat(depth));
            list.push_str("- item\n");
            list
        }),
        "[".repeat(20_000) + "x" + &"](y)".repeat(20_000),
    ] {
        let tree = parse_tree(&source);
        let mut depth = 0;
        let mut deepest = 0;
        walk(&tree.blocks, &mut depth, &mut deepest);
        assert!(deepest <= 70, "nesting {deepest}");
    }
}
