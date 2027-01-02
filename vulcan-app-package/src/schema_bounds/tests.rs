use serde_json::{json, Value};

use super::*;

fn check(documents: &[(&str, Value)]) -> Result<(), AppPackageError> {
    let payloads: BTreeMap<String, Vec<u8>> = documents
        .iter()
        .map(|(path, value)| ((*path).to_owned(), serde_json::to_vec(value).unwrap()))
        .collect();
    let roots = BTreeSet::from([documents[0].0]);
    check_schema_bounds(&payloads, &roots, 64, 100_000, 1024)
}

fn code(documents: &[(&str, Value)]) -> AppPackageErrorCode {
    check(documents).unwrap_err().code
}

fn chain(links: usize) -> Value {
    let mut defs = serde_json::Map::new();
    for index in 0..links {
        defs.insert(
            format!("d{index}"),
            json!({"$ref": format!("#/$defs/d{}", index + 1)}),
        );
    }
    defs.insert(format!("d{links}"), json!({"type": "object"}));
    json!({"$defs": defs, "$ref": "#/$defs/d0"})
}

#[test]
fn short_chains_recursion_anchors_and_relative_paths_pass() {
    check(&[("s.json", chain(50))]).unwrap();
    let tree = json!({"type": "object", "properties": {"children": {"type": "array", "items": {"$ref": "#"}}}});
    check(&[("s.json", tree)]).unwrap();
    let split = json!({"$ref": "common.json#/$defs/a"});
    let common = json!({"$defs": {"a": {"$ref": "#b"}, "b": {"$anchor": "b", "type": "string"}}});
    check(&[("schemas/s.json", split), ("schemas/common.json", common)]).unwrap();
    let dotted = json!({"$ref": "./sub/../common.json#/$defs/a~1b"});
    let common = json!({"$defs": {"a/b": {"type": "string"}}});
    check(&[("schemas/s.json", dotted), ("schemas/common.json", common)]).unwrap();
    let array = json!({"prefixItems": [{}, {"$ref": "#/prefixItems/0"}]});
    check(&[("s.json", array)]).unwrap();
}

#[test]
fn long_chains_exceed_the_depth_limit() {
    assert_eq!(
        code(&[("s.json", chain(2000))]),
        AppPackageErrorCode::LimitExceeded
    );
    assert_eq!(
        code(&[("s.json", chain(70))]),
        AppPackageErrorCode::LimitExceeded
    );
}

#[test]
fn chains_through_anchors_and_documents_are_measured() {
    let mut defs = serde_json::Map::new();
    for index in 0..100 {
        defs.insert(
            format!("d{index}"),
            json!({"$anchor": format!("a{index}"), "$ref": format!("#a{}", index + 1)}),
        );
    }
    defs.insert("d100".into(), json!({"$anchor": "a100"}));
    let anchored = json!({"$defs": defs, "$ref": "#a0"});
    assert_eq!(
        code(&[("s.json", anchored)]),
        AppPackageErrorCode::LimitExceeded
    );

    let mut documents = Vec::new();
    for index in 0..80 {
        documents.push((
            format!("s{index}.json"),
            json!({"$ref": format!("s{}.json", index + 1)}),
        ));
    }
    documents.push(("s80.json".into(), json!({})));
    let documents: Vec<(&str, Value)> = documents
        .iter()
        .map(|(path, value)| (path.as_str(), value.clone()))
        .collect();
    assert_eq!(code(&documents), AppPackageErrorCode::LimitExceeded);
}

