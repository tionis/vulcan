use super::*;
use crate::parser::tree::{parse_fragment_tree, parse_tree, EmbedSyntax};

/// Resolves `[[Name]]` to `Name.md` when the name is in `notes`, else
/// marks it unresolved; external links stay as written.
struct TestContext {
    notes: Vec<&'static str>,
}

impl EmitContext for TestContext {
    fn link(&mut self, link: &Link) -> LinkTarget {
        if link.destination.contains(':') {
            return LinkTarget::External(link.destination.clone());
        }
        let path = link.destination.split('#').next().unwrap_or_default();
        if self.notes.contains(&path) {
            LinkTarget::Internal(format!("{path}.md"))
        } else {
            LinkTarget::Unresolved
        }
    }

    fn image_source(&mut self, image: &Image) -> Option<String> {
        Some(image.destination.clone())
    }

    fn embed(&mut self, embed: &Embed, _range: &Range<usize>, block: bool) -> SafeHtml {
        let tag = if block { "div" } else { "span" };
        let kind = match embed.syntax {
            EmbedSyntax::Wiki => "wiki",
            EmbedSyntax::Markdown => "markdown",
        };
        let mut html = format!("<{tag} class=\"embed-{kind}\">");
        push_text(&mut html, &embed.destination);
        html.push_str("</");
        html.push_str(tag);
        html.push('>');
        SafeHtml::trusted(html)
    }

    fn tag_href(&mut self, tag: &str) -> Option<String> {
        (tag == "linked").then(|| "tags/linked/".to_string())
    }
}

fn render_with(source: &str, options: &EmitOptions<'_>) -> Emitted {
    let tree = parse_tree(source);
    let mut context = TestContext {
        notes: vec!["Known"],
    };
    let emitted = emit(&tree, &[], &mut context, options);
    assert_document_policy_holds(&emitted.html);
    emitted
}

fn render(source: &str) -> String {
    render_with(source, &EmitOptions::default()).html
}

/// The emitter's output passes a whole-document sanitizer that allows only
/// what the emitter writes unchanged: nothing it emits is active content,
/// and its escaping is the serializer's.
fn assert_document_policy_holds(html: &str) {
    let mut policy = ammonia::Builder::default();
    policy
        .link_rel(None)
        .add_tags([
            "details", "summary", "mark", "section", "input", "sup", "del", "span", "div", "pre",
        ])
        .add_generic_attributes([
            "class",
            "id",
            "data-line",
            "data-callout",
            "data-callout-fold",
            "data-task",
            "data-site-math",
            "data-site-mermaid-source",
        ])
        .add_tag_attributes("a", ["rel", "title"])
        .add_tag_attributes("details", ["open"])
        .add_tag_attributes("input", ["type", "checked", "disabled"])
        .add_tag_attributes("ol", ["start"])
        .add_tag_attributes("img", ["title"])
        .url_schemes(["http", "https", "mailto"].into_iter().collect());
    assert_eq!(
        policy.clean(html).to_string(),
        html,
        "document policy changed the output"
    );
}

#[test]
fn text_and_attributes_are_escaped() {
    let html = render("a <b & \"c\" [x](https://e.org/?a=1&b=\"2\" \"t\\\"itle\")");
    assert_eq!(
        html,
        "<p>a &lt;b &amp; \"c\" <a class=\"external-link\" href=\"https://e.org/?a=1&amp;b=&quot;2&quot;\" rel=\"noopener nofollow\" title=\"t&quot;itle\">x</a></p>\n"
    );
}

#[test]
fn unsafe_url_schemes_render_the_text_alone() {
    assert_eq!(
        render("[x](javascript:alert(1)) [y](data:text/html,hi) ![i](javascript:x)"),
        "<p>x y i</p>\n"
    );
    assert!(!safe_url("JavaScript:alert(1)"));
    assert!(!safe_url(" https://e.org"));
    assert!(!safe_url("tel:123"));
    assert!(safe_url("Folder/Note.md#h-x"));
    assert!(safe_url("a/b:c"));
    assert!(safe_url("mailto:x@e.org"));
}

#[test]
fn raw_html_is_sanitized_as_balanced_elements_around_markdown() {
    assert_eq!(
        render("a <span class=x onclick=y>in *em*</span> b"),
        "<p>a <span class=\"x\">in <em>em</em></span> b</p>\n"
    );
    assert_eq!(
        render("<details>\n\nmd *x*\n\n</details>\n\nafter"),
        "<details>\n<p>md <em>x</em></p>\n</details>\n<p>after</p>\n"
    );
    assert_eq!(render("<script>alert(1)</script>\n\nok"), "\n<p>ok</p>\n");
    assert_eq!(
        render("x <a href=\"javascript:alert(1)\">y</a>"),
        "<p>x <a rel=\"noopener noreferrer\">y</a></p>\n"
    );
}

