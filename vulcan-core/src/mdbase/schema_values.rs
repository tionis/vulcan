//! The values a type's schema allows for one frontmatter field, for editor
//! completion: `const`, `enum`, and the branches of `oneOf`, `anyOf`, and
//! `allOf`, following local `$ref`s and array `items`. Also the fields a
//! schema declares and the editor type of each, for properties forms.

use serde_json::Value;

/// How deep `$ref` chains and nested combinators are followed.
const MAX_DEPTH: usize = 16;

/// One value a schema allows for a field.
#[derive(Debug, Clone, PartialEq)]
pub struct MdbaseSchemaValue {
    pub value: Value,
    /// The `title` or `description` of the subschema declaring the value.
    pub description: Option<String>,
}

/// The values `schema` allows for the top-level field `key`, in schema
/// order and without duplicates. Values of an array field's items count as
/// values of the field. Only local (`#...`) references are followed; a field
/// with no enumerated values yields nothing.
#[must_use]
pub fn mdbase_schema_property_values(schema: &Value, key: &str) -> Vec<MdbaseSchemaValue> {
    let mut properties = Vec::new();
    property_schemas(schema, schema, key, 0, &mut properties);
    let mut values = Vec::new();
    for property in properties {
        enumerated_values(schema, property, 0, &mut values);
    }
    values
}

/// The top-level fields `schema` declares, in schema order and without
/// duplicates, with whether one is `required`. Fields declared in the
/// branches of `allOf`, `anyOf`, `oneOf`, `then`, and `else` and behind
/// local `$ref`s count; only `allOf` and the schema itself make one
/// required.
#[must_use]
pub fn mdbase_schema_property_keys(schema: &Value) -> Vec<(String, bool)> {
    let mut keys = Vec::new();
    declared_keys(schema, schema, 0, true, &mut keys);
    keys
}

fn declared_keys(
    root: &Value,
    schema: &Value,
    depth: usize,
    binding: bool,
    keys: &mut Vec<(String, bool)>,
) {
    if depth > MAX_DEPTH {
        return;
    }
    let Some(object) = schema.as_object() else {
        return;
    };
    let mut push = |key: &str, required: bool| match keys.iter_mut().find(|(k, _)| k == key) {
        Some((_, known)) => *known |= required,
        None => keys.push((key.to_string(), required)),
    };
    if let Some(properties) = object.get("properties").and_then(Value::as_object) {
        for key in properties.keys() {
            push(key, false);
        }
    }
    if binding {
        for key in object
            .get("required")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            push(key, true);
        }
    }
    for (combinator, binds) in [("allOf", binding), ("anyOf", false), ("oneOf", false)] {
        for branch in object
            .get(combinator)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            declared_keys(root, branch, depth + 1, binds, keys);
        }
    }
    for conditional in ["then", "else"] {
        if let Some(branch) = object.get(conditional) {
            declared_keys(root, branch, depth + 1, false, keys);
        }
    }
    if let Some(target) = local_ref(root, object.get("$ref")) {
        declared_keys(root, target, depth + 1, binding, keys);
    }
}

/// The editor type of field `key` in `schema`: `checkbox`, `number`,
/// `date`, `datetime`, `list`, `object`, or `text`, from the first
/// subschema declaring a JSON Schema `type` (`null` aside); `None` when
/// none does.
#[must_use]
pub fn mdbase_schema_property_type(schema: &Value, key: &str) -> Option<&'static str> {
    let mut properties = Vec::new();
    property_schemas(schema, schema, key, 0, &mut properties);
    properties
        .into_iter()
        .find_map(|property| editor_type(schema, property, 0))
}

fn editor_type(root: &Value, schema: &Value, depth: usize) -> Option<&'static str> {
    if depth > MAX_DEPTH {
        return None;
    }
    let object = schema.as_object()?;
    let declared = match object.get("type") {
        Some(Value::String(kind)) => Some(kind.as_str()),
        Some(Value::Array(kinds)) => kinds
            .iter()
            .filter_map(Value::as_str)
            .find(|kind| *kind != "null"),
        _ => None,
    };
    let kind = match declared {
        Some("boolean") => Some("checkbox"),
        Some("number" | "integer") => Some("number"),
        Some("array") => Some("list"),
        Some("object") => Some("object"),
        Some("string") => Some(match object.get("format").and_then(Value::as_str) {
            Some("date") => "date",
            Some("date-time") => "datetime",
            _ => "text",
        }),
        _ => None,
    };
    if kind.is_some() {
        return kind;
    }
    for combinator in ["allOf", "anyOf", "oneOf"] {
        for branch in object
            .get(combinator)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if let Some(kind) = editor_type(root, branch, depth + 1) {
                return Some(kind);
            }
        }
    }
    local_ref(root, object.get("$ref")).and_then(|target| editor_type(root, target, depth + 1))
}

/// The subschemas that describe field `key` of the object `schema` describes.
fn property_schemas<'a>(
    root: &'a Value,
    schema: &'a Value,
    key: &str,
    depth: usize,
    found: &mut Vec<&'a Value>,
) {
    if depth > MAX_DEPTH {
        return;
    }
    let Some(object) = schema.as_object() else {
        return;
    };
    if let Some(property) = object.get("properties").and_then(|p| p.get(key)) {
        found.push(property);
    }
    for combinator in ["allOf", "anyOf", "oneOf"] {
        for branch in object
            .get(combinator)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            property_schemas(root, branch, key, depth + 1, found);
        }
    }
    for conditional in ["then", "else"] {
        if let Some(branch) = object.get(conditional) {
            property_schemas(root, branch, key, depth + 1, found);
        }
    }
    if let Some(target) = local_ref(root, object.get("$ref")) {
        property_schemas(root, target, key, depth + 1, found);
    }
}

