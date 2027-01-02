#![no_main]

use libfuzzer_sys::fuzz_target;
use vulcan_app_package::{validate_app_package_bytes, PackageLimits};

// Raw `.vapp` bytes through the complete validation boundary. A lower blob
// ceiling keeps iterations fast; every other v1 limit stays at its maximum.
fuzz_target!(|data: &[u8]| {
    let limits = PackageLimits {
        blob_bytes: 1 << 20,
        ..PackageLimits::default()
    };
    if let Ok(package) = validate_app_package_bytes(data, &limits) {
        let paths: Vec<String> = package.manifest().files.keys().cloned().collect();
        for path in paths {
            package
                .read_payload(&path)
                .expect("a validated payload reads back");
        }
    }
});
