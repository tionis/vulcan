//! The worldbuilding model's interchange form of a note's frontmatter: `props`.
//!
//! rpg-engine stores a synced entity's frontmatter as `props`, an ordered JSON
//! object (worldbuilding spec 11.3, RFC 0001 §4.3). This module converts
//! between the two without depending on any connector:
//!
//! - [`frontmatter_to_props`] parses frontmatter YAML (core schema, key order
//!   kept) and turns whole-value note references into their interchange
//!   forms: `{"$id"}` for a typed note, `{"$file", "hash"}` for an
//!   attachment, `{"$page"}` for a synced untyped page, `{"$note"}` for
//!   anything else, each with `"shown"` for display text. Frontmatter that
//!   breaks the structural rules of [`crate::props_shape`] is refused before
//!   anything else walks it, with the first of `props.tooDeep`,
//!   `props.protoKey`, `props.integerKey` and `props.mixedReference`.
//! - [`props_to_frontmatter`] turns the references back into wikilinks and
//!   writes the canonical layout with [`crate::frontmatter_yaml`], the bytes
//!   Obsidian's `processFrontMatter` writes.
//! - [`PropObject::to_json`] is `JSON.stringify` and [`props_hash`] the
//!   `props_hash` over it, with ECMAScript string escaping and number
//!   formatting.
//!
//! Objects follow JavaScript property order (integer-like keys first in
//! ascending order, then insertion order), because the reference
//! implementation and rpg-engine hold props as JavaScript objects. The
//! spec repository's `fixtures/interchange` pins every output.

