//! Pulled props: a page's `props` as its note's frontmatter (worldbuilding
//! RFC 0001 §4.3–§4.5).
//!
//! The frontmatter is the props as stored, in canonical layout, with three
//! adjustments:
//!
//! - **References the vault cannot name** (§4.4, b2c9176): a `$id` or
//!   `$page` naming a page this vault has no note for is left out (the
//!   item, or the key when nothing else was in it), kept in route state,
//!   and reported as `pull.referenceElsewhere` by key and item key, never
//!   with its shown text. A readers projection's `{"$unresolved": true}` is
//!   dropped too, with nothing in the note or its diagnostics: only the
//!   run's count says how many.
//! - **Tags** (§4.5): tags the push kept back (anything not public on a
//!   page players read) come back from the note as it is, and a tag the
//!   note writes in its body is not written into its frontmatter again. An
//!   audience the app changed (props derive it from the page's readers)
//!   that disagrees with the body's tag is reported as
//!   `props.audienceMismatch`.
//! - **Nothing of Vulcan's own** is added beside props, so a note pushed
//!   and pulled again comes back byte for byte (spec IX-7), except a
//!   `title` the file name cannot carry on a page without `name`, and the
//!   readers' audience tag on props that say none.

use super::transform::audience_tag;
use std::collections::BTreeMap;
use std::sync::LazyLock;
use vulcan_core::interchange_props::{
    props_to_frontmatter, InterchangeContext, PropObject, PropValue,
};

/// An audience tag written in a note's body.
static BODY_AUDIENCE: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"(?:^|\s)#(audience/[\p{L}\p{N}_/-]+)").expect("pattern is valid")
});

/// A page's props made into frontmatter.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct PulledProps {
    /// The YAML between the fences; empty when nothing is left.
    pub(super) yaml: String,
    /// References left out, by path (`cites[0]`, `placements[p2].within`),
    /// with the stored value as JSON, for a later push to send back.
    pub(super) withheld: BTreeMap<String, String>,
    /// How many `$unresolved` placeholders were dropped.
    pub(super) hidden: usize,
    /// `(kind, message)` pairs for the report.
    pub(super) diagnostics: Vec<(String, String)>,
}

/// What a page's props are rendered against.
pub(super) struct PullPropsContext<'a> {
    /// Typed notes by entity id and pulled pages by page id.
    pub(super) names: &'a InterchangeContext,
    /// Tag prefixes the push lets through to pages players read.
    pub(super) public: &'a [String],
    /// The page's computed readers.
    pub(super) readers: &'a str,
    /// The page's title and the note's file name.
    pub(super) title: &'a str,
    pub(super) stem: &'a str,
    /// The note's body as the pull writes it.
    pub(super) body: &'a str,
    /// The note as it is in the vault, if it exists.
    pub(super) local: Option<&'a str>,
}

/// Renders `props` (`JSON.stringify` form) as frontmatter.
///
/// # Errors
///
/// Props that are not an object, or that the canonical layout cannot
/// write; the message names the problem.
pub(super) fn pulled_props(
    props: &str,
    context: &PullPropsContext<'_>,
) -> Result<PulledProps, String> {
    let props = serde_json::from_str::<PropObject>(props)
        .map_err(|_| "rpg-engine sent props that are not an object".to_string())?;
    let mut out = PulledProps::default();
    let mut kept = PropObject::new();
    for (key, value) in props.iter() {
        if let Some(value) = strip(value, key, context.names, &mut out) {
            kept.insert(key, value);
        }
    }
    let tags = settle_tags(&kept, context, &mut out);
    let mut object = PropObject::new();
    let mut placed = false;
    for (key, value) in kept.iter() {
        if key == "tags" {
            placed = true;
            if let Some(tags) = &tags {
                object.insert(key, tags.clone());
            }
        } else {
            object.insert(key, value.clone());
        }
    }
    if let (false, Some(tags)) = (placed, tags) {
        object.insert("tags", tags);
    }
    if context.title != context.stem
        && object.get("title").is_none()
        && object.get("name").is_none()
    {
        object.insert("title", PropValue::String(context.title.to_string()));
    }
    if !object.is_empty() {
        out.yaml =
            props_to_frontmatter(&object, context.names).map_err(|error| error.to_string())?;
    }
    Ok(out)
}

