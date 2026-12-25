//! Writing `sort_derived` (spec 5.4): the resolved core of `era` and
//! `relative` time values, so core Bases tables can sort them.

use super::WbSortRefresh;
use crate::refactor::{frontmatter_yaml_value, set_frontmatter_property_in_source};
use std::collections::BTreeSet;
use yaml_serde::Value as YamlValue;

/// Why a note's `sort_derived` values could not be written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WbRefreshError(pub String);

impl std::fmt::Display for WbRefreshError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for WbRefreshError {}

/// `source` with the `sort_derived` of each refresh of this note set to its
/// core; `None` when nothing changes. Only the top-level keys holding a
/// refreshed value are rewritten, so every other key stays as written.
///
/// # Errors
///
/// Fails when the frontmatter does not parse or a value's path no longer
/// leads to a time value.
pub fn refresh_sort_derived(
    source: &str,
    path: &str,
    refreshes: &[WbSortRefresh],
) -> Result<Option<String>, WbRefreshError> {
    let mut frontmatter = frontmatter_yaml_value(source)
        .ok_or_else(|| WbRefreshError(format!("{path}: the frontmatter does not parse")))?;
    let mut keys = BTreeSet::new();
    for refresh in refreshes.iter().filter(|refresh| refresh.path == path) {
        let segments = segments(&refresh.at)
            .ok_or_else(|| WbRefreshError(format!("{path}: invalid value path {}", refresh.at)))?;
        let value = walk(&mut frontmatter, &segments)
            .ok_or_else(|| WbRefreshError(format!("{path}: no time value at {}", refresh.at)))?;
        let YamlValue::Mapping(value) = value else {
            return Err(WbRefreshError(format!(
                "{path}: {} is not a time value",
                refresh.at
            )));
        };
        value.insert(
            YamlValue::String("sort_derived".to_string()),
            number(refresh.core),
        );
        if let Some(Segment::Key(key)) = segments.first() {
            keys.insert(key.clone());
        }
    }
    let mut updated = source.to_string();
    let YamlValue::Mapping(top) = &frontmatter else {
        return Err(WbRefreshError(format!(
            "{path}: the frontmatter is not a mapping"
        )));
    };
    for key in keys {
        let value = top.get(YamlValue::String(key.clone()));
        if let Some(next) = set_frontmatter_property_in_source(&updated, path, &key, value)
            .map_err(|error| WbRefreshError(format!("{path}: {error}")))?
        {
            updated = next;
        }
    }
    Ok((updated != source).then_some(updated))
}

/// A number as a writer writes it: whole numbers without a fraction.
fn number(core: f64) -> YamlValue {
    #[allow(clippy::cast_possible_truncation)]
    let whole = core as i64;
    #[allow(clippy::cast_precision_loss, clippy::float_cmp)]
    if core.fract() == 0.0 && whole as f64 == core {
        YamlValue::Number(whole.into())
    } else {
        YamlValue::Number(core.into())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Segment {
    Key(String),
    Index(usize),
}

/// `span.claims[0].from` → `span`, `claims`, 0, `from`.
fn segments(at: &str) -> Option<Vec<Segment>> {
    let mut out = Vec::new();
    for part in at.split('.') {
        let (key, mut rest) = match part.find('[') {
            Some(open) => (&part[..open], &part[open..]),
            None => (part, ""),
        };
        if key.is_empty() {
            return None;
        }
        out.push(Segment::Key(key.to_string()));
        while let Some(inner) = rest.strip_prefix('[') {
            let close = inner.find(']')?;
            out.push(Segment::Index(inner[..close].parse().ok()?));
            rest = &inner[close + 1..];
        }
        if !rest.is_empty() {
            return None;
        }
    }
    Some(out)
}

fn walk<'v>(value: &'v mut YamlValue, segments: &[Segment]) -> Option<&'v mut YamlValue> {
    let Some((first, rest)) = segments.split_first() else {
        return Some(value);
    };
    let next = match (first, value) {
        (Segment::Key(key), YamlValue::Mapping(mapping)) => {
            mapping.get_mut(YamlValue::String(key.clone()))?
        }
        (Segment::Index(index), YamlValue::Sequence(items)) => items.get_mut(*index)?,
        _ => return None,
    };
    walk(next, rest)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refresh(at: &str, core: f64) -> WbSortRefresh {
        WbSortRefresh {
            path: "a.md".to_string(),
            at: at.to_string(),
            written: None,
            core,
        }
    }

    #[test]
    fn writes_only_the_keys_holding_a_refreshed_value() {
        let source = "---\ntype: person\nname:   'Kept as written'\nspan:\n  from:\n    kind: era\n    era: ERA-1\n    sort_derived: 3\nplacements:\n  - within: \"[[Hall]]\"\n    from: {kind: relative, of: \"[[B]]\", offset: 2, offset_unit: a}\n---\nBody\n";
        let updated = refresh_sort_derived(
            source,
            "a.md",
            &[
                refresh("span.from", 100.0),
                refresh("placements[0].from", 2.5),
            ],
        )
        .expect("refresh")
        .expect("changed");
        assert!(updated.contains("name:   'Kept as written'\n"));
        assert!(updated.contains("    sort_derived: 100\n"), "{updated}");
        assert!(updated.contains("sort_derived: 2.5"), "{updated}");
        assert!(updated.ends_with("---\nBody\n"));
        let again = refresh_sort_derived(
            &updated,
            "a.md",
            &[
                refresh("span.from", 100.0),
                refresh("placements[0].from", 2.5),
            ],
        )
        .expect("refresh");
        assert_eq!(again, None);
    }

    #[test]
    fn refuses_paths_that_lead_nowhere() {
        let source = "---\nspan: {}\n---\n";
        assert!(refresh_sort_derived(source, "a.md", &[refresh("span.from", 1.0)]).is_err());
        assert_eq!(
            segments("span.claims[0].from"),
            Some(vec![
                Segment::Key("span".into()),
                Segment::Key("claims".into()),
                Segment::Index(0),
                Segment::Key("from".into()),
            ])
        );
        assert_eq!(segments("span..from"), None);
    }
}
