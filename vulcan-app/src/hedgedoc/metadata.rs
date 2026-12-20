//! HedgeDoc's YAML metadata block under `remote_metadata = "managed"`
//! (`docs/specs/hedgedoc-connector.md`, "Metadata").
//!
//! HedgeDoc reads a YAML block at the top of a note as the note's settings
//! (`title`, `tags`, `type: slide`, ...). Under managed metadata that block
//! stays out of the vault body: the route writes a generated one holding the
//! note's title and its `tags` property, plus the keys only HedgeDoc uses,
//! which the route's state keeps. Tags merge three-way as a set, because
//! HedgeDoc uses them to filter the history.

use crate::templates::{YamlMapping, YamlValue};
use crate::AppError;
use hedgesync_core::note_ref::split_frontmatter;
use serde::{Deserialize, Serialize};

/// What the route keeps per note about HedgeDoc's block.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct ManagedMetadata {
    /// The tags both sides last agreed on, for the three-way merge.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) tags: Vec<String>,
    /// The title HedgeDoc's block held after the last run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) title: Option<String>,
    /// Keys of HedgeDoc's block other than `title` and `tags`, written back
    /// on every push.
    #[serde(default, skip_serializing_if = "serde_json::Map::is_empty")]
    pub(super) keys: serde_json::Map<String, serde_json::Value>,
}

/// A parsed HedgeDoc metadata block.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct Block {
    pub(super) title: Option<String>,
    pub(super) tags: Option<Vec<String>>,
    pub(super) keys: serde_json::Map<String, serde_json::Value>,
}

/// The YAML between a block's delimiter lines.
fn inner_yaml(block: &str) -> &str {
    let inner = block.split_once('\n').map_or("", |(_, rest)| rest);
    let inner = inner.trim_end_matches(['\r', '\n', ' ', '\t']);
    inner.strip_suffix("---").unwrap_or(inner)
}

/// The YAML mapping a block holds, if it is one.
fn mapping(block: &str) -> Option<serde_json::Map<String, serde_json::Value>> {
    let yaml = inner_yaml(block);
    if yaml.trim().is_empty() {
        return Some(serde_json::Map::new());
    }
    match yaml_serde::from_str::<serde_json::Value>(yaml).ok()? {
        serde_json::Value::Object(map) => Some(map),
        serde_json::Value::Null => Some(serde_json::Map::new()),
        _ => None,
    }
}

/// Tags as HedgeDoc and Obsidian write them: a list, or one string of
/// comma-separated names; a leading `#` is dropped.
fn tag_list(value: &serde_json::Value) -> Option<Vec<String>> {
    let names: Vec<String> = match value {
        serde_json::Value::String(text) => text.split(',').map(str::to_string).collect(),
        serde_json::Value::Array(items) => items
            .iter()
            .map(|item| match item {
                serde_json::Value::String(text) => text.clone(),
                other => other.to_string(),
            })
            .collect(),
        serde_json::Value::Null => Vec::new(),
        _ => return None,
    };
    let mut tags = Vec::new();
    for name in names {
        let name = name.trim().trim_start_matches('#').trim().to_string();
        if !name.is_empty() && !tags.contains(&name) {
            tags.push(name);
        }
    }
    Some(tags)
}

/// Splits a leading metadata block off `text`: the parsed block and the
/// rest. `None` when the text does not begin with a YAML mapping block.
pub(super) fn split(text: &str) -> Option<(Block, &str)> {
    let (Some(block), body) = split_frontmatter(text) else {
        return None;
    };
    let mut keys = mapping(block)?;
    let title = match keys.remove("title") {
        Some(serde_json::Value::String(title)) => Some(title),
        Some(serde_json::Value::Null) | None => None,
        Some(other) => Some(other.to_string()),
    };
    let tags = keys.remove("tags").and_then(|value| tag_list(&value));
    Some((Block { title, tags, keys }, body))
}

/// `text` without a leading metadata block.
pub(super) fn strip(text: &str) -> &str {
    split(text).map_or(text, |(_, body)| body)
}

/// The vault note's tags: its `tags` property, from the file's head.
pub(super) fn vault_tags(head: &str) -> Vec<String> {
    let (Some(block), _) = split_frontmatter(head) else {
        return Vec::new();
    };
    mapping(block)
        .and_then(|map| map.get("tags").and_then(tag_list))
        .unwrap_or_default()
}

/// The file's head with its `tags` property set to `tags` (removed when
/// empty), the rest of the frontmatter as it is.
///
/// # Errors
///
/// When the frontmatter cannot be edited.
pub(super) fn with_tags(head: &str, path: &str, tags: &[String]) -> Result<String, AppError> {
    let value = (!tags.is_empty())
        .then(|| YamlValue::Sequence(tags.iter().cloned().map(YamlValue::String).collect()));
    let edited =
        vulcan_core::refactor::patch_frontmatter_source(head, path, &[("tags".into(), value)])
            .map_err(AppError::operation)?;
    Ok(edited)
}

/// The title HedgeDoc should show: the note's name, unless the body begins
/// with a level-1 heading, which HedgeDoc takes as the title itself.
pub(super) fn title_for(path: &str, body: &str) -> Option<String> {
    let first = body.lines().find(|line| !line.trim().is_empty());
    if first.is_some_and(|line| line.starts_with("# ") || line.trim_end() == "#") {
        return None;
    }
    let name = path.rsplit('/').next().unwrap_or(path);
    Some(name.strip_suffix(".md").unwrap_or(name).to_string())
}

