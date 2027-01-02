//! Test-only strict ZIP writer with knobs for producing hostile archives.

use std::fmt::Write as _;
use std::io::Write;

use serde_json::Value;

use super::canonical_json::to_canonical_vec;
use super::identity::PayloadDigest;

#[derive(Clone)]
pub(crate) struct TestEntry {
    pub name: Vec<u8>,
    pub data: Vec<u8>,
    pub method: u16,
    pub flags: u16,
    pub made_by: u16,
    pub version_needed: u16,
    pub external: u32,
    pub extra: Vec<u8>,
    pub comment: Vec<u8>,
    /// Replaces the compressed bytes (after compression) when set.
    pub raw: Option<Vec<u8>>,
    /// Overrides the declared uncompressed size in both headers.
    pub declared_size: Option<u32>,
}

impl TestEntry {
    pub fn new(name: &str, data: &[u8]) -> Self {
        Self {
            name: name.as_bytes().to_vec(),
            data: data.to_vec(),
            method: 0,
            flags: 0,
            made_by: 0x0314,
            version_needed: 20,
            external: 0o100_644 << 16,
            extra: Vec::new(),
            comment: Vec::new(),
            raw: None,
            declared_size: None,
        }
    }

    pub fn deflated(mut self) -> Self {
        self.method = 8;
        self
    }
}

/// Byte offsets of each header, for post-hoc patching.
pub(crate) struct Layout {
    pub locals: Vec<usize>,
    pub centrals: Vec<usize>,
    pub eocd: usize,
}

pub(crate) fn deflate(data: &[u8]) -> Vec<u8> {
    let mut encoder = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::best());
    encoder.write_all(data).unwrap();
    encoder.finish().unwrap()
}

#[allow(clippy::cast_possible_truncation)] // Test archives stay far below 4 GiB.
pub(crate) fn write_zip(entries: &[TestEntry]) -> (Vec<u8>, Layout) {
    let mut out = Vec::new();
    let mut central = Vec::new();
    let mut layout = Layout {
        locals: Vec::new(),
        centrals: Vec::new(),
        eocd: 0,
    };
    let mut central_offsets = Vec::new();
    for entry in entries {
        let compressed = entry.raw.clone().unwrap_or_else(|| match entry.method {
            8 => deflate(&entry.data),
            _ => entry.data.clone(),
        });
        let crc = crc32fast::hash(&entry.data);
        let size = entry.declared_size.unwrap_or(entry.data.len() as u32);
        let mut shared = Vec::new();
        shared.extend(entry.version_needed.to_le_bytes());
        shared.extend(entry.flags.to_le_bytes());
        shared.extend(entry.method.to_le_bytes());
        shared.extend(0_u16.to_le_bytes()); // time 00:00:00
        shared.extend(0x21_u16.to_le_bytes()); // date 1980-01-01
        shared.extend(crc.to_le_bytes());
        shared.extend((compressed.len() as u32).to_le_bytes());
        shared.extend(size.to_le_bytes());
        shared.extend((entry.name.len() as u16).to_le_bytes());
        shared.extend((entry.extra.len() as u16).to_le_bytes());

        let offset = out.len();
        layout.locals.push(offset);
        out.extend(0x0403_4b50_u32.to_le_bytes());
        out.extend(&shared);
        out.extend(&entry.name);
        out.extend(&entry.extra);
        out.extend(&compressed);

        central_offsets.push(central.len());
        central.extend(0x0201_4b50_u32.to_le_bytes());
        central.extend(entry.made_by.to_le_bytes());
        central.extend(&shared);
        central.extend((entry.comment.len() as u16).to_le_bytes());
        central.extend(0_u16.to_le_bytes()); // disk start
        central.extend(0_u16.to_le_bytes()); // internal attributes
        central.extend(entry.external.to_le_bytes());
        central.extend((offset as u32).to_le_bytes());
        central.extend(&entry.name);
        central.extend(&entry.extra);
        central.extend(&entry.comment);
    }
    let central_offset = out.len();
    layout.centrals = central_offsets
        .iter()
        .map(|offset| central_offset + offset)
        .collect();
    out.extend(&central);
    layout.eocd = out.len();
    out.extend(0x0605_4b50_u32.to_le_bytes());
    out.extend(0_u16.to_le_bytes());
    out.extend(0_u16.to_le_bytes());
    out.extend((entries.len() as u16).to_le_bytes());
    out.extend((entries.len() as u16).to_le_bytes());
    out.extend((central.len() as u32).to_le_bytes());
    out.extend((central_offset as u32).to_le_bytes());
    out.extend(0_u16.to_le_bytes());
    (out, layout)
}