#[test]
fn markdown_inside_an_unclosed_attribute_cannot_escape_it() {
    // The tag never closes, so the paragraphs after it are text.
    let html = render("<div title=\"a\n\nb\" onmouseover=\"alert(1)\">\n\n**c**");
    assert!(
        html.contains("<p>b\" onmouseover=\"alert(1)\"&gt;</p>"),
        "{html}"
    );
    // An open element whose attribute swallows the slot: each tag is
    // sanitized alone and the Markdown stays outside the attribute.
    let html = render("<div><span title=\"a\n\n**b** onmouseover=x\n\n</div>\n\nafter");
    assert!(
        html.contains("<p><strong>b</strong> onmouseover=x</p>"),
        "{html}"
    );
    assert!(html.ends_with("<p>after</p>\n"), "{html}");
}

#[test]
fn an_unclosed_raw_text_element_keeps_the_text_after_it() {
    let html = render("a thread \"Reminder: <title>\" from `reminders`, *kept*");
    assert!(!html.contains("vulcan-slot"), "{html}");
    assert!(
        html.contains("<code>reminders</code>, <em>kept</em>"),
        "{html}"
    );
    let html = render("<script>\n\n**x**\n\n</script>");
    assert!(
        !html.contains("vulcan-slot") && !html.contains("<script"),
        "{html}"
    );
}

#[test]
fn forged_slots_are_dropped() {
    let html = render(
        "<span><vulcan-slot data-n=\"00000000000000000000000000-0\"></vulcan-slot>*x*</span>",
    );
    assert!(!html.contains("vulcan-slot"), "{html}");
    assert!(html.contains("<em>x</em>"), "{html}");
}

#[test]
fn raw_html_policies() {
    let tree = parse_tree("a <span onclick=x>b</span>");
    let passthrough = emit(
        &tree,
        &[],
        &mut TestContext { notes: vec![] },
        &EmitOptions {
            raw_html: HtmlRawHtmlPolicy::Passthrough,
            ..EmitOptions::default()
        },
    );
    assert_eq!(passthrough.html, "<p>a <span onclick=x>b</span></p>\n");
    let stripped = emit(
        &tree,
        &[],
        &mut TestContext { notes: vec![] },
        &EmitOptions {
            raw_html: HtmlRawHtmlPolicy::Strip,
            ..EmitOptions::default()
        },
    );
    assert_eq!(stripped.html, "<p>a b</p>\n");
    assert_eq!(stripped.raw_html_tags, 2);
    assert_eq!(stripped.raw_html_stripped, 2);
}

#[test]
fn heading_ids_are_unicode_slugs_with_numbered_repeats() {
    let emitted = render_with(
        "# Café Über-Größe!\n\n## Café Über-Größe\n\n## 日本語 見出し\n\n## ?!",
        &EmitOptions::default(),
    );
    let ids = emitted
        .headings
        .iter()
        .map(|heading| heading.id.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        ids,
        [
            "h-café-über-größe",
            "h-café-über-größe-1",
            "h-日本語-見出し",
            "h-section"
        ]
    );
    assert_eq!(heading_id("A  B\tc"), "h-a-b-c");
    assert!(emitted
        .html
        .starts_with("<h1 id=\"h-café-über-größe\">Café Über-Größe!</h1>"));
}

#[test]
fn embedded_ids_are_namespaced_and_stay_out_of_the_outline() {
    let emitted = render_with(
        "## Title\n\nx[^a]\n\n[^a]: note",
        &EmitOptions {
            id_namespace: Some("e1"),
            ..EmitOptions::default()
        },
    );
    assert!(emitted.headings.is_empty());
    assert!(
        emitted.html.contains("<h2 id=\"h-e1.title\">"),
        "{}",
        emitted.html
    );
    assert!(emitted.html.contains("href=\"#fn-e1.1\" id=\"fnref-e1.1\""));
    assert!(emitted.html.contains("<li id=\"fn-e1.1\">"));
}

#[test]
fn callouts_render_foldable_ones_as_details() {
    assert_eq!(
        render("> [!tip]- Hint *x*\n> body"),
        "<details class=\"callout\" data-callout=\"tip\" data-callout-fold=\"-\"><summary class=\"callout-title\"><span class=\"callout-title-inner\">Hint <em>x</em></span></summary><div class=\"callout-content\">\n<p>body</p>\n</div></details>\n"
    );
    assert_eq!(
        render("> [!warning]\n> careful"),
        "<div class=\"callout\" data-callout=\"warning\"><div class=\"callout-title\"><div class=\"callout-title-inner\">Warning</div></div><div class=\"callout-content\">\n<p>careful</p>\n</div></div>\n"
    );
    assert!(render("> [!note]+\n> open").contains("data-callout-fold=\"+\" open=\"\""));
}

