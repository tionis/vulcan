use serde_json::{json, Value};

use super::*;

type Mutation = fn(&mut Value);
use crate::canonical_json::to_canonical_vec;

fn fixture(path: &str) -> Value {
    let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../docs/specs/vulcan-app/v1/");
    serde_json::from_slice(&std::fs::read(format!("{root}{path}")).unwrap()).unwrap()
}

fn minimal() -> Value {
    fixture("examples/minimal/manifest.source.json")
}

fn validate(value: &Value) -> Result<ValidatedManifest, AppPackageError> {
    validate_manifest_bytes(&to_canonical_vec(value).unwrap())
}

fn rejected(value: &Value) -> AppPackageError {
    validate(value).expect_err("manifest should be rejected")
}

fn assert_semantic(value: &Value, location: &str) {
    let error = rejected(value);
    assert_eq!(error.code, AppPackageErrorCode::ManifestSemantic, "{error}");
    assert_eq!(error.location.as_deref(), Some(location), "{error}");
}

/// A manifest exercising functions, commands, jobs, handlers, stores, and settings.
fn rich() -> Value {
    let file = |media: &str| json!({"size": 0, "digest": format!("blake3:{}", "0".repeat(64)), "media_type": media, "delivery": "whole"});
    let mut value = minimal();
    value["entrypoints"]["functions"] = json!({
        "run": {
            "runtime": "quickjs", "path": "backend/main.js", "export": "run",
            "input_schema": "schemas/input.json", "output_schema": "schemas/output.json",
            "capability_requests": ["clock", "notes"], "timeout_ms": 1000,
            "store_requirements": {"records": ["cel", "core_read"]}
        },
        "compute": {
            "runtime": "wasm", "path": "components/compute.wasm", "entry": "compute",
            "input_schema": "schemas/input.json", "output_schema": "schemas/output.json",
            "capability_requests": [], "timeout_ms": 1000
        }
    });
    value["entrypoints"]["commands"] = json!({
        "bulk": {
            "summary": "Bulk", "function": "run", "stdin": "json", "mutating": true,
            "positionals": [
                {"name": "action", "kind": "string", "required": true, "repeatable": false},
                {"name": "targets", "kind": "path", "required": false, "repeatable": true}
            ],
            "options": [
                {"name": "limit", "long": "--limit", "short": "-l", "kind": "integer", "required": false,
                 "repeatable": false, "minimum": 1, "maximum": 10, "default": 5, "conflicts_with": ["mode"]},
                {"name": "mode", "long": "--mode", "kind": "string", "required": false, "repeatable": false,
                 "enum": ["zeta", "alpha"], "default": "alpha"}
            ]
        }
    });
    value["entrypoints"]["jobs"] =
        json!({"nightly": {"function": "run", "retry": "idempotent", "max_attempts": 3}});
    value["entrypoints"]["event_handlers"] = json!({"changed": {"function": "run", "capability_request": "events", "events": ["file.changed", "file.created"]}});
    value["capability_requests"] = json!([
        {"id": "clock", "name": "runtime.clock", "required": true, "selector": {}},
        {"id": "events", "name": "events.subscribe", "required": false, "selector": {"events": ["file.changed"], "paths": ["*"]}},
        {"id": "notes", "name": "vault.notes.read", "required": true, "selector": {"paths": ["a/", "b/"], "tags": ["x"]}},
        {"id": "settings", "name": "app.settings.read", "required": false, "selector": {"keys": ["theme"], "targets": ["local", "shared"]}},
        {"id": "state", "name": "app.stores.read", "required": false, "selector": {"stores": ["db", "records"]}}
    ]);
    value["stores"] = json!({
        "db": {
            "profile": "device-local", "engine": "sqlite", "authority": "authoritative", "scope": "device",
            "replication": "none", "visibility": "admin", "retention": "preserve", "schema_version": 2,
            "quota_bytes": 1024,
            "migrations": [
                {"id": "init", "from_version": 0, "to_version": 1, "kind": "sql", "path": "migrations/001.sql"},
                {"id": "second", "from_version": 1, "to_version": 2, "kind": "sql", "path": "migrations/002.sql"}
            ]
        },
        "records": {
            "profile": "vault-collection", "engine": "mdbase", "authority": "authoritative", "scope": "vault",
            "replication": "file_tree", "visibility": "vault", "retention": "preserve", "schema_version": 1,
            "quota_bytes": 1024
        }
    });
    value["settings"] = json!({"version": 1, "schema": "schemas/settings.json", "scopes": {"theme": "shared-and-local"}});
    value["configuration"] = json!({"version": 1, "schema": "schemas/config.json"});
    value["signature_policy"] = json!({"required_signers": [
        {"publisher": "dev.vulcan.test", "key_id": "a", "public_key": "0".repeat(64)},
        {"publisher": "dev.vulcan.test", "key_id": "b", "public_key": "1".repeat(64)}
    ]});
    let files = value["files"].as_object_mut().unwrap();
    files.insert("backend/main.js".into(), file("text/javascript"));
    files.insert("components/compute.wasm".into(), file("application/wasm"));
    for schema in ["input", "output", "settings", "config"] {
        files.insert(
            format!("schemas/{schema}.json"),
            file("application/schema+json"),
        );
    }
    files.insert("migrations/001.sql".into(), file("application/sql"));
    files.insert(
        "migrations/002.sql".into(),
        file("application/sql; charset=utf-8"),
    );
    value
}

