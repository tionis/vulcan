//! Worldbuilding tools for MCP: `wb_check`, the rule layer over the
//! collection, paged and permission-filtered.

use serde_json::Value;
use vulcan_core::worldbuilding::check::WbSeverity;
use vulcan_core::{PermissionGuard, ProfilePermissionGuard, VaultPaths};

use crate::mcp_paging::{check_limit, decode_cursor, page_bounds, page_json};
use crate::mcp_protocol::{McpMethodError, McpWbCheckArgs};
use crate::worldbuilding::{build_wb_check_report, wb_read_scope};

const DEFAULT_LIMIT: usize = 100;
const MAX_LIMIT: usize = 500;

/// Run `wb check` for one MCP authority. Only readable notes are checked;
/// `errors` and `warnings` count every diagnostic, `diagnostics` holds one
/// page of those that match `severity` and `code`.
pub fn wb_check(
    paths: &VaultPaths,
    guard: &ProfilePermissionGuard,
    args: &McpWbCheckArgs,
) -> Result<Value, McpMethodError> {
    let severity = match args.severity.as_deref() {
        None => None,
        Some("error") => Some(WbSeverity::Error),
        Some("warning") => Some(WbSeverity::Warning),
        Some(other) => {
            return Err(McpMethodError::invalid_argument(
                format!("unsupported `wb_check.severity`: {other}; use `error` or `warning`"),
                Some("severity".to_string()),
            ))
        }
    };
    let limit = check_limit("wb_check", args.limit.unwrap_or(DEFAULT_LIMIT), MAX_LIMIT)?;
    let start = decode_cursor("wb_check", args.cursor.as_deref())?;
    if let Some(path) = &args.path {
        guard.check_read_path(path).map_err(|error| {
            McpMethodError::invalid_argument(error.to_string(), Some("path".to_string()))
        })?;
    }
    let scope =
        wb_read_scope(paths, guard).map_err(|error| McpMethodError::tool(error.to_string()))?;
    let mut report = build_wb_check_report(paths, args.path.as_deref(), Some(&scope.filter))
        .map_err(|error| McpMethodError::tool(error.to_string()))?;
    let matching: Vec<_> = report
        .diagnostics
        .drain(..)
        .filter(|diagnostic| severity.is_none_or(|severity| diagnostic.severity == severity))
        .filter(|diagnostic| {
            args.code.as_deref().is_none_or(|code| {
                diagnostic.code == code || diagnostic.code.starts_with(&format!("{code}."))
            })
        })
        .collect();
    let total = matching.len();
    let (start, end) = page_bounds(start, limit, total);
    report.diagnostics = matching[start..end].to_vec();
    let mut value =
        serde_json::to_value(&report).map_err(|error| McpMethodError::tool(error.to_string()))?;
    value["page"] = page_json(limit, start, end, Some(total), end < total);
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;
    use std::path::Path;
    use vulcan_core::resolve_permission_profile;

    fn copy_tree(from: &Path, to: &Path) {
        fs::create_dir_all(to).unwrap();
        for entry in fs::read_dir(from).unwrap() {
            let entry = entry.unwrap();
            let target = to.join(entry.file_name());
            if entry.file_type().unwrap().is_dir() {
                copy_tree(&entry.path(), &target);
            } else {
                fs::copy(entry.path(), target).unwrap();
            }
        }
    }

    /// The pack and the Chronicles pilot, plus one note with two errors.
    fn vault() -> tempfile::TempDir {
        let fixture = Path::new(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../vulcan-core/tests/fixtures/wb_pack"
        ));
        let dir = tempfile::tempdir().unwrap();
        for folder in ["_types", "_schema", "_worldbuilding"] {
            copy_tree(&fixture.join(folder), &dir.path().join(folder));
        }
        copy_tree(&fixture.join("notes/pilot"), &dir.path().join("pilot"));
        fs::write(
            dir.path().join("mdbase.yaml"),
            "spec_version: \"0.3.0\"\nsettings:\n  types_folder: _types\n  explicit_type_keys: [type]\n  validation: error\n",
        )
        .unwrap();
        fs::write(
            dir.path().join("pilot/Neu.md"),
            "---\ntype: npc\nschema: 1\ncanon: table\nuniverse: Chronicles\ntags:\n  - audience/players\nplot_hooks:\n  - x\nspan:\n  from: {kind: exact, t: 500}\n  to: {kind: exact, t: 400}\n---\n",
        )
        .unwrap();
        dir
    }

    fn args(value: Value) -> McpWbCheckArgs {
        serde_json::from_value(value).unwrap()
    }

    const GM_SL: &str = "---\ntype: npc-sl\nschema: 1\ncanon: personal\ntags:\n  - audience/gm\nabout: \"[[Baalthasar]]\"\nstates:\n  - status: dead\n    from: {kind: exact, t: 900}\n    key: s1\n---\n";

    /// [`vault`] plus a GM-only SL note and two profiles that cannot read
    /// it: `table` by its tag, `pathless` by its path.
    fn gm_vault() -> tempfile::TempDir {
        let vault = vault();
        fs::write(vault.path().join("pilot/Baalthasar (SL).md"), GM_SL).unwrap();
        fs::create_dir_all(vault.path().join(".vulcan")).unwrap();
        fs::write(
            vault.path().join(".vulcan/config.toml"),
            "[permissions.profiles.table]\nread = { allow = [\"folder:**\"], deny = [\"tag:audience/gm\"] }\n\n[permissions.profiles.pathless]\nread = { allow = [\"folder:**\"], deny = [\"note:pilot/Baalthasar (SL).md\"] }\n",
        )
        .unwrap();
        vault
    }

    fn guard(paths: &VaultPaths, profile: &str) -> ProfilePermissionGuard {
        ProfilePermissionGuard::new(
            paths,
            resolve_permission_profile(paths, Some(profile)).unwrap(),
        )
    }

    #[test]
    fn the_read_scope_applies_tag_rules_and_notices_hidden_gm_notes() {
        let vault = gm_vault();
        let paths = VaultPaths::new(vault.path());
        let sl = "pilot/Baalthasar (SL).md";
        let readonly = wb_read_scope(&paths, &guard(&paths, "readonly")).unwrap();
        assert!(!readonly.hides_gm_notes);
        assert!(readonly.filter.is_allowed(sl));
        for profile in ["table", "pathless"] {
            let scope = wb_read_scope(&paths, &guard(&paths, profile)).unwrap();
            assert!(scope.hides_gm_notes, "{profile}");
            assert!(!scope.filter.is_allowed(sl), "{profile}");
            assert!(scope.filter.is_allowed("pilot/Baalthasar.md"), "{profile}");
            assert!(scope.filter.is_allowed("_types/npc.md"), "{profile}");
            // The controls still load under a tag rule.
            let report = wb_check(&paths, &guard(&paths, profile), &args(json!({}))).unwrap();
            assert_eq!(report["valid"], false, "{report}");
        }
    }

    #[test]
    fn wb_check_pages_and_filters_diagnostics() {
        let vault = vault();
        let paths = VaultPaths::new(vault.path());
        let guard = ProfilePermissionGuard::new(
            &paths,
            resolve_permission_profile(&paths, Some("readonly")).unwrap(),
        );
        let all = wb_check(&paths, &guard, &args(json!({}))).unwrap();
        assert_eq!(all["valid"], false, "{all}");
        assert_eq!(all["errors"], 2, "{all}");
        assert_eq!(all["page"]["total"], 2);

        let first = wb_check(&paths, &guard, &args(json!({"limit": 1}))).unwrap();
        assert_eq!(first["diagnostics"].as_array().unwrap().len(), 1);
        assert_eq!(first["page"]["has_more"], true);
        let cursor = first["page"]["next_cursor"].as_str().unwrap();
        let second =
            wb_check(&paths, &guard, &args(json!({"limit": 1, "cursor": cursor}))).unwrap();
        assert_eq!(second["page"]["has_more"], false);
        assert_ne!(first["diagnostics"][0], second["diagnostics"][0]);

        let time = wb_check(&paths, &guard, &args(json!({"code": "time"}))).unwrap();
        assert_eq!(time["diagnostics"][0]["code"], "time.fromAfterTo", "{time}");
        assert_eq!(time["page"]["total"], 1);
        // Totals still count everything.
        assert_eq!(time["errors"], 2);
        let warnings = wb_check(&paths, &guard, &args(json!({"severity": "warning"}))).unwrap();
        assert_eq!(warnings["page"]["total"], 0);

        let one = wb_check(&paths, &guard, &args(json!({"path": "pilot/Neu.md"}))).unwrap();
        assert_eq!(one["notes"], 1);
    }

    #[test]
    fn wb_check_rejects_bad_arguments_and_unreadable_paths() {
        let vault = vault();
        fs::create_dir_all(vault.path().join(".vulcan")).unwrap();
        fs::write(
            vault.path().join(".vulcan/config.toml"),
            "[permissions.profiles.blind]\nread = { allow = [\"folder:**\"], deny = [\"note:pilot/Neu.md\"] }\n",
        )
        .unwrap();
        let paths = VaultPaths::new(vault.path());
        let readonly = ProfilePermissionGuard::new(
            &paths,
            resolve_permission_profile(&paths, Some("readonly")).unwrap(),
        );
        for bad in [
            json!({"severity": "fatal"}),
            json!({"limit": 0}),
            json!({"cursor": "nope"}),
        ] {
            assert!(
                matches!(
                    wb_check(&paths, &readonly, &args(bad.clone())),
                    Err(McpMethodError::Tool { .. })
                ),
                "{bad}"
            );
        }
        let blind = ProfilePermissionGuard::new(
            &paths,
            resolve_permission_profile(&paths, Some("blind")).unwrap(),
        );
        assert!(wb_check(&paths, &blind, &args(json!({"path": "pilot/Neu.md"}))).is_err());
        // The unreadable note is not checked, so the collection passes.
        let report = wb_check(&paths, &blind, &args(json!({}))).unwrap();
        assert_eq!(report["valid"], true, "{report}");
    }
}