/// The note a page renders to: its frontmatter, if any, and its body.
pub(super) fn render_with_props(yaml: &str, body: &str) -> String {
    let mut note = String::new();
    if !yaml.is_empty() {
        note.push_str("---\n");
        note.push_str(yaml);
        note.push_str("---\n");
        // One blank line after the frontmatter, unless the body brings it
        // (a body pushed from a note keeps the note's own).
        if !body.is_empty() && !body.starts_with('\n') {
            note.push('\n');
        }
    }
    note.push_str(body);
    if !body.is_empty() && !body.ends_with('\n') {
        note.push('\n');
    }
    note
}

/// `props` with the references a pull left out put back where they were,
/// for a push of a page that was pulled (RFC 0001 §4.4). A key the note
/// sets itself wins over one held back: the user changed it.
pub(super) fn restore_withheld(
    props: &PropObject,
    withheld: &BTreeMap<String, String>,
) -> PropObject {
    let mut out = props.clone();
    for (path, value) in withheld {
        let Ok(value) = serde_json::from_str::<PropValue>(value) else {
            continue;
        };
        let segments = parse_path(path);
        let Some((PathSegment::Key(first), rest)) = segments.split_first() else {
            continue;
        };
        if rest.is_empty() {
            if out.get(first).is_none() {
                out.insert(first, value);
            }
            continue;
        }
        // Inside a key the note left out entirely, rebuild it; inside one
        // it holds, put the item back.
        let mut current = out.get(first).cloned().unwrap_or_else(|| match rest[0] {
            PathSegment::Key(_) => PropValue::Object(PropObject::new()),
            PathSegment::Item(_) => PropValue::Array(Vec::new()),
        });
        restore_into(&mut current, rest, value);
        out.insert(first, current);
    }
    out
}

#[derive(Debug, PartialEq, Eq)]
enum PathSegment {
    Key(String),
    Item(String),
}

/// `placements[p2].within` as its segments; item keys that are all digits
/// are indexes.
fn parse_path(path: &str) -> Vec<PathSegment> {
    let mut segments = Vec::new();
    for part in path.split('.') {
        let (key, mut items) = match part.find('[') {
            Some(at) => (&part[..at], &part[at..]),
            None => (part, ""),
        };
        if !key.is_empty() {
            segments.push(PathSegment::Key(key.to_string()));
        }
        while let Some(rest) = items.strip_prefix('[') {
            let Some(end) = rest.find(']') else { break };
            segments.push(PathSegment::Item(rest[..end].to_string()));
            items = &rest[end + 1..];
        }
    }
    segments
}

fn restore_into(current: &mut PropValue, path: &[PathSegment], value: PropValue) {
    let Some((segment, rest)) = path.split_first() else {
        return;
    };
    match (segment, current) {
        (PathSegment::Key(key), PropValue::Object(object)) => {
            if rest.is_empty() {
                if object.get(key).is_none() {
                    object.insert(key, value);
                }
            } else if let Some(child) = object.get_mut(key) {
                restore_into(child, rest, value);
            }
        }
        (PathSegment::Item(item), PropValue::Array(items)) => {
            let keyed = items.iter_mut().find(|candidate| match candidate {
                PropValue::Object(object) => {
                    matches!(object.get("key"), Some(PropValue::String(key)) if key == item)
                }
                _ => false,
            });
            match (keyed, rest.is_empty()) {
                (Some(child), false) => restore_into(child, rest, value),
                (None, true) => match item.parse::<usize>() {
                    Ok(index) if index <= items.len() => items.insert(index, value),
                    _ => items.push(value),
                },
                // A keyed item the note no longer has: the user removed it.
                _ => {}
            }
        }
        _ => {}
    }
}

