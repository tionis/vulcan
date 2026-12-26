//! Runs the vulcan.el headless smoke test against the built binary.
//!
//! Needs Emacs 29 or newer on `PATH` (Eglot is built in). Skipped without
//! it, unless `VULCAN_REQUIRE_EMACS` is set, which turns a missing Emacs
//! into a failure.

use std::path::Path;
use std::process::Command;
use vulcan_test_support::user_dir_env;

fn emacs_available() -> bool {
    let Ok(output) = Command::new("emacs")
        .envs(user_dir_env())
        .args(["--batch", "-Q", "--eval"])
        .arg("(kill-emacs (if (version<= \"29.1\" emacs-version) 0 1))")
        .output()
    else {
        return false;
    };
    output.status.success()
}

#[test]
fn vulcan_el_smoke_test_passes() {
    if !emacs_available() {
        assert!(
            std::env::var_os("VULCAN_REQUIRE_EMACS").is_none(),
            "VULCAN_REQUIRE_EMACS is set but Emacs 29 or newer is missing"
        );
        eprintln!("skipping: needs Emacs 29 or newer on PATH");
        return;
    }
    let script = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("workspace root")
        .join("integrations/vulcan.el/test/smoke.el");
    let state = tempfile::tempdir().expect("state dir");
    let log = state.path().join("test.log");
    let output = Command::new("emacs")
        .envs(user_dir_env())
        .args(["--batch", "-Q", "-l"])
        .arg(&script)
        .env("VULCAN_BIN", env!("CARGO_BIN_EXE_vulcan"))
        .env("VULCAN_SMOKE_LOG", &log)
        .env("HOME", state.path())
        .stdin(std::process::Stdio::null())
        .output()
        .expect("emacs should run");
    let report = std::fs::read_to_string(&log).unwrap_or_default();
    assert!(
        output.status.success() && report.contains("all checks passed"),
        "vulcan.el smoke test failed:\n{report}{}",
        String::from_utf8_lossy(&output.stderr)
    );
}
