//! Generator for the committed strict ZIP reader vectors in
//! `docs/specs/vulcan-app/v1/examples/zip-profile/`: valid archives with
//! their exact identities and hostile archives with their expected error
//! codes. These are reader vectors, not golden builder output (the
//! deterministic builder adds its own `PackageBlobId` vectors in Gate B).
//! The test compares the committed files with this generator; set
//! `VULCAN_REGENERATE_APP_FIXTURES=1` to rewrite them after a reviewed change.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde_json::{json, Value};

use super::*;
use crate::canonical_json::to_canonical_vec;
use crate::test_support::{
    deep_wide_key_schema, deflate, hex_schema, package_entries, package_with_input_schema, put_u16,
    put_u32, ref_chain_schema, uppercase_authority_chain, write_zip, Layout, TestEntry,
};

fn spec_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../docs/specs/vulcan-app/v1/examples")
}

fn minimal_manifest() -> Value {
    serde_json::from_slice(&std::fs::read(spec_dir().join("minimal/manifest.source.json")).unwrap())
        .unwrap()
}

fn minimal_html() -> Vec<u8> {
    std::fs::read(spec_dir().join("minimal/assets/index.html")).unwrap()
}

fn minimal_entries() -> Vec<TestEntry> {
    let mut manifest = minimal_manifest();
    package_entries(
        &mut manifest,
        vec![TestEntry::new("assets/index.html", &minimal_html())],
    )
}

/// The minimal package: Stored entries, mode 0644, 1980-01-01.
fn minimal_package() -> Vec<u8> {
    write_zip(&minimal_entries()).0
}

fn minimal_deflated_package() -> Vec<u8> {
    let mut entries = minimal_entries();
    entries[1] = entries[1].clone().deflated();
    write_zip(&entries).0
}

struct Case {
    name: &'static str,
    description: &'static str,
    code: AppPackageErrorCode,
    bytes: Vec<u8>,
}

fn valid_cases() -> Vec<(&'static str, &'static str, Vec<u8>)> {
    vec![
        (
            "minimal-stored",
            "the minimal package with every entry Stored",
            minimal_package(),
        ),
        (
            "minimal-deflate",
            "the minimal package with its payload deflated",
            minimal_deflated_package(),
        ),
    ]
}

fn patched(mutate: impl FnOnce(&mut Vec<u8>, &Layout)) -> Vec<u8> {
    let (mut bytes, layout) = write_zip(&minimal_entries());
    mutate(&mut bytes, &layout);
    bytes
}

fn entries(mutate: impl FnOnce(&mut Vec<TestEntry>)) -> Vec<u8> {
    let mut entries = minimal_entries();
    mutate(&mut entries);
    write_zip(&entries).0
}

fn with_extra_file(
    path: &str,
    data: &[u8],
    media: &str,
    deflated: bool,
) -> (Value, Vec<TestEntry>) {
    let mut manifest = minimal_manifest();
    manifest["files"][path] =
        json!({"size": 0, "digest": "", "media_type": media, "delivery": "whole"});
    let mut extra = TestEntry::new(path, data);
    if deflated {
        extra = extra.deflated();
    }
    let entries = package_entries(
        &mut manifest,
        vec![TestEntry::new("assets/index.html", &minimal_html()), extra],
    );
    (manifest, entries)
}

/// The signed-store package with one hex digit of its Ed25519 signature
/// flipped and the entry CRC-32 updated, so only the signature is wrong.
fn tampered_signature_package() -> Vec<u8> {
    const RECORD: &str = "META-INF/signatures/test-key.json";
    let manifest: Value = serde_json::from_slice(
        &std::fs::read(spec_dir().join("signed-store/manifest.source.json")).unwrap(),
    )
    .unwrap();
    let mut record: Value = serde_json::from_slice(
        &std::fs::read(spec_dir().join("signed-store").join(RECORD)).unwrap(),
    )
    .unwrap();
    let signature = record["signature"].as_str().unwrap().to_owned();
    let flipped = if signature.starts_with('0') { '1' } else { '0' };
    record["signature"] = json!(format!("{flipped}{}", &signature[1..]));
    let mut entries = vec![TestEntry::new(
        "manifest.json",
        &to_canonical_vec(&manifest).unwrap(),
    )];
    let mut paths: Vec<String> = manifest["files"]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    paths.push(RECORD.to_owned());
    paths.sort();
    for path in paths {
        let data = if path == RECORD {
            to_canonical_vec(&record).unwrap()
        } else {
            std::fs::read(spec_dir().join("signed-store").join(&path)).unwrap()
        };
        entries.push(TestEntry::new(&path, &data));
    }
    write_zip(&entries).0
}

