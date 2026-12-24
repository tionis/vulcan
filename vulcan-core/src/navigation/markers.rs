//! The Waypoint persisted format: `%% Waypoint %%` and `%% Landmark %%`
//! triggers, and the `%% Begin … %%`/`%% End … %%` regions they expand into.
//!
//! Only the lines strictly between a region's begin and end lines are owned;
//! the marker lines themselves, and every byte outside them, are kept as
//! written. A trigger line is owned whole, as Waypoint replaces it.

use super::NavigationConfig;
use serde::{Deserialize, Serialize};
use std::ops::Range;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NavigationKind {
    Waypoint,
    Landmark,
}

impl NavigationKind {
    #[must_use]
    pub fn begin_marker(self) -> &'static str {
        match self {
            Self::Waypoint => "%% Begin Waypoint %%",
            Self::Landmark => "%% Begin Landmark %%",
        }
    }

    #[must_use]
    pub fn end_marker(self) -> &'static str {
        match self {
            Self::Waypoint => "%% End Waypoint %%",
            Self::Landmark => "%% End Landmark %%",
        }
    }

    fn callout(self) -> &'static str {
        match self {
            Self::Waypoint => "[!waypoint]",
            Self::Landmark => "[!landmark]",
        }
    }

    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Waypoint => "waypoint",
            Self::Landmark => "landmark",
        }
    }

    fn trigger(self, config: &NavigationConfig) -> &str {
        match self {
            Self::Waypoint => config.waypoint_marker.trim(),
            Self::Landmark => config.landmark_marker.trim(),
        }
    }
}

const KINDS: [NavigationKind; 2] = [NavigationKind::Waypoint, NavigationKind::Landmark];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MarkerForm {
    /// A trigger not yet expanded into a region.
    Trigger,
    /// A generated region between begin and end lines.
    Region,
}

/// One trigger or well-formed region in a note.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NavigationMarker {
    pub kind: NavigationKind,
    pub form: MarkerForm,
    /// 1-based line of the trigger or begin line.
    pub line: usize,
    /// 1-based line of the trigger or end line.
    pub end_line: usize,
    /// The bytes reconciliation replaces: the trigger line without its line
    /// ending, or everything between the begin and end lines.
    #[serde(skip)]
    pub owned: Range<usize>,
    /// Text before the marker on its line, such as a callout's `>`.
    #[serde(skip)]
    prefix: String,
    #[serde(skip)]
    line_ending: &'static str,
}

impl NavigationMarker {
    fn is_callout(&self) -> bool {
        self.prefix.trim_start().starts_with('>')
    }