use crate::frontmatter_yaml::{
    array_index, javascript_number_to_string, javascript_object_entries,
};
use regex::Regex;
use serde::de::{self, Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use serde::ser::{Serialize, SerializeMap, SerializeSeq, Serializer};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt::{self, Write as _};
use std::sync::LazyLock;
use yaml_serde::Value as YamlValue;

/// A whole, name-only wikilink (spec 2.3): group 1 is the name, group 2 the
/// display text.
static REFERENCE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\[\[([^\[\]/|#]+)(?:\|([^\[\]]+))?\]\]$").expect("reference pattern is valid")
});

/// One value of `props`: a JSON value whose objects keep JavaScript property
/// order.
#[derive(Debug, Clone, PartialEq)]
pub enum PropValue {
    Null,
    Bool(bool),
    /// A JavaScript number.
    Number(f64),
    String(String),
    Array(Vec<PropValue>),
    Object(PropObject),
}

/// A JSON object in JavaScript property order: integer-like keys (array
/// indices) first in ascending order, then the others in insertion order.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PropObject {
    entries: Vec<(String, PropValue)>,
}

impl PropObject {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets `key` as a JavaScript assignment does: an existing key keeps its
    /// position, a new array-index key goes among the others in ascending
    /// order, any other new key goes last.
    pub fn insert(&mut self, key: impl Into<String>, value: PropValue) {
        let key = key.into();
        if let Some(entry) = self
            .entries
            .iter_mut()
            .find(|(existing, _)| *existing == key)
        {
            entry.1 = value;
            return;
        }
        let position = match array_index(&key) {
            Some(index) => self
                .entries
                .iter()
                .position(|(existing, _)| array_index(existing).is_none_or(|other| other > index))
                .unwrap_or(self.entries.len()),
            None => self.entries.len(),
        };
        self.entries.insert(position, (key, value));
    }

    #[must_use]
    pub fn get(&self, key: &str) -> Option<&PropValue> {
        self.entries
            .iter()
            .find(|(existing, _)| existing == key)
            .map(|(_, value)| value)
    }

    pub fn get_mut(&mut self, key: &str) -> Option<&mut PropValue> {
        self.entries
            .iter_mut()
            .find(|(existing, _)| existing == key)
            .map(|(_, value)| value)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &PropValue)> {
        self.entries
            .iter()
            .map(|(key, value)| (key.as_str(), value))
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// `JSON.stringify(props)`: no whitespace, keys in order.
    #[must_use]
    pub fn to_json(&self) -> String {
        let mut out = String::new();
        write_json_object(&mut out, self, None, "");
        out
    }

    /// `JSON.stringify(props, null, 2)`, the fixture's `props.json` layout.
    #[must_use]
    pub fn to_json_pretty(&self) -> String {
        let mut out = String::new();
        write_json_object(&mut out, self, Some("  "), "");
        out
    }
}

impl PropValue {
    /// `JSON.stringify(value)`.
    #[must_use]
    pub fn to_json(&self) -> String {
        let mut out = String::new();
        write_json(&mut out, self, None, "");
        out
    }
}

/// `"sha256:"` and the lowercase hex SHA-256 of `JSON.stringify(props)`.
#[must_use]
pub fn props_hash(props: &PropObject) -> String {
    let digest = Sha256::digest(props.to_json().as_bytes());
    let mut out = String::with_capacity(7 + 64);
    out.push_str("sha256:");
    for byte in digest {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// What the converter knows about the vault: typed notes and their entity
/// ids, attachments and their content hashes, synced untyped pages and their
/// page ids. Names are note or attachment basenames as references write
/// them.
#[derive(Debug, Clone, Default)]
pub struct InterchangeContext {
    notes: BTreeMap<String, String>,
    files: BTreeMap<String, String>,
    pages: BTreeMap<String, String>,
    note_names: BTreeMap<String, String>,
    page_names: BTreeMap<String, String>,
}

impl InterchangeContext {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// A typed note `name` with entity id `id`.
    pub fn add_note(&mut self, name: impl Into<String>, id: impl Into<String>) {
        let (name, id) = (name.into(), id.into());
        self.note_names.insert(id.clone(), name.clone());
        self.notes.insert(name, id);
    }

    /// An attachment `name` with content hash `hash` (`blake3:<hex>`).
    pub fn add_file(&mut self, name: impl Into<String>, hash: impl Into<String>) {
        self.files.insert(name.into(), hash.into());
    }

    /// A synced untyped page `name` with page id `page_id`.
    pub fn add_page(&mut self, name: impl Into<String>, page_id: impl Into<String>) {
        let (name, page_id) = (name.into(), page_id.into());
        self.page_names.insert(page_id.clone(), name.clone());
        self.pages.insert(name, page_id);
    }

    /// Whether a typed note holds entity id `id`.
    #[must_use]
    pub fn names_entity(&self, id: &str) -> bool {
        self.note_names.contains_key(id)
    }

    /// Whether a synced untyped page with id `page_id` has a note.
    #[must_use]
    pub fn names_page(&self, page_id: &str) -> bool {
        self.page_names.contains_key(page_id)
    }

    /// Reads the fixture's `context.json` form:
    /// `{"notes": {name: id}, "pages": {name: page id}, "files": {name: hash}}`.
    ///
    /// # Errors
    ///
    /// Returns the JSON error for malformed input.
    pub fn from_json(source: &str) -> Result<Self, serde_json::Error> {
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Raw {
            #[serde(default)]
            notes: BTreeMap<String, String>,
            #[serde(default)]
            pages: BTreeMap<String, String>,
            #[serde(default)]
            files: BTreeMap<String, String>,
        }
        let raw: Raw = serde_json::from_str(source)?;
        let mut context = Self::new();
        for (name, id) in raw.notes {
            context.add_note(name, id);
        }
        for (name, page_id) in raw.pages {
            context.add_page(name, page_id);
        }
        for (name, hash) in raw.files {
            context.add_file(name, hash);
        }
        Ok(context)
    }

    fn reference(&self, name: &str, shown: Option<&str>) -> PropValue {
        let mut object = PropObject::new();
        if let Some(id) = self.notes.get(name) {
            object.insert("$id", PropValue::String(id.clone()));
        } else if let Some(hash) = self.files.get(name) {
            object.insert("$file", PropValue::String(name.to_string()));
            object.insert("hash", PropValue::String(hash.clone()));
        } else if let Some(page_id) = self.pages.get(name) {
            object.insert("$page", PropValue::String(page_id.clone()));
        } else {
            object.insert("$note", PropValue::String(name.to_string()));
        }
        if let Some(shown) = shown {
            object.insert("shown", PropValue::String(shown.to_string()));
        }
        PropValue::Object(object)
    }
}

/// Why a conversion failed. [`InterchangeError::code`] is the diagnostic code
/// shared with the TypeScript library.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InterchangeError {
    /// The frontmatter is not valid YAML.
    Yaml(String),
    /// The frontmatter is not a mapping.
    NotAnObject,
    /// Nested deeper than [`crate::props_shape::MAX_DEPTH`] levels.
    TooDeep,
    /// `__proto__` keys at any depth, which JavaScript hosts would treat as
    /// the object's prototype.
    ProtoKey { keys: Vec<String> },
    /// Integer-like keys at any depth, which JavaScript objects would
    /// reorder.
    IntegerKey { keys: Vec<String> },
    /// Reference objects holding a second reference key or a key outside
    /// their form, or the reserved `$rule`: the reference keys they hold.
    MixedReference { keys: Vec<String> },
    /// A value JSON or the canonical layout cannot carry: a YAML tag, a
    /// collection used as a key, or a non-finite number.
    Unsupported { path: String, reason: &'static str },
    /// A reference object whose target the context does not know, or that
    /// is malformed.
    UnknownReference { path: String, reference: String },
}

impl InterchangeError {
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::Yaml(_) => "props.yaml",
            Self::NotAnObject => "props.notAnObject",
            Self::TooDeep => "props.tooDeep",
            Self::ProtoKey { .. } => "props.protoKey",
            Self::IntegerKey { .. } => "props.integerKey",
            Self::MixedReference { .. } => "props.mixedReference",
            Self::Unsupported { .. } => "props.unsupported",
            Self::UnknownReference { .. } => "props.unknownReference",
        }
    }
}

impl fmt::Display for InterchangeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Yaml(error) => {
                write!(f, "{}: frontmatter is not valid YAML: {error}", self.code())
            }
            Self::NotAnObject => write!(f, "{}: frontmatter is not a mapping", self.code()),
            Self::TooDeep => write!(
                f,
                "{}: frontmatter nested deeper than {} levels",
                self.code(),
                crate::props_shape::MAX_DEPTH
            ),
            Self::ProtoKey { keys } | Self::IntegerKey { keys } | Self::MixedReference { keys } => {
                let what = match self {
                    Self::ProtoKey { .. } => "`__proto__` keys",
                    Self::IntegerKey { .. } => "integer-like keys would be reordered",
                    _ => "reference objects holding more than their form",
                };
                write!(f, "{}: {what}: {}", self.code(), keys.join(", "))
            }
            Self::Unsupported { path, reason } => {
                write!(f, "{}: {reason} at {path}", self.code())
            }
            Self::UnknownReference { path, reference } => {
                write!(
                    f,
                    "{}: unknown reference {reference} at {path}",
                    self.code()
                )
            }
        }
    }
}

