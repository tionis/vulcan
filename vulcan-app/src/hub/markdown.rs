//! Agent-written Markdown made safe to show: the link rules every surface
//! shares and sanitized HTML for the web app (`docs/specs/hub-attention.md`
//! §7.2 "Links" and §7.3). Agent text never produces markup that acts:
//! raw HTML is shown as text, images are never loaded, and a link is kept
//! only when it is an `http(s)` URL, shown with its host.

use pulldown_cmark::{CowStr, Event, LinkType, Parser, Tag, TagEnd};

/// Where links may point, beyond the open web.
#[derive(Debug, Clone, Copy, Default)]
pub struct LinkPolicy<'a> {
    /// The listener's own origin (`https://hub.example`). Links to it are
    /// kept only below `app_path`, so a post cannot link to a sign-in,
    /// consent or API route of the listener itself.
    pub own_origin: Option<&'a str>,
    /// The web app's path on that origin (`/mcp/app/`).
    pub app_path: Option<&'a str>,
}

/// A link that may be shown, with what the reader is told about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SafeLink {
    /// The address to open: absolute `http(s)`, without user info.
    pub href: String,
    /// The host in ASCII (punycode for international names).
    pub host: String,
    /// Whether the host has a punycode label (`xn--`), which can imitate
    /// another name; surfaces mark it.
    pub punycode: bool,
}

/// Whether `character` is a bidirectional control or a zero-width
/// character, which can disguise where a link goes.
#[must_use]
pub fn is_invisible(character: char) -> bool {
    matches!(
        character,
        '\u{00AD}'
            | '\u{061C}'
            | '\u{180E}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{2069}'
            | '\u{FEFF}'
    )
}

/// `text` without bidirectional controls and zero-width characters.
#[must_use]
pub fn strip_invisible(text: &str) -> String {
    text.chars()
        .filter(|&character| !is_invisible(character))
        .collect()
}

/// The link `raw` may become, or `None` when it must be shown as text: not
/// an absolute `http(s)` URL, or a route of the listener outside its app.
#[must_use]
pub fn safe_link(raw: &str, policy: &LinkPolicy<'_>) -> Option<SafeLink> {
    let cleaned = strip_invisible(raw);
    let mut url = url::Url::parse(cleaned.trim()).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    // User info can make a link read as another host (`https://bank@evil`).
    url.set_username("").ok()?;
    url.set_password(None).ok()?;
    let host = url.host_str()?.to_ascii_lowercase();
    if policy.own_origin.is_some_and(|own| is_own_host(&host, own)) {
        // Whatever the scheme or port (a proxy or HSTS may upgrade `http`):
        // only pages of the app, not its API.
        let app = policy.app_path?;
        let api = format!("{}/api/", app.trim_end_matches('/'));
        if !url.path().starts_with(app) || url.path().starts_with(&api) {
            return None;
        }
    }
    let punycode = host.split('.').any(|label| label.starts_with("xn--"));
    Some(SafeLink {
        href: url.to_string(),
        host,
        punycode,
    })
}

/// Whether `host` is the host of origin `own`, ignoring a trailing dot.
fn is_own_host(host: &str, own: &str) -> bool {
    let own = url::Url::parse(own)
        .ok()
        .and_then(|own| own.host_str().map(str::to_ascii_lowercase));
    own.is_some_and(|own| host.trim_end_matches('.') == own.trim_end_matches('.'))
}

/// The note a `[[wikilink]]` names, without its heading or block part.
#[must_use]
/// A note path with an empty, `.` or `..` segment names none, so a
/// wikilink can never climb out of the app's note route.
pub fn wikilink_note(target: &str) -> Option<&str> {
    let note = target.split(['#', '|']).next().unwrap_or_default().trim();
    let climbs = note.split(['/', '\\']).any(|segment| {
        let segment = segment.trim();
        segment.is_empty() || segment == "." || segment == ".."
    });
    (!note.is_empty() && !climbs).then_some(note)
}

