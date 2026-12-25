//! `history.playerBase` (spec 8.1; saga's ruling of 2026-12-25): a player
//! base (a `.base` whose filters require `audience/players`) whose formulas
//! or filters read GM notes. Static: it flags only what it can show, a
//! literal link or name that resolves to a note players cannot see, and
//! `file.backlinks`/`file.inlinks`, which count GM notes. A row's own links
//! are not followed: the link rule keeps them player-visible.

use super::{Target, World};
use crate::worldbuilding::check::{WbCheckInput, WbDiagnostic, WbSeverity};
use regex::Regex;
use std::collections::BTreeSet;
use std::sync::LazyLock;
use yaml_serde::Value as YamlValue;

const CODE: &str = "history.playerBase";
const PLAYERS_TAG: &str = "audience/players";

/// `link("X")`, `file("X")` and `"[[X]]"`, with either quote.
static LITERAL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?:\b(?:link|file)\(\s*["']([^"']+)["']|\[\[([^\]|#^]+))"#).expect("regex")
});
static BACKLINKS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\bfile\.(?:backlinks|inlinks)\b").expect("regex"));
static REQUIRES_TAG: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"^\s*file\.hasTag\(\s*["']audience/players["']\s*\)\s*$"#).expect("regex")
});
static FORMULA_REF: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\bformula\.([A-Za-z_][A-Za-z0-9_]*)").expect("regex"));

/// The lint over every `.base` file in `input.files`, read from the
/// collection root. Unreadable or unparsable bases are skipped: `bases eval`
/// reports those.
pub(super) fn lint(input: &WbCheckInput<'_>, world: &World<'_>) -> Vec<WbDiagnostic> {
    let visible = world.players_visible();
    let mut out = Vec::new();
    for path in input.files.iter().filter(|path| {
        std::path::Path::new(path.as_str())
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("base"))
    }) {
        let Ok(source) = std::fs::read_to_string(input.root.join(path)) else {
            continue;
        };
        let Ok(base) = yaml_serde::from_str::<YamlValue>(&source) else {
            continue;
        };
        let mut lint = Lint {
            world,
            visible: &visible,
            path,
            out: &mut out,
        };
        lint.base(&base);
    }
    out
}

struct Lint<'l, 'w> {
    world: &'l World<'w>,
    visible: &'l BTreeSet<String>,
    path: &'l str,
    out: &'l mut Vec<WbDiagnostic>,
}

impl Lint<'_, '_> {
    fn base(&mut self, base: &YamlValue) {
        let top = base.get("filters");
        let player_base = top.is_some_and(requires_tag);
        let locked = base.get("audience_mode_lock").and_then(YamlValue::as_str) == Some("players");
        if locked && !player_base {
            self.push(
                "filters",
                format!("the base is locked to the players' screen but its filters do not require `{PLAYERS_TAG}`"),
            );
        }
        let views: Vec<&YamlValue> = base
            .get("views")
            .and_then(YamlValue::as_sequence)
            .map_or_default(|views| views.iter().collect());
        let formulas: Vec<(String, String)> = base
            .get("formulas")
            .and_then(YamlValue::as_mapping)
            .into_iter()
            .flatten()
            .filter_map(|(name, expression)| {
                Some((name.as_str()?.to_string(), expression.as_str()?.to_string()))
            })
            .collect();
        let mut formulas_to_lint: BTreeSet<String> = BTreeSet::new();
        if player_base {
            formulas_to_lint.extend(formulas.iter().map(|(name, _)| name.clone()));
            if let Some(top) = top {
                self.expressions("filters", top);
            }
        }
        for (index, view) in views.iter().enumerate() {
            let filters = view.get("filters");
            let player_view = player_base || filters.is_some_and(requires_tag);
            if !player_view {
                continue;
            }
            if let Some(filters) = filters {
                self.expressions(&format!("views[{index}].filters"), filters);
            }
            if !player_base {
                let used = yaml_strings(view);
                formulas_to_lint.extend(used.iter().flat_map(|text| {
                    FORMULA_REF
                        .captures_iter(text)
                        .map(|captures| captures[1].to_string())
                        .collect::<Vec<_>>()
                }));
            }
        }
        for (name, expression) in &formulas {
            if formulas_to_lint.contains(name) {
                self.expression(&format!("formulas.{name}"), expression);
            }
        }
    }

    /// Every expression string inside a filter tree.
    fn expressions(&mut self, at: &str, filters: &YamlValue) {
        for text in yaml_strings(filters) {
            self.expression(at, &text);
        }
    }

    fn expression(&mut self, at: &str, expression: &str) {
        if BACKLINKS.is_match(expression) {
            self.push(
                at,
                "reads backlinks, which count notes players cannot see".to_string(),
            );
        }
        let mut reported = BTreeSet::new();
        for captures in LITERAL.captures_iter(expression) {
            let Some(name) = captures.get(1).or_else(|| captures.get(2)) else {
                continue;
            };
            let name = name.as_str().trim();
            let Some(Target::Note(target)) = self.world.resolve(&format!("[[{name}]]")) else {
                continue;
            };
            if !self.visible.contains(target) && reported.insert(target.to_string()) {
                self.push(at, format!("reads `{name}`, which players cannot see"));
            }
        }
    }

    fn push(&mut self, at: &str, message: String) {
        self.out.push(WbDiagnostic {
            code: CODE.to_string(),
            severity: WbSeverity::Warning,
            path: self.path.to_string(),
            at: at.to_string(),
            label: None,
            message,
            related_paths: Vec::new(),
        });
    }
}

/// Whether a filter tree requires the players' tag: the expression itself,
/// or one entry of an `and` chain (never under `or` or `not`).
fn requires_tag(filters: &YamlValue) -> bool {
    match filters {
        YamlValue::String(text) => REQUIRES_TAG.is_match(text),
        YamlValue::Mapping(mapping) => mapping
            .get("and")
            .and_then(YamlValue::as_sequence)
            .is_some_and(|items| items.iter().any(requires_tag)),
        _ => false,
    }
}

fn yaml_strings(value: &YamlValue) -> Vec<String> {
    match value {
        YamlValue::String(text) => vec![text.clone()],
        YamlValue::Sequence(items) => items.iter().flat_map(yaml_strings).collect(),
        YamlValue::Mapping(mapping) => mapping.values().flat_map(yaml_strings).collect(),
        _ => Vec::new(),
    }
}