impl std::error::Error for InterchangeError {}

/// Converts frontmatter YAML (without the `---` fences) into `props`. Empty
/// frontmatter gives empty props.
///
/// # Errors
///
/// See [`InterchangeError`]; the structural refusals list the offending
/// keys in document order.
pub fn frontmatter_to_props(
    source: &str,
    context: &InterchangeContext,
) -> Result<PropObject, InterchangeError> {
    let value: YamlValue =
        yaml_serde::from_str(source).map_err(|error| InterchangeError::Yaml(error.to_string()))?;
    frontmatter_value_to_props(&value, context)
}

/// [`frontmatter_to_props`] over parsed frontmatter.
///
/// # Errors
///
/// See [`frontmatter_to_props`].
pub fn frontmatter_value_to_props(
    value: &YamlValue,
    context: &InterchangeContext,
) -> Result<PropObject, InterchangeError> {
    let mapping = match value {
        YamlValue::Null => return Ok(PropObject::new()),
        YamlValue::Mapping(mapping) => mapping,
        _ => return Err(InterchangeError::NotAnObject),
    };
    structural(value)?;
    check_keys(mapping, "")?;
    mapping_to_props(mapping, "", context)
}

/// Converts `props` back into frontmatter YAML in the canonical layout
/// (without the `---` fences). Empty props give `{}\n`, as
/// [`crate::frontmatter_yaml::to_string_value`] does; callers writing a note
/// drop the block instead.
///
/// # Errors
///
/// Returns the structural refusals of [`frontmatter_to_props`],
/// `props.unknownReference` for a reference the context cannot name, and
/// `props.unsupported` for a non-finite number.
pub fn props_to_frontmatter(
    props: &PropObject,
    context: &InterchangeContext,
) -> Result<String, InterchangeError> {
    // Props from elsewhere obey the same structural rules: a mixed
    // reference would otherwise pass its other keys through.
    structural(&PropValue::Object(props.clone()))?;
    let value = object_to_yaml(props, "", context)?;
    // Props hold only strings, numbers, booleans, nulls and string-keyed
    // collections, which the writer always represents.
    crate::frontmatter_yaml::to_string_value(&value).map_err(|_| InterchangeError::Unsupported {
        path: display_path(""),
        reason: "a value the canonical layout cannot write",
    })
}