#[allow(clippy::too_many_lines)] // One flat list of named cases.
fn hostile_cases() -> Vec<Case> {
    use AppPackageErrorCode::*;
    let valid = minimal_package();
    let zeros = vec![0_u8; 1 << 20];
    let case = |name, description, code, bytes| Case {
        name,
        description,
        code,
        bytes,
    };
    vec![
        case(
            "truncated",
            "last byte removed",
            ZipStructure,
            valid[..valid.len() - 1].to_vec(),
        ),
        case(
            "trailing-byte",
            "one byte after the end of central directory",
            ZipStructure,
            [valid.as_slice(), b"x"].concat(),
        ),
        case(
            "prepended-byte",
            "one byte before the first local header",
            ZipStructure,
            [b"x".as_slice(), &valid].concat(),
        ),
        case(
            "archive-comment",
            "end of central directory declares a comment",
            ZipProfile,
            patched(|b, l| put_u16(b, l.eocd + 20, 1)),
        ),
        case(
            "zip64-entry-count",
            "end of central directory entry count 0xffff",
            ZipProfile,
            patched(|b, l| put_u16(b, l.eocd + 10, 0xffff)),
        ),
        case(
            "multi-disk",
            "end of central directory names disk 1",
            ZipProfile,
            patched(|b, l| put_u16(b, l.eocd + 4, 1)),
        ),
        case(
            "overlapping-entries",
            "second entry's local offset points at the first",
            ZipStructure,
            patched(|b, l| put_u32(b, l.centrals[1] + 42, 0)),
        ),
        case(
            "central-signature",
            "corrupt central directory signature",
            ZipStructure,
            patched(|b, l| put_u32(b, l.centrals[0], 0)),
        ),
        case(
            "local-header-mismatch",
            "local CRC-32 differs from the central directory",
            ZipProfile,
            patched(|b, l| b[l.locals[1] + 14] ^= 1),
        ),
        case(
            "local-name-mismatch",
            "local file name differs from the central directory",
            ZipProfile,
            patched(|b, l| b[l.locals[1] + 30] = b'A'),
        ),
        case(
            "crc-mismatch",
            "Stored payload byte changed without updating CRC-32",
            ZipStructure,
            patched(|b, l| b[l.locals[1] + 30 + 17] ^= 1),
        ),
        case(
            "encrypted",
            "general-purpose flag bit 0",
            ZipProfile,
            entries(|e| e[1].flags = 0x0001),
        ),
        case(
            "data-descriptor",
            "general-purpose flag bit 3",
            ZipProfile,
            entries(|e| e[1].flags = 0x0008),
        ),
        case(
            "bzip2",
            "compression method 12",
            ZipProfile,
            entries(|e| e[1].method = 12),
        ),
        case(
            "extra-field",
            "an extended-timestamp extra field",
            ZipProfile,
            entries(|e| e[1].extra = vec![0x55, 0x54, 1, 0, 0]),
        ),
        case(
            "entry-comment",
            "a central directory entry comment",
            ZipProfile,
            entries(|e| e[1].comment = b"c".to_vec()),
        ),
        case(
            "symlink",
            "Unix mode 0120755 (a symbolic link)",
            ZipProfile,
            entries(|e| e[1].external = 0o120_755 << 16),
        ),
        case(
            "directory-entry",
            "a directory entry `assets/`",
            InvalidPath,
            entries(|e| e.insert(1, TestEntry::new("assets/", b""))),
        ),
        case(
            "dot-dot-path",
            "entry name `../index.html`",
            InvalidPath,
            entries(|e| e[1].name = b"../index.html".to_vec()),
        ),
        case(
            "backslash-path",
            "entry name `assets\\index.html`",
            InvalidPath,
            entries(|e| e[1].name = b"assets\\index.html".to_vec()),
        ),
        case(
            "absolute-path",
            "entry name `/assets/index.html`",
            InvalidPath,
            entries(|e| e[1].name = b"/assets/index.html".to_vec()),
        ),
        case(
            "non-ascii-path",
            "UTF-8 entry name with the UTF-8 flag",
            InvalidPath,
            entries(|e| {
                e[1].name = "assets/índex.html".as_bytes().to_vec();
                e[1].flags = 0x0800;
            }),
        ),
        case(
            "duplicate-name",
            "the payload entry appears twice",
            PathCollision,
            entries(|e| e.push(e[1].clone())),
        ),
        case(
            "case-fold-collision",
            "`assets/index.html` and `assets/Index.html`",
            PathCollision,
            entries(|e| e.insert(1, TestEntry::new("assets/Index.html", b"x"))),
        ),
        case(
            "unsorted-entries",
            "payloads out of ASCII order",
            PathCollision,
            entries(|e| e.insert(1, TestEntry::new("zz.txt", b"x"))),
        ),
        case(
            "manifest-not-first",
            "payload before manifest.json",
            ZipProfile,
            entries(|e| e.swap(0, 1)),
        ),
        case(
            "manifest-not-canonical",
            "pretty-printed manifest.json",
            ManifestNotCanonical,
            entries(|e| e[0].data = serde_json::to_vec_pretty(&minimal_manifest()).unwrap()),
        ),
        case(
            "manifest-duplicate-key",
            "manifest.json repeats `format_version`",
            ManifestDuplicateKey,
            entries(|e| {
                let canonical = String::from_utf8(e[0].data.clone()).unwrap();
                e[0].data = canonical
                    .replacen('{', "{\"format_version\":1,", 1)
                    .into_bytes();
            }),
        ),
        case(
            "unlisted-entry",
            "archive entry missing from files",
            InventoryMismatch,
            entries(|e| e.push(TestEntry::new("assets/zz.js", b"x"))),
        ),
        case(
            "missing-payload",
            "files entry missing from the archive",
            InventoryMismatch,
            entries(|e| {
                e.remove(1);
            }),
        ),
        case(
            "payload-digest",
            "payload bytes differ from the manifest digest",
            PayloadIntegrity,
            entries(|e| {
                let last = e[1].data.len() - 2;
                e[1].data[last] ^= 0x20;
            }),
        ),
        case(
            "declared-ratio-bomb",
            "1 MiB of zeros deflated past 100:1",
            LimitExceeded,
            {
                let (_, entries) =
                    with_extra_file("assets/zeros.bin", &zeros, "application/octet-stream", true);
                write_zip(&entries).0
            },
        ),
        case(
            "lying-size-bomb",
            "headers and manifest declare 1000 bytes; the stream inflates to 1 MiB",
            LimitExceeded,
            {
                let (mut manifest, mut entries) =
                    with_extra_file("assets/zeros.bin", &zeros, "application/octet-stream", true);
                entries[2].declared_size = Some(1000);
                manifest["files"]["assets/zeros.bin"]["size"] = json!(1000);
                entries[0] = TestEntry::new("manifest.json", &to_canonical_vec(&manifest).unwrap());
                write_zip(&entries).0
            },
        ),
        case(
            "deflate-trailing-bytes",
            "bytes after the final Deflate block inside the entry",
            ZipStructure,
            entries(|e| {
                e[1] = e[1].clone().deflated();
                e[1].raw = Some([deflate(&e[1].data), b"junk".to_vec()].concat());
            }),
        ),
        case(
            "deflate-truncated",
            "Deflate stream cut short",
            ZipStructure,
            entries(|e| {
                e[1] = e[1].clone().deflated();
                let stream = deflate(&e[1].data);
                e[1].raw = Some(stream[..stream.len() - 2].to_vec());
            }),
        ),
        case(
            "byte-range-deflated",
            "byte-range delivery on a Deflate entry",
            ZipProfile,
            {
                let mut manifest = minimal_manifest();
                manifest["files"]["assets/index.html"]["delivery"] = json!("byte_range");
                write_zip(&package_entries(
                    &mut manifest,
                    vec![TestEntry::new("assets/index.html", &minimal_html()).deflated()],
                ))
                .0
            },
        ),
        case(
            "nested-signature-path",
            "signature record below a subdirectory",
            InventoryMismatch,
            entries(|e| e.insert(1, TestEntry::new("META-INF/signatures/a/b.json", b"{}"))),
        ),
        case(
            "signature-wrong-content",
            "signature record signs a different AppContentId",
            SignatureInvalid,
            {
                let mut record: Value = serde_json::from_slice(
                    &std::fs::read(
                        spec_dir().join("signed-store/META-INF/signatures/test-key.json"),
                    )
                    .unwrap(),
                )
                .unwrap();
                record["app_content_id"] = json!(AppContentId::compute(b"other").to_string());
                entries(|e| {
                    e.insert(
                        1,
                        TestEntry::new(
                            "META-INF/signatures/test-key.json",
                            &to_canonical_vec(&record).unwrap(),
                        ),
                    );
                })
            },
        ),
        case(
            "signature-bad-ed25519",
            "a record for the right AppContentId whose Ed25519 signature does not verify",
            SignatureInvalid,
            tampered_signature_package(),
        ),
        case(
            "directory-attribute-dos",
            "a well-formed file name with the DOS directory attribute",
            ZipProfile,
            entries(|e| {
                e[1].made_by = 0x0014;
                e[1].external = 0x10;
            }),
        ),
        case(
            "directory-attribute-unix",
            "a well-formed file name with Unix mode S_IFDIR",
            ZipProfile,
            entries(|e| e[1].external = 0o040_755 << 16),
        ),
        case(
            "setuid-mode",
            "Unix mode 0104644",
            ZipProfile,
            entries(|e| e[1].external = 0o104_644 << 16),
        ),
        case(
            "world-writable-mode",
            "Unix mode 0100666",
            ZipProfile,
            entries(|e| e[1].external = 0o100_666 << 16),
        ),
        case(
            "truncated-entry-data",
            "ten bytes cut from the last entry's data, end of central directory intact",
            ZipStructure,
            {
                let (bytes, layout) = write_zip(&minimal_entries());
                let central = layout.centrals[0];
                let mut cut = [&bytes[..central - 10], &bytes[central..]].concat();
                put_u32(
                    &mut cut,
                    layout.eocd - 10 + 16,
                    u32::try_from(central - 10).unwrap(),
                );
                cut
            },
        ),
        case(
            "file-directory-collision",
            "`assets` is both a file and the directory of `assets/index.html`",
            PathCollision,
            entries(|e| e.insert(1, TestEntry::new("assets", b"x"))),
        ),
        case(
            "device-name",
            "entry name `assets/aux.js`",
            InvalidPath,
            entries(|e| e[1].name = b"assets/aux.js".to_vec()),
        ),
        case(
            "trailing-dot",
            "entry name `assets./index.html`",
            InvalidPath,
            entries(|e| e[1].name = b"assets./index.html".to_vec()),
        ),
        case(
            "schema-too-large",
            "a referenced 300 KiB JSON Schema payload of random hex, beyond the 256 KiB schema limit",
            LimitExceeded,
            {
                let mut manifest = minimal_manifest();
                let schema = hex_schema(300 * 1024);
                manifest["files"]["schemas/settings.json"] = json!({"size": 0, "digest": "", "media_type": "application/schema+json", "delivery": "whole"});
                manifest["settings"] = json!({"version": 1, "schema": "schemas/settings.json", "scopes": {"theme": "shared"}});
                write_zip(&package_entries(
                    &mut manifest,
                    vec![
                        TestEntry::new("assets/index.html", &minimal_html()),
                        TestEntry::new("schemas/settings.json", &schema).deflated(),
                    ],
                ))
                .0
            },
        ),
        case(
            "ref-chain",
            "an input schema whose `$ref` chain is 2,000 links long",
            LimitExceeded,
            write_zip(&package_with_input_schema(minimal_manifest(), &minimal_html(), &ref_chain_schema(2000), &[])).0,
        ),
        case(
            "ref-uppercase-authority",
            "a chain of schema files linked by uppercase absolute `$ref` URIs, outside the relative reference syntax",
            PayloadSchema,
            {
                let (input, extra) = uppercase_authority_chain(50);
                write_zip(&package_with_input_schema(minimal_manifest(), &minimal_html(), &input, &extra)).0
            },
        ),
        case(
            "schema-deep-wide-keys",
            "an input schema of 120 nested objects with 1,800-byte keys around a 15,000-element array",
            LimitExceeded,
            write_zip(&package_with_input_schema(minimal_manifest(), &minimal_html(), &deep_wide_key_schema(), &[])).0,
        ),
        case(
            "schema-duplicate-anchor",
            "an input schema declaring the `$anchor` name `x` twice",
            PayloadSchema,
            write_zip(&package_with_input_schema(
                minimal_manifest(),
                &minimal_html(),
                br##"{"$defs":{"a":{"$anchor":"x"},"b":{"$anchor":"x"}},"$ref":"#x"}"##,
                &[],
            ))
            .0,
        ),
        case(
            "signature-missing",
            "required signer without a record",
            SignatureMissing,
            {
                let mut manifest = minimal_manifest();
                manifest["signature_policy"] = json!({"required_signers": [{
                    "publisher": "dev.vulcan.test", "key_id": "test-key",
                    "public_key": "03a107bff3ce10be1d70dd18e74bc09967e4d6309ba50d5f1ddc8664125531b8"
                }]});
                write_zip(&package_entries(
                    &mut manifest,
                    vec![TestEntry::new("assets/index.html", &minimal_html())],
                ))
                .0
            },
        ),
    ]
}

