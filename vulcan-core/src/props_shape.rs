//! The structural rules every frontmatter mapping obeys before anything else
//! walks it (worldbuilding spec 2.2 and 11.3):
//!
//! - nesting is at most [`MAX_DEPTH`] levels: the mapping is level 1, each
//!   nested map or list one more;
//! - no `__proto__` key at any depth;
//! - no integer-like key (`^(0|[1-9][0-9]*)$`) at any depth;
//! - an object with a reference key (`$id`, `$page`, `$note`, `$file`,
//!   `$rule`, `$unresolved`) is exactly its form: one reference key and
//!   `shown` (and `hash` with `$file`), all strings, or exactly
//!   `{"$unresolved": true}`; `$rule` has no form yet, so any object
//!   holding it is mixed.
//!
//! [`inspect`] walks iteratively, so arbitrarily deep input cannot exhaust
//! the stack, and stops at the depth limit before looking at anything else.
//! It works over YAML and JSON values through [`ShapeNode`].

/// The deepest nesting allowed; the mapping itself is level 1.
pub const MAX_DEPTH: usize = 32;

/// The keys that make an object a reference.
pub const REFERENCE_KEYS: [&str; 6] = ["$id", "$page", "$note", "$file", "$rule", "$unresolved"];

/// One step of a path into frontmatter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    Key(String),
    Index(usize),
}

/// A path into frontmatter, from the mapping down.
pub type ShapePath = Vec<Step>;

/// `placements[0].floors.0`, the form `wb check` diagnostics use; a key
/// containing `.`, `[`, `]` or `"` is a JSON string in brackets
/// (`params["geo.lat"]`).
#[must_use]
pub fn display_path(path: &[Step]) -> String {
    let mut out = String::new();
    for step in path {
        match step {
            Step::Key(key) if key.contains(['.', '[', ']', '"']) => {
                out.push('[');
                out.push_str(&serde_json::Value::from(key.as_str()).to_string());
                out.push(']');
            }
            Step::Key(key) => {
                if !out.is_empty() {
                    out.push('.');
                }
                out.push_str(key);
            }
            Step::Index(index) => {
                out.push('[');
                out.push_str(&index.to_string());
                out.push(']');
            }
        }
    }
    out
}

/// What [`inspect`] found, each list in document order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Shape {
    /// Nested deeper than [`MAX_DEPTH`]; nothing else was looked at.
    pub too_deep: bool,
    /// Paths of `__proto__` keys.
    pub proto_keys: Vec<ShapePath>,
    /// Paths of integer-like keys.
    pub integer_keys: Vec<ShapePath>,
    /// Paths of keys containing `.` (a rule-layer error, `shape.dotKey`;
    /// interchange carries them).
    pub dot_keys: Vec<ShapePath>,
    /// Paths of mixed reference objects, with the reference keys each holds.
    pub mixed_references: Vec<(ShapePath, Vec<String>)>,
}

impl Shape {
    /// Whether every rule interchange enforces holds (`dot_keys` aside).
    #[must_use]
    pub fn is_clean(&self) -> bool {
        !self.too_deep
            && self.proto_keys.is_empty()
            && self.integer_keys.is_empty()
            && self.mixed_references.is_empty()
    }

    /// Whether computations must skip the note (`shape.tooDeep`,
    /// `shape.protoKey`).
    #[must_use]
    pub fn blocks(&self) -> bool {
        self.too_deep || !self.proto_keys.is_empty()
    }

    /// The refusal for interchange and sync, by the spec's order: tooDeep,
    /// protoKey, integerKey, mixedReference; with the offending keys in
    /// document order.
    #[must_use]
    pub fn refusal(&self) -> Option<(&'static str, Vec<String>)> {
        let last_keys = |paths: &[ShapePath]| {
            let mut keys: Vec<String> = Vec::new();
            for path in paths {
                if let Some(Step::Key(key)) = path.last() {
                    if !keys.contains(key) {
                        keys.push(key.clone());
                    }
                }
            }
            keys
        };
        if self.too_deep {
            return Some(("props.tooDeep", Vec::new()));
        }
        if !self.proto_keys.is_empty() {
            return Some(("props.protoKey", last_keys(&self.proto_keys)));
        }
        if !self.integer_keys.is_empty() {
            return Some(("props.integerKey", last_keys(&self.integer_keys)));
        }
        if !self.mixed_references.is_empty() {
            let mut keys: Vec<String> = Vec::new();
            for (_, held) in &self.mixed_references {
                for key in held {
                    if !keys.contains(key) {
                        keys.push(key.clone());
                    }
                }
            }
            return Some(("props.mixedReference", keys));
        }
        None
    }
}

