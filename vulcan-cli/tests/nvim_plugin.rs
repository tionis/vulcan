//! Runs the vulcan.nvim headless smoke test against the built binary.
//!
//! Skipped when `nvim` 0.10 or newer is not on `PATH`, unless
//! `VULCAN_REQUIRE_NVIM` is set, which turns a missing Neovim into a failure.

use std::path::Path;
use std::process::Command;
use vulcan_test_support::user_dir_env;

fn neovim_available() -> bool {
    let Ok(output) = Command::new("nvim")
        .envs(user_dir_env())
        .args([
            "--headless",
            "-u",
            "NONE",
            "--clean",
            "+lua io.write(vim.fn.has('nvim-0.10'))",
            "+qa!",
        ])
        .output()
    else {
        return false;
    };
    String::from_utf8_lossy(&output.stdout).trim() == "1"
        || String::from_utf8_lossy(&output.stderr).trim() == "1"
}

/// Runs one headless script from `integrations/vulcan.nvim/test/` with the
/// built binary and `extra` arguments; `None` when Neovim is unavailable.
fn run_script(name: &str, extra: &[&str]) -> Option<String> {
    if !neovim_available() {
        assert!(
            std::env::var_os("VULCAN_REQUIRE_NVIM").is_none(),
            "VULCAN_REQUIRE_NVIM is set but nvim 0.10+ is not available"
        );
        eprintln!("skipping: nvim 0.10+ is not on PATH");
        return None;
    }
    let script = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("workspace root")
        .join("integrations/vulcan.nvim/test")
        .join(name);
    // Keep the user's Neovim state and logs out of the test.
    let state = tempfile::tempdir().expect("state dir");
    let output = Command::new("nvim")
        .envs(user_dir_env())
        .args(["--headless", "-u", "NONE", "-l"])
        .arg(&script)
        .arg(env!("CARGO_BIN_EXE_vulcan"))
        .args(extra)
        .env("XDG_STATE_HOME", state.path())
        .output()
        .expect("nvim should run");
    let report = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        output.status.success() && report.contains("all checks passed"),
        "vulcan.nvim {name} failed:\n{report}"
    );
    Some(report)
}

#[test]
fn vulcan_nvim_smoke_test_passes() {
    run_script("smoke.lua", &[]);
}

#[test]
fn vulcan_nvim_holds_live_sessions_on_bound_notes() {
    let server = hedgesync_testserver::TestServer::start();
    server.add_note("plan", "remote\n");
    if run_script("live.lua", &[server.url()]).is_none() {
        return;
    }
    assert_eq!(
        server.text("plan").as_deref(),
        Some("remote\ntyped\n"),
        "the line typed in Neovim reached HedgeDoc"
    );
}