    /// The note text with this marker's owned bytes replaced by `tree`, the
    /// generated list lines without line endings.
    #[must_use]
    pub fn render(&self, text: &str, tree: &[String]) -> String {
        let prefix = if self.is_callout() {
            self.prefix.as_str()
        } else {
            ""
        };
        let ending = self.line_ending;
        let mut lines = Vec::new();
        let mut push = |line: &str| {
            if line.is_empty() {
                lines.push(prefix.trim_end().to_string());
            } else {
                lines.push(format!("{prefix}{line}"));
            }
        };
        // Waypoint writes the tree followed by one blank line.
        let body = tree.iter().map(String::as_str).chain([""]);
        let replacement = match self.form {
            MarkerForm::Trigger => {
                if self.is_callout() {
                    push(self.kind.callout());
                }
                push(self.kind.begin_marker());
                if tree.is_empty() {
                    push("");
                }
                body.for_each(&mut push);
                push(self.kind.end_marker());
                lines.join(ending)
            }
            MarkerForm::Region => {
                if tree.is_empty() {
                    push("");
                }
                body.for_each(&mut push);
                let mut joined = lines.join(ending);
                joined.push_str(ending);
                joined
            }
        };
        let mut rendered = String::with_capacity(text.len() + replacement.len());
        rendered.push_str(&text[..self.owned.start]);
        rendered.push_str(&replacement);
        rendered.push_str(&text[self.owned.end..]);
        rendered
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MarkerIssueKind {
    /// A begin line without its end line.
    UnclosedRegion,
    /// An end line without a begin line before it.
    UnopenedRegion,
    /// A begin line inside another region.
    NestedRegion,
    /// A trigger sharing its line with other text, which expanding it would
    /// destroy.
    SharedTriggerLine,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MarkerIssue {
    pub kind: MarkerIssueKind,
    pub navigation: NavigationKind,
    /// 1-based line.
    pub line: usize,
    #[serde(skip)]
    pub byte_range: Range<usize>,
}

impl MarkerIssue {
    #[must_use]
    pub fn message(&self) -> String {
        let kind = self.navigation.as_str();
        match self.kind {
            MarkerIssueKind::UnclosedRegion => format!(
                "`{}` on line {} has no matching `{}`",
                self.navigation.begin_marker(),
                self.line,
                self.navigation.end_marker()
            ),
            MarkerIssueKind::UnopenedRegion => format!(
                "`{}` on line {} has no matching `{}` before it",
                self.navigation.end_marker(),
                self.line,
                self.navigation.begin_marker()
            ),
            MarkerIssueKind::NestedRegion => format!(
                "a {kind} region begins on line {} inside another generated region",
                self.line
            ),
            MarkerIssueKind::SharedTriggerLine => format!(
                "the {kind} trigger on line {} shares its line with other text; put it on a line of its own",
                self.line
            ),
        }
    }
}

/// The triggers, regions, and malformed markers of one note.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct NavigationMarkers {
    pub markers: Vec<NavigationMarker>,
    pub issues: Vec<MarkerIssue>,
}

impl NavigationMarkers {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.markers.is_empty() && self.issues.is_empty()
    }

    /// Whether the note declares this kind at all, even malformed; a parent
    /// tree stops at any note declaring a waypoint, as Waypoint does.
    #[must_use]
    pub fn declares(&self, kind: NavigationKind) -> bool {
        self.markers.iter().any(|marker| marker.kind == kind)
            || self.issues.iter().any(|issue| issue.navigation == kind)
    }

    /// The kind this note is: a waypoint wins over a landmark.
    #[must_use]
    pub fn kind(&self) -> Option<NavigationKind> {
        KINDS.into_iter().find(|kind| self.declares(*kind))
    }
}

struct Line<'a> {
    number: usize,
    start: usize,
    /// The line without its ending.
    content: &'a str,
    ending: &'static str,
    /// Offset just past the line ending.
    next: usize,
}

fn lines(text: &str) -> impl Iterator<Item = Line<'_>> {
    let mut offset = 0;
    text.split_inclusive('\n')
        .enumerate()
        .map(move |(index, raw)| {
            let start = offset;
            offset += raw.len();
            let (content, ending) = if let Some(content) = raw.strip_suffix("\r\n") {
                (content, "\r\n")
            } else if let Some(content) = raw.strip_suffix('\n') {
                (content, "\n")
            } else {
                (raw, "")
            };
            Line {
                number: index + 1,
                start,
                content,
                ending,
                next: offset,
            }
        })
}

/// A fenced code block's opening fence: its character and length.
fn fence(content: &str) -> Option<(char, usize)> {
    let stripped = content.trim_start_matches(['>', ' ', '\t']);
    let marker = stripped.chars().next()?;
    if marker != '`' && marker != '~' {
        return None;
    }
    let length = stripped.chars().take_while(|ch| *ch == marker).count();
    (length >= 3).then_some((marker, length))
}