fn item_path(path: &str, index: usize, item: &PropValue) -> String {
    match item {
        PropValue::Object(object) => match object.get("key") {
            Some(PropValue::String(key)) => format!("{path}[{key}]"),
            _ => format!("{path}[{index}]"),
        },
        _ => format!("{path}[{index}]"),
    }
}

/// `value` without the references the vault cannot name; `None` when
/// nothing is left of it.
fn strip(
    value: &PropValue,
    path: &str,
    names: &InterchangeContext,
    out: &mut PulledProps,
) -> Option<PropValue> {
    match value {
        PropValue::Object(object) => {
            if object.get("$unresolved").is_some() {
                out.hidden += 1;
                return None;
            }
            let unnamed = match (object.get("$id"), object.get("$page")) {
                (Some(PropValue::String(id)), _) => !names.names_entity(id),
                (_, Some(PropValue::String(page))) => !names.names_page(page),
                _ => false,
            };
            if unnamed {
                out.withheld.insert(path.to_string(), value.to_json());
                out.diagnostics.push((
                    "pull.referenceElsewhere".to_string(),
                    format!("`{path}` names a page this vault has no note for; left out of the note and kept for the push"),
                ));
                return None;
            }
            if ["$id", "$page", "$note", "$file"]
                .iter()
                .any(|key| object.get(key).is_some())
            {
                return Some(value.clone());
            }
            let mut kept = PropObject::new();
            for (key, child) in object.iter() {
                if let Some(child) = strip(child, &format!("{path}.{key}"), names, out) {
                    kept.insert(key, child);
                }
            }
            Some(PropValue::Object(kept))
        }
        PropValue::Array(items) => {
            let kept = items
                .iter()
                .enumerate()
                .filter_map(|(index, item)| strip(item, &item_path(path, index, item), names, out))
                .collect::<Vec<_>>();
            (items.is_empty() || !kept.is_empty()).then_some(PropValue::Array(kept))
        }
        other => Some(other.clone()),
    }
}

fn strings(value: Option<&PropValue>) -> Vec<String> {
    match value {
        Some(PropValue::Array(items)) => items
            .iter()
            .filter_map(|item| match item {
                PropValue::String(text) => Some(text.clone()),
                _ => None,
            })
            .collect(),
        Some(PropValue::String(text)) => vec![text.clone()],
        _ => Vec::new(),
    }
}

/// The tags the note's frontmatter should hold, `None` for none.
fn settle_tags(
    props: &PropObject,
    context: &PullPropsContext<'_>,
    out: &mut PulledProps,
) -> Option<PropValue> {
    let mut tags = strings(props.get("tags"));
    // Tags the push kept back come back from the note.
    if let Some(local) = context.local {
        let is_public = |tag: &str| {
            context
                .public
                .iter()
                .any(|prefix| tag.starts_with(prefix.as_str()))
        };
        for tag in local_tags(local) {
            if !is_public(&tag) && !tags.contains(&tag) {
                tags.push(tag);
            }
        }
    }
    let body_audience = BODY_AUDIENCE
        .captures_iter(context.body)
        .filter_map(|captures| captures.get(1).map(|tag| tag.as_str().to_string()))
        .collect::<Vec<_>>();
    let props_audience = tags
        .iter()
        .filter(|tag| tag.starts_with("audience/"))
        .cloned()
        .collect::<Vec<_>>();
    if !body_audience.is_empty() {
        let disagrees = props_audience
            .iter()
            .any(|tag| !body_audience.contains(tag));
        if disagrees {
            out.diagnostics.push((
                "props.audienceMismatch".to_string(),
                format!(
                    "the page's audience in rpg-engine ({}) disagrees with the tag in the note's body ({}); fix the body's tag",
                    props_audience.join(", "),
                    body_audience.join(", ")
                ),
            ));
        }
        // The body says it; a GMs' audience from the app still stands, so a
        // disagreement never widens the note.
        tags.retain(|tag| {
            if body_audience.contains(tag) {
                false
            } else if tag.starts_with("audience/") {
                disagrees && tag == "audience/gm"
            } else {
                true
            }
        });
    } else if props_audience.is_empty() {
        tags.push(audience_tag(context.readers).to_string());
    }
    if tags.is_empty() && props.get("tags").is_none() {
        return None;
    }
    (!tags.is_empty()).then(|| PropValue::Array(tags.into_iter().map(PropValue::String).collect()))
}

