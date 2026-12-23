//! Branching timelines (algorithms A.4.2, C25): whether an entity exists
//! at a time on each line of history.

use super::{holds_bounds, Bounds, Comparison, Resolution, Span, TimeContext, TimeValue};
use serde::ser::SerializeMap;
use serde::{Deserialize, Serialize, Serializer};
use std::collections::BTreeMap;

/// A branch of a timeline (spec 5.8): a line of history in `[split, merge)`.
#[derive(Debug, Clone, PartialEq, Default, Deserialize, Serialize)]
pub struct Branch {
    pub code: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub split: Option<TimeValue>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge: Option<TimeValue>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_branch: Option<String>,
}

/// A span's edges on one branch; `branch: unknown` holds in exactly one
/// branch, unknown which.
#[derive(Debug, Clone, PartialEq, Default, Deserialize, Serialize)]
pub struct BranchOverride {
    pub branch: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<TimeValue>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<TimeValue>,
}

/// The answer of `exists`: one answer, or one per line (spec 7.2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Existence {
    One(Comparison),
    ByBranch(BTreeMap<String, Comparison>),
}

impl Serialize for Existence {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::One(answer) => answer.serialize(serializer),
            Self::ByBranch(answers) => {
                let mut map = serializer.serialize_map(Some(2))?;
                map.serialize_entry("status", "by_branch")?;
                map.serialize_entry("answers", answers)?;
                map.end()
            }
        }
    }
}

const UNKNOWN_BRANCH: &str = "unknown";

/// A line of history a query runs in: a branch, or the trunk (`None`).
/// An uncertain line is compared with the line it split from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Line<'b> {
    pub code: Option<&'b str>,
    pub certain: bool,
}