/// The `cases.json` entry for one archive, computed from its bytes.
fn index_entry(description: &str, bytes: &[u8]) -> Value {
    match validate_app_package_bytes(bytes, &PackageLimits::default()) {
        Ok(package) => json!({
            "description": description,
            "expect": "valid",
            "app_content_id": package.content_id().to_string(),
            "package_blob_id": package.blob_id().to_string(),
        }),
        Err(error) => json!({"description": description, "expect": error.code}),
    }
}

#[test]
fn committed_zip_profile_vectors_match_the_generator() {
    let dir = spec_dir().join("zip-profile");
    let mut generated: Vec<(&str, &str, Vec<u8>)> = valid_cases();
    for case in hostile_cases() {
        let error = validate_app_package_bytes(&case.bytes, &PackageLimits::default())
            .err()
            .unwrap_or_else(|| panic!("{} should be rejected", case.name));
        assert_eq!(error.code, case.code, "{}: {error}", case.name);
        generated.push((case.name, case.description, case.bytes));
    }
    if std::env::var_os("VULCAN_REGENERATE_APP_FIXTURES").is_some() {
        std::fs::create_dir_all(&dir).unwrap();
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path
                .extension()
                .is_some_and(|extension| extension == "vapp")
            {
                std::fs::remove_file(path).unwrap();
            }
        }
        let mut index = BTreeMap::new();
        for (name, description, bytes) in &generated {
            std::fs::write(dir.join(format!("{name}.vapp")), bytes).unwrap();
            index.insert(*name, index_entry(description, bytes));
        }
        let index_bytes = [serde_json::to_vec_pretty(&index).unwrap(), b"\n".to_vec()].concat();
        std::fs::write(dir.join("cases.json"), index_bytes).unwrap();
    }

    // The committed archives are the vectors: each must validate to exactly
    // its recorded result. (Deflate output may differ between compressor
    // versions, so regenerated bytes are not compared.)
    let committed: BTreeMap<String, Value> =
        serde_json::from_slice(&std::fs::read(dir.join("cases.json")).unwrap()).unwrap();
    let mut names: Vec<&str> = generated.iter().map(|(name, _, _)| *name).collect();
    names.sort_unstable();
    assert!(
        committed.keys().map(String::as_str).eq(names),
        "cases.json is stale"
    );
    let vapp_files = std::fs::read_dir(&dir)
        .unwrap()
        .filter(|entry| {
            entry
                .as_ref()
                .unwrap()
                .path()
                .extension()
                .is_some_and(|e| e == "vapp")
        })
        .count();
    assert_eq!(vapp_files, committed.len(), "stale zip-profile archives");
    for (name, expected) in &committed {
        let bytes = std::fs::read(dir.join(format!("{name}.vapp"))).unwrap();
        let description = expected["description"].as_str().unwrap();
        assert_eq!(&index_entry(description, &bytes), expected, "{name}");
    }

    // The valid vectors carry the minimal fixture's normative content identity.
    let vector: Value = serde_json::from_slice(
        &std::fs::read(spec_dir().join("minimal/identity-test-vector.json")).unwrap(),
    )
    .unwrap();
    for name in ["minimal-stored", "minimal-deflate"] {
        assert_eq!(
            committed[name]["app_content_id"], vector["app_content_id"],
            "{name}"
        );
    }
}
