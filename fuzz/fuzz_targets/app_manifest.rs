#![no_main]

use libfuzzer_sys::fuzz_target;
use vulcan_app_package::canonical_json::to_canonical_vec;
use vulcan_app_package::validate_manifest_bytes;

// `manifest.json` bytes through strict canonical parsing, schema, and
// semantic validation. An accepted manifest must round-trip through the
// typed model to its exact canonical bytes.
fuzz_target!(|data: &[u8]| {
    if let Ok(manifest) = validate_manifest_bytes(data) {
        let value = serde_json::to_value(manifest.manifest()).expect("manifest serializes");
        assert_eq!(
            to_canonical_vec(&value).expect("canonical form"),
            manifest.bytes()
        );
    }
});