impl TimeContext<'_> {
    fn branch(&self, code: &str) -> Option<&Branch> {
        self.timeline
            .branches
            .iter()
            .find(|branch| branch.code == code)
    }

    /// The branch a branch split from; `None` for the trunk.
    pub(crate) fn parent_of(&self, code: &str) -> Option<&str> {
        self.branch(code)?.parent_branch.as_deref()
    }

    /// Whether a branch's window `[split, merge)` holds at `q`.
    fn branch_window(&self, branch: &Branch, q: &Bounds) -> Comparison {
        let (split, merge) = self.window(branch.split.as_ref(), branch.merge.as_ref());
        holds_bounds(&split, &merge, q)
    }

    /// The lines at `q` (C25): the active top-level branches, each replaced
    /// by its active children; the trunk when no branch is active.
    pub(crate) fn lines_at(&self, q: &Bounds) -> Vec<Line<'_>> {
        let mut lines = Vec::new();
        self.expand_lines(None, true, q, &mut lines, 0);
        if lines.is_empty() {
            lines.push(Line {
                code: None,
                certain: true,
            });
        }
        lines
    }

    fn expand_lines<'b>(
        &'b self,
        parent: Option<&str>,
        certain: bool,
        q: &Bounds,
        lines: &mut Vec<Line<'b>>,
        depth: usize,
    ) {
        if depth > self.timeline.branches.len() {
            return; // A cycle of parent_branch: the rule layer reports it.
        }
        for branch in &self.timeline.branches {
            if branch.parent_branch.as_deref() != parent {
                continue;
            }
            let window = self.branch_window(branch, q);
            if window == Comparison::No {
                continue;
            }
            let certain = certain && window == Comparison::Yes;
            let before = lines.len();
            self.expand_lines(Some(&branch.code), certain, q, lines, depth + 1);
            if lines.len() == before {
                lines.push(Line {
                    code: Some(&branch.code),
                    certain,
                });
            }
        }
    }

    /// A line and its ancestors, outermost first.
    pub(crate) fn ancestry<'b>(&'b self, code: Option<&'b str>) -> Vec<&'b str> {
        let mut chain = Vec::new();
        let mut current = code;
        while let Some(code) = current {
            if chain.contains(&code) {
                break; // A cycle: the rule layer reports it.
            }
            chain.push(code);
            current = self.parent_of(code);
        }
        chain.reverse();
        chain
    }

    /// Whether every window of a line's ancestry holds `yes` (the trunk
    /// always does).
    pub(crate) fn line_certain(&self, code: Option<&str>, q: &Bounds) -> bool {
        self.ancestry(code).into_iter().all(|code| {
            self.branch(code)
                .is_some_and(|branch| self.branch_window(branch, q) == Comparison::Yes)
        })
    }

    /// The line a named branch answers on at `q`: the branch inside its
    /// window, else the line it split from; `None` for an undeclared code.
    pub(crate) fn named_line(&self, code: &str, q: &Bounds) -> Option<Line<'_>> {
        let mut current = Some(self.branch(code)?.code.as_str());
        let mut seen = Vec::new();
        while let Some(code) = current {
            if seen.contains(&code) {
                break;
            }
            seen.push(code);
            let branch = self.branch(code)?;
            match self.branch_window(branch, q) {
                Comparison::Yes => {
                    return Some(Line {
                        code: Some(code),
                        certain: true,
                    })
                }
                Comparison::Possibly => {
                    return Some(Line {
                        code: Some(code),
                        certain: false,
                    })
                }
                _ => current = branch.parent_branch.as_deref(),
            }
        }
        Some(Line {
            code: None,
            certain: true,
        })
    }

    /// A span's edges on a line: the trunk's, then the `by_branch` items of
    /// the line's ancestry, outermost first, and with `with_unknown` the
    /// `branch: unknown` items (never on the trunk).
    pub(crate) fn span_on_line<'s>(
        &self,
        span: &'s Span,
        code: Option<&str>,
        with_unknown: bool,
    ) -> (Option<&'s TimeValue>, Option<&'s TimeValue>) {
        let mut from = span.from.as_ref();
        let mut to = span.to.as_ref();
        let mut apply = |branch: &str| {
            for item in span.by_branch.iter().filter(|item| item.branch == branch) {
                if item.from.is_some() {
                    from = item.from.as_ref();
                }
                if item.to.is_some() {
                    to = item.to.as_ref();
                }
            }
        };
        for branch in self.ancestry(code) {
            apply(branch);
        }
        if with_unknown && code.is_some() {
            apply(UNKNOWN_BRANCH);
        }
        (from, to)
    }

    fn exists_on_line(
        &self,
        span: &Span,
        code: Option<&str>,
        q: &Bounds,
        at: Option<&TimeValue>,
    ) -> Comparison {
        let (from, to) = self.span_on_line(span, code, false);
        let answer = self.holds_given_at(from, to, q, at);
        if code.is_none()
            || !span
                .by_branch
                .iter()
                .any(|item| item.branch == UNKNOWN_BRANCH)
        {
            return answer;
        }
        let (from, to) = self.span_on_line(span, code, true);
        if self.holds_given_at(from, to, q, at) == answer {
            answer
        } else {
            Comparison::Possibly
        }
    }

    /// A line's answer; an uncertain line is compared with the full answer
    /// of the line it split from (C25).
    fn exists_line(
        &self,
        span: &Span,
        line: Line<'_>,
        q: &Bounds,
        at: Option<&TimeValue>,
    ) -> Comparison {
        let answer = self.exists_on_line(span, line.code, q, at);
        let Some(code) = line.code.filter(|_| !line.certain) else {
            return answer;
        };
        let parent = self.parent_of(code);
        let back = self.exists_line(
            span,
            Line {
                code: parent,
                certain: self.line_certain(parent, q),
            },
            q,
            at,
        );
        if back == answer {
            answer
        } else {
            Comparison::Possibly
        }
    }

    /// `exists(span, at, branch?)` (A.4.2, C25).
    #[must_use]
    pub fn exists(&self, span: &Span, at: &TimeValue, branch: Option<&str>) -> Existence {
        match self.resolve(at) {
            Resolution::Bounds(q) => self.exists_given(span, &q, branch, Some(at)),
            // Without bounds no branch can be chosen; on a timeline without
            // branches the order chains may still decide (C66).
            Resolution::Unknown(why) if branch.is_some() || !self.timeline.branches.is_empty() => {
                Existence::One(Comparison::Unknown(why))
            }
            Resolution::Unknown(_) => {
                Existence::One(self.holds(span.from.as_ref(), span.to.as_ref(), at))
            }
            Resolution::Unsupported(what) => Existence::One(Comparison::Unsupported(what)),
        }
    }

    /// `exists` on resolved query bounds (C51: `t` converted to the
    /// span's timeline); `at`, when the bounds are its own on this
    /// timeline, lends its order terms (C66).
    #[must_use]
    pub fn exists_given(
        &self,
        span: &Span,
        q: &Bounds,
        branch: Option<&str>,
        at: Option<&TimeValue>,
    ) -> Existence {
        if let Some(code) = branch {
            return Existence::One(match self.named_line(code, q) {
                Some(line) => self.exists_line(span, line, q, at),
                None => Comparison::Unknown("missing".to_string()),
            });
        }
        let answers: Vec<(String, Comparison)> = self
            .lines_at(q)
            .into_iter()
            .map(|line| {
                (
                    line.code.unwrap_or("trunk").to_string(),
                    self.exists_line(span, line, q, at),
                )
            })
            .collect();
        if answers.iter().all(|(_, answer)| *answer == answers[0].1) {
            Existence::One(answers[0].1.clone())
        } else {
            Existence::ByBranch(answers.into_iter().collect())
        }
    }
}