#[test]
fn fixtures_validate_and_match_their_identity_vectors() {
    for fixture_dir in ["minimal", "signed-store"] {
        let value = fixture(&format!("examples/{fixture_dir}/manifest.source.json"));
        let vector = fixture(&format!("examples/{fixture_dir}/identity-test-vector.json"));
        let validated = validate(&value).unwrap();
        assert_eq!(validated.content_id().to_string(), vector["app_content_id"]);
        assert_eq!(
            validated.bytes().len() as u64,
            vector["canonical_manifest_bytes"]
        );
    }
}

#[test]
fn the_typed_model_round_trips_to_the_exact_canonical_bytes() {
    for value in [
        minimal(),
        rich(),
        fixture("examples/signed-store/manifest.source.json"),
    ] {
        let validated = validate(&value).unwrap_or_else(|error| panic!("{error}"));
        let reserialized =
            to_canonical_vec(&serde_json::to_value(validated.manifest()).unwrap()).unwrap();
        assert_eq!(reserialized, validated.bytes());
    }
}

#[test]
fn authoring_json_that_is_not_canonical_is_rejected() {
    let pretty = serde_json::to_vec_pretty(&minimal()).unwrap();
    assert_eq!(
        validate_manifest_bytes(&pretty).unwrap_err().code,
        AppPackageErrorCode::ManifestNotCanonical
    );
}

#[test]
fn unknown_major_versions_fail_closed_before_schema_validation() {
    let mut value = minimal();
    value["format_version"] = json!(2);
    value["future"] = json!(true);
    assert_eq!(
        rejected(&value).code,
        AppPackageErrorCode::UnsupportedVersion
    );
    let mut value = minimal();
    value["api_versions"]["wasm"] = json!("2");
    let error = rejected(&value);
    assert_eq!(error.code, AppPackageErrorCode::UnsupportedVersion);
    assert_eq!(error.location.as_deref(), Some("/api_versions/wasm"));
}

#[test]
fn schema_violations_report_the_instance_path() {
    let mut value = minimal();
    value["app"]["unknown"] = json!(1);
    assert_eq!(rejected(&value).code, AppPackageErrorCode::ManifestSchema);
    let mut value = minimal();
    value["files"]["assets/index.html"]["digest"] = json!(format!("blake3:{}", "A".repeat(64)));
    let error = rejected(&value);
    assert_eq!(error.code, AppPackageErrorCode::ManifestSchema);
    assert_eq!(
        error.location.as_deref(),
        Some("/files/assets~1index.html/digest")
    );
    let mut value = minimal();
    value["entrypoints"]["views"] = json!({});
    assert_eq!(rejected(&value).code, AppPackageErrorCode::ManifestSchema);
}

#[test]
fn noncanonical_collection_order_is_rejected_not_sorted() {
    let mut value = rich();
    value["capability_requests"]
        .as_array_mut()
        .unwrap()
        .swap(0, 1);
    assert_semantic(&value, "/capability_requests");

    let mut value = rich();
    value["capability_requests"][2]["selector"]["paths"] = json!(["b/", "a/"]);
    assert_semantic(&value, "/capability_requests/2/selector/paths");

    let mut value = rich();
    value["capability_requests"][3]["selector"]["targets"] = json!(["shared", "local"]);
    assert_semantic(&value, "/capability_requests/3/selector/targets");

    let mut value = rich();
    value["entrypoints"]["functions"]["run"]["capability_requests"] = json!(["notes", "clock"]);
    assert_semantic(&value, "/entrypoints/functions/run/capability_requests");

    let mut value = rich();
    value["entrypoints"]["event_handlers"]["changed"]["events"] =
        json!(["file.created", "file.changed"]);
    assert_semantic(&value, "/entrypoints/event_handlers/changed/events");

    let mut value = rich();
    value["entrypoints"]["functions"]["run"]["store_requirements"]["records"] =
        json!(["core_read", "cel"]);
    assert_semantic(
        &value,
        "/entrypoints/functions/run/store_requirements/records",
    );

    let mut value = rich();
    value["signature_policy"]["required_signers"]
        .as_array_mut()
        .unwrap()
        .swap(0, 1);
    assert_semantic(&value, "/signature_policy/required_signers");

    let mut value = rich();
    value["stores"]["db"]["migrations"]
        .as_array_mut()
        .unwrap()
        .swap(0, 1);
    assert_semantic(&value, "/stores/db/migrations/0");

    // Option enums keep authored presentation order.
    let value = rich();
    assert_eq!(
        value["entrypoints"]["commands"]["bulk"]["options"][1]["enum"],
        json!(["zeta", "alpha"])
    );
    validate(&value).unwrap();
}