/// A tree [`inspect`] can walk: maps with string keys, lists and scalars.
pub trait ShapeNode {
    /// The entries of a map, in document order, keys as strings.
    fn entries(&self) -> Option<Vec<(String, &Self)>>;
    /// The items of a list.
    fn items(&self) -> Option<Vec<&Self>>;
    /// Whether the value is a string.
    fn is_string(&self) -> bool;
    /// Whether the value is the boolean `true`.
    fn is_true(&self) -> bool;
}

impl ShapeNode for serde_json::Value {
    fn entries(&self) -> Option<Vec<(String, &Self)>> {
        self.as_object().map(|object| {
            object
                .iter()
                .map(|(key, value)| (key.clone(), value))
                .collect()
        })
    }

    fn items(&self) -> Option<Vec<&Self>> {
        self.as_array().map(|items| items.iter().collect())
    }

    fn is_string(&self) -> bool {
        self.is_string()
    }

    fn is_true(&self) -> bool {
        self.as_bool() == Some(true)
    }
}

impl ShapeNode for yaml_serde::Value {
    fn entries(&self) -> Option<Vec<(String, &Self)>> {
        match self {
            Self::Mapping(mapping) => Some(
                mapping
                    .iter()
                    .map(|(key, value)| (crate::frontmatter_yaml::javascript_key(key), value))
                    .collect(),
            ),
            Self::Tagged(tagged) => tagged.value.entries(),
            _ => None,
        }
    }

    fn items(&self) -> Option<Vec<&Self>> {
        match self {
            Self::Sequence(items) => Some(items.iter().collect()),
            Self::Tagged(tagged) => tagged.value.items(),
            _ => None,
        }
    }

    fn is_string(&self) -> bool {
        matches!(self, Self::String(_))
    }

    fn is_true(&self) -> bool {
        matches!(self, Self::Bool(true))
    }
}

/// `^(0|[1-9][0-9]*)$`.
#[must_use]
pub fn is_integer_key(key: &str) -> bool {
    key == "0"
        || (key.starts_with(|ch: char| ('1'..='9').contains(&ch))
            && key.bytes().all(|byte| byte.is_ascii_digit()))
}

/// The reference keys a map holds when it is a mixed reference: not
/// exactly one of the forms `{"$id"|"$page"|"$note": string, "shown"?:
/// string}`, `{"$file": string, "hash"?: string, "shown"?: string}` or
/// `{"$unresolved": true}`. `$rule` has no form, so it is always mixed.
fn mixed<N: ShapeNode>(entries: &[(String, &N)]) -> Option<Vec<String>> {
    let held: Vec<String> = entries
        .iter()
        .map(|(key, _)| key.as_str())
        .filter(|key| REFERENCE_KEYS.contains(key))
        .map(str::to_string)
        .collect();
    let form = match held.as_slice() {
        [] => return None,
        [only] if only != "$rule" => only.as_str(),
        _ => return Some(held),
    };
    let exact = if form == "$unresolved" {
        entries.len() == 1 && entries[0].1.is_true()
    } else {
        entries.iter().all(|(key, value)| {
            (key == form || key == "shown" || (form == "$file" && key == "hash"))
                && value.is_string()
        })
    };
    (!exact).then_some(held)
}