impl crate::props_shape::ShapeNode for PropValue {
    fn entries(&self) -> Option<Vec<(String, &Self)>> {
        match self {
            Self::Object(object) => Some(
                object
                    .iter()
                    .map(|(key, value)| (key.to_string(), value))
                    .collect(),
            ),
            _ => None,
        }
    }

    fn items(&self) -> Option<Vec<&Self>> {
        match self {
            Self::Array(items) => Some(items.iter().collect()),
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

/// The structural refusals of [`crate::props_shape`], first match by the
/// spec's order.
fn structural<N: crate::props_shape::ShapeNode>(value: &N) -> Result<(), InterchangeError> {
    match crate::props_shape::inspect(value).refusal() {
        None => Ok(()),
        Some(("props.tooDeep", _)) => Err(InterchangeError::TooDeep),
        Some(("props.protoKey", keys)) => Err(InterchangeError::ProtoKey { keys }),
        Some(("props.integerKey", keys)) => Err(InterchangeError::IntegerKey { keys }),
        Some((_, keys)) => Err(InterchangeError::MixedReference { keys }),
    }
}

fn check_keys(mapping: &yaml_serde::Mapping, path: &str) -> Result<(), InterchangeError> {
    for key in mapping.keys() {
        if matches!(
            key,
            YamlValue::Sequence(_) | YamlValue::Mapping(_) | YamlValue::Tagged(_)
        ) {
            return Err(InterchangeError::Unsupported {
                path: display_path(path),
                reason: "a collection or tagged value used as a key",
            });
        }
    }
    Ok(())
}

fn mapping_to_props(
    mapping: &yaml_serde::Mapping,
    path: &str,
    context: &InterchangeContext,
) -> Result<PropObject, InterchangeError> {
    check_keys(mapping, path)?;
    let mut object = PropObject::new();
    for (key, value) in javascript_object_entries(mapping) {
        let child = join_key(path, &key);
        let value = yaml_to_props(value, &child, context)?;
        object.insert(key, value);
    }
    Ok(object)
}

fn yaml_to_props(
    value: &YamlValue,
    path: &str,
    context: &InterchangeContext,
) -> Result<PropValue, InterchangeError> {
    Ok(match value {
        YamlValue::Null => PropValue::Null,
        YamlValue::Bool(flag) => PropValue::Bool(*flag),
        YamlValue::Number(number) => {
            let number = number.as_f64().unwrap_or(f64::NAN);
            if !number.is_finite() {
                return Err(InterchangeError::Unsupported {
                    path: display_path(path),
                    reason: "a non-finite number",
                });
            }
            PropValue::Number(number)
        }
        YamlValue::String(text) => match REFERENCE.captures(text) {
            Some(captures) => context.reference(
                captures.get(1).map_or("", |name| name.as_str()),
                captures.get(2).map(|shown| shown.as_str()),
            ),
            None => PropValue::String(text.clone()),
        },
        YamlValue::Sequence(items) => PropValue::Array(
            items
                .iter()
                .enumerate()
                .map(|(index, item)| yaml_to_props(item, &format!("{path}[{index}]"), context))
                .collect::<Result<_, _>>()?,
        ),
        YamlValue::Mapping(mapping) => PropValue::Object(mapping_to_props(mapping, path, context)?),
        YamlValue::Tagged(_) => {
            return Err(InterchangeError::Unsupported {
                path: display_path(path),
                reason: "a YAML tag",
            })
        }
    })
}

fn object_to_yaml(
    object: &PropObject,
    path: &str,
    context: &InterchangeContext,
) -> Result<YamlValue, InterchangeError> {
    if let Some(name) = reference_name(object, path, context)? {
        let text = match object.get("shown") {
            Some(PropValue::String(shown)) => format!("[[{name}|{shown}]]"),
            Some(_) => {
                return Err(InterchangeError::UnknownReference {
                    path: display_path(path),
                    reference: object.to_json(),
                })
            }
            None => format!("[[{name}]]"),
        };
        return Ok(YamlValue::String(text));
    }
    let mut mapping = yaml_serde::Mapping::new();
    for (key, value) in object.iter() {
        let child = join_key(path, key);
        mapping.insert(
            YamlValue::String(key.to_string()),
            value_to_yaml(value, &child, context)?,
        );
    }
    Ok(YamlValue::Mapping(mapping))
}

/// The name a reference object stands for, or `None` when the object is not
/// a reference. `$id`, `$page`, `$file`, `$note` are checked in that order.
fn reference_name(
    object: &PropObject,
    path: &str,
    context: &InterchangeContext,
) -> Result<Option<String>, InterchangeError> {
    let unknown = || InterchangeError::UnknownReference {
        path: display_path(path),
        reference: object.to_json(),
    };
    let lookup = |key: &str, names: Option<&BTreeMap<String, String>>| match object.get(key) {
        None => Ok(None),
        Some(PropValue::String(value)) => match names {
            Some(names) => names.get(value).cloned().map(Some).ok_or_else(unknown),
            None => Ok(Some(value.clone())),
        },
        Some(_) => Err(unknown()),
    };
    if let Some(name) = lookup("$id", Some(&context.note_names))? {
        return Ok(Some(name));
    }
    if let Some(name) = lookup("$page", Some(&context.page_names))? {
        return Ok(Some(name));
    }
    if let Some(name) = lookup("$file", None)? {
        return Ok(Some(name));
    }
    lookup("$note", None)
}

fn value_to_yaml(
    value: &PropValue,
    path: &str,
    context: &InterchangeContext,
) -> Result<YamlValue, InterchangeError> {
    Ok(match value {
        PropValue::Null => YamlValue::Null,
        PropValue::Bool(flag) => YamlValue::Bool(*flag),
        PropValue::Number(number) => {
            if !number.is_finite() {
                return Err(InterchangeError::Unsupported {
                    path: display_path(path),
                    reason: "a non-finite number",
                });
            }
            YamlValue::Number(yaml_serde::Number::from(*number))
        }
        PropValue::String(text) => YamlValue::String(text.clone()),
        PropValue::Array(items) => YamlValue::Sequence(
            items
                .iter()
                .enumerate()
                .map(|(index, item)| value_to_yaml(item, &format!("{path}[{index}]"), context))
                .collect::<Result<_, _>>()?,
        ),
        PropValue::Object(object) => object_to_yaml(object, path, context)?,
    })
}

fn join_key(path: &str, key: &str) -> String {
    if path.is_empty() {
        key.to_string()
    } else {
        format!("{path}.{key}")
    }
}

fn display_path(path: &str) -> String {
    if path.is_empty() {
        "the top level".to_string()
    } else {
        path.to_string()
    }
}

fn write_json(out: &mut String, value: &PropValue, indent: Option<&str>, current: &str) {
    match value {
        PropValue::Null => out.push_str("null"),
        PropValue::Bool(flag) => out.push_str(if *flag { "true" } else { "false" }),
        // `JSON.stringify` writes non-finite numbers as `null`.
        PropValue::Number(number) if !number.is_finite() => out.push_str("null"),
        PropValue::Number(number) => out.push_str(&javascript_number_to_string(*number)),
        PropValue::String(text) => write_json_string(out, text),
        PropValue::Array(items) => {
            if items.is_empty() {
                out.push_str("[]");
                return;
            }
            let inner = indent.map(|step| format!("{current}{step}"));
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                if let Some(inner) = &inner {
                    out.push('\n');
                    out.push_str(inner);
                }
                write_json(out, item, indent, inner.as_deref().unwrap_or(""));
            }
            if indent.is_some() {
                out.push('\n');
                out.push_str(current);
            }
            out.push(']');
        }
        PropValue::Object(object) => write_json_object(out, object, indent, current),
    }
}

fn write_json_object(out: &mut String, object: &PropObject, indent: Option<&str>, current: &str) {
    if object.is_empty() {
        out.push_str("{}");
        return;
    }
    let inner = indent.map(|step| format!("{current}{step}"));
    out.push('{');
    for (index, (key, value)) in object.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        if let Some(inner) = &inner {
            out.push('\n');
            out.push_str(inner);
        }
        write_json_string(out, key);
        out.push(':');
        if indent.is_some() {
            out.push(' ');
        }
        write_json(out, value, indent, inner.as_deref().unwrap_or(""));
    }
    if indent.is_some() {
        out.push('\n');
        out.push_str(current);
    }
    out.push('}');
}

/// ECMAScript `JSON.stringify` string escaping: `"` and `\`, the short
/// escapes for backspace, form feed, newline, carriage return and tab, other
/// control characters as `\u00xx`, everything else raw.
fn write_json_string(out: &mut String, text: &str) {
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ch if u32::from(ch) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", u32::from(ch));
            }
            ch => out.push(ch),
        }
    }
    out.push('"');
}