/// Find the triggers and regions in `text`. Frontmatter and fenced code
/// blocks are skipped, so documentation that quotes a marker is left alone.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn parse_navigation_markers(text: &str, config: &NavigationConfig) -> NavigationMarkers {
    let mut result = NavigationMarkers::default();
    let mut open: Option<(NavigationKind, Line<'_>, String)> = None;
    let mut in_fence: Option<(char, usize)> = None;
    let mut in_frontmatter = false;

    for line in lines(text) {
        if line.number == 1 && line.content.trim_end() == "---" {
            in_frontmatter = true;
            continue;
        }
        if in_frontmatter {
            if matches!(line.content.trim_end(), "---" | "...") {
                in_frontmatter = false;
            }
            continue;
        }
        if open.is_none() {
            if let Some((marker, length)) = in_fence {
                if fence(line.content)
                    .is_some_and(|(close, count)| close == marker && count >= length)
                {
                    in_fence = None;
                }
                continue;
            }
            if let Some(opening) = fence(line.content) {
                in_fence = Some(opening);
                continue;
            }
        }

        if let Some((kind, begin, prefix)) = &open {
            if line.content.contains(kind.end_marker()) {
                result.markers.push(NavigationMarker {
                    kind: *kind,
                    form: MarkerForm::Region,
                    line: begin.number,
                    end_line: line.number,
                    owned: begin.next..line.start,
                    prefix: prefix.clone(),
                    line_ending: if begin.ending.is_empty() {
                        "\n"
                    } else {
                        begin.ending
                    },
                });
                open = None;
                continue;
            }
            for nested in KINDS {
                let issue = if line.content.contains(nested.begin_marker()) {
                    MarkerIssueKind::NestedRegion
                } else if nested != *kind && line.content.contains(nested.end_marker()) {
                    MarkerIssueKind::UnopenedRegion
                } else {
                    continue;
                };
                result.issues.push(MarkerIssue {
                    kind: issue,
                    navigation: nested,
                    line: line.number,
                    byte_range: line.start..line.start + line.content.len(),
                });
            }
            continue;
        }

        let mut matched = false;
        for kind in KINDS {
            if let Some(position) = line.content.find(kind.begin_marker()) {
                open = Some((
                    kind,
                    Line {
                        number: line.number,
                        start: line.start,
                        content: line.content,
                        ending: line.ending,
                        next: line.next,
                    },
                    line.content[..position].to_string(),
                ));
                matched = true;
                break;
            }
            if line.content.contains(kind.end_marker()) {
                result.issues.push(MarkerIssue {
                    kind: MarkerIssueKind::UnopenedRegion,
                    navigation: kind,
                    line: line.number,
                    byte_range: line.start..line.start + line.content.len(),
                });
                matched = true;
                break;
            }
        }
        if matched {
            continue;
        }
        for kind in KINDS {
            let trigger = kind.trigger(config);
            let Some(position) = line.content.find(trigger) else {
                continue;
            };
            let prefix = &line.content[..position];
            let rest = &line.content[position + trigger.len()..];
            let prefix_is_layout = prefix.chars().all(|ch| ch == '>' || ch.is_whitespace());
            if !prefix_is_layout || !rest.trim().is_empty() {
                result.issues.push(MarkerIssue {
                    kind: MarkerIssueKind::SharedTriggerLine,
                    navigation: kind,
                    line: line.number,
                    byte_range: line.start..line.start + line.content.len(),
                });
            } else {
                result.markers.push(NavigationMarker {
                    kind,
                    form: MarkerForm::Trigger,
                    line: line.number,
                    end_line: line.number,
                    owned: line.start..line.start + line.content.len(),
                    prefix: prefix.to_string(),
                    line_ending: if line.ending.is_empty() {
                        "\n"
                    } else {
                        line.ending
                    },
                });
            }
            break;
        }
    }

    if let Some((kind, begin, _)) = open {
        result.issues.push(MarkerIssue {
            kind: MarkerIssueKind::UnclosedRegion,
            navigation: kind,
            line: begin.number,
            byte_range: begin.start..begin.start + begin.content.len(),
        });
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> NavigationMarkers {
        parse_navigation_markers(text, &NavigationConfig::default())
    }

    fn tree() -> Vec<String> {
        vec!["- [[A]]".to_string(), "- [[B]]".to_string()]
    }

    #[test]
    fn trigger_expands_into_a_region_and_keeps_surrounding_bytes() {
        let text = "# Folder\n\nIntro\n%% Waypoint %%\nOutro  \n";
        let markers = parse(text);
        assert!(markers.issues.is_empty());
        let [marker] = markers.markers.as_slice() else {
            panic!("one marker: {markers:?}");
        };
        assert_eq!(marker.form, MarkerForm::Trigger);
        assert_eq!(marker.line, 4);
        assert_eq!(
            marker.render(text, &tree()),
            "# Folder\n\nIntro\n%% Begin Waypoint %%\n- [[A]]\n- [[B]]\n\n%% End Waypoint %%\nOutro  \n"
        );
    }

    #[test]
    fn region_replaces_only_inner_lines_and_is_idempotent() {
        let text = "Before\n  %% Begin Waypoint %%   \n- [[Old]]\nhand edit\n%% End Waypoint %% trailing\nAfter";
        let markers = parse(text);
        let [marker] = markers.markers.as_slice() else {
            panic!("one marker: {markers:?}");
        };
        assert_eq!(marker.form, MarkerForm::Region);
        assert_eq!((marker.line, marker.end_line), (2, 5));
        let rendered = marker.render(text, &tree());
        assert_eq!(
            rendered,
            "Before\n  %% Begin Waypoint %%   \n- [[A]]\n- [[B]]\n\n%% End Waypoint %% trailing\nAfter"
        );
        let again = parse(&rendered);
        assert_eq!(again.markers[0].render(&rendered, &tree()), rendered);
    }

    #[test]
    fn callout_triggers_get_waypoint_callouts_and_prefixed_lines() {
        let text = "> %% Landmark %%\n";
        let markers = parse(text);
        let rendered = markers.markers[0].render(text, &tree());
        assert_eq!(
            rendered,
            "> [!landmark]\n> %% Begin Landmark %%\n> - [[A]]\n> - [[B]]\n>\n> %% End Landmark %%\n"
        );
        let again = parse(&rendered);
        assert_eq!(again.markers[0].kind, NavigationKind::Landmark);
        assert_eq!(again.markers[0].render(&rendered, &tree()), rendered);
        // Waypoint's own unspaced callouts stay unspaced.
        let waypoint = ">%% Begin Waypoint %%\n>- [[A]]\n>- [[B]]\n>\n>%% End Waypoint %%\n";
        let parsed = parse(waypoint);
        assert_eq!(parsed.markers[0].render(waypoint, &tree()), waypoint);
    }

    #[test]
    fn crlf_endings_and_empty_trees_follow_waypoint() {
        let text = "%% Waypoint %%\r\nNext\r\n";
        let markers = parse(text);
        let rendered = markers.markers[0].render(text, &[]);
        assert_eq!(
            rendered,
            "%% Begin Waypoint %%\r\n\r\n\r\n%% End Waypoint %%\r\nNext\r\n"
        );
        let again = parse(&rendered);
        assert_eq!(again.markers[0].render(&rendered, &[]), rendered);
    }

    #[test]
    fn custom_markers_frontmatter_and_code_fences() {
        let config = NavigationConfig {
            waypoint_marker: "%% TOC %%".to_string(),
            ..NavigationConfig::default()
        };
        let text = "---\nnote: \"%% TOC %%\"\n---\n```md\n%% TOC %%\n%% Begin Waypoint %%\n```\n> ~~~\n> %% Landmark %%\n> ~~~\n%% Waypoint %%\n%% TOC %%\n";
        let markers = parse_navigation_markers(text, &config);
        assert!(markers.issues.is_empty(), "{:?}", markers.issues);
        let [marker] = markers.markers.as_slice() else {
            panic!("one marker: {markers:?}");
        };
        assert_eq!(marker.line, 12);
        assert_eq!(marker.kind, NavigationKind::Waypoint);
    }

    #[test]
    fn malformed_markers_are_reported() {
        let unclosed = parse("%% Begin Waypoint %%\n- [[A]]\n");
        assert_eq!(unclosed.issues[0].kind, MarkerIssueKind::UnclosedRegion);
        assert!(unclosed.markers.is_empty());
        assert_eq!(unclosed.kind(), Some(NavigationKind::Waypoint));

        let unopened = parse("- [[A]]\n%% End Landmark %%\n");
        assert_eq!(unopened.issues[0].kind, MarkerIssueKind::UnopenedRegion);
        assert_eq!(unopened.issues[0].line, 2);

        let nested = parse(
            "%% Begin Waypoint %%\n%% Begin Landmark %%\n%% End Landmark %%\n%% End Waypoint %%\n",
        );
        assert_eq!(nested.issues[0].kind, MarkerIssueKind::NestedRegion);
        assert_eq!(nested.issues[1].kind, MarkerIssueKind::UnopenedRegion);

        let shared = parse("See %% Waypoint %% here\n");
        assert_eq!(shared.issues[0].kind, MarkerIssueKind::SharedTriggerLine);
        assert!(shared.issues[0].message().contains("line 1"));

        let both = parse("%% Waypoint %%\n\n%% Landmark %%\n");
        assert_eq!(both.markers.len(), 2);
        assert_eq!(both.kind(), Some(NavigationKind::Waypoint));
    }
}
