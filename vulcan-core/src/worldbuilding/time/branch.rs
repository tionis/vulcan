//! Branching timelines (algorithms A.4.2, C25): whether an entity exists
//! at a time on each line of history.

use super::{Comparison, Span, TimeContext, TimeValue};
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

impl TimeContext<'_> {
    fn branch(&self, code: &str) -> Option<&Branch> {
        self.timeline
            .branches
            .iter()
            .find(|branch| branch.code == code)
    }

    /// Whether a branch's window holds at `at`.
    fn window_holds(&self, branch: &Branch, at: &TimeValue) -> Comparison {
        self.holds(branch.split.as_ref(), branch.merge.as_ref(), at)
    }

    /// The active branches among `candidates`, each replaced by its active
    /// children.
    fn lines<'b>(&'b self, parent: Option<&str>, at: &TimeValue, lines: &mut Vec<&'b Branch>) {
        for branch in &self.timeline.branches {
            if branch.parent_branch.as_deref() != parent
                || !matches!(
                    self.window_holds(branch, at),
                    Comparison::Yes | Comparison::Possibly
                )
            {
                continue;
            }
            let before = lines.len();
            self.lines(Some(&branch.code), at, lines);
            if lines.len() == before {
                lines.push(branch);
            }
        }
    }

    /// The branch and its ancestors, outermost first.
    fn ancestry<'b>(&'b self, branch: &'b Branch) -> Vec<&'b Branch> {
        let mut chain = vec![branch];
        let mut current = branch;
        while let Some(parent) = current
            .parent_branch
            .as_deref()
            .and_then(|code| self.branch(code))
        {
            if chain.iter().any(|seen| seen.code == parent.code) {
                break; // A cycle: the rule layer reports it.
            }
            chain.push(parent);
            current = parent;
        }
        chain.reverse();
        chain
    }

    /// `holds` of a span with the overrides of `codes` applied in order.
    fn holds_with<'s>(
        &self,
        span: &'s Span,
        codes: impl IntoIterator<Item = &'s str>,
        at: &TimeValue,
    ) -> Comparison {
        let mut from = span.from.as_ref();
        let mut to = span.to.as_ref();
        for code in codes {
            for item in span.by_branch.iter().filter(|item| item.branch == code) {
                if item.from.is_some() {
                    from = item.from.as_ref();
                }
                if item.to.is_some() {
                    to = item.to.as_ref();
                }
            }
        }
        self.holds(from, to, at)
    }

    /// The answer on the trunk: no branch overrides.
    fn trunk_answer(&self, span: &Span, at: &TimeValue) -> Comparison {
        self.holds_with(span, [], at)
    }

    /// The answer on one branch's line.
    fn line_answer(&self, span: &Span, branch: &Branch, at: &TimeValue) -> Comparison {
        let ancestry = self.ancestry(branch);
        let codes = || ancestry.iter().map(|branch| branch.code.as_str());
        let mut answer = self.holds_with(span, codes(), at);
        if span
            .by_branch
            .iter()
            .any(|item| item.branch == UNKNOWN_BRANCH)
            && self.holds_with(span, codes().chain([UNKNOWN_BRANCH]), at) != answer
        {
            answer = Comparison::Possibly;
        }
        if self.window_holds(branch, at) == Comparison::Possibly
            && self.parent_answer(span, branch, at) != answer
        {
            answer = Comparison::Possibly;
        }
        answer
    }

    /// The answer on the line a branch split from.
    fn parent_answer(&self, span: &Span, branch: &Branch, at: &TimeValue) -> Comparison {
        match branch
            .parent_branch
            .as_deref()
            .and_then(|code| self.branch(code))
        {
            Some(parent) => self.branch_answer(span, parent, at),
            None => self.trunk_answer(span, at),
        }
    }

    /// The answer on a named branch: outside its window, its parent's.
    fn branch_answer(&self, span: &Span, branch: &Branch, at: &TimeValue) -> Comparison {
        match self.window_holds(branch, at) {
            Comparison::Yes | Comparison::Possibly => self.line_answer(span, branch, at),
            _ => self.parent_answer(span, branch, at),
        }
    }

    /// `exists(span, at, branch?)` (A.4.2, C25).
    #[must_use]
    pub fn exists(&self, span: &Span, at: &TimeValue, branch: Option<&str>) -> Existence {
        if let Some(code) = branch {
            return Existence::One(match self.branch(code) {
                Some(branch) => self.branch_answer(span, branch, at),
                None => Comparison::Unknown("missing".to_string()),
            });
        }
        let mut lines = Vec::new();
        self.lines(None, at, &mut lines);
        if lines.is_empty() {
            return Existence::One(self.trunk_answer(span, at));
        }
        let answers: BTreeMap<String, Comparison> = lines
            .iter()
            .map(|line| (line.code.clone(), self.line_answer(span, line, at)))
            .collect();
        let mut distinct = answers.values();
        let first = distinct.next().cloned().unwrap_or(Comparison::Possibly);
        if distinct.all(|answer| *answer == first) {
            Existence::One(first)
        } else {
            Existence::ByBranch(answers)
        }
    }
}