fn enumerated_values(
    root: &Value,
    schema: &Value,
    depth: usize,
    values: &mut Vec<MdbaseSchemaValue>,
) {
    if depth > MAX_DEPTH {
        return;
    }
    let Some(object) = schema.as_object() else {
        return;
    };
    let description = object
        .get("title")
        .or_else(|| object.get("description"))
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    let mut push = |value: &Value| {
        if !values.iter().any(|known| known.value == *value) {
            values.push(MdbaseSchemaValue {
                value: value.clone(),
                description: description.clone(),
            });
        }
    };
    if let Some(value) = object.get("const") {
        push(value);
    }
    for value in object
        .get("enum")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        push(value);
    }
    for combinator in ["oneOf", "anyOf", "allOf"] {
        for branch in object
            .get(combinator)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            enumerated_values(root, branch, depth + 1, values);
        }
    }
    if let Some(items) = object.get("items") {
        enumerated_values(root, items, depth + 1, values);
    }
    if let Some(target) = local_ref(root, object.get("$ref")) {
        enumerated_values(root, target, depth + 1, values);
    }
}

/// The subschema a local `$ref` such as `#/$defs/status` points to.
fn local_ref<'a>(root: &'a Value, reference: Option<&Value>) -> Option<&'a Value> {
    let pointer = reference?.as_str()?.strip_prefix('#')?;
    root.pointer(pointer)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn values(schema: &Value, key: &str) -> Vec<Value> {
        mdbase_schema_property_values(schema, key)
            .into_iter()
            .map(|value| value.value)
            .collect()
    }

    #[test]
    fn collects_enum_const_and_one_of_values() {
        let schema = json!({
            "type": "object",
            "properties": {
                "status": {"enum": ["open", "done"]},
                "kind": {"const": "task"},
                "priority": {"oneOf": [
                    {"const": 1, "title": "High"},
                    {"const": 2, "description": "Low"},
                    {"type": "null"}
                ]},
                "due": {"type": "string"}
            }
        });
        assert_eq!(
            values(&schema, "status"),
            vec![json!("open"), json!("done")]
        );
        assert_eq!(values(&schema, "kind"), vec![json!("task")]);
        let priority = mdbase_schema_property_values(&schema, "priority");
        assert_eq!(priority.len(), 2);
        assert_eq!(priority[0].description.as_deref(), Some("High"));
        assert_eq!(priority[1].description.as_deref(), Some("Low"));
        assert!(values(&schema, "due").is_empty());
        assert!(values(&schema, "missing").is_empty());
    }

    #[test]
    fn follows_local_refs_combinators_and_array_items() {
        let schema = json!({
            "$defs": {"state": {"enum": ["a", "b"]}},
            "allOf": [
                {"properties": {"state": {"$ref": "#/$defs/state"}}},
                {"properties": {"state": {"anyOf": [{"const": "b"}, {"const": "c"}]}}}
            ],
            "properties": {
                "labels": {"type": "array", "items": {"enum": ["x", "y"]}},
                "remote": {"$ref": "other.json#/state"}
            }
        });
        assert_eq!(
            values(&schema, "state"),
            vec![json!("a"), json!("b"), json!("c")]
        );
        assert_eq!(values(&schema, "labels"), vec![json!("x"), json!("y")]);
        assert!(values(&schema, "remote").is_empty());
    }

    #[test]
    fn stops_on_reference_cycles() {
        let schema = json!({
            "$defs": {"loop": {"$ref": "#/$defs/loop"}},
            "properties": {"field": {"$ref": "#/$defs/loop"}}
        });
        assert!(values(&schema, "field").is_empty());
    }

    #[test]
    fn lists_declared_fields_and_their_editor_types() {
        let schema = json!({
            "$defs": {"when": {"type": "string", "format": "date"}},
            "required": ["title"],
            "properties": {
                "title": {"type": "string"},
                "done": {"type": "boolean"},
                "due": {"$ref": "#/$defs/when"},
                "tags": {"type": "array", "items": {"type": "string"}},
                "estimate": {"type": ["null", "integer"]},
                "at": {"type": "string", "format": "date-time"},
                "status": {"enum": ["open", "done"]}
            },
            "allOf": [{"required": ["status"], "properties": {"meta": {"type": "object"}}}],
            "anyOf": [{"required": ["extra"]}]
        });
        assert_eq!(
            mdbase_schema_property_keys(&schema),
            vec![
                ("at".to_string(), false),
                ("done".to_string(), false),
                ("due".to_string(), false),
                ("estimate".to_string(), false),
                ("status".to_string(), true),
                ("tags".to_string(), false),
                ("title".to_string(), true),
                ("meta".to_string(), false),
            ]
        );
        let kind = |key| mdbase_schema_property_type(&schema, key);
        assert_eq!(kind("title"), Some("text"));
        assert_eq!(kind("done"), Some("checkbox"));
        assert_eq!(kind("due"), Some("date"));
        assert_eq!(kind("tags"), Some("list"));
        assert_eq!(kind("estimate"), Some("number"));
        assert_eq!(kind("at"), Some("datetime"));
        assert_eq!(kind("meta"), Some("object"));
        assert_eq!(kind("status"), None);
        assert_eq!(kind("missing"), None);
    }
}