/// Checks `root`, the frontmatter mapping (anything else has no keys to
/// check, and counts as level 1).
#[must_use]
pub fn inspect<N: ShapeNode>(root: &N) -> Shape {
    let mut shape = Shape::default();
    // The depth limit first, before anything else looks below it.
    let mut stack: Vec<(&N, usize)> = vec![(root, 1)];
    while let Some((node, depth)) = stack.pop() {
        let children: Vec<&N> = match (node.entries(), node.items()) {
            (Some(entries), _) => entries.into_iter().map(|(_, value)| value).collect(),
            (None, Some(items)) => items,
            (None, None) => continue,
        };
        if depth > MAX_DEPTH {
            shape.too_deep = true;
            return shape;
        }
        stack.extend(children.into_iter().map(|child| (child, depth + 1)));
    }
    // Then the keys, in document order: children pushed in reverse.
    let mut stack: Vec<(&N, ShapePath)> = vec![(root, Vec::new())];
    while let Some((node, path)) = stack.pop() {
        if let Some(entries) = node.entries() {
            if let Some(held) = mixed(&entries) {
                shape.mixed_references.push((path.clone(), held));
            }
            for (key, _) in &entries {
                let mut at = path.clone();
                at.push(Step::Key(key.clone()));
                if key == "__proto__" {
                    shape.proto_keys.push(at);
                } else {
                    if is_integer_key(key) {
                        shape.integer_keys.push(at.clone());
                    }
                    if key.contains('.') {
                        shape.dot_keys.push(at);
                    }
                }
            }
            for (key, value) in entries.into_iter().rev() {
                let mut at = path.clone();
                at.push(Step::Key(key));
                stack.push((value, at));
            }
        } else if let Some(items) = node.items() {
            for (index, item) in items.into_iter().enumerate().rev() {
                let mut at = path.clone();
                at.push(Step::Index(index));
                stack.push((item, at));
            }
        }
    }
    shape
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn nested(levels: usize) -> serde_json::Value {
        // `levels` maps, the outermost the frontmatter mapping.
        let mut value = json!("leaf");
        for _ in 0..levels {
            value = json!({ "a": value });
        }
        value
    }

    #[test]
    fn thirty_two_levels_are_allowed_and_thirty_three_are_not() {
        assert!(inspect(&nested(32)).is_clean());
        let deeper = inspect(&nested(33));
        assert!(deeper.too_deep);
        assert_eq!(
            deeper.refusal().map(|(code, _)| code),
            Some("props.tooDeep")
        );
    }

    #[test]
    fn lists_count_as_levels() {
        let mut value = json!(1);
        for _ in 0..31 {
            value = json!([value]);
        }
        assert!(inspect(&json!({ "a": value.clone() })).is_clean());
        assert!(inspect(&json!({ "a": [value] })).too_deep);
    }

    #[test]
    fn very_deep_input_does_not_exhaust_the_stack() {
        let mut value = json!(0);
        for _ in 0..50_000 {
            value = serde_json::Value::Array(vec![value]);
        }
        let mut root = json!({});
        root["a"] = value;
        assert!(inspect(&root).too_deep);
        // Drop iteratively: serde_json's Drop recurses.
        let mut current = root["a"].take();
        while let serde_json::Value::Array(mut items) = current {
            current = items.pop().unwrap_or(serde_json::Value::Null);
        }
    }

    #[test]
    fn keys_are_found_at_any_depth_in_document_order() {
        let yaml: yaml_serde::Value = yaml_serde::from_str(
            "ranks: {\"2\": b, \"1\": a, \"010\": c}\nplacements:\n  - within: \"[[Askia]]\"\n    floors: {\"0\": cellar, x: null}\ntraits:\n  __proto__: {polluted: true}\n",
        )
        .expect("yaml");
        let shape = inspect(&yaml);
        assert_eq!(
            shape
                .integer_keys
                .iter()
                .map(|path| display_path(path))
                .collect::<Vec<_>>(),
            ["ranks.2", "ranks.1", "placements[0].floors.0"]
        );
        assert_eq!(display_path(&shape.proto_keys[0]), "traits.__proto__");
        // The prototype key wins the refusal.
        assert_eq!(
            shape.refusal(),
            Some(("props.protoKey", vec!["__proto__".to_string()]))
        );
    }

    #[test]
    fn reference_objects_hold_exactly_their_form() {
        let clean = json!({
            "a": {"$id": "x", "shown": "X"},
            "b": {"$file": "m.png", "hash": "blake3:00"},
            "c": {"$note": "N"},
            "d": {"$unresolved": true},
        });
        assert!(inspect(&clean).is_clean());
        let shape = inspect(&json!({
            "a": {"$id": "x", "$note": "N"},
            "b": {"$note": "N", "secret": 1},
            "c": {"$note": "N", "hash": "blake3:00"},
            "d": {"$rule": "r"},
            "e": {"$id": 7},
            "f": {"$unresolved": true, "name": "N"},
            "g": {"$unresolved": "yes"},
        }));
        let found: Vec<_> = shape
            .mixed_references
            .iter()
            .map(|(path, keys)| (display_path(path), keys.clone()))
            .collect();
        assert_eq!(
            found,
            [
                (
                    "a".to_string(),
                    vec!["$id".to_string(), "$note".to_string()]
                ),
                ("b".to_string(), vec!["$note".to_string()]),
                ("c".to_string(), vec!["$note".to_string()]),
                ("d".to_string(), vec!["$rule".to_string()]),
                ("e".to_string(), vec!["$id".to_string()]),
                ("f".to_string(), vec!["$unresolved".to_string()]),
                ("g".to_string(), vec!["$unresolved".to_string()]),
            ]
        );
    }
}