impl Serialize for PropValue {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Null => serializer.serialize_unit(),
            Self::Bool(flag) => serializer.serialize_bool(*flag),
            Self::Number(number) => {
                // Whole numbers JavaScript holds exactly go out as integers.
                const SAFE: f64 = 9_007_199_254_740_991.0;
                if number.fract() == 0.0
                    && number.abs() <= SAFE
                    && !(*number == 0.0 && number.is_sign_negative())
                {
                    #[allow(clippy::cast_possible_truncation)]
                    serializer.serialize_i64(*number as i64)
                } else if number.is_finite() {
                    serializer.serialize_f64(*number)
                } else {
                    serializer.serialize_unit()
                }
            }
            Self::String(text) => serializer.serialize_str(text),
            Self::Array(items) => {
                let mut seq = serializer.serialize_seq(Some(items.len()))?;
                for item in items {
                    seq.serialize_element(item)?;
                }
                seq.end()
            }
            Self::Object(object) => object.serialize(serializer),
        }
    }
}

impl Serialize for PropObject {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(self.len()))?;
        for (key, value) in self.iter() {
            map.serialize_entry(key, value)?;
        }
        map.end()
    }
}

/// Deserializes in document order, as `JSON.parse` builds the object.
impl<'de> Deserialize<'de> for PropValue {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ValueVisitor;

