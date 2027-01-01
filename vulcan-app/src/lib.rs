#![forbid(unsafe_code)]

//! Reusable application-layer workflow services for Vulcan.
//!
//! `vulcan-core` owns vault semantics, parsing, indexing, config models, and
//! synchronous domain logic. `vulcan-app` composes those primitives into
//! reusable workflows that may touch the filesystem or coordinate multiple
//! core operations without pulling in CLI/TUI concerns.
//!
//! Depend on this crate when you are building a local integration, daemon, MCP
//! handler, or test harness that wants Vulcan's higher-level workflows without
//! terminal rendering or `clap` parsing. The app layer remains synchronous and
//! returns typed reports that callers can serialize as JSON, display in a CLI,
//! or expose through future daemon endpoints.
//!
//! Common entrypoints:
//!
//! - Full local workflows: `notes`, `scan`, `browse`, `config`, `trust`, and
//!   `plugins`.
//! - Static export/site generation: `export`, `site`, and `serve`.
//! - Task and template automation: `tasks` and `templates`.
//! - Agent skill commands and custom tools: `tools`, which handles discovery,
//!   schema validation, permission ceilings, execution, linting, and authoring
//!   reports.
//! - Optional web workflows: `web`, enabled by the `web` feature.
//!
//! `vulcan-app` should not contain TUI state, terminal styling, editor/browser
//! launching, or direct stdout/stderr rendering. Those concerns belong in
//! `vulcan-cli` or a future daemon transport adapter.

#[cfg(feature = "web")]
mod credential_transport;
mod device_state;
mod durable_file;
mod error;
#[cfg(feature = "web")]
mod http_retry;
pub mod keyed_state;
pub mod language_check;
#[cfg(feature = "web")]
pub mod link_titles;
#[cfg(feature = "web")]
pub mod web_archive;
#[cfg(windows)]
pub use vulcan_winacl as windows_acl;

pub mod agenda;
pub mod artifact;
pub mod assets;
pub mod background_policy;
pub mod bases;
pub mod batch_commit;
pub mod binding_graph;
pub mod bindings;
pub mod branch_replay;
pub mod browse;
#[cfg(feature = "browser-cookies")]
pub mod browser_cookies;
pub mod bundled_skills;
pub mod canvas;
pub mod changesets;
pub mod chat;
pub mod checkbox;
pub mod collab;
pub mod commit;
pub mod config;
pub mod contacts;
pub mod customjs;
pub mod daemon_config_file;
pub mod data_templates;
pub mod decomposition;
pub mod device_config;
pub mod device_identity;
pub mod device_key;
pub mod device_replace;
pub mod device_revoke;
pub mod editor;
pub mod editor_plugins;
pub mod execution;
pub mod export;
pub mod folder_notes;
pub mod git_ops;
pub mod gitwiki;
pub mod hedgedoc;
pub mod helix_config;
pub mod hub;
pub mod inbox;
pub mod integrations;
pub mod mcp_access;
pub mod mcp_assistant;
pub mod mcp_authority;
pub mod mcp_catalog;
pub mod mcp_changesets;
pub mod mcp_completion;
pub mod mcp_config;
pub mod mcp_core;
pub mod mcp_custom;
pub mod mcp_discovery;
pub mod mcp_dispatch;
pub mod mcp_files;
pub mod mcp_git;
pub mod mcp_graph;
pub mod mcp_help;
pub mod mcp_hub;
pub mod mcp_input;
pub mod mcp_lint;
pub mod mcp_notes;
pub mod mcp_operations;
pub mod mcp_paging;
pub mod mcp_pim;
pub mod mcp_progress;
pub mod mcp_protocol;
pub mod mcp_read_tools;
pub mod mcp_scan;
pub mod mcp_schemas;
pub mod mcp_session_protocol;
pub mod mcp_skills;
pub mod mcp_sync;
pub mod mcp_task_ext;
pub mod mcp_tasks;
pub mod mcp_tool_exec;
pub mod mcp_web;
pub mod mcp_worldbuilding;
pub mod mdbase;
pub mod mdbase_conformance;
pub mod metabind;
pub mod navigation;
pub mod note_writes;
pub mod notes;
pub mod notify;
pub mod numerals;
pub mod obsidian_companion;
pub mod outline_markdown;
pub mod periodic;
pub mod pim;
pub mod plugins;
pub mod properties;
pub mod publication;
pub mod publish;
pub mod pull;
pub mod quickadd;
pub mod refactor;
pub mod relationships;
pub mod remote_error;
pub mod request_log;
pub mod routed;
pub mod rpgengine;
pub mod scan;
pub mod schedule_trust;
pub mod schedules;
pub mod serve;
pub mod silverbullet;
pub mod site;
pub mod state_lock;
pub mod sync;
pub mod sync_conflicts;
pub mod sync_device_files;
pub mod sync_devices;
pub mod sync_failures;
pub mod sync_forge;
pub mod sync_proposals;
pub mod sync_registration;
pub mod sync_semantic;
pub mod sync_state;
pub mod sync_transport;
pub mod sync_transport_all;
pub mod tasks;
pub mod templates;
pub(crate) mod text_merge;
pub mod textbundle;
pub mod tool_grants;
pub mod tools;
pub mod trust;
pub mod update;
pub mod vault_enroll;
pub mod vault_layout;
pub mod warnings;
#[cfg(feature = "web")]
pub mod web;
/// Whether this build reaches the web (the `web` feature): language checks,
/// link titles, and web tools refuse without it. Dependents whose own
/// feature flags may differ from this crate's read this instead.
pub const WEB_ENABLED: bool = cfg!(feature = "web");
pub mod web_api;
pub mod wiki_package;
pub mod worldbuilding;
pub mod write_attribution;

