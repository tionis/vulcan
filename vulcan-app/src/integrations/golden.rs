//! Golden plans: connector reports pinned as JSON, so a refactor of a
//! connector's planner proves it changed nothing. Each golden lives in
//! `src/integrations/golden/<name>.json`; `VULCAN_BLESS=1 cargo test`
//! rewrites them after an intended change.

use serde::Serialize;
use std::path::PathBuf;

/// Compares `value`'s pretty JSON with the golden `name`, or writes it
/// when `VULCAN_BLESS` is set.
///
/// # Panics
///
/// When the JSON differs from the golden, or the golden is missing.
pub(crate) fn assert_golden(name: &str, value: &impl Serialize) {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("src/integrations/golden")
        .join(format!("{name}.json"));
    let actual = serde_json::to_string_pretty(value).expect("golden serializes") + "\n";
    if std::env::var_os("VULCAN_BLESS").is_some() {
        std::fs::write(&path, &actual).expect("write golden");
        return;
    }
    let expected = std::fs::read_to_string(&path)
        .unwrap_or_else(|_| panic!("no golden {}; run with VULCAN_BLESS=1", path.display()));
    assert!(
        expected == actual,
        "{name} differs from its golden {}; if the change is intended, rerun with VULCAN_BLESS=1\n--- expected\n{expected}\n--- actual\n{actual}",
        path.display()
    );
}