        impl<'de> Visitor<'de> for ValueVisitor {
            type Value = PropValue;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a JSON value")
            }

            fn visit_unit<E: de::Error>(self) -> Result<PropValue, E> {
                Ok(PropValue::Null)
            }

            fn visit_none<E: de::Error>(self) -> Result<PropValue, E> {
                Ok(PropValue::Null)
            }

            fn visit_some<D: Deserializer<'de>>(
                self,
                deserializer: D,
            ) -> Result<PropValue, D::Error> {
                PropValue::deserialize(deserializer)
            }

            fn visit_bool<E: de::Error>(self, value: bool) -> Result<PropValue, E> {
                Ok(PropValue::Bool(value))
            }

            #[allow(clippy::cast_precision_loss)]
            fn visit_i64<E: de::Error>(self, value: i64) -> Result<PropValue, E> {
                Ok(PropValue::Number(value as f64))
            }

            #[allow(clippy::cast_precision_loss)]
            fn visit_u64<E: de::Error>(self, value: u64) -> Result<PropValue, E> {
                Ok(PropValue::Number(value as f64))
            }

            fn visit_f64<E: de::Error>(self, value: f64) -> Result<PropValue, E> {
                Ok(PropValue::Number(value))
            }

            fn visit_str<E: de::Error>(self, value: &str) -> Result<PropValue, E> {
                Ok(PropValue::String(value.to_string()))
            }

            fn visit_string<E: de::Error>(self, value: String) -> Result<PropValue, E> {
                Ok(PropValue::String(value))
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<PropValue, A::Error> {
                let mut items = Vec::new();
                while let Some(item) = seq.next_element()? {
                    items.push(item);
                }
                Ok(PropValue::Array(items))
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<PropValue, A::Error> {
                let mut object = PropObject::new();
                while let Some((key, value)) = map.next_entry::<String, PropValue>()? {
                    object.insert(key, value);
                }
                Ok(PropValue::Object(object))
            }
        }

        deserializer.deserialize_any(ValueVisitor)
    }
}