/// The tags in a note's frontmatter.
fn local_tags(note: &str) -> Vec<String> {
    let Some(rest) = note.strip_prefix("---\n") else {
        return Vec::new();
    };
    let Some(end) = rest.find("\n---") else {
        return Vec::new();
    };
    let Ok(yaml) = yaml_serde::from_str::<yaml_serde::Value>(&rest[..=end]) else {
        return Vec::new();
    };
    match yaml.get("tags") {
        Some(yaml_serde::Value::Sequence(items)) => items
            .iter()
            .filter_map(|item| item.as_str().map(str::to_string))
            .collect(),
        Some(yaml_serde::Value::String(tag)) => vec![tag.clone()],
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names() -> InterchangeContext {
        let mut names = InterchangeContext::new();
        names.add_note("Furt", "id-furt");
        names.add_page("Overview", "pg-overview");
        names
    }

    fn render(props: &str, body: &str, local: Option<&str>) -> (String, PulledProps) {
        let names = names();
        let public = vec!["audience/".to_string()];
        let pulled = pulled_props(
            props,
            &PullPropsContext {
                names: &names,
                public: &public,
                readers: "all",
                title: "Hralf",
                stem: "Hralf",
                body,
                local,
            },
        )
        .expect("props");
        (render_with_props(&pulled.yaml, body), pulled)
    }

    #[test]
    fn props_become_canonical_frontmatter_with_references_by_name() {
        let (note, pulled) = render(
            r#"{"type":"npc","name":"Hralf","cites":[{"$id":"id-furt","shown":"die Furt"},{"$page":"pg-overview"}],"tags":["audience/players"]}"#,
            "A ferryman.\n",
            None,
        );
        assert_eq!(
            note,
            "---\ntype: npc\nname: Hralf\ncites:\n  - \"[[Furt|die Furt]]\"\n  - \"[[Overview]]\"\ntags:\n  - audience/players\n---\n\nA ferryman.\n"
        );
        assert!(pulled.diagnostics.is_empty());
    }

    #[test]
    fn a_reference_to_an_entity_the_vault_lacks_is_withheld_by_item_key() {
        let (note, pulled) = render(
            r#"{"type":"npc","world":{"$id":"id-elsewhere","shown":"Secret"},"placements":[{"within":{"$id":"id-elsewhere"},"key":"p2"},{"within":{"$id":"id-furt"},"key":"p3"}],"tags":["audience/players"]}"#,
            "Body.\n",
            None,
        );
        assert!(!note.contains("world"), "{note}");
        assert!(!note.contains("Secret"), "{note}");
        assert!(note.contains("within: \"[[Furt]]\""), "{note}");
        assert!(note.contains("key: p2"), "{note}");
        assert_eq!(
            pulled.withheld.keys().collect::<Vec<_>>(),
            vec!["placements[p2].within", "world"]
        );
        assert_eq!(
            pulled.withheld["world"],
            r#"{"$id":"id-elsewhere","shown":"Secret"}"#
        );
        assert!(pulled.diagnostics.iter().all(
            |(kind, message)| kind == "pull.referenceElsewhere" && !message.contains("Secret")
        ));
    }

    #[test]
    fn withheld_references_go_back_where_they_were_unless_the_note_set_them() {
        let (_, pulled) = render(
            r#"{"type":"npc","world":{"$id":"id-elsewhere"},"cites":[{"$id":"id-furt"},{"$id":"id-elsewhere"}],"placements":[{"within":{"$id":"id-elsewhere"},"key":"p2"}],"tags":["audience/players"]}"#,
            "Body.\n",
            None,
        );
        let note = serde_json::from_str::<PropObject>(
            r#"{"type":"npc","cites":[{"$id":"id-furt"}],"placements":[{"key":"p2"}],"tags":["audience/players"]}"#,
        )
        .expect("props");
        assert_eq!(
            restore_withheld(&note, &pulled.withheld).to_json(),
            r#"{"type":"npc","cites":[{"$id":"id-furt"},{"$id":"id-elsewhere"}],"placements":[{"key":"p2","within":{"$id":"id-elsewhere"}}],"tags":["audience/players"],"world":{"$id":"id-elsewhere"}}"#
        );
        let set =
            serde_json::from_str::<PropObject>(r#"{"world":{"$note":"Mine"}}"#).expect("props");
        assert_eq!(
            restore_withheld(&set, &pulled.withheld)
                .get("world")
                .map(PropValue::to_json),
            Some(r#"{"$note":"Mine"}"#.to_string())
        );
    }

    #[test]
    fn unresolved_placeholders_leave_no_trace_in_the_note() {
        let (note, pulled) = render(
            r#"{"type":"npc","cites":[{"$unresolved":true}],"allies":[{"$unresolved":true},{"$id":"id-furt"}],"tags":["audience/players"]}"#,
            "Body.\n",
            None,
        );
        assert_eq!(
            note,
            "---\ntype: npc\nallies:\n  - \"[[Furt]]\"\ntags:\n  - audience/players\n---\n\nBody.\n"
        );
        assert_eq!(pulled.hidden, 2);
        assert!(pulled.diagnostics.is_empty());
        assert!(pulled.withheld.is_empty());
    }

    #[test]
    fn tags_kept_back_on_push_come_back_from_the_note() {
        let local = "---\ntype: npc\ntags:\n  - audience/players\n  - lorebook/x\n---\n\nOld.\n";
        let (note, _) = render(
            r#"{"type":"npc","tags":["audience/players"]}"#,
            "New.\n",
            Some(local),
        );
        assert_eq!(
            note,
            "---\ntype: npc\ntags:\n  - audience/players\n  - lorebook/x\n---\n\nNew.\n"
        );
    }

    #[test]
    fn a_note_whose_audience_tag_is_in_its_body_round_trips_byte_for_byte() {
        let original = "---\nkind: prep\n---\n\nNext time. #audience/gm\n";
        let (note, pulled) = render(
            r#"{"kind":"prep","tags":["audience/gm"]}"#,
            "Next time. #audience/gm\n",
            Some(original),
        );
        assert_eq!(note, original);
        assert!(pulled.diagnostics.is_empty());
    }

    #[test]
    fn an_app_audience_change_against_the_bodys_tag_is_reported() {
        let original = "---\nkind: prep\n---\n\nNext time. #audience/players\n";
        let (note, pulled) = render(
            r#"{"kind":"prep","tags":["audience/gm"]}"#,
            "Next time. #audience/players\n",
            Some(original),
        );
        assert!(pulled
            .diagnostics
            .iter()
            .any(|(kind, _)| kind == "props.audienceMismatch"));
        // Narrowed in the app: the GMs' tag stands, so the note never reads
        // as the players'.
        assert!(note.contains("audience/gm"), "{note}");
        let (note, pulled) = render(
            r#"{"kind":"prep","tags":["audience/players"]}"#,
            "Next time. #audience/gm\n",
            None,
        );
        assert!(pulled
            .diagnostics
            .iter()
            .any(|(kind, _)| kind == "props.audienceMismatch"));
        assert!(!note.contains("audience/players"), "{note}");
    }

    #[test]
    fn props_without_an_audience_get_the_readers_tag_and_a_title_the_name_lacks() {
        let names = names();
        let public = vec!["audience/".to_string()];
        let pulled = pulled_props(
            r#"{"kind":"status"}"#,
            &PullPropsContext {
                names: &names,
                public: &public,
                readers: "restricted",
                title: "Where: things",
                stem: "Where things",
                body: "",
                local: None,
            },
        )
        .expect("props");
        assert_eq!(
            pulled.yaml,
            "kind: status\ntags:\n  - audience/gm\ntitle: \"Where: things\"\n"
        );
    }
}