#[test]
fn dangling_references_are_rejected() {
    let cases: [(&str, Mutation); 11] = [
        ("/entrypoints/commands/bulk/function", |v| {
            v["entrypoints"]["commands"]["bulk"]["function"] = json!("missing");
        }),
        ("/entrypoints/jobs/nightly/function", |v| {
            v["entrypoints"]["jobs"]["nightly"]["function"] = json!("missing");
        }),
        ("/entrypoints/event_handlers/changed/function", |v| {
            v["entrypoints"]["event_handlers"]["changed"]["function"] = json!("missing");
        }),
        (
            "/entrypoints/event_handlers/changed/capability_request",
            |v| {
                v["entrypoints"]["event_handlers"]["changed"]["capability_request"] =
                    json!("missing");
            },
        ),
        ("/entrypoints/views/main/capability_requests", |v| {
            v["entrypoints"]["views"]["main"]["capability_requests"] = json!(["missing"]);
        }),
        ("/entrypoints/functions/run/store_requirements/db", |v| {
            v["entrypoints"]["functions"]["run"]["store_requirements"] = json!({"db": ["cel"]});
        }),
        ("/entrypoints/functions/run/store_requirements/nope", |v| {
            v["entrypoints"]["functions"]["run"]["store_requirements"] = json!({"nope": ["cel"]});
        }),
        ("/capability_requests/4/selector/stores", |v| {
            v["capability_requests"][4]["selector"]["stores"] = json!(["missing"]);
        }),
        ("/capability_requests/3/selector/keys", |v| {
            v["capability_requests"][3]["selector"]["keys"] = json!(["missing"]);
        }),
        ("/entrypoints/functions/run/input_schema", |v| {
            v["entrypoints"]["functions"]["run"]["input_schema"] = json!("schemas/missing.json");
        }),
        ("/entrypoints/views/main/path", |v| {
            v["entrypoints"]["views"]["main"]["path"] = json!("assets/missing.html");
        }),
    ];
    for (location, mutate) in cases {
        let mut value = rich();
        mutate(&mut value);
        assert_semantic(&value, location);
    }
}

#[test]
fn referenced_payloads_must_have_the_required_media_type() {
    let cases = [
        (
            "assets/index.html",
            "text/plain",
            "/entrypoints/views/main/path",
        ),
        (
            "backend/main.js",
            "application/wasm",
            "/entrypoints/functions/run/path",
        ),
        (
            "components/compute.wasm",
            "text/javascript",
            "/entrypoints/functions/compute/path",
        ),
        (
            "schemas/input.json",
            "application/json",
            "/entrypoints/functions/compute/input_schema",
        ),
        (
            "migrations/001.sql",
            "text/plain",
            "/stores/db/migrations/0/path",
        ),
        (
            "schemas/settings.json",
            "application/json",
            "/settings/schema",
        ),
        (
            "schemas/config.json",
            "application/json",
            "/configuration/schema",
        ),
    ];
    for (path, media, location) in cases {
        let mut value = rich();
        value["files"][path]["media_type"] = json!(media);
        assert_semantic(&value, location);
    }
}

#[test]
fn wildcards_cannot_combine_with_other_selector_values() {
    let mut value = rich();
    value["capability_requests"][4]["selector"]["stores"] = json!(["*", "db"]);
    assert_semantic(&value, "/capability_requests/4/selector/stores");
    value["capability_requests"][4]["selector"]["stores"] = json!(["*"]);
    validate(&value).unwrap();
}

#[test]
fn migration_chains_must_be_adjacent_and_complete() {
    let mut value = rich();
    value["stores"]["db"]["schema_version"] = json!(3);
    assert_semantic(&value, "/stores/db/migrations");
    let mut value = rich();
    value["stores"]["db"]["migrations"][1]["to_version"] = json!(3);
    assert_semantic(&value, "/stores/db/migrations/1");
    let mut value = rich();
    value["stores"]["db"]["migrations"][1]["id"] = json!("init");
    assert_semantic(&value, "/stores/db/migrations/1");
    let mut value = rich();
    value["stores"]["db"]["migrations"] = json!([]);
    assert_semantic(&value, "/stores/db/migrations");
    let mut value = rich();
    value["stores"]["db"]["migrations"][0]["from_version"] = json!(1);
    value["stores"]["db"]["migrations"][0]["to_version"] = json!(2);
    assert_semantic(&value, "/stores/db/migrations/0");
}