/// The block a route writes: `title`, `tags`, then HedgeDoc's own keys;
/// nothing at all when there is nothing to say.
pub(super) fn render(
    title: Option<&str>,
    tags: &[String],
    keys: &serde_json::Map<String, serde_json::Value>,
) -> String {
    let mut map = YamlMapping::new();
    if let Some(title) = title {
        map.insert(
            YamlValue::String("title".into()),
            YamlValue::String(title.to_string()),
        );
    }
    if !tags.is_empty() {
        map.insert(
            YamlValue::String("tags".into()),
            YamlValue::Sequence(tags.iter().cloned().map(YamlValue::String).collect()),
        );
    }
    for (key, value) in keys {
        if let Ok(value) = yaml_serde::to_value(value) {
            map.insert(YamlValue::String(key.clone()), value);
        }
    }
    if map.is_empty() {
        return String::new();
    }
    let yaml =
        vulcan_core::frontmatter_yaml::to_string(&YamlValue::Mapping(map)).unwrap_or_default();
    format!("---\n{yaml}---\n")
}

/// Merges tag sets three-way: a tag stays when both sides have it or one
/// side added it since `base`, and goes when one side removed it. Without a
/// base both sides' tags are kept. The vault's order comes first.
pub(super) fn merge_tags(
    base: Option<&[String]>,
    vault: &[String],
    remote: &[String],
) -> Vec<String> {
    let added = |tag: &String| base.is_none_or(|base| !base.contains(tag));
    let mut merged = Vec::new();
    for tag in vault {
        if (remote.contains(tag) || added(tag)) && !merged.contains(tag) {
            merged.push(tag.clone());
        }
    }
    for tag in remote {
        if !vault.contains(tag) && added(tag) && !merged.contains(tag) {
            merged.push(tag.clone());
        }
    }
    merged
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tags(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_string()).collect()
    }

    #[test]
    fn blocks_split_into_title_tags_and_hedgedocs_own_keys() {
        let (block, body) =
            split("---\ntitle: Plan\ntags: [a, '#b']\ntype: slide\n---\n# Body\n").unwrap();
        assert_eq!(block.title.as_deref(), Some("Plan"));
        assert_eq!(block.tags, Some(tags(&["a", "b"])));
        assert_eq!(block.keys["type"], "slide");
        assert_eq!(body, "# Body\n");
        assert!(split("no block\n").is_none());
        assert!(
            split("---\n- a list\n---\nbody\n").is_none(),
            "only mappings are metadata"
        );
        assert_eq!(strip("---\n---\nbody\n"), "body\n");
    }

    #[test]
    fn generated_blocks_round_trip_and_vanish_when_empty() {
        let mut keys = serde_json::Map::new();
        keys.insert("type".into(), "slide".into());
        let block = render(Some("Plan: one"), &tags(&["a", "b"]), &keys);
        assert_eq!(
            block,
            "---\ntitle: \"Plan: one\"\ntags:\n  - a\n  - b\ntype: slide\n---\n"
        );
        let text = format!("{block}text");
        let (parsed, rest) = split(&text).unwrap();
        assert_eq!(parsed.title.as_deref(), Some("Plan: one"));
        assert_eq!(parsed.tags, Some(tags(&["a", "b"])));
        assert_eq!(parsed.keys, keys);
        assert_eq!(rest, "text");
        assert_eq!(render(None, &[], &serde_json::Map::new()), "");
    }

    #[test]
    fn tags_merge_as_sets() {
        let base = tags(&["a", "b", "c"]);
        // The vault dropped b and added d; HedgeDoc dropped c and added e.
        assert_eq!(
            merge_tags(
                Some(&base),
                &tags(&["a", "c", "d"]),
                &tags(&["a", "b", "e"])
            ),
            tags(&["a", "d", "e"])
        );
        assert_eq!(
            merge_tags(None, &tags(&["a"]), &tags(&["b", "a"])),
            tags(&["a", "b"])
        );
    }

    #[test]
    fn titles_come_from_the_name_unless_a_heading_leads() {
        assert_eq!(
            title_for("Shared/Plan.md", "Text\n").as_deref(),
            Some("Plan")
        );
        assert_eq!(title_for("Shared/Plan.md", "\n# Heading\n"), None);
        assert_eq!(title_for("Plan.md", "## Sub\n").as_deref(), Some("Plan"));
    }

    #[test]
    fn vault_tags_read_and_write_the_frontmatter() {
        let head = "---\nhedgedoc: x\ntags: [one]\n---\n";
        assert_eq!(vault_tags(head), tags(&["one"]));
        let written = with_tags(head, "N.md", &tags(&["one", "two"])).unwrap();
        assert_eq!(vault_tags(&written), tags(&["one", "two"]));
        assert!(written.starts_with("---\nhedgedoc: x\n"));
        let cleared = with_tags(&written, "N.md", &[]).unwrap();
        assert_eq!(cleared, "---\nhedgedoc: x\n---\n");
        assert_eq!(
            vault_tags(&with_tags("", "N.md", &tags(&["new"])).unwrap()),
            tags(&["new"])
        );
    }
}
