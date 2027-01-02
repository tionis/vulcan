use std::fmt::Write as _;

use ed25519_dalek::{Signer, SigningKey};
use serde_json::{json, Value};

use super::*;
use crate::canonical_json::to_canonical_vec;
use crate::signature::signed_statement;
use crate::test_support::{
    deep_wide_key_schema, deflate, hex_schema, package_entries, package_with_input_schema, put_u16,
    put_u32, ref_chain_schema, uppercase_authority_chain, write_zip, Layout, TestEntry,
};

type EntryMutation = fn(&mut TestEntry);

const HTML: &[u8] = b"<!doctype html><title>t</title>";

fn spec(path: &str) -> Vec<u8> {
    std::fs::read(format!(
        "{}/../docs/specs/vulcan-app/v1/{path}",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap()
}

fn minimal_manifest() -> Value {
    serde_json::from_slice(&spec("examples/minimal/manifest.source.json")).unwrap()
}

fn minimal_entries() -> Vec<TestEntry> {
    let mut manifest = minimal_manifest();
    package_entries(
        &mut manifest,
        vec![TestEntry::new("assets/index.html", HTML)],
    )
}

fn zip(entries: &[TestEntry]) -> (Vec<u8>, Layout) {
    write_zip(entries)
}

fn code_of(bytes: &[u8]) -> AppPackageErrorCode {
    code_with(bytes, &PackageLimits::default())
}

fn code_with(bytes: &[u8], limits: &PackageLimits) -> AppPackageErrorCode {
    match validate_app_package_bytes(bytes, limits) {
        Ok(_) => panic!("package should be rejected"),
        Err(error) => error.code,
    }
}

fn patched(mutate: impl FnOnce(&mut Vec<u8>, &Layout)) -> Vec<u8> {
    let (mut bytes, layout) = zip(&minimal_entries());
    mutate(&mut bytes, &layout);
    bytes
}

fn with_entries(mutate: impl FnOnce(&mut Vec<TestEntry>)) -> Vec<u8> {
    let mut entries = minimal_entries();
    mutate(&mut entries);
    zip(&entries).0
}

#[test]
fn the_signed_store_fixture_validates_with_its_identity_vector() {
    let blob = spec("examples/signed-store/package.vapp");
    let vector: Value =
        serde_json::from_slice(&spec("examples/signed-store/identity-test-vector.json")).unwrap();
    let package = validate_app_package_bytes(&blob, &PackageLimits::default()).unwrap();
    assert_eq!(package.content_id().to_string(), vector["app_content_id"]);
    assert_eq!(package.blob_id().to_string(), vector["package_blob_id"]);
    assert_eq!(package.signatures().len(), 1);
    assert!(package.signatures()[0].required);
    assert_eq!(package.manifest().app.id, "dev.vulcan.signed-store");
    let html = package.read_payload("assets/index.html").unwrap();
    assert_eq!(html, spec("examples/signed-store/assets/index.html"));
    assert_eq!(
        package.read_payload("manifest.json").unwrap_err().code,
        AppPackageErrorCode::InventoryMismatch
    );
}

#[test]
fn stored_and_deflated_packages_share_one_content_identity() {
    let stored = zip(&minimal_entries()).0;
    let mut entries = minimal_entries();
    entries[1] = entries[1].clone().deflated();
    let deflated = zip(&entries).0;
    let left = validate_app_package_bytes(&stored, &PackageLimits::default()).unwrap();
    let right = validate_app_package_bytes(&deflated, &PackageLimits::default()).unwrap();
    assert_eq!(left.content_id(), right.content_id());
    assert_ne!(left.blob_id(), right.blob_id());
    assert_eq!(left.blob_id(), PackageBlobId::compute(&stored));
}

#[test]
fn transport_and_structure_violations_are_rejected() {
    use AppPackageErrorCode::*;
    let (valid, _) = zip(&minimal_entries());
    let small = PackageLimits {
        blob_bytes: valid.len() as u64 - 1,
        ..PackageLimits::default()
    };
    assert_eq!(code_with(&valid, &small), LimitExceeded);
    assert_eq!(code_of(&valid[..valid.len() - 1]), ZipStructure);
    assert_eq!(code_of(&[valid.as_slice(), b"x"].concat()), ZipStructure);
    assert_eq!(code_of(&[b"x".as_slice(), &valid].concat()), ZipStructure);
    assert_eq!(code_of(b""), ZipStructure);
    assert_eq!(code_of(b"PK\x05\x06"), ZipStructure);
    // An archive comment: nonzero length, comment bytes after the EOCD.
    let commented = patched(|bytes, layout| {
        put_u16(bytes, layout.eocd + 20, 1);
        bytes.push(b'c');
    });
    assert_eq!(code_of(&commented), ZipStructure);
    let declared_comment = patched(|bytes, layout| put_u16(bytes, layout.eocd + 20, 1));
    assert_eq!(code_of(&declared_comment), ZipProfile);
    assert_eq!(
        code_of(&patched(|b, l| put_u16(b, l.eocd + 10, 0xffff))),
        ZipProfile
    );
    assert_eq!(
        code_of(&patched(|b, l| put_u32(b, l.eocd + 16, 0xffff_ffff))),
        ZipProfile
    );
    assert_eq!(
        code_of(&patched(|b, l| put_u16(b, l.eocd + 4, 1))),
        ZipProfile
    );
    assert_eq!(
        code_of(&patched(|b, l| put_u16(b, l.eocd + 8, 1))),
        ZipProfile
    );
    assert_eq!(
        code_of(&patched(|b, l| put_u32(b, l.centrals[1] + 42, 0))),
        ZipStructure
    );
    assert_eq!(
        code_of(&patched(|b, l| put_u32(b, l.centrals[0], 0))),
        ZipStructure
    );
    assert_eq!(
        code_of(&patched(|b, l| put_u32(b, l.locals[1], 0))),
        ZipStructure
    );
    let few = PackageLimits {
        entries: 1,
        ..PackageLimits::default()
    };
    assert_eq!(code_with(&valid, &few), LimitExceeded);
}

#[test]
fn entries_outside_the_zip_profile_are_rejected() {
    use AppPackageErrorCode::*;
    let cases: Vec<(&str, EntryMutation, AppPackageErrorCode)> = vec![
        ("encryption", |e| e.flags = 0x0001, ZipProfile),
        ("strong encryption", |e| e.flags = 0x0040, ZipProfile),
        ("data descriptor", |e| e.flags = 0x0008, ZipProfile),
        ("other flag", |e| e.flags = 0x0002, ZipProfile),
        ("bzip2", |e| e.method = 12, ZipProfile),
        ("zip64 version", |e| e.version_needed = 45, ZipProfile),
        (
            "extra field",
            |e| e.extra = vec![0x55, 0x54, 0, 0],
            ZipProfile,
        ),
        ("entry comment", |e| e.comment = b"c".to_vec(), ZipProfile),
        ("symlink", |e| e.external = 0o120_755 << 16, ZipProfile),
        ("fifo", |e| e.external = 0o010_644 << 16, ZipProfile),
        (
            "unix directory",
            |e| e.external = 0o040_755 << 16,
            ZipProfile,
        ),
        (
            "dos directory",
            |e| {
                e.made_by = 0x0014;
                e.external = 0x10;
            },
            ZipProfile,
        ),
        ("ntfs host", |e| e.made_by = 0x0a14, ZipProfile),
        (
            "zip64 size",
            |e| e.declared_size = Some(0xffff_ffff),
            ZipProfile,
        ),
        ("stored size lie", |e| e.declared_size = Some(1), ZipProfile),
    ];
    for (label, mutate, expected) in cases {
        let bytes = with_entries(|entries| mutate(&mut entries[1]));
        assert_eq!(code_of(&bytes), expected, "{label}");
    }
    // DOS-host regular files are accepted.
    let bytes = with_entries(|entries| {
        entries[1].made_by = 0x0014;
        entries[1].external = 0x20;
    });
    validate_app_package_bytes(&bytes, &PackageLimits::default()).unwrap();
}

#[test]
fn local_headers_must_agree_with_the_central_directory() {
    use AppPackageErrorCode::*;
    for (offset, label) in [(14, "crc"), (10, "time"), (8, "method")] {
        let bytes = patched(|b, l| b[l.locals[1] + offset] ^= 1);
        assert_eq!(code_of(&bytes), ZipProfile, "{label}");
    }
    let bytes = patched(|b, l| b[l.locals[1] + 30] = b'A');
    assert_eq!(code_of(&bytes), ZipProfile);
}

#[test]
fn names_must_be_canonical_unique_and_ordered() {
    use AppPackageErrorCode::*;
    for name in ["../x", "a\\b", "/abs", "assets/", "ümlaut", "a//b", "C:x"] {
        let bytes = with_entries(|entries| entries[1].name = name.as_bytes().to_vec());
        assert_eq!(code_of(&bytes), InvalidPath, "{name}");
    }
    let duplicate = with_entries(|entries| entries.push(entries[1].clone()));
    assert_eq!(code_of(&duplicate), PathCollision);
    let folded = with_entries(|entries| entries.push(TestEntry::new("assets/index.htmL", HTML)));
    assert_eq!(code_of(&folded), PathCollision);
    let folded_manifest =
        with_entries(|entries| entries.push(TestEntry::new("manifest.JSON", HTML)));
    assert_eq!(code_of(&folded_manifest), PathCollision);
    let unsorted = with_entries(|entries| entries.insert(1, TestEntry::new("zzz", HTML)));
    assert_eq!(code_of(&unsorted), PathCollision);
    let manifest_second = with_entries(|entries| entries.swap(0, 1));
    assert_eq!(code_of(&manifest_second), ZipProfile);
}

#[test]
fn decompression_is_bounded_by_actual_produced_bytes() {
    use AppPackageErrorCode::*;
    let zeros = vec![0_u8; 1 << 20];
    let mut manifest = minimal_manifest();
    manifest["files"]["assets/zeros.bin"] = json!({"size": 0, "digest": "", "media_type": "application/octet-stream", "delivery": "whole"});
    let bomb = package_entries(
        &mut manifest,
        vec![
            TestEntry::new("assets/index.html", HTML),
            TestEntry::new("assets/zeros.bin", &zeros).deflated(),
        ],
    );
    assert_eq!(code_of(&zip(&bomb).0), LimitExceeded, "declared ratio");

    // The headers lie small; the stream is a bomb.
    let mut lying = bomb.clone();
    lying[2].declared_size = Some(1000);
    manifest["files"]["assets/zeros.bin"]["size"] = json!(1000);
    lying[0] = TestEntry::new("manifest.json", &to_canonical_vec(&manifest).unwrap());
    assert_eq!(
        code_of(&zip(&lying).0),
        LimitExceeded,
        "lying declared size"
    );

    // The headers lie large: fewer bytes are produced than declared.
    let mut manifest = minimal_manifest();
    let mut entries = package_entries(
        &mut manifest,
        vec![TestEntry::new("assets/index.html", HTML).deflated()],
    );
    entries[1].declared_size = Some(u32::try_from(HTML.len()).unwrap() + 1);
    manifest["files"]["assets/index.html"]["size"] = json!(HTML.len() + 1);
    entries[0] = TestEntry::new("manifest.json", &to_canonical_vec(&manifest).unwrap());
    assert_eq!(code_of(&zip(&entries).0), ZipStructure);

    // Bytes after the final Deflate block, inside the entry.
    let mut entries = minimal_entries();
    entries[1] = entries[1].clone().deflated();
    entries[1].raw = Some([deflate(HTML), b"junk".to_vec()].concat());
    assert_eq!(code_of(&zip(&entries).0), ZipStructure);

    // A truncated Deflate stream.
    let mut entries = minimal_entries();
    entries[1] = entries[1].clone().deflated();
    let stream = deflate(HTML);
    entries[1].raw = Some(stream[..stream.len() - 2].to_vec());
    assert_eq!(code_of(&zip(&entries).0), ZipStructure);

    // Corrupt Deflate data.
    let mut entries = minimal_entries();
    entries[1] = entries[1].clone().deflated();
    entries[1].raw = Some(vec![0xff; 16]);
    assert_eq!(code_of(&zip(&entries).0), ZipStructure);

    // CRC mismatch on Stored data.
    let bytes = patched(|b, l| b[l.locals[1] + 30 + "assets/index.html".len()] ^= 1);
    assert_eq!(code_of(&bytes), ZipStructure);

    let (valid, _) = zip(&minimal_entries());
    let tight = PackageLimits {
        manifest_bytes: 100,
        ..PackageLimits::default()
    };
    assert_eq!(code_with(&valid, &tight), LimitExceeded);
    let tight = PackageLimits {
        total_uncompressed_bytes: 100,
        ..PackageLimits::default()
    };
    assert_eq!(code_with(&valid, &tight), LimitExceeded);
}

#[test]
fn the_manifest_and_archive_must_be_a_bijection() {
    use AppPackageErrorCode::*;
    let unlisted = with_entries(|entries| entries.push(TestEntry::new("assets/zz.js", b"x")));
    assert_eq!(code_of(&unlisted), InventoryMismatch);
    let missing = with_entries(|entries| {
        entries.remove(1);
    });
    assert_eq!(code_of(&missing), InventoryMismatch);
    let nested_signature = with_entries(|entries| {
        entries.insert(1, TestEntry::new("META-INF/signatures/a/b.json", b"{}"));
    });
    assert_eq!(code_of(&nested_signature), InventoryMismatch);

    let mut manifest = minimal_manifest();
    let mut entries = package_entries(
        &mut manifest,
        vec![TestEntry::new("assets/index.html", HTML)],
    );
    entries[1].data = b"<!doctype html><title>T</title>".to_vec();
    assert_eq!(code_of(&zip(&entries).0), PayloadIntegrity, "digest");
    entries[1].data = b"<!doctype html>".to_vec();
    assert_eq!(code_of(&zip(&entries).0), PayloadIntegrity, "size");

    let mut manifest = minimal_manifest();
    manifest["files"]["assets/index.html"]["delivery"] = json!("byte_range");
    let entries = package_entries(
        &mut manifest,
        vec![TestEntry::new("assets/index.html", HTML).deflated()],
    );
    assert_eq!(
        code_of(&zip(&entries).0),
        ZipProfile,
        "byte range must be stored"
    );

    let mut entries = minimal_entries();
    entries[0].data = serde_json::to_vec_pretty(&minimal_manifest()).unwrap();
    assert_eq!(code_of(&zip(&entries).0), ManifestNotCanonical);
}

fn signing_key(seed: u8) -> SigningKey {
    SigningKey::from_bytes(&[seed; 32])
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut out, byte| {
        let _ = write!(out, "{byte:02x}");
        out
    })
}

fn signer(key: &SigningKey, key_id: &str) -> Value {
    json!({"publisher": "dev.vulcan.test", "key_id": key_id, "public_key": hex(key.verifying_key().as_bytes())})
}

fn record(key: &SigningKey, key_id: &str, content_id: AppContentId) -> Vec<u8> {
    let signature = key.sign(&signed_statement(content_id));
    let mut value = signer(key, key_id);
    value["version"] = json!(1);
    value["algorithm"] = json!("ed25519");
    value["app_content_id"] = json!(content_id.to_string());
    value["signature"] = json!(hex(&signature.to_bytes()));
    to_canonical_vec(&value).unwrap()
}

/// A package requiring `required` signers, carrying `records` built from the final content ID.
fn signed_package(
    required: &[(&SigningKey, &str)],
    records: impl FnOnce(AppContentId) -> Vec<(String, Vec<u8>)>,
) -> Vec<u8> {
    let mut manifest = minimal_manifest();
    if !required.is_empty() {
        manifest["signature_policy"] = json!({"required_signers":
            required.iter().map(|(key, id)| signer(key, id)).collect::<Vec<_>>()});
    }
    let mut entries = package_entries(
        &mut manifest,
        vec![TestEntry::new("assets/index.html", HTML)],
    );
    let content_id = AppContentId::compute(&entries[0].data);
    entries.extend(
        records(content_id)
            .into_iter()
            .map(|(name, data)| TestEntry::new(&name, &data)),
    );
    entries[1..].sort_by(|left, right| left.name.cmp(&right.name));
    zip(&entries).0
}

#[test]
fn detached_signatures_are_verified_against_the_policy() {
    use AppPackageErrorCode::*;
    let key = signing_key(1);
    let other = signing_key(2);
    let path = |id: &str| format!("META-INF/signatures/{id}.json");

    let bytes = signed_package(&[(&key, "main")], |id| {
        vec![(path("main"), record(&key, "main", id))]
    });
    let package = validate_app_package_bytes(&bytes, &PackageLimits::default()).unwrap();
    assert!(package.signatures()[0].required);

    // An unknown but valid signer is untrusted evidence, not a rejection.
    let bytes = signed_package(&[], |id| vec![(path("extra"), record(&other, "extra", id))]);
    let package = validate_app_package_bytes(&bytes, &PackageLimits::default()).unwrap();
    assert!(!package.signatures()[0].required);

    let missing = signed_package(&[(&key, "main")], |_| vec![]);
    assert_eq!(code_of(&missing), SignatureMissing);
    let wrong_key = signed_package(&[(&key, "main")], |id| {
        vec![(path("main"), record(&other, "main", id))]
    });
    assert_eq!(code_of(&wrong_key), SignatureMissing);
    let wrong_name = signed_package(&[], |id| vec![(path("other"), record(&key, "main", id))]);
    assert_eq!(code_of(&wrong_name), SignatureInvalid);
    let wrong_content = signed_package(&[], |_| {
        vec![(
            path("main"),
            record(&key, "main", AppContentId::compute(b"other")),
        )]
    });
    assert_eq!(code_of(&wrong_content), SignatureInvalid);
    let tampered = signed_package(&[], |id| {
        let mut value: Value = serde_json::from_slice(&record(&key, "main", id)).unwrap();
        let signature = value["signature"].as_str().unwrap().to_owned();
        let flipped = if signature.starts_with('0') { "1" } else { "0" };
        value["signature"] = json!(format!("{flipped}{}", &signature[1..]));
        vec![(path("main"), to_canonical_vec(&value).unwrap())]
    });
    assert_eq!(code_of(&tampered), SignatureInvalid);
    let pretty = signed_package(&[], |id| {
        let value: Value = serde_json::from_slice(&record(&key, "main", id)).unwrap();
        vec![(path("main"), serde_json::to_vec_pretty(&value).unwrap())]
    });
    assert_eq!(code_of(&pretty), SignatureInvalid);
    let oversized = signed_package(&[], |_| vec![(path("main"), vec![b' '; 16_385])]);
    assert_eq!(code_of(&oversized), LimitExceeded);
}

fn schema_package(schemas: &[(&str, Value)], configure: impl FnOnce(&mut Value)) -> Vec<u8> {
    let mut manifest = minimal_manifest();
    let mut payloads = vec![
        TestEntry::new("assets/index.html", HTML),
        TestEntry::new("backend/main.js", b"export function run() {}"),
    ];
    manifest["files"]["backend/main.js"] =
        json!({"size": 0, "digest": "", "media_type": "text/javascript", "delivery": "whole"});
    for (path, schema) in schemas {
        manifest["files"][*path] = json!({"size": 0, "digest": "", "media_type": "application/schema+json", "delivery": "whole"});
        payloads.push(TestEntry::new(path, &serde_json::to_vec(schema).unwrap()));
    }
    manifest["entrypoints"]["functions"]["run"] = json!({
        "runtime": "quickjs", "path": "backend/main.js", "export": "run",
        "input_schema": "schemas/input.json", "output_schema": "schemas/output.json",
        "capability_requests": [], "timeout_ms": 1000
    });
    configure(&mut manifest);
    zip(&package_entries(&mut manifest, payloads)).0
}

#[test]
fn packaged_schemas_compile_against_the_package_only() {
    use AppPackageErrorCode::*;
    let input =
        json!({"type": "object", "properties": {"limit": {"$ref": "common.json#/$defs/count"}}});
    let common = json!({"$defs": {"count": {"type": "integer", "minimum": 1}}});
    let output =
        json!({"$schema": "https://json-schema.org/draft/2020-12/schema", "type": "object"});
    let valid = [
        ("schemas/input.json", input.clone()),
        ("schemas/output.json", output.clone()),
        ("schemas/common.json", common.clone()),
    ];
    let command = |manifest: &mut Value, default: Value| {
        manifest["entrypoints"]["commands"]["run"] = json!({
            "summary": "Run", "function": "run", "positionals": [], "stdin": "none", "mutating": false,
            "options": [{"name": "limit", "long": "--limit", "kind": "integer", "required": false,
                         "repeatable": false, "default": default}]
        });
    };
    validate_app_package_bytes(
        &schema_package(&valid, |m| command(m, json!(3))),
        &PackageLimits::default(),
    )
    .unwrap();
    assert_eq!(
        code_of(&schema_package(&valid, |m| command(m, json!(0)))),
        PayloadSchema,
        "default"
    );

    let remote = json!({"$ref": "https://example.com/schema.json"});
    assert_eq!(
        code_of(&schema_package(
            &[
                ("schemas/input.json", remote),
                ("schemas/output.json", output.clone())
            ],
            |_| {}
        )),
        PayloadSchema
    );
    let redirect = json!({"$id": "https://example.com/", "$ref": "common.json"});
    assert_eq!(
        code_of(&schema_package(
            &[
                ("schemas/input.json", redirect),
                ("schemas/output.json", output.clone()),
                ("schemas/common.json", common)
            ],
            |_| {}
        )),
        PayloadSchema
    );
    let draft7 = json!({"$schema": "http://json-schema.org/draft-07/schema#"});
    assert_eq!(
        code_of(&schema_package(
            &[
                ("schemas/input.json", draft7),
                ("schemas/output.json", output.clone())
            ],
            |_| {}
        )),
        PayloadSchema
    );

    // Not JSON at all: replace the schema bytes, keeping digests consistent.
    let mut manifest = minimal_manifest();
    manifest["files"]["backend/main.js"] =
        json!({"size": 0, "digest": "", "media_type": "text/javascript", "delivery": "whole"});
    for path in ["schemas/input.json", "schemas/output.json"] {
        manifest["files"][path] = json!({"size": 0, "digest": "", "media_type": "application/schema+json", "delivery": "whole"});
    }
    manifest["entrypoints"]["functions"]["run"] = json!({
        "runtime": "quickjs", "path": "backend/main.js", "export": "run",
        "input_schema": "schemas/input.json", "output_schema": "schemas/output.json",
        "capability_requests": [], "timeout_ms": 1000
    });
    let not_json = zip(&package_entries(
        &mut manifest,
        vec![
            TestEntry::new("assets/index.html", HTML),
            TestEntry::new("backend/main.js", b"x"),
            TestEntry::new("schemas/input.json", b"{not json"),
            TestEntry::new("schemas/output.json", b"{}"),
        ],
    ))
    .0;
    assert_eq!(code_of(&not_json), PayloadSchema);
}

#[test]
fn settings_schemas_are_closed_and_match_the_declared_scopes() {
    use AppPackageErrorCode::*;
    let output = json!({});
    let settings = |schema: Value| {
        schema_package(
            &[
                ("schemas/input.json", json!({})),
                ("schemas/output.json", output.clone()),
                ("schemas/settings.json", schema),
            ],
            |manifest| {
                manifest["settings"] = json!({"version": 1, "schema": "schemas/settings.json", "scopes": {"theme": "shared"}});
            },
        )
    };
    let good = json!({"type": "object", "additionalProperties": false,
                      "properties": {"theme": {"type": "string", "default": "dark"}}});
    validate_app_package_bytes(&settings(good), &PackageLimits::default()).unwrap();
    let open = json!({"type": "object", "properties": {"theme": {"type": "string"}}});
    assert_eq!(code_of(&settings(open)), PayloadSchema);
    let extra = json!({"type": "object", "additionalProperties": false,
                       "properties": {"theme": {}, "font": {}}});
    assert_eq!(code_of(&settings(extra)), PayloadSchema);
    let bad_default = json!({"type": "object", "additionalProperties": false,
                             "properties": {"theme": {"type": "string", "default": 3}}});
    assert_eq!(code_of(&settings(bad_default)), PayloadSchema);
}

#[test]
fn packaged_schemas_have_their_own_small_limits() {
    use AppPackageErrorCode::*;
    let schema = hex_schema;
    let package = |sizes: &[usize]| {
        let mut manifest = minimal_manifest();
        let mut payloads = vec![TestEntry::new("assets/index.html", HTML)];
        for (index, size) in sizes.iter().enumerate() {
            let path = format!("schemas/s{index}.json");
            manifest["files"][&path] = json!({"size": 0, "digest": "", "media_type": "application/schema+json", "delivery": "whole"});
            payloads.push(TestEntry::new(&path, &schema(*size)).deflated());
        }
        zip(&package_entries(&mut manifest, payloads)).0
    };
    // Unreferenced schema payloads count too; they are never parsed.
    validate_app_package_bytes(&package(&[1000, 1000]), &PackageLimits::default()).unwrap();
    validate_app_package_bytes(&package(&[262_144]), &PackageLimits::default()).unwrap();
    for sizes in [&[262_145][..], &[200_000; 6]] {
        let error =
            validate_app_package_bytes(&package(sizes), &PackageLimits::default()).unwrap_err();
        assert_eq!(error.code, LimitExceeded, "{sizes:?}");
        assert!(
            error.message.contains("JSON Schemas are limited"),
            "{error}"
        );
    }
    let tight = PackageLimits {
        total_schema_bytes: 1500,
        ..PackageLimits::default()
    };
    assert_eq!(code_with(&package(&[1000, 1000]), &tight), LimitExceeded);
}

#[test]
fn the_reader_entry_point_validates_one_immutable_copy() {
    let bytes = zip(&minimal_entries()).0;
    let package = validate_app_package(
        std::io::Cursor::new(bytes.clone()),
        &PackageLimits::default(),
    )
    .unwrap();
    assert_eq!(package.blob_id(), PackageBlobId::compute(&bytes));
    assert_eq!(package.read_payload("assets/index.html").unwrap(), HTML);
    let small = PackageLimits {
        blob_bytes: bytes.len() as u64 - 1,
        ..PackageLimits::default()
    };
    let error = validate_app_package(std::io::Cursor::new(bytes), &small).unwrap_err();
    assert_eq!(error.code, AppPackageErrorCode::LimitExceeded);
}

#[test]
fn a_record_for_the_right_content_fails_on_its_ed25519_signature() {
    let key = signing_key(1);
    let bytes = signed_package(&[], |id| {
        let mut value: Value = serde_json::from_slice(&record(&key, "main", id)).unwrap();
        let signature = value["signature"].as_str().unwrap().to_owned();
        let flipped = if signature.starts_with('0') { "1" } else { "0" };
        value["signature"] = json!(format!("{flipped}{}", &signature[1..]));
        vec![(
            "META-INF/signatures/main.json".to_owned(),
            to_canonical_vec(&value).unwrap(),
        )]
    });
    let error = validate_app_package_bytes(&bytes, &PackageLimits::default()).unwrap_err();
    assert_eq!(error.code, AppPackageErrorCode::SignatureInvalid);
    assert!(error.message.contains("does not verify"), "{error}");
}

#[test]
fn special_unix_modes_and_file_directory_collisions_are_rejected() {
    use AppPackageErrorCode::*;
    for mode in [0o104_644, 0o102_644, 0o101_644, 0o100_646] {
        let bytes = with_entries(|entries| entries[1].external = mode << 16);
        assert_eq!(code_of(&bytes), ZipProfile, "{mode:o}");
    }
    let bytes = with_entries(|entries| entries[1].external = 0o100_755 << 16);
    validate_app_package_bytes(&bytes, &PackageLimits::default()).unwrap();
    let bytes = with_entries(|entries| entries.insert(1, TestEntry::new("assets", b"x")));
    assert_eq!(code_of(&bytes), PathCollision);
}

/// Validate on a 2 MiB thread, tokio's blocking-pool default.
fn on_small_stack(bytes: Vec<u8>) -> Result<(), AppPackageErrorCode> {
    std::thread::Builder::new()
        .stack_size(2 << 20)
        .spawn(move || {
            validate_app_package_bytes(&bytes, &PackageLimits::default())
                .map(|_| ())
                .map_err(|error| error.code)
        })
        .unwrap()
        .join()
        .expect("validation must not overflow a 2 MiB stack")
}

#[test]
fn ref_chains_are_bounded_before_compilation_on_a_small_stack() {
    let long = zip(&package_with_input_schema(
        minimal_manifest(),
        HTML,
        &ref_chain_schema(2000),
        &[],
    ))
    .0;
    assert_eq!(
        on_small_stack(long),
        Err(AppPackageErrorCode::LimitExceeded)
    );
    // A chain just inside the depth limit compiles on the same stack.
    let near = zip(&package_with_input_schema(
        minimal_manifest(),
        HTML,
        &ref_chain_schema(58),
        &[],
    ))
    .0;
    assert_eq!(on_small_stack(near), Ok(()));
    let over = zip(&package_with_input_schema(
        minimal_manifest(),
        HTML,
        &ref_chain_schema(64),
        &[],
    ))
    .0;
    assert_eq!(
        on_small_stack(over),
        Err(AppPackageErrorCode::LimitExceeded)
    );
}

#[test]
fn unresolvable_references_and_huge_documents_fail_fast_on_a_small_stack() {
    let (input, extra) = uppercase_authority_chain(3000);
    let chain = zip(&package_with_input_schema(
        minimal_manifest(),
        HTML,
        &input,
        &extra,
    ))
    .0;
    assert_eq!(
        on_small_stack(chain),
        Err(AppPackageErrorCode::PayloadSchema)
    );
    let wide = zip(&package_with_input_schema(
        minimal_manifest(),
        HTML,
        &deep_wide_key_schema(),
        &[],
    ))
    .0;
    assert_eq!(
        on_small_stack(wide),
        Err(AppPackageErrorCode::LimitExceeded)
    );
}