pub use error::AppError;

#[cfg(test)]
mod contract_tests {
    use crate::browse::VaultStatusReport;
    use crate::notes::NoteAppendReport;
    use crate::tasks::TaskMutationReport;
    use crate::templates::TemplateCreationTriggerReport;
    use serde_json::json;

    #[test]
    fn vault_status_report_keeps_stable_json_contract() {
        let status = VaultStatusReport {
            vault_root: "/vault".to_string(),
            note_count: 12,
            attachment_count: 3,
            canvas_count: 2,
            excalidraw_count: 0,
            last_scan: Some("2026-05-11T12:00:00Z".to_string()),
            cache_bytes: 4096,
            git_branch: Some("main".to_string()),
            git_dirty: true,
            git_staged: 1,
            git_unstaged: 2,
            git_untracked: 3,
            git_repository_root: None,
            git_vault_prefix: None,
            mkdocs_config: None,
            layout_hints: Vec::new(),
            graph_confidence: None,
            config_diagnostics: 0,
            config_parse_failures: 0,
        };

        assert_eq!(
            serde_json::to_value(&status).expect("status report serializes"),
            json!({
                "vault_root": "/vault",
                "note_count": 12,
                "attachment_count": 3,
                "canvas_count": 2,
                "last_scan": "2026-05-11T12:00:00Z",
                "cache_bytes": 4096,
                "git_branch": "main",
                "git_dirty": true,
                "git_staged": 1,
                "git_unstaged": 2,
                "git_untracked": 3,
                "graph_confidence": null
            })
        );
    }

    #[test]
    fn reusable_app_reports_keep_stable_json_contracts() {
        let append = NoteAppendReport {
            path: "Daily/2026-05-11.md".to_string(),
            mode: "after_heading".to_string(),
            created: true,
            heading: Some("Log".to_string()),
            period_type: Some("daily".to_string()),
            reference_date: Some("2026-05-11".to_string()),
            warnings: vec!["created missing note".to_string()],
            dry_run: false,
            changed_paths: vec!["Daily/2026-05-11.md".to_string()],
            content: "# 2026-05-11\n\n## Log\n- hello\n".to_string(),
        };

        assert_eq!(
            serde_json::to_value(&append).expect("note append report serializes"),
            json!({
                "path": "Daily/2026-05-11.md",
                "mode": "after_heading",
                "created": true,
                "heading": "Log",
                "period_type": "daily",
                "reference_date": "2026-05-11",
                "warnings": ["created missing note"]
            })
        );

        let mutation = TaskMutationReport {
            action: "complete".to_string(),
            dry_run: false,
            path: "Tasks/Call Alex.md".to_string(),
            moved_from: None,
            moved_to: None,
            changes: Vec::new(),
            changed_paths: vec!["Tasks/Call Alex.md".to_string()],
        };

        assert_eq!(
            serde_json::to_value(&mutation).expect("task mutation report serializes"),
            json!({
                "action": "complete",
                "dry_run": false,
                "path": "Tasks/Call Alex.md",
                "moved_from": null,
                "moved_to": null,
                "changes": []
            })
        );

        let trigger = TemplateCreationTriggerReport {
            path: "Projects/Alpha.md".to_string(),
            triggered: true,
            template: Some("project".to_string()),
            engine: Some("native".to_string()),
            warnings: Vec::new(),
            diagnostics: Vec::new(),
            changed_paths: vec!["Projects/Alpha.md".to_string()],
        };

        assert_eq!(
            serde_json::to_value(&trigger).expect("template creation trigger report serializes"),
            json!({
                "path": "Projects/Alpha.md",
                "triggered": true,
                "template": "project",
                "engine": "native",
                "warnings": [],
                "diagnostics": []
            })
        );
    }
}