/// Fill `files[path].size`/`digest` for each payload, canonicalize the
/// manifest, and order entries: manifest first, then ASCII path order.
pub(crate) fn package_entries(manifest: &mut Value, payloads: Vec<TestEntry>) -> Vec<TestEntry> {
    for payload in &payloads {
        let name = String::from_utf8(payload.name.clone()).unwrap();
        if let Some(file) = manifest["files"].get_mut(&name) {
            file["size"] = payload.data.len().into();
            file["digest"] = PayloadDigest::compute(&payload.data).to_string().into();
        }
    }
    let mut entries = vec![TestEntry::new(
        "manifest.json",
        &to_canonical_vec(manifest).unwrap(),
    )];
    let mut payloads = payloads;
    payloads.sort_by(|left, right| left.name.cmp(&right.name));
    entries.extend(payloads);
    entries
}

pub(crate) fn put_u16(bytes: &mut [u8], offset: usize, value: u16) {
    bytes[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
}

pub(crate) fn put_u32(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

/// A JSON Schema of exactly `size` bytes whose padding is pseudo-random hex,
/// which Deflate cannot shrink past the 100:1 ratio limit.
pub(crate) fn hex_schema(size: usize) -> Vec<u8> {
    let prefix = b"{\"description\":\"";
    let suffix = b"\"}";
    let hex_len = size - prefix.len() - suffix.len();
    let mut random = vec![0_u8; hex_len.div_ceil(2)];
    blake3::Hasher::new()
        .update(b"vulcan-app schema padding")
        .finalize_xof()
        .fill(&mut random);
    let hex: String = random.iter().fold(String::new(), |mut hex, byte| {
        let _ = write!(hex, "{byte:02x}");
        hex
    });
    [prefix.as_slice(), &hex.as_bytes()[..hex_len], suffix].concat()
}

/// A JSON Schema whose root `$ref` starts a chain of `links` `$defs` hops.
pub(crate) fn ref_chain_schema(links: usize) -> Vec<u8> {
    let mut defs = serde_json::Map::new();
    for index in 0..links {
        defs.insert(
            format!("d{index}"),
            serde_json::json!({"$ref": format!("#/$defs/d{}", index + 1)}),
        );
    }
    defs.insert(format!("d{links}"), serde_json::json!({"type": "object"}));
    serde_json::to_vec(&serde_json::json!({"$defs": defs, "$ref": "#/$defs/d0"})).unwrap()
}

/// The minimal package plus a `QuickJS` function whose input schema is
/// `input`, and further schema payloads. Schemas are Stored, so the
/// decompression ratio never decides a vector.
pub(crate) fn package_with_input_schema(
    mut manifest: Value,
    html: &[u8],
    input: &[u8],
    extra_schemas: &[(String, Vec<u8>)],
) -> Vec<TestEntry> {
    let file = |media: &str| serde_json::json!({"size": 0, "digest": "", "media_type": media, "delivery": "whole"});
    manifest["files"]["backend/main.js"] = file("text/javascript");
    manifest["files"]["schemas/input.json"] = file("application/schema+json");
    manifest["files"]["schemas/output.json"] = file("application/schema+json");
    manifest["entrypoints"]["functions"]["run"] = serde_json::json!({
        "runtime": "quickjs", "path": "backend/main.js", "export": "run",
        "input_schema": "schemas/input.json", "output_schema": "schemas/output.json",
        "capability_requests": [], "timeout_ms": 1000
    });
    let mut payloads = vec![
        TestEntry::new("assets/index.html", html),
        TestEntry::new("backend/main.js", b"export function run() {}"),
        TestEntry::new("schemas/input.json", input),
        TestEntry::new("schemas/output.json", b"{}"),
    ];
    for (path, bytes) in extra_schemas {
        manifest["files"][path] = file("application/schema+json");
        payloads.push(TestEntry::new(path, bytes));
    }
    package_entries(&mut manifest, payloads)
}

/// An input schema starting a chain of `documents` one-line schema files
/// referenced by uppercase absolute URIs, which compilers normalize.
pub(crate) fn uppercase_authority_chain(documents: usize) -> (Vec<u8>, Vec<(String, Vec<u8>)>) {
    let link = |index: usize| {
        format!("{{\"$ref\":\"HTTPS://PACKAGE.VULCAN-APP.INVALID/schemas/c{index}.json\"}}")
            .into_bytes()
    };
    let extra = (0..documents)
        .map(|index| {
            let bytes = if index + 1 == documents {
                b"{}".to_vec()
            } else {
                link(index + 1)
            };
            (format!("schemas/c{index}.json"), bytes)
        })
        .collect();
    (link(0), extra)
}

/// 120 nested objects with 1,800-byte pseudo-random keys around a
/// 15,000-element array: deep, wide, and large-keyed in under 256 KiB.
pub(crate) fn deep_wide_key_schema() -> Vec<u8> {
    let mut random = vec![0_u8; 120 * 900];
    blake3::Hasher::new()
        .update(b"vulcan-app schema keys")
        .finalize_xof()
        .fill(&mut random);
    let mut value = serde_json::json!(vec![0; 15_000]);
    for chunk in random.chunks(900) {
        let key = chunk.iter().fold(String::new(), |mut key, byte| {
            let _ = write!(key, "{byte:02x}");
            key
        });
        let mut object = serde_json::Map::new();
        object.insert(key, value);
        value = Value::Object(object);
    }
    serde_json::to_vec(&value).unwrap()
}