/// `path` percent-encoded segment by segment, for an app address.
#[must_use]
pub fn encode_path(path: &str) -> String {
    path.split('/')
        .map(|segment| {
            url::form_urlencoded::byte_serialize(segment.as_bytes())
                .collect::<String>()
                .replace('+', "%20")
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// The name an image or embed is shown by: its alt text, else the last
/// part of its address.
#[must_use]
pub fn image_name(alt: &str, destination: &str) -> String {
    let alt = alt.trim();
    if !alt.is_empty() {
        return alt.to_string();
    }
    let destination = destination
        .split(['?', '#', '|'])
        .next()
        .unwrap_or_default();
    destination
        .rsplit('/')
        .next()
        .filter(|name| !name.is_empty())
        .unwrap_or("image")
        .to_string()
}

/// Post body Markdown as sanitized HTML for the web app: the vault
/// renderer's fragment mode without anything that acts. Raw HTML becomes
/// text, images and embeds become `🖼 name`, links are kept only when
/// [`safe_link`] allows them (opening in a new tab, with their host shown),
/// and `[[wikilinks]]` link into the app through `wikilink` or stay text.
#[must_use]
pub fn body_html(
    source: &str,
    policy: &LinkPolicy<'_>,
    wikilink: &dyn Fn(&str) -> Option<String>,
) -> String {
    let mut events: Vec<Event<'_>> = Vec::new();
    // For each open link: what its end writes, if it was kept.
    let mut links: Vec<Option<String>> = Vec::new();
    let mut image: Option<(String, String)> = None;
    // No footnotes: their ids and `#` links would be chosen by the agent
    // (and could take over a post's deep-link target).
    let mut options = vulcan_core::fragment_parser_options();
    options.remove(pulldown_cmark::Options::ENABLE_FOOTNOTES);
    for event in Parser::new_ext(source, options) {
        if let Some((alt, destination)) = image.as_mut() {
            match event {
                Event::End(TagEnd::Image) => {
                    let name = image_name(alt, destination);
                    events.push(Event::Text(CowStr::from(format!("🖼 {name}"))));
                    image = None;
                }
                Event::Text(text) | Event::Code(text) => alt.push_str(&text),
                _ => {}
            }
            continue;
        }
        match event {
            Event::Start(Tag::Image { dest_url, .. }) => {
                image = Some((String::new(), dest_url.to_string()));
            }
            Event::Start(Tag::Link {
                link_type,
                dest_url,
                ..
            }) => {
                let (open, close) = if matches!(link_type, LinkType::WikiLink { .. }) {
                    wikilink_note(&dest_url)
                        .and_then(wikilink)
                        .map_or((None, None), |href| {
                            (
                                Some(format!(
                                    r#"<a class="wikilink" href="{}">"#,
                                    attribute(&href)
                                )),
                                Some("</a>".to_string()),
                            )
                        })
                } else {
                    safe_link(&dest_url, policy).map_or((None, None), |link| {
                        let warning = if link.punycode { " ⚠" } else { "" };
                        (
                            Some(format!(
                                r#"<a href="{}" rel="noopener noreferrer nofollow" target="_blank">"#,
                                attribute(&link.href)
                            )),
                            Some(format!(
                                r#"</a> <span class="link-host">({}{warning})</span>"#,
                                text(&link.host)
                            )),
                        )
                    })
                };
                if let Some(open) = open {
                    events.push(Event::InlineHtml(CowStr::from(open)));
                }
                links.push(close);
            }
            Event::End(TagEnd::Link) => {
                if let Some(Some(close)) = links.pop() {
                    events.push(Event::InlineHtml(CowStr::from(close)));
                }
            }
            // Raw HTML is shown as what it is.
            Event::Html(raw) | Event::InlineHtml(raw) => events.push(Event::Text(raw)),
            other => events.push(other),
        }
    }
    let mut html = String::new();
    pulldown_cmark::html::push_html(&mut html, events.into_iter());
    html
}

fn text(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn attribute(value: &str) -> String {
    text(value).replace('"', "&quot;").replace('\'', "&#39;")
}

#[cfg(test)]
mod tests {
    use super::*;

    const POLICY: LinkPolicy<'static> = LinkPolicy {
        own_origin: Some("https://hub.example"),
        app_path: Some("/mcp/app/"),
    };

    #[test]
    fn links_are_http_without_user_info_and_hosts_are_ascii() {
        let link = safe_link("https://user:pw@GitHub.com/a?b#c", &POLICY).unwrap();
        assert_eq!(link.href, "https://github.com/a?b#c");
        assert_eq!(link.host, "github.com");
        assert!(!link.punycode);
        let international = safe_link("https://bücher.example/", &POLICY).unwrap();
        assert_eq!(international.host, "xn--bcher-kva.example");
        assert!(international.punycode);
        assert!(
            safe_link("https://xn--80ak6aa92e.com/", &POLICY)
                .unwrap()
                .punycode
        );
        for refused in [
            "javascript:alert(1)",
            "data:text/html,x",
            "mailto:a@b.c",
            "/relative",
            "Note.md",
            "https://hub.example/mcp/oauth/authorize",
            "https://hub.example/mcp/hub/logout",
            // The own host by another scheme, port or a trailing dot.
            "http://hub.example/mcp/oauth/authorize?client_id=x",
            "https://hub.example./mcp/oauth/authorize?client_id=x",
            "https://HUB.example:8443/mcp/hub/logout",
            "https://hub.example/mcp/app/../oauth/authorize",
            "https://hub.example/mcp/app/%2e%2e/oauth/authorize",
            // The app's API is not a page.
            "https://hub.example/mcp/app/api/files/x",
        ] {
            assert_eq!(safe_link(refused, &POLICY), None, "{refused}");
        }
        assert!(safe_link("https://hub.example/mcp/app/grimoire/n/A", &POLICY).is_some());
        // Invisible characters cannot disguise the scheme or the host.
        let hidden = safe_link("ht\u{200B}tps://exa\u{202E}mple.com/", &POLICY).unwrap();
        assert_eq!(hidden.host, "example.com");
    }

    #[test]
    fn body_html_shows_raw_html_as_text_and_never_loads_images() {
        let html = body_html(
            "**Bold** <script>alert(1)</script> [x](javascript:alert(1)) \
             [docs](https://github.com/a) ![pixel](https://track.example/p.png) \
             [[Projects/Alpha#Plan|Alpha]] ![[diagram.png]]\n\n| a |\n|---|\n| 1 |",
            &POLICY,
            &|note| Some(format!("grimoire/n/{}", encode_path(note))),
        );
        assert!(html.contains("<strong>Bold</strong>"), "{html}");
        assert!(html.contains("&lt;script&gt;"), "{html}");
        assert!(!html.contains("<script"), "{html}");
        assert!(!html.contains("javascript:"), "{html}");
        assert!(!html.contains("<img"), "{html}");
        assert!(html.contains("🖼 pixel"), "{html}");
        assert!(html.contains("🖼 diagram.png"), "{html}");
        assert!(html.contains(
            r#"<a href="https://github.com/a" rel="noopener noreferrer nofollow" target="_blank">docs</a> <span class="link-host">(github.com)</span>"#
        ), "{html}");
        assert!(
            html.contains(r#"<a class="wikilink" href="grimoire/n/Projects/Alpha">"#),
            "{html}"
        );
        assert!(html.contains("<table>"), "{html}");
        for climbing in [
            "../../../oauth/authorize",
            "a/./b",
            "a//b",
            "./x",
            "a\\..\\b",
        ] {
            assert_eq!(wikilink_note(climbing), None, "{climbing}");
        }
        let climbed = body_html("[[../../../oauth/authorize]]", &POLICY, &|note| {
            Some(format!("grimoire/n/{}", encode_path(note)))
        });
        assert!(!climbed.contains("<a"), "{climbed}");
        // Footnotes are plain text: no agent-chosen ids or `#` links.
        let footnote = body_html("note[^post-01ABC]\n\n[^post-01ABC]: x", &POLICY, &|_| None);
        assert!(!footnote.contains("id="), "{footnote}");
        assert!(!footnote.contains("href"), "{footnote}");
        let plain = body_html("[[Alpha]]", &POLICY, &|_| None);
        assert!(!plain.contains("<a"), "{plain}");
        assert!(plain.contains("Alpha"), "{plain}");
    }
}