#[test]
fn links_tags_embeds_and_images() {
    assert_eq!(
        render("[[Known]] [[Missing|gone]] #linked #plain ![[Other]] ![[pic.png|20x10]] ![a](p.png \"t\")"),
        concat!(
            "<p><a class=\"internal-link\" href=\"Known.md\">Known</a> ",
            "<a class=\"internal-link is-unresolved\">gone</a> ",
            "<a class=\"tag\" href=\"tags/linked/\">#linked</a> <span class=\"tag\">#plain</span></p>\n",
            "<div class=\"embed-wiki\">Other</div>\n",
            "<p><span class=\"embed-wiki\">pic.png</span> <img src=\"p.png\" alt=\"a\" title=\"t\"></p>\n",
        )
    );
}

#[test]
fn tasks_tables_highlights_and_anchors() {
    assert_eq!(
        render("- [ ] open\n- [/] doing ^d\n- plain"),
        "<ul class=\"contains-task-list\">\n<li class=\"task-list-item\" data-task=\"\"><input type=\"checkbox\" class=\"task-list-item-checkbox\" disabled=\"\"> open</li>\n<li id=\"^d\" class=\"task-list-item\" data-task=\"/\"><input type=\"checkbox\" class=\"task-list-item-checkbox\" disabled=\"\" checked=\"\"> doing</li>\n<li>plain</li>\n</ul>\n"
    );
    assert_eq!(
        render("| a | b |\n|:-:|--:|\n| ==x== | y |\n\n^t"),
        "<table id=\"^t\">\n<thead>\n<tr><th class=\"align-center\">a</th><th class=\"align-right\">b</th></tr>\n</thead>\n<tbody>\n<tr><td class=\"align-center\"><mark>x</mark></td><td class=\"align-right\">y</td></tr>\n</tbody>\n</table>\n"
    );
}

#[test]
fn block_elements_carry_source_lines() {
    let source = "---\na: 1\n---\n# T\n\npara\n\n- one\n- two\n\n```rust\nx\n```";
    let html = render_with(
        source,
        &EmitOptions {
            lines: Some(source),
            ..EmitOptions::default()
        },
    )
    .html;
    assert_eq!(
        html,
        "<h1 id=\"h-t\" data-line=\"3\">T</h1>\n<p data-line=\"5\">para</p>\n<ul data-line=\"7\">\n<li data-line=\"7\">one</li>\n<li data-line=\"8\">two</li>\n</ul>\n<pre data-line=\"10\"><code class=\"language-rust\">x\n</code></pre>\n"
    );
}

#[test]
fn line_breaks_follow_strict_line_breaks() {
    assert_eq!(render("a\nb"), "<p>a<br>\nb</p>\n");
    let strict = render_with(
        "a\nb",
        &EmitOptions {
            strict_line_breaks: true,
            ..EmitOptions::default()
        },
    );
    assert_eq!(strict.html, "<p>a\nb</p>\n");
}

#[test]
fn math_mermaid_and_footnotes() {
    let html = render("$x<y$ and\n\n```mermaid\ngraph\n```\n\nref[^n] [^missing]\n\n[^n]: *note*");
    assert!(
        html.contains("<span class=\"math math-inline\" data-site-math=\"inline\">x&lt;y</span>")
    );
    assert!(html.contains("<pre data-site-mermaid-source=\"true\"><code class=\"language-mermaid\">graph\n</code></pre>"));
    assert!(html.contains(
        "ref<sup class=\"footnote-ref\"><a href=\"#fn-1\" id=\"fnref-1\">1</a></sup> [^missing]"
    ));
    assert!(html.contains("<li id=\"fn-1\">\n<p><em>note</em></p>\n<a href=\"#fnref-1\" class=\"footnote-backref\">↩</a>\n</li>"));
}

#[test]
fn comments_never_render() {
    let html = render("a %%secret [[Known]]%% b\n\n%% open\nhidden");
    assert_eq!(html, "<p>a  b</p>\n");
}

#[test]
fn fragments_render_without_frontmatter_handling() {
    let tree = parse_fragment_tree("---\nnot: frontmatter\n---");
    let html = emit(
        &tree,
        &[],
        &mut TestContext { notes: vec![] },
        &EmitOptions::default(),
    )
    .html;
    assert!(html.starts_with("<hr>"), "{html}");
}

#[test]
fn pathological_nesting_emits() {
    let html = render(&(">".repeat(50_000) + " deep"));
    assert!(html.contains("deep"));
    let html = render(&("*".repeat(30_000) + "x" + &"*".repeat(30_000)));
    assert!(html.contains('x'));
}