#[test]
fn command_descriptors_follow_the_cli_contract() {
    let base = "/entrypoints/commands/bulk";
    let cases: [(String, Mutation); 11] = [
        (format!("{base}/positionals/0"), |v| {
            v["entrypoints"]["commands"]["bulk"]["positionals"][0]["repeatable"] = json!(true);
        }),
        (format!("{base}/positionals/1"), |v| {
            v["entrypoints"]["commands"]["bulk"]["positionals"][0]["required"] = json!(false);
            v["entrypoints"]["commands"]["bulk"]["positionals"][1]["required"] = json!(true);
        }),
        (format!("{base}/positionals/0"), |v| {
            v["entrypoints"]["commands"]["bulk"]["positionals"][0]["name"] = json!("stdin");
        }),
        (format!("{base}/options/0"), |v| {
            v["entrypoints"]["commands"]["bulk"]["options"][0]["name"] = json!("action");
        }),
        (format!("{base}/options/0"), |v| {
            v["entrypoints"]["commands"]["bulk"]["options"][0]["long"] = json!("--dry-run");
        }),
        (format!("{base}/options/1"), |v| {
            v["entrypoints"]["commands"]["bulk"]["options"][1]["long"] = json!("--limit");
        }),
        (format!("{base}/options/1"), |v| {
            v["entrypoints"]["commands"]["bulk"]["options"][1]["short"] = json!("-l");
        }),
        (format!("{base}/options/0/conflicts_with"), |v| {
            v["entrypoints"]["commands"]["bulk"]["options"][0]["conflicts_with"] =
                json!(["missing"]);
        }),
        (format!("{base}/options/0/default"), |v| {
            v["entrypoints"]["commands"]["bulk"]["options"][0]["default"] = json!(11);
        }),
        (format!("{base}/options/1/default"), |v| {
            v["entrypoints"]["commands"]["bulk"]["options"][1]["default"] = json!("beta");
        }),
        (format!("{base}/options/0"), |v| {
            v["entrypoints"]["commands"]["bulk"]["options"][0]["minimum"] = json!(20);
        }),
    ];
    for (location, mutate) in cases {
        let mut value = rich();
        mutate(&mut value);
        assert_semantic(&value, &location);
    }
}

#[test]
fn files_reject_reserved_and_case_folded_paths() {
    let entry = minimal()["files"]["assets/index.html"].clone();
    let mut value = minimal();
    value["files"]["Assets/index.html"] = entry.clone();
    let error = rejected(&value);
    assert_eq!(error.code, AppPackageErrorCode::PathCollision);
    for reserved in ["Manifest.json", "meta-inf/Signatures/k.json"] {
        let mut value = minimal();
        value["files"][reserved] = entry.clone();
        assert_eq!(
            rejected(&value).code,
            AppPackageErrorCode::PathCollision,
            "{reserved}"
        );
    }
    let mut value = minimal();
    value["files"]["assets"] = entry.clone();
    let error = rejected(&value);
    assert_eq!(error.code, AppPackageErrorCode::PathCollision);
    assert_eq!(error.location.as_deref(), Some("/files/assets/index.html"));
    for listed in ["manifest.json", "META-INF/signatures/k.json"] {
        let mut value = minimal();
        value["files"][listed] = entry.clone();
        assert_semantic(&value, &format!("/files/{listed}"));
    }
}

#[test]
fn license_expressions_follow_spdx_syntax() {
    for valid in [
        "MIT",
        "Apache-2.0 OR MIT",
        "GPL-2.0+",
        "GPL-2.0-only WITH Classpath-exception-2.0",
        "(MIT AND BSD-3-Clause) OR LicenseRef-Proprietary",
        "DocumentRef-spdx-tool-1.2:LicenseRef-MIT-Style-2",
    ] {
        validate_license_expression(valid).unwrap_or_else(|error| panic!("{valid}: {error}"));
    }
    for invalid in [
        "",
        "MIT OR",
        "(MIT",
        "MIT)",
        "MIT and Apache-2.0",
        "MIT WITH",
        "MIT/Apache-2.0",
        "AND",
        "LicenseRef-",
        "MIT Apache-2.0",
        "MIT WITH (X)",
    ] {
        assert!(validate_license_expression(invalid).is_err(), "{invalid:?}");
    }
    let mut value = minimal();
    value["app"]["license"] = json!("MIT or Apache-2.0");
    assert_semantic(&value, "/app/license");
}