#[test]
fn references_the_walk_cannot_resolve_fail_closed() {
    let target = ("schemas/c1.json", json!({}));
    for reference in [
        "HTTPS://PACKAGE.VULCAN-APP.INVALID/schemas/c1.json",
        "https://package.vulcan-app.invalid/schemas/c1.json",
        "https://package.vulcan-app.invalid:443/schemas/c1.json",
        "//package.vulcan-app.invalid/schemas/c1.json",
        "/schemas/c1.json",
        "%631.json",
        "c1.json?x=1",
        "urn:x",
        "../../c1.json",
        "missing.json",
        "c1.json#/nothing",
        "c1.json#no-anchor",
        "#/$defs/missing",
        "c1.json#%zz",
    ] {
        let source = ("schemas/c0.json", json!({"$ref": reference}));
        assert_eq!(
            code(&[source, target.clone()]),
            AppPackageErrorCode::PayloadSchema,
            "{reference}"
        );
    }
    // A string `$ref` counts even where the compiler would not follow it.
    assert_eq!(
        code(&[("s.json", json!({"const": {"$ref": "https://x"}}))]),
        AppPackageErrorCode::PayloadSchema
    );
}

#[test]
fn deep_wide_and_large_documents_are_bounded_before_the_walk() {
    let mut nested = json!({});
    for _ in 0..70 {
        nested = json!({"not": nested});
    }
    assert_eq!(
        code(&[("s.json", nested)]),
        AppPackageErrorCode::LimitExceeded
    );

    // Long keys around a wide array: no pointer string is built per node.
    let mut wide = json!(vec![0; 15_000]);
    for level in 0..120 {
        let mut object = serde_json::Map::new();
        object.insert(format!("{level:04}{}", "k".repeat(1_800)), wide);
        wide = Value::Object(object);
    }
    let error = check(&[("s.json", wide)]).unwrap_err();
    assert_eq!(error.code, AppPackageErrorCode::LimitExceeded);
    assert!(error.message.contains("depth"), "{error}");

    assert_eq!(
        code(&[("s.json", json!(vec![0; 100_001]))]),
        AppPackageErrorCode::LimitExceeded
    );

    let many: serde_json::Map<String, Value> = (0..1025)
        .map(|index| (format!("p{index}"), json!({"$ref": "#/$defs/x"})))
        .collect();
    let many = json!({"$defs": {"x": {}}, "properties": many});
    assert_eq!(
        code(&[("s.json", many)]),
        AppPackageErrorCode::LimitExceeded
    );
}

#[test]
fn dynamic_references_and_embedded_resources_are_outside_the_profile() {
    for schema in [
        json!({"$dynamicRef": "#x"}),
        json!({"$defs": {"a": {"$dynamicAnchor": "x"}}}),
        json!({"$defs": {"a": {"$id": "a.json"}}}),
        json!({"$id": "other.json"}),
    ] {
        assert_eq!(
            code(&[("s.json", schema)]),
            AppPackageErrorCode::PayloadSchema
        );
    }
    check(&[(
        "schemas/s.json",
        json!({"$id": "s.json", "properties": {"$id": {"type": "string"}}}),
    )])
    .unwrap();
    check(&[(
        "schemas/s.json",
        json!({"$id": "https://package.vulcan-app.invalid/schemas/s.json"}),
    )])
    .unwrap();
}

#[test]
fn error_locations_name_the_node() {
    let error = check(&[(
        "s.json",
        json!({"properties": {"a/b": {"$ref": "nope.json"}}}),
    )])
    .unwrap_err();
    assert_eq!(error.location.as_deref(), Some("s.json#/properties/a~1b"));
}

#[test]
fn duplicate_anchor_names_are_rejected() {
    let schema = json!({"$defs": {"a": {"$anchor": "x"}, "b": {"$anchor": "x"}}, "$ref": "#x"});
    let error = check(&[("s.json", schema)]).unwrap_err();
    assert_eq!(error.code, AppPackageErrorCode::PayloadSchema);
    assert!(error.message.contains("more than once"), "{error}");
    // The same name in two documents is fine: anchors are per document.
    let left = json!({"$anchor": "x", "$ref": "right.json#x"});
    let right = json!({"$anchor": "x"});
    check(&[("left.json", left), ("right.json", right)]).unwrap();
}