impl<'de> Deserialize<'de> for PropObject {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        match PropValue::deserialize(deserializer)? {
            PropValue::Object(object) => Ok(object),
            _ => Err(de::Error::custom("props must be a JSON object")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context() -> InterchangeContext {
        let mut context = InterchangeContext::new();
        context.add_note("Baalthasar", "id-baal");
        context.add_page("Magieregeln", "pg-magie");
        context.add_file("karte.png", "blake3:ab");
        context
    }

    fn props(source: &str) -> PropObject {
        frontmatter_to_props(source, &context()).expect("props")
    }

    #[test]
    fn references_take_their_interchange_form_in_lookup_order() {
        let props = props(concat!(
            "npc: \"[[Baalthasar|Baal]]\"\n",
            "image: \"[[karte.png]]\"\n",
            "rules: \"[[Magieregeln]]\"\n",
            "other: \"[[Niemand]]\"\n",
            "path: \"[[Maps/Karte]]\"\n",
            "heading: \"[[Baalthasar#Jugend]]\"\n",
            "prose: siehe [[Baalthasar]]\n",
        ));
        assert_eq!(
            props.to_json(),
            concat!(
                r#"{"npc":{"$id":"id-baal","shown":"Baal"},"#,
                r#""image":{"$file":"karte.png","hash":"blake3:ab"},"#,
                r#""rules":{"$page":"pg-magie"},"other":{"$note":"Niemand"},"#,
                r#""path":"[[Maps/Karte]]","heading":"[[Baalthasar#Jugend]]","#,
                r#""prose":"siehe [[Baalthasar]]"}"#
            )
        );
    }

    #[test]
    fn integer_like_top_level_keys_refuse_the_note() {
        let error = frontmatter_to_props("a: 1\n\"2075\": x\n7: y\n\"010\": z\n", &context())
            .expect_err("integer keys refuse");
        assert_eq!(error.code(), "props.integerKey");
        assert_eq!(
            error,
            InterchangeError::IntegerKey {
                keys: vec!["2075".to_string(), "7".to_string()]
            }
        );
    }

    #[test]
    fn nested_objects_follow_javascript_property_order() {
        // Frontmatter may not hold integer-like keys at any depth (spec 2.2)...
        let error = frontmatter_to_props(
            "outer:\n  b: 1\n  \"10\": 2\n  a: 3\n  \"2\": 4\n",
            &InterchangeContext::default(),
        )
        .expect_err("nested integer keys");
        assert_eq!(
            error,
            InterchangeError::IntegerKey {
                keys: vec!["10".to_string(), "2".to_string()]
            }
        );
        // ...but props read from JSON still follow JavaScript's order.
        let props: PropObject =
            serde_json::from_str(r#"{"outer":{"b":1,"10":2,"a":3,"2":4}}"#).expect("props");
        assert_eq!(props.to_json(), r#"{"outer":{"2":4,"10":2,"b":1,"a":3}}"#);
    }

    #[test]
    fn json_matches_ecmascript_stringify() {
        let props = props(
            "n: [3.0, -212, 0.1, 1e21, 1e-7, 0, -0.0]\ns: \"quote \\\" back \\\\ tab \\t nl \\n bell \\u0007 ä ’\"\nnull_value:\nflags: [true, false]\n",
        );
        assert_eq!(
            props.to_json(),
            r#"{"n":[3,-212,0.1,1e+21,1e-7,0,0],"s":"quote \" back \\ tab \t nl \n bell \u0007 ä ’","null_value":null,"flags":[true,false]}"#
        );
    }

    #[test]
    fn pretty_json_matches_stringify_with_two_spaces() {
        let props = props("a: []\nb: {}\nc:\n  - x: 1\n");
        assert_eq!(
            props.to_json_pretty(),
            "{\n  \"a\": [],\n  \"b\": {},\n  \"c\": [\n    {\n      \"x\": 1\n    }\n  ]\n}"
        );
    }

    #[test]
    fn props_round_trip_to_the_canonical_layout() {
        let props = props(
            "npc: '[[Baalthasar|Baal]]'\ncoords: [1, 2]\nzeit: {kind: approx}\nstage: null\n",
        );
        assert_eq!(
            props_to_frontmatter(&props, &context()).expect("frontmatter"),
            "npc: \"[[Baalthasar|Baal]]\"\ncoords:\n  - 1\n  - 2\nzeit:\n  kind: approx\nstage:\n"
        );
    }

    #[test]
    fn unknown_ids_are_refused_when_writing_back() {
        let props: PropObject =
            serde_json::from_str(r#"{"within":[{"$id":"missing"}]}"#).expect("json");
        let error = props_to_frontmatter(&props, &context()).expect_err("unknown id");
        assert_eq!(error.code(), "props.unknownReference");
        assert!(error.to_string().contains("within[0]"), "{error}");
    }

    #[test]
    fn deserializing_keeps_document_order_and_serializing_keeps_it() {
        let source = r#"{"z":1,"a":{"y":true,"b":null},"m":[1.5,"x"]}"#;
        let props: PropObject = serde_json::from_str(source).expect("json");
        assert_eq!(props.to_json(), source);
        assert_eq!(serde_json::to_string(&props).expect("serialize"), source);
    }

    #[test]
    fn empty_frontmatter_is_empty_props_and_lists_are_refused() {
        assert!(frontmatter_to_props("", &context())
            .expect("empty")
            .is_empty());
        assert_eq!(
            frontmatter_to_props("- a\n", &context())
                .expect_err("list")
                .code(),
            "props.notAnObject"
        );
        assert_eq!(
            frontmatter_to_props("x: .inf\n", &context())
                .expect_err("inf")
                .code(),
            "props.unsupported"
        );
    }

    #[test]
    fn props_hash_is_sha256_of_the_compact_json() {
        // printf '%s' '{"type":"npc"}' | sha256sum
        assert_eq!(
            props_hash(&props("type: npc\n")),
            "sha256:73292665324a1c11786c430a03c710c42ecf93248d6eafd0cd0ef4b6eb6f8849"
        );
    }
}
