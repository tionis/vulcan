#![cfg_attr(not(test), forbid(unsafe_code))]

//! CLI and terminal-facing adapters for Vulcan.
//!
//! Reusable workflow orchestration should live in `vulcan-app` or
//! `vulcan-core`; this crate owns argument parsing, TUI state, interactive I/O,
//! terminal rendering, and other CLI-specific behavior.
//!
//! Depend on this crate only when embedding the CLI itself or when tests need to
//! exercise the exact command parser/help/output behavior. Reusable business
//! logic, daemon endpoints, MCP handlers, and non-terminal integrations should
//! call `vulcan-app` or `vulcan-core` directly.
//!
//! Owned surfaces:
//!
//! - `clap` command definitions and shell completions.
//! - Terminal/TUI/editor/browser interactions.
//! - Human and JSON output adapters over shared app/core reports.
//! - Current MCP stdio and Streamable HTTP server adapters. The registry,
//!   protocol, and transport boundaries are being split so Phase 10 can reuse
//!   the concepts without importing terminal rendering or CLI-only state.

// Progress and diagnostics on stderr must never abort a command: with
// `2>&1 | head -1` the reader goes away mid-run, and std's `eprintln!`
// panics on the broken pipe, unwinding out of a half-applied write. These
// shadow std's macros for the whole crate and drop stderr write errors.
macro_rules! eprintln {
    ($($arg:tt)*) => {{
        use ::std::io::Write as _;
        let _ = ::std::writeln!(::std::io::stderr(), $($arg)*);
    }};
}

// Unused in some feature sets.
#[allow(unused_macros)]
macro_rules! eprint {
    ($($arg:tt)*) => {{
        use ::std::io::Write as _;
        let _ = ::std::write!(::std::io::stderr(), $($arg)*);
    }};
}

mod bases_tui;
mod browse_preview;
mod browse_tui;
mod bundle_server;
mod calendar_view;
mod cli;
mod commands;
mod commit;
mod config_tui;
mod daily_tui;
mod editor;
mod js_repl;
mod mcp;
mod note_picker;
mod output;
mod preview_images;
mod resolve;
mod routing;
mod serve;
mod site_server;
mod template_prompt;
mod terminal_markdown;

pub(crate) use commands::edit::{
    print_diff_report, print_edit_report, run_diff_command, run_edit_command, EditReport,
};
pub(crate) use commands::inbox::{print_inbox_report, run_inbox_command};
#[cfg(test)]
pub(crate) use commands::template::TemplateSummary;
pub(crate) use commands::template::{
    print_template_create_report, print_template_insert_report, print_template_list_report,
    print_template_preview_report, run_template_command, run_template_creation_triggers,
    run_template_insert_command, run_template_preview_command, run_template_show_command,
    TemplateCommandResult,
};
pub(crate) use vulcan_app::notes::NoteAppendMode;

mod plugins {
    use crate::CliError;
    use serde_json::Value;
    pub(crate) use vulcan_app::plugins::{list_plugins, PluginDescriptor};
    use vulcan_core::{DataviewJsResult, PluginEvent, VaultPaths, Verbosity};

    pub(crate) fn run_plugin(
        paths: &VaultPaths,
        active_permission_profile: Option<&str>,
        name: &str,
    ) -> Result<DataviewJsResult, CliError> {
        vulcan_app::plugins::run_plugin(paths, active_permission_profile, name)
            .map_err(CliError::operation)
    }

    pub(crate) fn dispatch_plugin_event(
        paths: &VaultPaths,
        active_permission_profile: Option<&str>,
        event: PluginEvent,
        payload: &Value,
        verbosity: Verbosity,
    ) -> Result<(), CliError> {
        vulcan_app::plugins::dispatch_plugin_event(
            paths,
            active_permission_profile,
            event,
            payload,
            verbosity,
        )
        .map_err(CliError::operation)
    }
}

mod tools {
    use crate::CliError;
    use serde_json::Value;
    use std::sync::Arc;
    pub(crate) use vulcan_app::tools::{
        build_all_tool_types_report, build_custom_tool_js_registry, build_tool_compat_report,
        build_tool_types_report, lint_custom_tools, CustomToolCompatReport, CustomToolDescriptor,
        CustomToolLintReport, CustomToolRunOptions, CustomToolRunReport, CustomToolShowReport,
        CustomToolTypesReport, CustomToolTypesSuiteReport,
    };
    use vulcan_core::{DataviewJsToolRegistry, JsRuntimeSandbox, VaultPaths};

    pub(crate) fn list_custom_tools(
        paths: &VaultPaths,
        active_permission_profile: Option<&str>,
    ) -> Result<Vec<CustomToolDescriptor>, CliError> {
        vulcan_app::tools::list_custom_tools(paths, active_permission_profile)
            .map_err(CliError::operation)
    }

    pub(crate) fn show_custom_tool(
        paths: &VaultPaths,
        active_permission_profile: Option<&str>,
        name: &str,
    ) -> Result<CustomToolShowReport, CliError> {
        vulcan_app::tools::show_custom_tool(paths, active_permission_profile, name)
            .map_err(CliError::operation)
    }

    pub(crate) fn run_custom_tool(
        paths: &VaultPaths,
        active_permission_profile: Option<&str>,
        name: &str,
        input: &Value,
        run_options: &CustomToolRunOptions,
    ) -> Result<CustomToolRunReport, CliError> {
        vulcan_app::tools::run_custom_tool(
            paths,
            active_permission_profile,
            name,
            input,
            run_options,
        )
        .map_err(CliError::operation)
    }

    pub(crate) fn resolve_custom_tool_cli_name(
        paths: &VaultPaths,
        name: &str,
    ) -> Result<String, CliError> {
        vulcan_app::tools::resolve_custom_tool_cli_name(paths, name).map_err(CliError::operation)
    }

    pub(crate) fn build_custom_tool_cli_input(
        paths: &VaultPaths,
        name: &str,
        args: &[String],
    ) -> Result<(String, Value), CliError> {
        vulcan_app::tools::build_custom_tool_cli_input(paths, name, args)
            .map_err(CliError::operation)
    }

    pub(crate) fn runtime_tool_registry(
        paths: &VaultPaths,
        active_permission_profile: Option<&str>,
        surface: &str,
    ) -> Arc<dyn DataviewJsToolRegistry> {
        build_custom_tool_js_registry(paths, active_permission_profile, surface)
    }

    pub(crate) fn require_trusted_tool_execution(
        paths: &VaultPaths,
        name: Option<&str>,
    ) -> Result<(), CliError> {
        vulcan_app::tools::require_trusted_tool_execution(paths, name).map_err(CliError::operation)
    }

    pub(crate) fn tool_sandbox(value: JsRuntimeSandbox) -> &'static str {
        match value {
            JsRuntimeSandbox::Strict => "strict",
            JsRuntimeSandbox::Fs => "fs",
            JsRuntimeSandbox::Net => "net",
            JsRuntimeSandbox::None => "none",
        }
    }
}

pub(crate) use commands::agent::{print_init_summary, run_init_command};
pub(crate) use commands::bases::{bases_rows, print_bases_report, render_bases_markdown};
pub(crate) use commands::completions::{
    collect_complete_candidates, collect_complete_candidates_no_vault,
    fix_fish_nested_subcommand_guards, generate_dynamic_completions, run_complete_command,
};
pub(crate) use commands::docs::{
    cli_command_tree, collect_cli_leaf_tool_names, collect_help_command_topics,
    custom_tool_registry_entry, resolve_help_topic, McpToolsReport, ToolRegistryEntry,
};
/// Names a new vault tool may not take: the assistant's own tool names and
/// every CLI command, so a tool alias never shadows one.
pub(crate) fn custom_tool_reserved_names() -> Vec<String> {
    static NAMES: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    NAMES
        .get_or_init(|| {
            std::thread::Builder::new()
                .name("vulcan-custom-tool-names".to_string())
                .stack_size(16 * 1024 * 1024)
                .spawn(|| {
                    let mut reserved_names = default_assistant_tool_reserved_names()
                        .into_iter()
                        .collect::<BTreeSet<_>>();
                    reserved_names.extend(collect_cli_leaf_tool_names(&cli_command_tree()));
                    reserved_names.into_iter().collect()
                })
                .expect("custom-tool name builder should start")
                .join()
                .expect("custom-tool name builder should complete")
        })
        .clone()
}

mod trust {
    use crate::CliError;
    use std::path::{Path, PathBuf};

    pub(crate) fn is_trusted(vault_root: &Path) -> bool {
        vulcan_app::trust::is_trusted(vault_root)
    }

    pub(crate) fn add_trust(vault_root: &Path) -> Result<bool, CliError> {
        vulcan_app::trust::add_trust(vault_root).map_err(CliError::operation)
    }

    pub(crate) fn revoke_trust(vault_root: &Path) -> Result<bool, CliError> {
        vulcan_app::trust::revoke_trust(vault_root).map_err(CliError::operation)
    }

    pub(crate) fn list_trusted() -> Result<Vec<PathBuf>, CliError> {
        vulcan_app::trust::list_trusted().map_err(CliError::operation)
    }
}

mod app_config {
    use crate::CliError;
    use std::path::Path;
    use toml::Value as TomlValue;
    use vulcan_core::VaultPaths;

    pub(crate) use vulcan_app::config::{
        ConfigBatchReport, ConfigDescriptor, ConfigDocumentSaveReport, ConfigGetReport,
        ConfigListEntry, ConfigListReport, ConfigMutationOperation, ConfigSetReport,
        ConfigShowReport, ConfigTarget, ConfigTargetSupport, ConfigUnsetReport, ConfigValueKind,
        ConfigValueSource,
    };

    pub(crate) fn build_config_show_report(
        paths: &VaultPaths,
        section: Option<&str>,
        selected_permission_profile: Option<&str>,
    ) -> Result<ConfigShowReport, CliError> {
        vulcan_app::config::build_config_show_report(paths, section, selected_permission_profile)
            .map_err(CliError::operation)
    }

    pub(crate) fn build_config_show_report_from_overrides(
        paths: &VaultPaths,
        shared_toml: &TomlValue,
        local_toml: &TomlValue,
        section: Option<&str>,
        selected_permission_profile: Option<&str>,
    ) -> Result<ConfigShowReport, CliError> {
        vulcan_app::config::build_config_show_report_from_overrides(
            paths,
            shared_toml,
            local_toml,
            section,
            selected_permission_profile,
        )
        .map_err(CliError::operation)
    }

    pub(crate) fn build_config_get_report(
        paths: &VaultPaths,
        key: &str,
    ) -> Result<ConfigGetReport, CliError> {
        vulcan_app::config::build_config_get_report(paths, key).map_err(CliError::operation)
    }

    pub(crate) fn build_config_list_report(
        paths: &VaultPaths,
        section: Option<&str>,
    ) -> Result<ConfigListReport, CliError> {
        vulcan_app::config::build_config_list_report(paths, section).map_err(CliError::operation)
    }

    pub(crate) fn build_config_list_report_from_overrides(
        paths: &VaultPaths,
        shared_toml: &TomlValue,
        local_toml: &TomlValue,
        section: Option<&str>,
    ) -> Result<ConfigListReport, CliError> {
        vulcan_app::config::build_config_list_report_from_overrides(
            paths,
            shared_toml,
            local_toml,
            section,
        )
        .map_err(CliError::operation)
    }

    pub(crate) fn config_descriptor_catalog() -> Vec<ConfigDescriptor> {
        vulcan_app::config::config_descriptor_catalog()
    }

    pub(crate) fn plan_config_set_report_for_target(
        paths: &VaultPaths,
        key: &str,
        raw_value: &str,
        target: ConfigTarget,
        dry_run: bool,
    ) -> Result<ConfigSetReport, CliError> {
        vulcan_app::config::plan_config_set_report_for_target(
            paths, key, raw_value, target, dry_run,
        )
        .map_err(CliError::operation)
    }

    pub(crate) fn plan_config_set_report_to(
        paths: &VaultPaths,
        key: &str,
        value: &TomlValue,
        target: ConfigTarget,
        dry_run: bool,
    ) -> Result<ConfigSetReport, CliError> {
        vulcan_app::config::plan_config_set_report_to(paths, key, value, target, dry_run)
            .map_err(CliError::operation)
    }

    pub(crate) fn apply_config_set_report(
        paths: &VaultPaths,
        report: ConfigSetReport,
    ) -> Result<ConfigSetReport, CliError> {
        vulcan_app::config::apply_config_set_report(paths, report).map_err(CliError::operation)
    }

    pub(crate) fn plan_config_unset_report(
        paths: &VaultPaths,
        key: &str,
        target: ConfigTarget,
        dry_run: bool,
    ) -> Result<ConfigUnsetReport, CliError> {
        vulcan_app::config::plan_config_unset_report(paths, key, target, dry_run)
            .map_err(CliError::operation)
    }

    pub(crate) fn apply_config_unset_report(
        paths: &VaultPaths,
        report: ConfigUnsetReport,
    ) -> Result<ConfigUnsetReport, CliError> {
        vulcan_app::config::apply_config_unset_report(paths, report).map_err(CliError::operation)
    }

    pub(crate) fn plan_config_batch_report(
        paths: &VaultPaths,
        operations: &[ConfigMutationOperation],
        target: ConfigTarget,
        dry_run: bool,
    ) -> Result<ConfigBatchReport, CliError> {
        vulcan_app::config::plan_config_batch_report(paths, operations, target, dry_run)
            .map_err(CliError::operation)
    }

    pub(crate) fn apply_config_batch_report(
        paths: &VaultPaths,
        report: ConfigBatchReport,
    ) -> Result<ConfigBatchReport, CliError> {
        vulcan_app::config::apply_config_batch_report(paths, report).map_err(CliError::operation)
    }

    pub(crate) fn plan_config_document_save_for_target(
        paths: &VaultPaths,
        rendered_contents: &str,
        target: ConfigTarget,
    ) -> Result<ConfigDocumentSaveReport, CliError> {
        vulcan_app::config::plan_config_document_save_for_target(paths, rendered_contents, target)
            .map_err(CliError::operation)
    }

    pub(crate) fn apply_config_document_save(
        paths: &VaultPaths,
        report: ConfigDocumentSaveReport,
    ) -> Result<ConfigDocumentSaveReport, CliError> {
        vulcan_app::config::apply_config_document_save(paths, report).map_err(CliError::operation)
    }

    pub(crate) fn load_config_file_toml(path: &Path) -> Result<TomlValue, CliError> {
        vulcan_app::config::load_config_file_toml(path).map_err(CliError::operation)
    }

    pub(crate) fn set_config_toml_value(
        config: &mut TomlValue,
        path: &[&str],
        value: TomlValue,
    ) -> Result<(), CliError> {
        vulcan_app::config::set_config_toml_value(config, path, value).map_err(CliError::operation)
    }

    pub(crate) fn remove_config_toml_value(
        config: &mut TomlValue,
        path: &[&str],
    ) -> Result<bool, CliError> {
        vulcan_app::config::remove_config_toml_value(config, path).map_err(CliError::operation)
    }
}

pub use cli::{
    AgentCommand, AgentImportArgs, AgentInstallArgs, AgentPrintConfigArgs, AgentRuntimeArg,
    ArtifactCommand, ArtifactHierarchyArg, AutomationCommand, BasesCommand, CacheCommand,
    CalendarCommand, CalendarFullCalendarCommand, CalendarTypesCommand, CheckpointCommand, Cli,
    ClonePlatformArg, ColorMode, Command, ConfigAliasCommand, ConfigCommand, ConfigImportArgs,
    ConfigImportCommand, ConfigImportSelection, ConfigLocalCommand, ConfigPermissionsCommand,
    ConfigPermissionsProfileCommand, ConfigTargetArg, ContactCommand, CustomJsCommand,
    DaemonAgentKindArg, DaemonCommand, DaemonCompanionCommand, DaemonConfigCommand,
    DaemonWebhookFormatArg, DailyCommand, DataviewCommand, DataviewJsArg, DescribeFormatArg,
    DeviceConfigCommand, EpubTocStyle, ExchangeCommand, ExportArgs, ExportCommand,
    ExportEvaluateArgs, ExportFormat, ExportProfileCommand, ExportProfileFormatArg,
    ExportProfileRuleCommand, ExportQueryArgs, ExportTransformArgs, FolderNotePlacementArg,
    GitChangesetCommand, GitCommand, GraphCommand, GraphExportFormat, IndexCommand, InitArgs,
    IntegrationBindingCommand, IntegrationCommand, KanbanCommand, LoginModeArg, McpCommand,
    McpConnectionsCommand, McpRemoteCommand, McpTransportArg, MdbaseCommand,
    MdbaseWriteRepairCommand, MetabindCommand, NoteAppendPeriodicArg, NoteCheckboxState,
    NoteCommand, NoteGetMode, NumeralsCommand, OrdinaryWriteRepairCommand,
    OutlineBlockReferencePolicyArg, OutlineCollectionPermissionArg, OutlineCollectionsCommand,
    OutlineCommand, OutlineExcludedTargetPolicyArg, OutlinePullConflictOperationArg, OutputFormat,
    PeriodicOpenArgs, PeriodicSubcommand, PinTargetArg, PluginCommand, PluginEventArg,
    PluginSandboxArg, PropertySortArg, PublishCommand, PullCommand, QueryEngineArg, QueryFormatArg,
    RefactorCommand, RefreshMode, RenderArgs, RenderMode, RepairCommand, SavedCommand,
    SavedCreateCommand, ScheduleCommand, SearchBackendArg, SearchMode, SearchSortArg, SiteCommand,
    SkillCommand, SuggestCommand, SuggestLinkStatusArg, SyncCommand, SyncDeviceCommand,
    SyncForgeCommand, SyncScheduleCommand, SyncSelectionArgs, SyncTargetArgs, SyncTransportCommand,
    TagSortArg, TasksCommand, TasksListSourceArg, TasksPomodoroCommand, TasksReminderCommand,
    TasksTrackCommand, TasksTrackSummaryPeriodArg, TasksViewCommand, TemplateEngineArg,
    TemplateRenderArgs, TemplateSubcommand, TermuxNetworkArg, TextBundleCommand, ToolCommand,
    ToolInitTemplateArg, TransportPolicyArg, TrustCommand, UpdateChannelArg, UpdateChannelArgs,
    UpdateCommand, UpdateNetworkArg, UpdatePolicyArgs, UpdateScheduleCommand, VaultCommand,
    VectorQueueCommand, VectorsCommand, WebCommand, WebFetchMode, WikiPackageCommand,
    WikiSourceLocatorsArg,
};
use vulcan_core::Verbosity;

#[must_use]
pub fn build_version() -> &'static str {
    option_env!("VULCAN_BUILD_VERSION").unwrap_or(env!("CARGO_PKG_VERSION"))
}

#[must_use]
pub fn build_update_channel() -> &'static str {
    option_env!("VULCAN_UPDATE_CHANNEL").unwrap_or("stable")
}

use crate::commit::AutoCommitPolicy;
use crate::output::{
    paginated_items, print_json, print_json_lines, print_selected_human_fields,
    render_dataview_inline_value, render_human_value, select_fields, ListOutputControls,
};
use crate::resolve::{interactive_note_selection_allowed, resolve_note_argument};
use bundle_server::{serve_frontend_bundle_profile, FrontendBundleServeOptions};
use clap::error::ErrorKind;
use clap::{CommandFactory, FromArgMatches, ValueEnum};
use clap_complete::generate;
use regex::Regex;
use serde::Serialize;
use serde_json::{json, Value};
use serve::{serve_forever, ServeOptions};
use site_server::{build_site_with_policy_and_progress, spawn_site_server, SiteServeOptions};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::ffi::OsString;
use std::fmt::{Display, Formatter, Write as FmtWrite};
use std::fs;
use std::io;
#[cfg(feature = "web")]
use std::io::Write as IoWrite;
use std::io::{IsTerminal, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use toml::Value as TomlValue;
use vulcan_app::browse::{
    DataviewBlockResult as AppDataviewBlockResult, DataviewEvalReport as AppDataviewEvalReport,
};
use vulcan_app::export::outline::{
    load_outline_link_transform, plan_outline_publication_with_options, write_outline_zip,
    OutlinePublicationOptions,
};
use vulcan_app::export::{
    apply_export_profile_create, apply_export_profile_delete, apply_export_profile_rule_add,
    apply_export_profile_rule_delete, apply_export_profile_rule_move,
    apply_export_profile_rule_update, apply_export_profile_set, build_content_transform_rules,
    build_export_profile_list, build_export_profile_rule_list, build_export_profile_show_report,
    execute_export_selection, execute_graph_export_selection, export_profile_format_label,
    export_profile_query_args, prepare_audience_export_data, prepare_audience_outline_export_data,
    prepare_evaluated_export_data, prepare_export_data, prepare_outline_export_data,
    render_csv_export_payload, render_json_export_payload, render_markdown_export_payload,
    require_export_profile_format, require_export_profile_path, validate_export_profile_config,
    write_epub_export as app_write_epub_export, write_sqlite_export, write_zip_export,
    BoolConfigUpdate, ConfigValueUpdate, CsvExportSummary,
    EpubExportOptions as AppEpubExportOptions, EpubRenderCallbacks as AppEpubRenderCallbacks,
    ExportAudience, ExportEvaluation, ExportProfileCreateRequest, ExportProfileDeleteReport,
    ExportProfileListEntry, ExportProfileRuleListEntry, ExportProfileRuleMoveRequest,
    ExportProfileRuleRequest, ExportProfileRuleWriteAction, ExportProfileRuleWriteReport,
    ExportProfileSetRequest, ExportProfileShowReport, ExportProfileWriteAction,
    ExportProfileWriteReport, JsonExportSummary, MarkdownExportSummary, PreparedExportData,
};
#[cfg(feature = "web")]
use vulcan_app::integrations::{begin_route_run, ensure_route_owner};
use vulcan_app::integrations::{
    list_routes as list_integration_routes, load_route_runtime_state, route as integration_route,
    route_applies_on_this_device, route_is_due, validate_routes as validate_integration_routes,
    RouteDiagnosticSeverity,
};
#[cfg(test)]
use vulcan_app::mcp_catalog::McpToolAnnotations;
use vulcan_app::outline_markdown::OutlineMarkdownOptions;
use vulcan_app::publication::{
    gate_publication_selection, GateOptions, PublicationAudience, PublicationSource,
};
#[cfg(feature = "web")]
use vulcan_app::publish::outline::{
    bind_outline_profile_collection, provision_outline_profile_collection,
    publish_outline_with_options_and_progress, validate_outline_collection_create,
    validate_outline_collection_update, HttpOutlineClient, OutlineApi, OutlineCollectionCreate,
    OutlineCollectionUpdate, OutlineConflictField, OutlineConflictPolicy, OutlineConflictSide,
    OutlineConflictSideState, OutlinePublishAction, OutlinePublishActionKind,
    OutlinePublishOptions, OutlinePublishPhase, OutlinePublishProgress, OutlineRemoteCollection,
};
#[cfg(feature = "web")]
use vulcan_app::pull::outline::{
    abort_outline_pull_conflicts, adopt_outline_document_binding,
    pull_outline_with_options_and_write_authorizer,
    pull_outline_with_options_progress_and_write_authorizer, OutlinePullAction,
    OutlinePullActionKind, OutlinePullConflictPolicy, OutlinePullConflictResolution,
    OutlinePullConflictStatusReport, OutlinePullMissingPolicy, OutlinePullMissingResolution,
    OutlinePullOptions, OutlinePullPhase, OutlinePullProgress, OutlinePullReport, OutlinePullScope,
    OutlinePullStaleAttachmentPolicy,
};
use vulcan_app::pull::outline::{
    load_outline_pulled_bindings, outline_pull_conflict_status, remove_outline_document_binding,
};
use vulcan_app::refactor::{
    bulk_replace, link_mentions, merge_tags, rename_alias, rename_block_ref, rename_heading,
    rename_property,
};
use vulcan_app::scan::refresh_cache_incrementally_with_progress;
use vulcan_app::site::{
    build_frontend_bundle as app_build_frontend_bundle,
    build_site_doctor_report as app_build_site_doctor_report,
    build_site_profiles_report as app_build_site_profiles_report, FrontendBundleRequest,
    SiteBuildPhase, SiteBuildProgress, SiteBuildReport, SiteBuildRequest, SiteDoctorReport,
    SiteProfileListEntry,
};
use vulcan_app::templates::TemplateInsertMode;
#[cfg(test)]
use vulcan_app::templates::TemplateVariables;
#[cfg(test)]
use vulcan_app::templates::{
    list_templates_in_directory, prepare_template_insertion, render_template_variable,
    resolve_template_file, template_variables_for_path, TemplateCandidate, TemplateTimestamp,
};
use vulcan_core::config::OutlineBlockReferencePolicyConfig;
use vulcan_core::config::OutlineExcludedTargetPolicyConfig;
#[cfg(test)]
use vulcan_core::config::TemplatesConfig;
use vulcan_core::config::{
    ContentTransformRuleConfig, ExportEpubTocStyleConfig, ExportGraphFormatConfig,
    ExportProfileConfig, ExportProfileFormat,
};
use vulcan_core::vault_discovery::{
    discover_init_root, discover_vault_root, resolve_named_vault, VaultRootDiscovery,
};
use vulcan_core::{
    create_checkpoint, default_assistant_tool_reserved_names, delete_saved_report, doctor_fix,
    doctor_vault, export_static_search_index_with_filter, list_checkpoints, list_saved_reports,
    load_saved_report, load_vault_config, query_change_report, query_notes_with_filter,
    rebuild_vault_with_progress, repair_fts, resolve_note_reference, save_saved_report, scan_vault,
    scan_vault_with_progress, search_vault_with_filter, verify_cache, watch_vault, AutoScanMode,
    BacklinkRecord, BacklinksReport, BasesEvalReport, BulkMutationReport, CacheVerifyReport,
    ChangeAnchor, ChangeItem, ChangeKind, ChangeReport, CheckpointRecord, DataviewJsResult,
    DoctorDiagnosticIssue, DoctorFixReport, DoctorLinkIssue, DoctorReport, DqlQueryResult,
    DuplicateSuggestionsReport, LinkSuggestion, LinkSuggestionsReport, MentionSuggestion,
    MentionSuggestionsReport, MergeCandidate, MoveSummary, NoteQuery, NoteRecord, NotesReport,
    OutgoingLinkRecord, OutgoingLinksReport, PermissionFilter, PermissionGuard, PluginEvent,
    ProfilePermissionGuard, QueryReport, RebuildQuery, RebuildReport, RefactorChange,
    RefactorReport, RepairFtsQuery, RepairFtsReport, ResolvedPermissionProfile, SavedExport,
    SavedExportFormat, SavedReportDefinition, SavedReportKind, SavedReportQuery,
    SavedReportSummary, ScanMode, ScanPhase, ScanProgress, ScanSummary, SearchHit, SearchQuery,
    SearchReport, SearchSort, SelectionPlan, VaultPaths, WatchOptions, WatchReport,
};
#[derive(Debug)]
pub struct CliError {
    exit_code: u8,
    code: &'static str,
    message: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BulkNoteSelection {
    Filters(Vec<String>),
    Paths(Vec<String>),
}

impl CliError {
    pub(crate) fn io(error: &io::Error) -> Self {
        Self {
            exit_code: 1,
            code: "io_error",
            message: format!("failed to read current working directory: {error}"),
        }
    }

    pub(crate) fn operation(error: impl Display) -> Self {
        Self {
            exit_code: 1,
            code: "operation_failed",
            message: error.to_string(),
        }
    }

    /// `--route daemon` could not be answered by the daemon.
    pub(crate) fn daemon_unavailable(error: impl Display) -> Self {
        Self {
            exit_code: 1,
            code: "daemon_unavailable",
            message: error.to_string(),
        }
    }

    pub(crate) fn issues(message: impl Into<String>) -> Self {
        Self {
            exit_code: 2,
            code: "issues_detected",
            message: message.into(),
        }
    }

    /// Exit code 2, no message: `daemon plan` printed pending changes.
    pub(crate) fn changes_pending() -> Self {
        Self {
            exit_code: 2,
            code: "changes_pending",
            message: String::new(),
        }
    }

    /// Exit code 1, no message: a report that names its own errors was
    /// already printed.
    pub(crate) fn reported_failure() -> Self {
        Self {
            exit_code: 1,
            code: "operation_failed",
            message: String::new(),
        }
    }

    /// Exit code 2, no message — used by `--exit-code` when query/search returns zero results.
    pub(crate) fn no_results() -> Self {
        Self {
            exit_code: 2,
            code: "no_results",
            message: String::new(),
        }
    }

    pub(crate) fn clap(error: &clap::Error) -> Self {
        Self {
            exit_code: 2,
            code: "invalid_arguments",
            message: error.to_string(),
        }
    }

    #[must_use]
    pub fn exit_code(&self) -> u8 {
        self.exit_code
    }

    #[must_use]
    pub fn code(&self) -> &'static str {
        self.code
    }
}

impl Display for CliError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for CliError {}

impl From<vulcan_app::AppError> for CliError {
    fn from(error: vulcan_app::AppError) -> Self {
        let code = match error.code() {
            Some("concurrent_modification") => "concurrent_modification",
            // Canonical saved-view failures, so scripts can branch on them.
            Some("view_not_found") => "view_not_found",
            Some("invalid_view") => "invalid_view",
            Some("context_required") => "context_required",
            Some("context_not_found") => "context_not_found",
            Some("context_type_mismatch") => "context_type_mismatch",
            Some("unsupported_presentation") => "unsupported_presentation",
            Some("path_conflict") => "path_conflict",
            Some("unsupported_context") => "unsupported_context",
            Some("record_not_found") => "record_not_found",
            Some("invalid_request") => "invalid_request",
            // mdbase query and authorization failures, kept alike on every frontend.
            Some("invalid_query") => "invalid_query",
            Some("permission_denied") => "permission_denied",
            // Template rendering failures: missing answers, broken tags, scripts.
            Some("template_input_required") => "template_input_required",
            Some("template_syntax_error") => "template_syntax_error",
            Some("template_script_error") => "template_script_error",
            Some("template_script_timeout") => "template_script_timeout",
            _ => "operation_failed",
        };
        Self {
            exit_code: 1,
            code,
            message: error.to_string(),
        }
    }
}

fn permission_error_to_cli(error: impl Display) -> CliError {
    CliError::operation(error)
}

pub(crate) fn selected_permission_profile(
    cli: &Cli,
    paths: &VaultPaths,
) -> Result<ResolvedPermissionProfile, CliError> {
    vulcan_core::resolve_selected_permission_profile(paths, cli.permissions.as_deref())
        .map_err(permission_error_to_cli)
}

fn check_selected_permissions(cli: &Cli, paths: &VaultPaths) -> Result<(), CliError> {
    match vulcan_core::resolve_selected_permission_profile(paths, cli.permissions.as_deref()) {
        Err(error @ vulcan_core::PermissionError::DeviceProfileUnavailable { .. }) => {
            Err(permission_error_to_cli(error))
        }
        _ => Ok(()),
    }
}

pub(crate) fn selected_permission_guard(
    cli: &Cli,
    paths: &VaultPaths,
) -> Result<ProfilePermissionGuard, CliError> {
    selected_permission_profile(cli, paths)
        .map(|selection| ProfilePermissionGuard::new(paths, selection))
}

pub(crate) fn selected_read_permission_filter(
    cli: &Cli,
    paths: &VaultPaths,
) -> Result<Option<PermissionFilter>, CliError> {
    Ok(restricted_read_filter(&selected_permission_guard(
        cli, paths,
    )?))
}

/// The guard's static read filter, or `None` when it grants every path.
pub(crate) fn restricted_read_filter(guard: &ProfilePermissionGuard) -> Option<PermissionFilter> {
    let filter = guard.read_filter();
    (!filter.path_permission().is_unrestricted()).then_some(filter)
}

const SCAN_PROGRESS_STEP: usize = 250;

#[derive(Clone, Copy)]
enum RefreshTarget {
    Command,
    Browse,
}

#[derive(Clone, Copy)]
pub(crate) struct AnsiPalette {
    enabled: bool,
}

impl AnsiPalette {
    pub(crate) fn new(enabled: bool) -> Self {
        Self { enabled }
    }

    pub(crate) fn bold(self, text: &str) -> String {
        self.wrap("1", text)
    }

    pub(crate) fn cyan(self, text: &str) -> String {
        self.wrap("36", text)
    }

    pub(crate) fn green(self, text: &str) -> String {
        self.wrap("32", text)
    }

    pub(crate) fn yellow(self, text: &str) -> String {
        self.wrap("33", text)
    }

    pub(crate) fn red(self, text: &str) -> String {
        self.wrap("31", text)
    }

    pub(crate) fn dim(self, text: &str) -> String {
        self.wrap("2", text)
    }

    fn wrap(self, code: &str, text: &str) -> String {
        if self.enabled {
            format!("\x1b[{code}m{text}\x1b[0m")
        } else {
            text.to_string()
        }
    }
}

struct ScanProgressReporter {
    palette: AnsiPalette,
    started_at: Instant,
    last_phase: Option<ScanPhase>,
    next_checkpoint: usize,
}

impl ScanProgressReporter {
    fn new(use_color: bool) -> Self {
        Self {
            palette: AnsiPalette::new(use_color),
            started_at: Instant::now(),
            last_phase: None,
            next_checkpoint: SCAN_PROGRESS_STEP,
        }
    }

    fn record(&mut self, progress: &ScanProgress) {
        match progress.phase {
            ScanPhase::PreparingFiles => {
                if self.last_phase != Some(progress.phase) {
                    eprintln!(
                        "{} {} files for a {} scan...",
                        self.palette.cyan("Preparing"),
                        progress.discovered,
                        match progress.mode {
                            ScanMode::Full => "full",
                            ScanMode::Incremental => "incremental",
                        }
                    );
                    self.last_phase = Some(progress.phase);
                }
            }
            ScanPhase::ScanningFiles => {
                if progress.processed == 0 {
                    eprintln!(
                        "{} {} files; running {} scan...",
                        self.palette.cyan("Discovered"),
                        progress.discovered,
                        self.palette.bold(match progress.mode {
                            ScanMode::Full => "full",
                            ScanMode::Incremental => "incremental",
                        })
                    );
                    self.last_phase = Some(progress.phase);
                    self.next_checkpoint = SCAN_PROGRESS_STEP.min(progress.discovered.max(1));
                    return;
                }

                if progress.processed >= self.next_checkpoint
                    || progress.processed == progress.discovered
                {
                    let elapsed = self.started_at.elapsed();
                    let rate =
                        count_as_f64(progress.processed) / elapsed.as_secs_f64().max(f64::EPSILON);
                    let remaining = progress.discovered.saturating_sub(progress.processed);
                    eprintln!(
                        "{} {}/{} files: {} added, {} updated, {} unchanged, {} deleted | {} | {}",
                        self.palette.cyan("Scanned"),
                        self.palette.bold(&progress.processed.to_string()),
                        progress.discovered,
                        self.palette.green(&progress.added.to_string()),
                        self.palette.yellow(&progress.updated.to_string()),
                        progress.unchanged,
                        self.palette.red(&progress.deleted.to_string()),
                        self.palette.dim(&format!("{rate:.0} files/s")),
                        self.palette
                            .dim(&format!("ETA {}", format_eta(remaining, rate)))
                    );
                    while self.next_checkpoint <= progress.processed {
                        self.next_checkpoint += SCAN_PROGRESS_STEP;
                    }
                }
            }
            ScanPhase::RefreshingPropertyCatalog | ScanPhase::ResolvingLinks => {
                if self.last_phase != Some(progress.phase) {
                    eprintln!(
                        "{}...",
                        self.palette.cyan(match progress.phase {
                            ScanPhase::RefreshingPropertyCatalog => "Refreshing property catalog",
                            ScanPhase::ResolvingLinks => "Resolving links",
                            ScanPhase::PreparingFiles
                            | ScanPhase::ScanningFiles
                            | ScanPhase::Completed => unreachable!(),
                        })
                    );
                    self.last_phase = Some(progress.phase);
                }
            }
            ScanPhase::Completed => {}
        }
    }
}

struct SiteBuildProgressReporter {
    palette: AnsiPalette,
    started_at: Instant,
    last_phase: Option<SiteBuildPhase>,
    next_checkpoint: usize,
}

#[cfg(feature = "web")]
struct OutlinePublishProgressReporter {
    palette: AnsiPalette,
    last_phase: Option<OutlinePublishPhase>,
    verbosity: Verbosity,
    interactive: bool,
    compact_line_active: bool,
    last_compact_processed: Option<usize>,
}

#[cfg(feature = "web")]
struct OutlinePullProgressReporter {
    palette: AnsiPalette,
    last_phase: Option<OutlinePullPhase>,
}

#[cfg(feature = "web")]
impl OutlinePullProgressReporter {
    fn new(use_color: bool) -> Self {
        Self {
            palette: AnsiPalette::new(use_color),
            last_phase: None,
        }
    }

    fn record(&mut self, progress: &OutlinePullProgress) {
        if self.last_phase != Some(progress.phase) {
            let message = match progress.phase {
                OutlinePullPhase::ListingRemote => "Listing Outline documents...",
                OutlinePullPhase::Planning => "Planning Outline pull reconciliation...",
                OutlinePullPhase::Applying => "Applying pulled documents...",
                OutlinePullPhase::DownloadingAttachments => "Downloading Outline attachments...",
                OutlinePullPhase::Scanning => "Refreshing the vault index...",
                OutlinePullPhase::Completed => "Outline pull complete.",
            };
            eprintln!("{}", self.palette.cyan(message));
            self.last_phase = Some(progress.phase);
        }
        if let Some(path) = progress.current_path.as_deref() {
            let ordinal = progress.processed.saturating_add(1).min(progress.total);
            if progress.total <= 10 || ordinal == progress.total || ordinal.is_multiple_of(25) {
                eprintln!(
                    "{} {}/{} | {}",
                    self.palette.cyan("Processing"),
                    self.palette.bold(&ordinal.to_string()),
                    progress.total,
                    self.palette.dim(path),
                );
            }
        }
    }
}

#[cfg(feature = "web")]
impl OutlinePublishProgressReporter {
    fn new(use_color: bool, verbosity: Verbosity, interactive: bool) -> Self {
        Self {
            palette: AnsiPalette::new(use_color),
            last_phase: None,
            verbosity,
            interactive,
            compact_line_active: false,
            last_compact_processed: None,
        }
    }

    fn selecting(&self) {
        eprintln!("{}", self.palette.cyan("Selecting notes for Outline..."));
    }

    fn preparing(&self) {
        eprintln!(
            "{}",
            self.palette.cyan("Preparing Outline-compatible content...")
        );
    }

    fn record(&mut self, progress: &OutlinePublishProgress) {
        if self.last_phase != Some(progress.phase) {
            self.finish_compact_line();
            let message = match progress.phase {
                OutlinePublishPhase::Planning => "Reading Outline and planning reconciliation...",
                OutlinePublishPhase::ReconcilingDocuments => "Reconciling document hierarchy...",
                OutlinePublishPhase::UploadingAttachments => "Uploading attachments...",
                OutlinePublishPhase::UpdatingDocuments => "Updating document content...",
                OutlinePublishPhase::ArchivingDocuments => "Archiving removed documents...",
                OutlinePublishPhase::Completed => "Outline reconciliation complete.",
            };
            if progress.total > 0 && progress.phase != OutlinePublishPhase::Completed {
                let unit = match progress.phase {
                    OutlinePublishPhase::UploadingAttachments => "attachments",
                    OutlinePublishPhase::Planning
                    | OutlinePublishPhase::ReconcilingDocuments
                    | OutlinePublishPhase::UpdatingDocuments
                    | OutlinePublishPhase::ArchivingDocuments => "documents",
                    OutlinePublishPhase::Completed => unreachable!(),
                };
                eprintln!(
                    "{}",
                    self.palette.cyan(&format!(
                        "{} ({} {})...",
                        message.trim_end_matches("..."),
                        progress.total,
                        unit,
                    ))
                );
            } else {
                eprintln!("{}", self.palette.cyan(message));
            }
            self.last_phase = Some(progress.phase);
            self.last_compact_processed = None;
        }
        if self.verbosity.is_verbose() {
            let Some(path) = progress.current_path.as_deref() else {
                return;
            };
            let ordinal = progress.processed.saturating_add(1).min(progress.total);
            eprintln!(
                "{} {}/{} | {}",
                self.palette.cyan("Processing"),
                self.palette.bold(&ordinal.to_string()),
                progress.total,
                self.palette.dim(path),
            );
        } else if progress.current_path.is_none()
            && matches!(
                progress.phase,
                OutlinePublishPhase::ReconcilingDocuments
                    | OutlinePublishPhase::UploadingAttachments
                    | OutlinePublishPhase::UpdatingDocuments
                    | OutlinePublishPhase::ArchivingDocuments
            )
        {
            self.compact(progress.processed, progress.total);
        }
    }

    fn compact(&mut self, processed: usize, total: usize) {
        if total == 0 || self.last_compact_processed == Some(processed) {
            return;
        }
        self.last_compact_processed = Some(processed);
        let message = outline_publish_progress_counter(processed, total);
        if self.interactive {
            eprint!("\r  {}", self.palette.cyan(&message));
            let _ = IoWrite::flush(&mut io::stderr());
            self.compact_line_active = true;
        } else if should_print_outline_publish_progress_checkpoint(processed, total) {
            eprintln!("  {}", self.palette.cyan(&message));
        }
    }

    fn finish_compact_line(&mut self) {
        if self.compact_line_active {
            eprintln!();
            self.compact_line_active = false;
        }
    }
}

#[cfg(feature = "web")]
impl Drop for OutlinePublishProgressReporter {
    fn drop(&mut self) {
        self.finish_compact_line();
    }
}

#[cfg(feature = "web")]
fn outline_publish_progress_counter(processed: usize, total: usize) -> String {
    let bounded = processed.min(total);
    let percentage = bounded
        .saturating_mul(100)
        .checked_div(total)
        .unwrap_or(100);
    format!("Progress: {bounded}/{total} ({percentage}%)")
}

#[cfg(feature = "web")]
fn should_print_outline_publish_progress_checkpoint(processed: usize, total: usize) -> bool {
    processed == total || (processed > 0 && processed.is_multiple_of(25))
}

impl SiteBuildProgressReporter {
    fn new(use_color: bool) -> Self {
        Self {
            palette: AnsiPalette::new(use_color),
            started_at: Instant::now(),
            last_phase: None,
            next_checkpoint: 25,
        }
    }

    fn record(&mut self, progress: &SiteBuildProgress) {
        match progress.phase {
            SiteBuildPhase::Planning => {
                if self.last_phase != Some(progress.phase) {
                    eprintln!("{}", self.palette.cyan("Planning site build..."));
                    self.last_phase = Some(progress.phase);
                }
            }
            SiteBuildPhase::RenderingNotes => {
                if progress.processed == 0 {
                    eprintln!(
                        "{} {} note(s)...",
                        self.palette.cyan("Rendering"),
                        self.palette.bold(&progress.total.to_string()),
                    );
                    self.last_phase = Some(progress.phase);
                    self.next_checkpoint = 25.min(progress.total.max(1));
                    return;
                }

                if progress.processed >= self.next_checkpoint
                    || progress.processed == progress.total
                    || progress.total <= 10
                {
                    let elapsed = self.started_at.elapsed();
                    let rate =
                        count_as_f64(progress.processed) / elapsed.as_secs_f64().max(f64::EPSILON);
                    let current = progress.current_path.as_deref().unwrap_or_default();
                    eprintln!(
                        "{} {}/{} note(s) | {}{}",
                        self.palette.cyan("Rendered"),
                        self.palette.bold(&progress.processed.to_string()),
                        progress.total,
                        self.palette.dim(&format!("{rate:.1} notes/s")),
                        if current.is_empty() {
                            String::new()
                        } else {
                            format!(" | {}", self.palette.dim(current))
                        }
                    );
                    while self.next_checkpoint <= progress.processed {
                        self.next_checkpoint += 25;
                    }
                }
            }
            SiteBuildPhase::CopyingAssets => {
                self.report_stage_once(
                    "Writing note pages and copying static assets...",
                    progress.phase,
                );
            }
            SiteBuildPhase::WritingSearchIndex => {
                self.report_stage_once("Building search index...", progress.phase);
            }
            SiteBuildPhase::WritingGraph => {
                self.report_stage_once("Building graph export...", progress.phase);
            }
            SiteBuildPhase::WritingPages => {
                self.report_stage_once("Writing pages and manifests...", progress.phase);
            }
            SiteBuildPhase::Finalizing => {
                self.report_stage_once("Finalizing site output...", progress.phase);
            }
        }
    }

    fn report_stage_once(&mut self, message: &str, phase: SiteBuildPhase) {
        if self.last_phase != Some(phase) {
            eprintln!("{}", self.palette.cyan(message));
            self.last_phase = Some(phase);
        }
    }
}

fn color_enabled_for_terminal(is_tty: bool) -> bool {
    is_tty
        && std::env::var_os("NO_COLOR").is_none()
        && !std::env::var("TERM").is_ok_and(|value| value == "dumb")
}

fn resolve_use_color(mode: ColorMode, is_tty: bool) -> bool {
    match mode {
        ColorMode::Always => true,
        ColorMode::Never => false,
        ColorMode::Auto => color_enabled_for_terminal(is_tty),
    }
}

pub(crate) fn format_eta(remaining_units: usize, rate_per_second: f64) -> String {
    if remaining_units == 0 || rate_per_second <= f64::EPSILON {
        return "0s".to_string();
    }

    format_duration(Duration::from_secs_f64(
        count_as_f64(remaining_units) / rate_per_second,
    ))
}

fn format_duration(duration: Duration) -> String {
    let seconds = duration.as_secs_f64();
    if seconds < 1.0 {
        "<1s".to_string()
    } else if seconds < 60.0 {
        format!("{seconds:.1}s")
    } else if seconds < 3_600.0 {
        let minutes = (seconds / 60.0).floor();
        let remaining = seconds - (minutes * 60.0);
        format!("{minutes:.0}m {remaining:.0}s")
    } else {
        let hours = (seconds / 3_600.0).floor();
        let minutes = ((seconds - (hours * 3_600.0)) / 60.0).floor();
        format!("{hours:.0}h {minutes:.0}m")
    }
}

pub(crate) fn count_as_f64(value: usize) -> f64 {
    f64::from(u32::try_from(value).unwrap_or(u32::MAX))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResolvedExport {
    format: SavedExportFormat,
    path: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct BatchRunItemReport {
    name: String,
    kind: Option<SavedReportKind>,
    ok: bool,
    row_count: Option<usize>,
    export_format: Option<SavedExportFormat>,
    export_path: Option<String>,
    error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct BatchRunReport {
    total: usize,
    succeeded: usize,
    failed: usize,
    items: Vec<BatchRunItemReport>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct AutomationRunReport {
    actions: Vec<String>,
    reports: Option<BatchRunReport>,
    scan: Option<ScanSummary>,
    doctor_issues: Option<vulcan_core::DoctorSummary>,
    doctor_fix: Option<DoctorFixReport>,
    cache_verify: Option<CacheVerifyReport>,
    repair_fts: Option<RepairFtsReport>,
    issues_detected: bool,
}

type DataviewEvalReport = AppDataviewEvalReport;
type DataviewBlockResult = AppDataviewBlockResult;

#[derive(Debug, Clone, PartialEq, Eq)]
struct NoteEntryInsertion {
    updated: String,
    line_number: i64,
    change: RefactorChange,
}

pub(crate) use vulcan_app::bases::BasesCreateReport;

#[allow(clippy::large_enum_variant)]
enum SavedExecution {
    Search(SearchReport),
    Notes(NotesReport),
    Bases(BasesEvalReport),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct SavedReportDeleteReport {
    name: String,
    path: PathBuf,
    deleted: bool,
}

impl SavedExecution {
    fn kind(&self) -> SavedReportKind {
        match self {
            Self::Search(_) => SavedReportKind::Search,
            Self::Notes(_) => SavedReportKind::Notes,
            Self::Bases(_) => SavedReportKind::Bases,
        }
    }
}

fn stored_export_from_args(export: &ExportArgs) -> Result<Option<SavedExport>, CliError> {
    match (export.export, export.export_path.as_ref()) {
        (Some(format), Some(path)) => Ok(Some(SavedExport {
            format: saved_export_format(format),
            path: path_to_string(path)?,
        })),
        (None, None) => Ok(None),
        _ => Err(CliError::operation(
            "export flags require both --export and --export-path",
        )),
    }
}

fn saved_report_definition_from_create(
    cli: &Cli,
    command: &SavedCreateCommand,
) -> Result<SavedReportDefinition, CliError> {
    Ok(match command {
        SavedCreateCommand::Search {
            name,
            query,
            filters,
            mode,
            tag,
            path_prefix,
            has_property,
            sort,
            match_case,
            context_size,
            raw_query,
            fuzzy,
            description,
            export,
        } => SavedReportDefinition {
            name: name.clone(),
            description: description.clone(),
            fields: cli.fields.clone(),
            limit: cli.limit,
            export: stored_export_from_args(export)?,
            query: SavedReportQuery::Search {
                query: query.clone(),
                mode: cli_search_mode(*mode),
                tag: tag.clone(),
                path_prefix: path_prefix.clone(),
                has_property: has_property.clone(),
                filters: filters.clone(),
                context_size: *context_size,
                sort: sort.map(cli_search_sort),
                match_case: match_case.then_some(true),
                raw_query: *raw_query,
                fuzzy: *fuzzy,
            },
        },
        SavedCreateCommand::Notes {
            name,
            filters,
            sort,
            desc,
            description,
            export,
        } => SavedReportDefinition {
            name: name.clone(),
            description: description.clone(),
            fields: cli.fields.clone(),
            limit: cli.limit,
            export: stored_export_from_args(export)?,
            query: SavedReportQuery::Notes {
                filters: filters.clone(),
                sort_by: sort.clone(),
                sort_descending: *desc,
            },
        },
        SavedCreateCommand::Bases {
            name,
            file,
            description,
            export,
        } => SavedReportDefinition {
            name: name.clone(),
            description: description.clone(),
            fields: cli.fields.clone(),
            limit: cli.limit,
            export: stored_export_from_args(export)?,
            query: SavedReportQuery::Bases { file: file.clone() },
        },
    })
}

fn resolve_cli_export(export: &ExportArgs) -> Result<Option<ResolvedExport>, CliError> {
    match (export.export, export.export_path.as_ref()) {
        (Some(format), Some(path)) => Ok(Some(ResolvedExport {
            format: saved_export_format(format),
            path: resolve_relative_output_path(
                path,
                &std::env::current_dir().map_err(|error| CliError::io(&error))?,
            ),
        })),
        (None, None) => Ok(None),
        _ => Err(CliError::operation(
            "export flags require both --export and --export-path",
        )),
    }
}

fn resolve_saved_export(paths: &VaultPaths, export: &SavedExport) -> ResolvedExport {
    ResolvedExport {
        format: export.format,
        path: resolve_relative_output_path(Path::new(&export.path), paths.vault_root()),
    }
}

fn resolve_runtime_export(
    paths: &VaultPaths,
    definition: &SavedReportDefinition,
    override_export: &ExportArgs,
) -> Result<Option<ResolvedExport>, CliError> {
    if let Some(export) = resolve_cli_export(override_export)? {
        return Ok(Some(export));
    }

    definition
        .export
        .as_ref()
        .map(|export| Ok(resolve_saved_export(paths, export)))
        .transpose()
}

fn resolve_relative_output_path(path: &Path, base: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        base.join(path)
    }
}

fn path_to_string(path: &Path) -> Result<String, CliError> {
    path.to_str()
        .map(ToString::to_string)
        .ok_or_else(|| CliError::operation("export paths must be valid UTF-8"))
}

/// An unknown `[publish.outline.profiles.<name>]`, with close names.
fn unknown_outline_profile(config: &vulcan_core::VaultConfig, name: &str) -> CliError {
    CliError::operation(output::unknown_name_message(
        "Outline profile",
        name,
        config.publish.outline.profiles.keys().map(String::as_str),
        "profiles live under `[publish.outline.profiles.<name>]`",
    ))
}

/// An unknown `[integrations.routes.<name>]`, with close names.
fn unknown_integration_route(config: &vulcan_core::VaultConfig, name: &str) -> CliError {
    CliError::operation(output::unknown_name_message(
        "integration route",
        name,
        config.integrations.routes.keys().map(String::as_str),
        "`vulcan integration list` shows them",
    ))
}

pub(crate) fn slash_display_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

fn print_outline_diagnostics(diagnostics: &[vulcan_app::export::outline::OutlineDiagnostic]) {
    use vulcan_app::export::outline::OutlineDiagnosticKind;

    let mut block_references = BTreeMap::<(String, bool), Vec<_>>::new();
    let mut excluded_targets = BTreeMap::<(String, bool), Vec<_>>::new();
    for diagnostic in diagnostics {
        if diagnostic.kind == OutlineDiagnosticKind::UnsupportedLink && diagnostic.policy.is_some()
        {
            block_references
                .entry((
                    diagnostic
                        .source_path
                        .clone()
                        .unwrap_or_else(|| "<unknown>".to_string()),
                    diagnostic.is_warning(),
                ))
                .or_default()
                .push(diagnostic);
            continue;
        }
        if diagnostic.kind == OutlineDiagnosticKind::ExcludedTarget
            && diagnostic.excluded_target_policy.is_some()
        {
            excluded_targets
                .entry((
                    diagnostic
                        .source_path
                        .clone()
                        .unwrap_or_else(|| "<unknown>".to_string()),
                    diagnostic.is_warning(),
                ))
                .or_default()
                .push(diagnostic);
            continue;
        }
        print_outline_ungrouped_diagnostic(diagnostic);
    }
    for ((source_path, warning), grouped) in block_references {
        let level = if warning { "warning" } else { "error" };
        let count = grouped.len();
        let noun = if count == 1 { "link" } else { "links" };
        if warning {
            let rendering = outline_fallback_rendering(&grouped);
            eprintln!(
                "{level}: {count} Obsidian block-reference {noun} in {source_path} rendered as {rendering} for Outline"
            );
        } else {
            eprintln!(
                "{level}: {count} Obsidian block-reference {noun} in {source_path} cannot be represented by Outline"
            );
            eprintln!(
                "hint: rerun with --block-reference-policy annotated-text to preserve labels and destinations, plain-text for labels only, or custom with --link-transform"
            );
        }
        for diagnostic in grouped.iter().take(3) {
            if let (Some(line), Some(column), Some(target)) = (
                diagnostic.line,
                diagnostic.column,
                diagnostic.target.as_deref(),
            ) {
                eprintln!("  {source_path}:{line}:{column}: {target}");
            }
        }
        if count > 3 {
            eprintln!("  ... and {} more", count - 3);
        }
    }
    for ((source_path, warning), grouped) in excluded_targets {
        let level = if warning { "warning" } else { "error" };
        let count = grouped.len();
        let noun = if count == 1 { "link" } else { "links" };
        if warning {
            let rendering = outline_fallback_rendering(&grouped);
            eprintln!(
                "{level}: {count} {noun} in {source_path} to notes outside the publication query rendered as {rendering} for Outline"
            );
        } else {
            eprintln!(
                "{level}: {count} {noun} in {source_path} resolve to notes outside the publication query"
            );
            eprintln!(
                "hint: rerun with --excluded-target-policy annotated-text to preserve labels and destinations, plain-text for labels only, or custom with --link-transform"
            );
        }
        for diagnostic in grouped.iter().take(3) {
            if let (Some(line), Some(column), Some(target)) = (
                diagnostic.line,
                diagnostic.column,
                diagnostic.target.as_deref(),
            ) {
                eprintln!("  {source_path}:{line}:{column}: {target}");
            }
        }
        if count > 3 {
            eprintln!("  ... and {} more", count - 3);
        }
    }
}

fn print_outline_ungrouped_diagnostic(diagnostic: &vulcan_app::export::outline::OutlineDiagnostic) {
    use vulcan_app::export::outline::OutlineDiagnosticKind;

    let level = if diagnostic.is_warning() {
        "warning"
    } else {
        "error"
    };
    if diagnostic.kind == OutlineDiagnosticKind::TransformFailure {
        if let (Some(source_path), Some(line), Some(column)) = (
            diagnostic.source_path.as_deref(),
            diagnostic.line,
            diagnostic.column,
        ) {
            eprintln!(
                "{level}: {source_path}:{line}:{column}: {}",
                diagnostic.message
            );
            return;
        }
    }
    eprintln!("{level}: {}", diagnostic.message);
}

fn outline_fallback_rendering(
    diagnostics: &[&vulcan_app::export::outline::OutlineDiagnostic],
) -> &'static str {
    use vulcan_app::export::outline::OutlineDiagnosticAction;

    if diagnostics.iter().any(|diagnostic| {
        diagnostic.action == Some(OutlineDiagnosticAction::RenderedCustomTransform)
    }) {
        "custom text"
    } else if diagnostics
        .iter()
        .any(|diagnostic| diagnostic.action == Some(OutlineDiagnosticAction::RenderedAnnotatedText))
    {
        "annotated text"
    } else {
        "plain text"
    }
}

fn outline_export_request<'a>(
    profile_name: &str,
    profile: &'a vulcan_core::config::OutlinePublishProfileConfig,
    read_filter: Option<&'a PermissionFilter>,
) -> Result<ExportContentRequest<'a>, CliError> {
    let request = ExportContentRequest {
        query: profile.query.as_deref(),
        query_json: profile.query_json.as_deref(),
        selection: profile.selection.as_ref(),
        read_filter,
        transforms: profile.content_transform_rules.as_deref(),
        evaluation: None,
        audience: None,
    };
    let source_count = usize::from(request.query.is_some())
        + usize::from(request.query_json.is_some())
        + usize::from(request.selection.is_some());
    if source_count != 1 {
        return Err(CliError::operation(format!(
            "Outline profile `{profile_name}` must set exactly one of `query`, `query_json`, or `selection`"
        )));
    }
    Ok(request)
}

/// How an Outline profile's publication is gated; see
/// [`prepare_outline_profile_publication`].
#[derive(Clone, Default)]
struct OutlineProfileGate<'a> {
    /// The integration route's own `permissions`, which must agree with the
    /// profile's.
    route_permissions: Option<&'a str>,
    remote_base_url: Option<&'a str>,
    skip_violations: bool,
    dry_run: bool,
    /// Notes other routes pulled into the vault from the same collection,
    /// by path, with their `/doc/<id>` link targets.
    external_documents: BTreeMap<String, String>,
}

struct OutlineProfilePublication {
    publication: vulcan_app::export::outline::OutlinePublicationPlan,
    audience: Option<PublicationAudience>,
    gate: Option<vulcan_app::publication::PublicationGateReport>,
}

/// Select, gate, prepare, and plan an Outline profile's publication. With a
/// bound (or selected) permission profile the run goes through
/// [`gate_publication_selection`], links to notes the audience cannot read
/// are redacted, and excluded targets default to the `redact` policy.
/// A note both pushed by this profile and pulled by a route of the same
/// collection would have two owners overwriting each other; name them.
#[cfg(feature = "web")]
fn doubly_owned_outline_refusal(
    profile: &str,
    publication: &vulcan_app::export::outline::OutlinePublicationPlan,
    route_pulled: &BTreeMap<String, (String, String)>,
) -> Option<String> {
    let doubly_owned = publication
        .documents
        .iter()
        .filter_map(|document| {
            route_pulled.get(&document.source_path).map(|(route, _)| {
                format!("\n  {} (pulled by route `{route}`)", document.source_path)
            })
        })
        .collect::<String>();
    (!doubly_owned.is_empty()).then(|| {
        format!(
            "Outline profile `{profile}` selects notes that an integration route of the same collection pulls; leave them out of one of the two:{doubly_owned}"
        )
    })
}

/// Notes that pull or mirror routes for other Outline profiles of the same
/// collection have materialized, by vault path, with the route's name and
/// the remote document ID, so a publication links to them instead of
/// redacting the links, and refuses to push them itself. A route whose
/// state cannot be read is skipped: its notes are then treated as excluded,
/// which only removes links.
#[cfg(feature = "web")]
fn route_pulled_outline_documents(
    paths: &VaultPaths,
    config: &vulcan_core::VaultConfig,
    profile: &str,
    collection_id: &str,
) -> BTreeMap<String, (String, String)> {
    let mut documents = BTreeMap::new();
    for (name, route) in &config.integrations.routes {
        if route.profile == profile
            || route.direction == vulcan_core::config::IntegrationRouteDirectionConfig::Push
        {
            continue;
        }
        let same_collection = config
            .publish
            .outline
            .profiles
            .get(&route.profile)
            .and_then(|outline| outline.collection_id.as_deref())
            == Some(collection_id);
        if !same_collection {
            continue;
        }
        if let Ok(pulled) =
            vulcan_app::pull::outline::load_outline_pulled_paths(paths, name, collection_id)
        {
            documents.extend(
                pulled
                    .into_iter()
                    .map(|(path, remote_id)| (path, (name.clone(), remote_id))),
            );
        }
    }
    documents
}

fn prepare_outline_profile_publication(
    cli: &Cli,
    paths: &VaultPaths,
    profile: &str,
    profile_config: &vulcan_core::config::OutlinePublishProfileConfig,
    read_filter: Option<&PermissionFilter>,
    gate_options: OutlineProfileGate<'_>,
) -> Result<OutlineProfilePublication, CliError> {
    let bound_permissions = match (
        gate_options.route_permissions,
        profile_config.permissions.as_deref(),
    ) {
        (Some(route), Some(bound)) if route.trim() != bound.trim() => {
            return Err(CliError::operation(format!(
                "integration route permissions `{route}` disagree with Outline profile `{profile}` permissions `{bound}`"
            )));
        }
        (route, bound) => route.or(bound),
    };
    let audience =
        PublicationAudience::resolve(paths, bound_permissions, cli.permissions.as_deref())
            .map_err(CliError::operation)?;
    let read_filter = audience
        .as_ref()
        .map_or(read_filter, |audience| Some(audience.filter()));
    let request = outline_export_request(profile, profile_config, read_filter)?;
    let collection_title = profile_config
        .collection_title
        .as_deref()
        .unwrap_or(profile);
    let markdown_options = OutlineMarkdownOptions {
        remove_toc: profile_config.remove_toc.unwrap_or(false),
    };
    let mut publication_options = outline_publication_options(paths, profile_config)?;
    publication_options.external_documents = gate_options.external_documents;
    let (prepared, gate) = if let Some(audience) = audience.as_ref() {
        let gated = gate_publication_selection(
            paths,
            audience,
            PublicationSource {
                query: request.query,
                query_json: request.query_json,
                selection: request.selection,
            },
            GateOptions {
                target: "outline",
                profile,
                remote_base_url: gate_options.remote_base_url,
                skip_violations: gate_options.skip_violations,
                dry_run: gate_options.dry_run,
            },
        )
        .map_err(CliError::operation)?;
        if profile_config.excluded_target_policy.is_none() {
            publication_options.excluded_target_policy = OutlineExcludedTargetPolicyConfig::Redact;
        }
        let redaction = publication_options.redaction.clone();
        let prepared = prepare_audience_outline_export_data(
            paths,
            &gated.report,
            ExportAudience {
                audience,
                redaction: &redaction,
            },
            request.transforms,
            markdown_options,
        )
        .map_err(CliError::operation)?;
        (prepared, Some(gated.gate))
    } else {
        let query_report = execute_export_selection(
            paths,
            request.query,
            request.query_json,
            request.selection,
            request.read_filter,
        )
        .map_err(CliError::operation)?;
        let prepared = prepare_outline_export_data(
            paths,
            &query_report,
            request.read_filter,
            request.transforms,
            markdown_options,
        )
        .map_err(CliError::operation)?;
        (prepared, None)
    };
    let publication = plan_outline_publication_with_options(
        paths,
        collection_title,
        &prepared.notes,
        &prepared.links,
        publication_options,
    )
    .map_err(CliError::operation)?;
    Ok(OutlineProfilePublication {
        publication,
        audience,
        gate,
    })
}

#[cfg(feature = "web")]
#[allow(clippy::too_many_lines)]
fn run_publish_command(
    cli: &Cli,
    paths: &VaultPaths,
    command: &PublishCommand,
    read_filter: Option<&PermissionFilter>,
    use_stderr_color: bool,
    adoption_profile: Option<&str>,
    route_permissions: Option<&str>,
) -> Result<(), CliError> {
    let PublishCommand::Outline {
        profile,
        dry_run,
        overwrite_conflicts,
        overwrite_conflict,
        adopt_pulled,
        adopt_pulled_from,
        adopt_map,
        adopt_unmanaged,
        interactive,
        create_collection,
        skip_violations,
    } = command;
    if *interactive
        && (cli.output != OutputFormat::Human
            || !io::stdin().is_terminal()
            || !io::stderr().is_terminal())
    {
        return Err(CliError::operation(
            "interactive Outline conflict handling requires human output and terminal stdin/stderr",
        ));
    }
    let loaded = load_vault_config(paths);
    let profile_config = loaded
        .config
        .publish
        .outline
        .profiles
        .get(profile)
        .ok_or_else(|| unknown_outline_profile(&loaded.config, profile))?;
    let required = |value: &Option<String>, name: &str| {
        value
            .as_deref()
            .filter(|value| !value.trim().is_empty())
            .map(str::to_string)
            .ok_or_else(|| {
                CliError::operation(format!(
                    "Outline publish profile `{profile}` requires `{name}`"
                ))
            })
    };
    let base_url = required(&profile_config.base_url, "base_url")?;
    let token_env = required(&profile_config.token_env, "token_env")?;
    let token = std::env::var(&token_env).map_err(|_| {
        CliError::operation(format!(
            "Outline token environment variable `{token_env}` is not set"
        ))
    })?;
    let collection_title = profile_config
        .collection_title
        .as_deref()
        .unwrap_or(profile);
    let mut progress =
        (cli.output == OutputFormat::Human && !cli.verbosity().is_quiet()).then(|| {
            OutlinePublishProgressReporter::new(
                use_stderr_color,
                cli.verbosity(),
                io::stderr().is_terminal(),
            )
        });
    if let Some(progress) = progress.as_ref() {
        progress.selecting();
    }
    let route_pulled =
        profile_config
            .collection_id
            .as_deref()
            .map_or_else(BTreeMap::new, |collection_id| {
                route_pulled_outline_documents(paths, &loaded.config, profile, collection_id)
            });
    let OutlineProfilePublication {
        publication,
        audience,
        gate,
    } = prepare_outline_profile_publication(
        cli,
        paths,
        profile,
        profile_config,
        read_filter,
        OutlineProfileGate {
            route_permissions,
            remote_base_url: Some(&base_url),
            skip_violations: *skip_violations,
            dry_run: *dry_run,
            external_documents: route_pulled
                .iter()
                .map(|(path, (_, remote_id))| (path.clone(), format!("/doc/{remote_id}")))
                .collect(),
        },
    )?;
    if let Some(message) = doubly_owned_outline_refusal(profile, &publication, &route_pulled) {
        return Err(CliError::operation(message));
    }
    if let Some(progress) = progress.as_ref() {
        progress.preparing();
    }
    let retained_paths = gate
        .as_ref()
        .map_or_else(Vec::new, |gate| gate.skipped.clone());
    let client = HttpOutlineClient::new(
        &base_url,
        token,
        Duration::from_secs(profile_config.timeout_seconds.unwrap_or(30).clamp(1, 300)),
        profile_config.max_retries.unwrap_or(3),
        profile_config.page_size.unwrap_or(100),
    )
    .map_err(CliError::operation)?;
    let (collection_id, provision) = match profile_config
        .collection_id
        .as_deref()
        .filter(|value| !value.trim().is_empty())
    {
        Some(collection_id) => (collection_id.to_string(), None),
        None if *create_collection || profile_config.auto_create_collection.unwrap_or(false) => {
            if *dry_run {
                return Err(CliError::operation(format!(
                    "Outline profile `{profile}` has no collection_id; dry-run cannot create or inspect the collection. Run `vulcan outline collections create {profile} {collection_title:?} --dry-run`, then run a live publish or collection create."
                )));
            }
            let provision = provision_outline_profile_collection(
                paths,
                &client,
                profile,
                &OutlineCollectionCreate {
                    name: collection_title.to_string(),
                    ..OutlineCollectionCreate::default()
                },
                false,
                false,
            )
            .map_err(CliError::operation)?;
            let collection_id = provision
                .collection
                .as_ref()
                .map(|collection| collection.id.clone())
                .ok_or_else(|| CliError::operation("Outline collection creation returned no UUID"))?;
            if cli.output == OutputFormat::Human && !cli.verbosity().is_quiet() {
                eprintln!(
                    "Created Outline collection `{}` ({collection_id}) and saved it to {}.",
                    collection_title, provision.config_path
                );
            }
            (collection_id, Some(provision))
        }
        None => {
            return Err(CliError::operation(format!(
                "Outline publish profile `{profile}` requires `collection_id`; set `auto_create_collection = true` or pass --create-collection"
            )))
        }
    };
    let conflict_policy = outline_conflict_policy(*overwrite_conflicts, overwrite_conflict)
        .retaining_paths(retained_paths.iter().cloned());
    let publish_options = OutlinePublishOptions {
        adopt_pull_bindings: if *adopt_pulled {
            let pull_profile = adopt_pulled_from
                .as_deref()
                .or(adoption_profile)
                .unwrap_or(profile);
            let bindings = load_outline_pulled_bindings(paths, pull_profile, &collection_id)
                .map_err(CliError::operation)?;
            match adopt_map {
                Some(map_path) => {
                    let source = fs::read_to_string(map_path).map_err(|error| {
                        CliError::operation(format!(
                            "failed to read adoption map {}: {error}",
                            map_path.display()
                        ))
                    })?;
                    let map = vulcan_app::pull::outline::parse_outline_adoption_map(&source)
                        .map_err(CliError::operation)?;
                    vulcan_app::pull::outline::remap_outline_pulled_bindings(bindings, &map)
                        .map_err(CliError::operation)?
                }
                None => bindings,
            }
        } else {
            Vec::new()
        },
        adopt_unmanaged: *adopt_unmanaged,
    };
    let mut report = publish_outline_with_options_and_progress(
        paths,
        &client,
        profile,
        &collection_id,
        &publication,
        *dry_run,
        &conflict_policy,
        &publish_options,
        |event| {
            if let Some(progress) = progress.as_mut() {
                progress.record(event);
            }
        },
    )
    .map_err(CliError::operation)?;
    if *interactive && report.conflicts > 0 {
        let approved = {
            let stdin = io::stdin();
            let mut input = stdin.lock();
            let stderr = io::stderr();
            let mut output = stderr.lock();
            prompt_outline_conflicts(&report.plan.actions, &mut input, &mut output)?
        };
        if let Some(paths_to_overwrite) = approved {
            let reviewed_policy = OutlineConflictPolicy::overwrite_paths(paths_to_overwrite)
                .retaining_paths(retained_paths.iter().cloned());
            report = publish_outline_with_options_and_progress(
                paths,
                &client,
                profile,
                &collection_id,
                &publication,
                false,
                &reviewed_policy,
                &publish_options,
                |event| {
                    if let Some(progress) = progress.as_mut() {
                        progress.record(event);
                    }
                },
            )
            .map_err(CliError::operation)?;
        }
    }
    report.collection_provision = provision;
    report.permissions = audience.as_ref().map(PublicationAudience::summary);
    report.gate = gate;
    print_outline_publish_report(cli.output, &report, cli.verbosity())
}

#[cfg(feature = "web")]
#[allow(clippy::too_many_lines)]
fn run_outline_command(
    cli: &Cli,
    paths: &VaultPaths,
    command: &OutlineCommand,
) -> Result<(), CliError> {
    let OutlineCommand::Collections { command } = command;
    let profile_name = match command {
        OutlineCollectionsCommand::List { profile, .. }
        | OutlineCollectionsCommand::Show { profile, .. }
        | OutlineCollectionsCommand::Create { profile, .. }
        | OutlineCollectionsCommand::Update { profile, .. }
        | OutlineCollectionsCommand::Archive { profile, .. }
        | OutlineCollectionsCommand::Restore { profile, .. }
        | OutlineCollectionsCommand::Bind { profile, .. } => profile,
    };
    let loaded = load_vault_config(paths);
    let profile = loaded
        .config
        .publish
        .outline
        .profiles
        .get(profile_name)
        .ok_or_else(|| unknown_outline_profile(&loaded.config, profile_name))?;
    let required = |value: &Option<String>, name: &str| {
        value
            .as_deref()
            .filter(|value| !value.trim().is_empty())
            .map(str::to_string)
            .ok_or_else(|| {
                CliError::operation(format!(
                    "Outline publish profile `{profile_name}` requires `{name}`"
                ))
            })
    };
    let base_url = required(&profile.base_url, "base_url")?;
    let token_env = required(&profile.token_env, "token_env")?;
    let token = std::env::var(&token_env).map_err(|_| {
        CliError::operation(format!(
            "Outline token environment variable `{token_env}` is not set"
        ))
    })?;
    let client = HttpOutlineClient::new(
        &base_url,
        token,
        Duration::from_secs(profile.timeout_seconds.unwrap_or(30).clamp(1, 300)),
        profile.max_retries.unwrap_or(3),
        profile.page_size.unwrap_or(100),
    )
    .map_err(CliError::operation)?;

    match command {
        OutlineCollectionsCommand::List {
            query, archived, ..
        } => {
            let collections = client
                .list_collections(query.as_deref(), *archived)
                .map_err(CliError::operation)?;
            print_outline_collections(cli.output, &collections, &ListOutputControls::from_cli(cli))
        }
        OutlineCollectionsCommand::Show { collection_id, .. } => {
            let collection = client
                .collection_info(collection_id)
                .map_err(CliError::operation)?;
            print_outline_collection(cli.output, &collection)
        }
        OutlineCollectionsCommand::Create {
            name,
            description,
            icon,
            color,
            permission,
            sharing,
            no_bind_profile,
            replace_profile_collection,
            dry_run,
            ..
        } => {
            let request = OutlineCollectionCreate {
                name: name.clone(),
                description: description.clone(),
                icon: icon.clone(),
                color: color.clone(),
                permission: permission.map(|value| value.as_outline_value().to_string()),
                sharing: *sharing,
            };
            validate_outline_collection_create(&request).map_err(CliError::operation)?;
            if *no_bind_profile {
                if *dry_run {
                    print_outline_mutation_plan(cli.output, "create", None, &request)
                } else {
                    let collection = client
                        .create_collection(&request)
                        .map_err(CliError::operation)?;
                    print_outline_collection(cli.output, &collection)
                }
            } else {
                let report = provision_outline_profile_collection(
                    paths,
                    &client,
                    profile_name,
                    &request,
                    *replace_profile_collection,
                    *dry_run,
                )
                .map_err(CliError::operation)?;
                match cli.output {
                    OutputFormat::Json => print_json(&report),
                    OutputFormat::Human | OutputFormat::Markdown => {
                        if let Some(collection) = &report.collection {
                            println!(
                                "Created Outline collection `{}` ({}) and saved collection_id to {}.",
                                collection.name, collection.id, report.config_path
                            );
                        } else {
                            println!(
                                "Would create Outline collection `{}` and save its UUID to {}.",
                                report.requested_name, report.config_path
                            );
                        }
                        Ok(())
                    }
                }
            }
        }
        OutlineCollectionsCommand::Update {
            collection_id,
            name,
            description,
            clear_description,
            icon,
            clear_icon,
            color,
            clear_color,
            permission,
            clear_permission,
            sharing,
            dry_run,
            ..
        } => {
            let request = OutlineCollectionUpdate {
                name: name.clone(),
                description: optional_nullable(description.as_ref(), *clear_description),
                icon: optional_nullable(icon.as_ref(), *clear_icon),
                color: optional_nullable(color.as_ref(), *clear_color),
                permission: if *clear_permission {
                    Some(Value::Null)
                } else {
                    permission.map(|value| Value::String(value.as_outline_value().to_string()))
                },
                sharing: *sharing,
            };
            validate_outline_collection_update(&request).map_err(CliError::operation)?;
            if *dry_run {
                print_outline_mutation_plan(cli.output, "update", Some(collection_id), &request)
            } else {
                let collection = client
                    .update_collection(collection_id, &request)
                    .map_err(CliError::operation)?;
                print_outline_collection(cli.output, &collection)
            }
        }
        OutlineCollectionsCommand::Archive {
            collection_id,
            allow_bound,
            dry_run,
            ..
        } => {
            let bound_profiles = outline_profiles_for_collection(paths, collection_id);
            if !*allow_bound && !bound_profiles.is_empty() {
                return Err(CliError::operation(format!(
                    "Outline collection `{collection_id}` is referenced by profile(s) {}; unbind them or pass --allow-bound",
                    bound_profiles.join(", ")
                )));
            }
            if *dry_run {
                print_outline_mutation_plan(cli.output, "archive", Some(collection_id), &json!({}))
            } else {
                let collection = client
                    .archive_collection(collection_id)
                    .map_err(CliError::operation)?;
                print_outline_collection(cli.output, &collection)
            }
        }
        OutlineCollectionsCommand::Restore {
            collection_id,
            dry_run,
            ..
        } => {
            if *dry_run {
                print_outline_mutation_plan(cli.output, "restore", Some(collection_id), &json!({}))
            } else {
                let collection = client
                    .restore_collection(collection_id)
                    .map_err(CliError::operation)?;
                print_outline_collection(cli.output, &collection)
            }
        }
        OutlineCollectionsCommand::Bind {
            collection_id,
            replace_profile_collection,
            dry_run,
            ..
        } => {
            client
                .collection_info(collection_id)
                .map_err(CliError::operation)?;
            let report = bind_outline_profile_collection(
                paths,
                profile_name,
                collection_id,
                *replace_profile_collection,
                *dry_run,
            )
            .map_err(CliError::operation)?;
            match cli.output {
                OutputFormat::Json => print_json(&report),
                OutputFormat::Human | OutputFormat::Markdown => {
                    println!(
                        "{} collection_id `{collection_id}` in {}.",
                        if *dry_run { "Would set" } else { "Set" },
                        report.config_path.display()
                    );
                    Ok(())
                }
            }
        }
    }
}

#[cfg(feature = "web")]
fn optional_nullable(value: Option<&String>, clear: bool) -> Option<Value> {
    if clear {
        Some(Value::Null)
    } else {
        value.cloned().map(Value::String)
    }
}

#[cfg(feature = "web")]
fn outline_profiles_for_collection(paths: &VaultPaths, collection_id: &str) -> Vec<String> {
    load_vault_config(paths)
        .config
        .publish
        .outline
        .profiles
        .into_iter()
        .filter_map(|(name, profile)| {
            (profile.collection_id.as_deref() == Some(collection_id)).then_some(name)
        })
        .collect()
}

#[cfg(feature = "web")]
fn print_outline_collections(
    output: OutputFormat,
    collections: &[OutlineRemoteCollection],
    controls: &ListOutputControls,
) -> Result<(), CliError> {
    let collections = paginated_items(collections, controls);
    match output {
        OutputFormat::Json => {
            let rows = collections
                .iter()
                .map(serde_json::to_value)
                .collect::<Result<Vec<_>, _>>()
                .map_err(CliError::operation)?
                .into_iter()
                .map(|row| select_fields(row, controls.fields.as_deref()))
                .collect::<Vec<_>>();
            print_json(&rows)
        }
        OutputFormat::Human | OutputFormat::Markdown => {
            for collection in collections {
                println!(
                    "{}\t{}\t{}{}",
                    collection.id,
                    collection.name,
                    collection.url.as_deref().unwrap_or("-"),
                    if collection.archived_at.is_some() {
                        "\tarchived"
                    } else {
                        ""
                    }
                );
            }
            Ok(())
        }
    }
}

#[cfg(feature = "web")]
fn print_outline_collection(
    output: OutputFormat,
    collection: &OutlineRemoteCollection,
) -> Result<(), CliError> {
    match output {
        OutputFormat::Json => print_json(collection),
        OutputFormat::Human | OutputFormat::Markdown => {
            println!("name\t{}", collection.name);
            println!("id\t{}", collection.id);
            println!("url\t{}", collection.url.as_deref().unwrap_or("-"));
            println!(
                "status\t{}",
                if collection.archived_at.is_some() {
                    "archived"
                } else {
                    "active"
                }
            );
            Ok(())
        }
    }
}

#[cfg(feature = "web")]
fn print_outline_mutation_plan(
    output: OutputFormat,
    action: &str,
    collection_id: Option<&str>,
    request: &impl Serialize,
) -> Result<(), CliError> {
    let report = json!({
        "action": action,
        "collection_id": collection_id,
        "request": request,
        "dry_run": true,
    });
    match output {
        OutputFormat::Json => print_json(&report),
        OutputFormat::Human | OutputFormat::Markdown => {
            println!(
                "Would {action} Outline collection{}.",
                collection_id.map_or_default(|id| format!(" `{id}`"))
            );
            Ok(())
        }
    }
}

#[cfg(not(feature = "web"))]
fn run_outline_command(
    _cli: &Cli,
    _paths: &VaultPaths,
    _command: &OutlineCommand,
) -> Result<(), CliError> {
    Err(CliError::operation(
        "Outline collection management requires the `web` feature",
    ))
}

#[cfg(not(feature = "web"))]
fn run_pull_command(
    _cli: &Cli,
    _paths: &VaultPaths,
    _command: &PullCommand,
    _use_stderr_color: bool,
    _route: Option<&vulcan_core::config::IntegrationRouteConfig>,
    _state_profile: Option<&str>,
) -> Result<(), CliError> {
    Err(CliError::operation(
        "Outline pulling requires the `web` feature",
    ))
}

/// Integration routes refuse to run on configuration that failed to parse,
/// or whose diagnostics concern the sections routes read (`integrations`,
/// `publish`, `permissions`, `folder_notes`), since a dropped section could
/// silently change what a route touches. Diagnostics about other sections,
/// such as untrusted embedding settings, do not block them. The refusal
/// names the diagnostics.
fn integration_config_refusal(diagnostics: &[vulcan_core::ConfigDiagnostic]) -> Option<String> {
    const SECTIONS: [&str; 4] = ["integrations", "publish", "permissions", "folder_notes"];
    let blocking = diagnostics
        .iter()
        .filter(|diagnostic| {
            diagnostic.kind == vulcan_core::ConfigDiagnosticKind::ParseFailure
                || SECTIONS
                    .iter()
                    .any(|section| diagnostic.message.contains(section))
        })
        .collect::<Vec<_>>();
    if blocking.is_empty() {
        return None;
    }
    let mut message =
        "cannot manage integration routes while configuration has diagnostics:".to_string();
    for diagnostic in blocking {
        message.push_str("\n  ");
        message.push_str(&diagnostic.path.display().to_string());
        message.push_str(": ");
        message.push_str(&diagnostic.message);
    }
    Some(message)
}

#[allow(clippy::too_many_lines)]
fn run_integration_command(
    cli: &Cli,
    paths: &VaultPaths,
    command: &IntegrationCommand,
) -> Result<(), CliError> {
    let loaded = load_vault_config(paths);
    if let Some(message) = integration_config_refusal(&loaded.diagnostics) {
        return Err(CliError::operation(message));
    }
    let palette = AnsiPalette::new(
        cli.output == OutputFormat::Human
            && resolve_use_color(cli.color, io::stdout().is_terminal()),
    );
    match command {
        IntegrationCommand::Binding { command } => {
            commands::bindings::handle_binding_command(cli, paths, &loaded.config, command)
        }
        IntegrationCommand::List => {
            let routes = list_integration_routes(&loaded.config);
            match cli.output {
                OutputFormat::Json => print_json(&routes),
                OutputFormat::Human | OutputFormat::Markdown => {
                    let runtimes = routes
                        .iter()
                        .map(|route| load_route_runtime_state(paths, &route.name))
                        .collect::<Result<Vec<_>, _>>()
                        .map_err(CliError::operation)?;
                    let rows = routes
                        .iter()
                        .zip(&runtimes)
                        .map(|(route, runtime)| commands::integration::RouteRow {
                            route,
                            runtime: runtime.as_ref(),
                            applies_here: route_applies_on_this_device(&route.config),
                        })
                        .collect::<Vec<_>>();
                    print!(
                        "{}",
                        commands::integration::render_route_list(&rows, cli.output, palette)
                    );
                    Ok(())
                }
            }
        }
        IntegrationCommand::Show { name } => {
            let route = integration_route(&loaded.config, name)
                .ok_or_else(|| unknown_integration_route(&loaded.config, name))?;
            match cli.output {
                OutputFormat::Json => print_json(&route),
                OutputFormat::Human | OutputFormat::Markdown => {
                    let runtime =
                        load_route_runtime_state(paths, name).map_err(CliError::operation)?;
                    print!(
                        "{}",
                        commands::integration::render_route_show(
                            &commands::integration::RouteRow {
                                route: &route,
                                runtime: runtime.as_ref(),
                                applies_here: route_applies_on_this_device(&route.config),
                            },
                            palette,
                        )
                    );
                    Ok(())
                }
            }
        }
        IntegrationCommand::Validate { name } => {
            if let Some(name) = name {
                if integration_route(&loaded.config, name).is_none() {
                    return Err(unknown_integration_route(&loaded.config, name));
                }
            }
            let mut report = validate_integration_routes(&loaded.config);
            if let Some(name) = name {
                report
                    .diagnostics
                    .retain(|diagnostic| diagnostic.route == *name);
                report.route_count = 1;
                report.valid = report
                    .diagnostics
                    .iter()
                    .all(|diagnostic| diagnostic.severity != RouteDiagnosticSeverity::Error);
            }
            match cli.output {
                OutputFormat::Json => print_json(&report)?,
                OutputFormat::Human | OutputFormat::Markdown => {
                    print!(
                        "{}",
                        commands::integration::render_route_validation(
                            &report.diagnostics,
                            report.route_count,
                            palette,
                        )
                    );
                }
            }
            if report.valid {
                Ok(())
            } else {
                Err(CliError::issues("integration route validation failed"))
            }
        }
        IntegrationCommand::Plan { name } => {
            run_configured_integration_route(cli, paths, &loaded.config, name, true, false, true)
        }
        IntegrationCommand::Run {
            name,
            all,
            scheduled,
            dry_run,
            interactive,
            no_commit,
        } => {
            let names = if *all {
                loaded
                    .config
                    .integrations
                    .routes
                    .iter()
                    .filter(|(_, route)| route.enabled)
                    .filter(|(_, route)| *dry_run || route_applies_on_this_device(route))
                    .map(|(name, _)| name.clone())
                    .collect::<Vec<_>>()
            } else if *scheduled {
                let now = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map_err(CliError::operation)?
                    .as_secs();
                let mut due = Vec::new();
                for (name, route) in &loaded.config.integrations.routes {
                    let Some(schedule) = route.schedule.as_deref().filter(|_| route.enabled) else {
                        continue;
                    };
                    if !*dry_run && !route_applies_on_this_device(route) {
                        continue;
                    }
                    let runtime =
                        load_route_runtime_state(paths, name).map_err(CliError::operation)?;
                    if route_is_due(
                        schedule,
                        runtime.and_then(|state| state.last_successful_unix_seconds),
                        now,
                    ) {
                        due.push(name.clone());
                    }
                }
                due
            } else {
                vec![name
                    .clone()
                    .expect("clap requires a route name, --all, or --scheduled")]
            };
            let skipped_elsewhere = if *dry_run {
                Vec::new()
            } else {
                loaded
                    .config
                    .integrations
                    .routes
                    .iter()
                    .filter(|(_, route)| route.enabled && !route_applies_on_this_device(route))
                    .map(|(name, _)| name.clone())
                    .collect::<Vec<_>>()
            };
            if names.is_empty() && *all && !skipped_elsewhere.is_empty() {
                // Every enabled route belongs to another device: a successful no-op, like an
                // empty scheduled batch, so the same timer can run on every device.
                if cli.output == OutputFormat::Json {
                    print_json(&json!({
                        "all": true,
                        "ran": [],
                        "skipped_owned_elsewhere": skipped_elsewhere,
                    }))?;
                } else {
                    println!("No enabled integration routes apply on this device.");
                }
                return Ok(());
            }
            if names.is_empty() {
                if *scheduled {
                    if cli.output == OutputFormat::Json {
                        print_json(&json!({"scheduled": true, "due": []}))?;
                    } else {
                        println!("No scheduled integration routes are due.");
                    }
                    return Ok(());
                }
                return Err(CliError::operation("no enabled integration routes to run"));
            }
            for name in names {
                run_configured_integration_route(
                    cli,
                    paths,
                    &loaded.config,
                    &name,
                    *dry_run,
                    *interactive,
                    *no_commit,
                )?;
            }
            Ok(())
        }
        IntegrationCommand::Status { name }
            if loaded
                .config
                .integrations
                .routes
                .get(name)
                .is_some_and(|route| route.connector.is_reference_source()) =>
        {
            let route = &loaded.config.integrations.routes[name];
            let runtime = load_route_runtime_state(paths, name).map_err(CliError::operation)?;
            let guard = selected_permission_guard(cli, paths)?;
            let source = vulcan_app::pim::list_sources(paths, &loaded.config, &guard)
                .map_err(CliError::operation)?
                .into_iter()
                .find(|source| source.name == *name);
            let report = json!({
                "route": name,
                "connector": route.connector,
                "enabled": route.enabled,
                "direction": route.direction,
                "authority": route.authority,
                "schedule": route.schedule.as_deref(),
                "runtime": &runtime,
                "source": &source,
            });
            match cli.output {
                OutputFormat::Json => print_json(&report),
                OutputFormat::Human | OutputFormat::Markdown => {
                    println!(
                        "Route: {name} ({} reference source)",
                        route.connector.as_str()
                    );
                    println!("Enabled: {}", route.enabled);
                    if let Some(source) = source {
                        println!("Events: {}", source.events);
                        if let Some(error) = source.last_error {
                            println!("Last error: {error}");
                        }
                    }
                    match runtime.and_then(|runtime| runtime.last_run) {
                        Some(run) => println!("Last run: {} ({})", run.operation_id, run.outcome),
                        None => println!("Last run: never"),
                    }
                    Ok(())
                }
            }
        }
        IntegrationCommand::Status { name } => {
            let (route, collection_id, destination) =
                configured_outline_route(&loaded.config, name)?;
            let runtime = load_route_runtime_state(paths, name).map_err(CliError::operation)?;
            let bindings = load_outline_pulled_bindings(paths, name, collection_id)
                .map_err(CliError::operation)?;
            let conflicts = destination
                .map(|destination| {
                    outline_pull_conflict_status(paths, name, collection_id, destination)
                })
                .transpose()
                .map_err(CliError::operation)?;
            let report = json!({
                "route": name,
                "enabled": route.enabled,
                "direction": route.direction,
                "authority": route.authority,
                "schedule": route.schedule.as_deref(),
                "runtime": &runtime,
                "binding_count": bindings.len(),
                "conflicts": &conflicts,
            });
            match cli.output {
                OutputFormat::Json => print_json(&report),
                OutputFormat::Human | OutputFormat::Markdown => {
                    print!(
                        "{}",
                        commands::integration::render_route_status(
                            &commands::integration::RouteStatus {
                                name,
                                config: route,
                                runtime: runtime.as_ref(),
                                binding_count: bindings.len(),
                                conflict_files: conflicts
                                    .as_ref()
                                    .map(|conflicts| conflicts.found_conflict_files),
                                incomplete_operation: conflicts.as_ref().and_then(|conflicts| {
                                    conflicts.incomplete_operation_id.as_deref()
                                }),
                            },
                            palette,
                        )
                    );
                    Ok(())
                }
            }
        }
        IntegrationCommand::Bindings { name } => {
            let (_route, collection_id, destination) =
                configured_outline_route(&loaded.config, name)?;
            let bindings = load_outline_pulled_bindings(paths, name, collection_id)
                .map_err(CliError::operation)?;
            match cli.output {
                OutputFormat::Json => print_json(&bindings),
                OutputFormat::Human | OutputFormat::Markdown => {
                    let pairs = bindings
                        .iter()
                        .map(|binding| {
                            (
                                binding.remote_document_id.clone(),
                                binding.local_path.clone(),
                            )
                        })
                        .collect::<Vec<_>>();
                    print!(
                        "{}",
                        commands::integration::render_route_bindings(
                            name,
                            destination,
                            &pairs,
                            cli.output,
                            palette,
                        )
                    );
                    Ok(())
                }
            }
        }
        IntegrationCommand::AdoptPull {
            name,
            from,
            adopt_map,
            dry_run,
        } => {
            let (route, collection_id, destination) =
                configured_outline_route(&loaded.config, name)?;
            let destination = destination.ok_or_else(|| {
                CliError::operation("adopting pull state requires route `local_root`")
            })?;
            let scope = vulcan_app::pull::outline::OutlinePullAdoptionScope {
                root_document_ids: route.remote_roots.iter().cloned().collect(),
                document_bindings: route
                    .document_bindings
                    .iter()
                    .map(|(remote_id, path)| {
                        (remote_id.clone(), path.to_string_lossy().replace('\\', "/"))
                    })
                    .collect(),
            };
            let map = match adopt_map {
                Some(map_path) => {
                    let source = fs::read_to_string(map_path).map_err(|error| {
                        CliError::operation(format!(
                            "failed to read adoption map {}: {error}",
                            map_path.display()
                        ))
                    })?;
                    vulcan_app::pull::outline::parse_outline_adoption_map(&source)
                        .map_err(CliError::operation)?
                }
                None => BTreeMap::new(),
            };
            let report = vulcan_app::pull::outline::adopt_outline_pull_state(
                paths,
                from,
                name,
                collection_id,
                destination,
                None,
                &scope,
                &map,
                *dry_run,
            )
            .map_err(CliError::operation)?;
            match cli.output {
                OutputFormat::Json => print_json(&report),
                OutputFormat::Human | OutputFormat::Markdown => {
                    let action = if report.dry_run {
                        "would_adopt"
                    } else {
                        "adopted"
                    };
                    for (remote_id, local_path) in &report.adopted {
                        println!("{action}\t{remote_id}\t{local_path}");
                    }
                    println!(
                        "{} binding(s) from `{}`; {} outside the route's remote roots and {} outside local_root left out; {} attachment(s) outside local_root dropped",
                        report.adopted.len(),
                        report.from_profile,
                        report.outside_scope,
                        report.outside_destination,
                        report.dropped_attachments
                    );
                    Ok(())
                }
            }
        }
        IntegrationCommand::Bind {
            name,
            remote_document_id,
            local_path,
            dry_run,
        } => run_configured_outline_bind(
            cli,
            paths,
            &loaded.config,
            name,
            remote_document_id,
            local_path,
            *dry_run,
        ),
        IntegrationCommand::Unbind {
            name,
            remote_document_id,
            dry_run,
        } => {
            let (_route, collection_id, destination) =
                configured_outline_route(&loaded.config, name)?;
            let destination = destination.ok_or_else(|| {
                CliError::operation("document unbinding requires route `local_root`")
            })?;
            let report = remove_outline_document_binding(
                paths,
                name,
                collection_id,
                destination,
                remote_document_id,
                None,
                *dry_run,
            )
            .map_err(CliError::operation)?;
            match cli.output {
                OutputFormat::Json => print_json(&report),
                OutputFormat::Human | OutputFormat::Markdown => {
                    println!(
                        "{}\t{}\t{}",
                        report.action, report.remote_document_id, report.local_path
                    );
                    Ok(())
                }
            }
        }
    }
}

fn configured_outline_route<'a>(
    config: &'a vulcan_core::VaultConfig,
    name: &str,
) -> Result<
    (
        &'a vulcan_core::config::IntegrationRouteConfig,
        &'a str,
        Option<&'a str>,
    ),
    CliError,
> {
    let route = config
        .integrations
        .routes
        .get(name)
        .ok_or_else(|| unknown_integration_route(config, name))?;
    if route.connector.is_reference_source() {
        return Err(CliError::operation(format!(
            "integration route `{name}` is a read-only `{}` reference source; this operation applies only to Outline routes",
            route.connector.as_str()
        )));
    }
    let profile = config
        .publish
        .outline
        .profiles
        .get(&route.profile)
        .ok_or_else(|| unknown_outline_profile(config, &route.profile))?;
    let collection_id = profile
        .collection_id
        .as_deref()
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| CliError::operation("Outline route profile requires `collection_id`"))?;
    let destination = route.local_root.as_deref().and_then(Path::to_str);
    Ok((route, collection_id, destination))
}

#[cfg(feature = "web")]
fn run_configured_outline_bind(
    cli: &Cli,
    paths: &VaultPaths,
    config: &vulcan_core::VaultConfig,
    name: &str,
    remote_document_id: &str,
    local_path: &str,
    dry_run: bool,
) -> Result<(), CliError> {
    let (route, collection_id, destination) = configured_outline_route(config, name)?;
    let destination = destination
        .ok_or_else(|| CliError::operation("document binding requires route `local_root`"))?;
    let profile = &config.publish.outline.profiles[&route.profile];
    let base_url = profile
        .base_url
        .as_deref()
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| CliError::operation("Outline route profile requires `base_url`"))?;
    let token_env = profile
        .token_env
        .as_deref()
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| CliError::operation("Outline route profile requires `token_env`"))?;
    let token = std::env::var(token_env).map_err(|_| {
        CliError::operation(format!(
            "Outline token environment variable `{token_env}` is not set"
        ))
    })?;
    let client = HttpOutlineClient::new(
        base_url,
        token,
        Duration::from_secs(profile.timeout_seconds.unwrap_or(30).clamp(1, 300)),
        profile.max_retries.unwrap_or(3),
        profile.page_size.unwrap_or(100),
    )
    .map_err(CliError::operation)?;
    let report = adopt_outline_document_binding(
        paths,
        &client,
        name,
        collection_id,
        destination,
        remote_document_id,
        local_path,
        Some(&client.connector_identity()),
        dry_run,
    )
    .map_err(CliError::operation)?;
    match cli.output {
        OutputFormat::Json => print_json(&report),
        OutputFormat::Human | OutputFormat::Markdown => {
            println!(
                "{}\t{}\t{}",
                report.action, report.remote_document_id, report.local_path
            );
            Ok(())
        }
    }
}

#[cfg(not(feature = "web"))]
fn run_configured_outline_bind(
    _cli: &Cli,
    _paths: &VaultPaths,
    _config: &vulcan_core::VaultConfig,
    _name: &str,
    _remote_document_id: &str,
    _local_path: &str,
    _dry_run: bool,
) -> Result<(), CliError> {
    Err(CliError::operation(
        "Outline document binding requires the `web` feature",
    ))
}

#[cfg(feature = "web")]
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn run_configured_integration_route(
    cli: &Cli,
    paths: &VaultPaths,
    config: &vulcan_core::VaultConfig,
    name: &str,
    dry_run: bool,
    interactive: bool,
    no_commit: bool,
) -> Result<(), CliError> {
    use vulcan_core::config::{
        IntegrationMissingPolicyConfig as MissingPolicy,
        IntegrationRouteAuthorityConfig as Authority, IntegrationRouteDirectionConfig as Direction,
    };

    let validation = validate_integration_routes(config);
    if !validation.valid {
        return Err(CliError::issues(
            "integration route configuration is invalid; run `vulcan integration validate`",
        ));
    }
    if config
        .integrations
        .routes
        .get(name)
        .is_some_and(|route| route.connector.is_reference_source())
    {
        return commands::calendar::run_reference_route(cli, paths, config, name, dry_run);
    }
    let (route, _, destination) = configured_outline_route(config, name)?;
    if !route.enabled {
        return Err(CliError::operation(format!(
            "integration route `{name}` is disabled"
        )));
    }
    if !dry_run {
        ensure_route_owner(name, route).map_err(CliError::operation)?;
    }
    let run_lock = (!dry_run)
        .then(|| begin_route_run(paths, name, false))
        .transpose()
        .map_err(CliError::operation)?;
    let pull = PullCommand::Outline {
        profile: route.profile.clone(),
        into: destination.unwrap_or(".").to_string(),
        dry_run,
        conflict_operation: None,
        overwrite_conflicts: route.authority == Authority::Remote,
        conflict_markers: false,
        interactive: interactive && route.authority == Authority::Review,
        apply_remote_moves: route.apply_remote_moves,
        root_document: route.remote_roots.clone(),
        max_depth: route.max_depth,
        exclude_document: route.excluded_documents.clone(),
        max_documents: route.max_documents.unwrap_or(10_000),
        max_content_bytes: route.max_content_bytes.unwrap_or(268_435_456),
        max_attachments: route.max_attachments.unwrap_or(10_000),
        max_attachment_bytes: route.max_attachment_bytes.unwrap_or(26_214_400),
        max_total_attachment_bytes: route.max_total_attachment_bytes.unwrap_or(1_073_741_824),
        archive_missing: (route.missing_policy == MissingPolicy::Archive).then(|| {
            route
                .missing_archive
                .as_deref()
                .expect("validated archive policy")
                .to_string_lossy()
                .replace('\\', "/")
        }),
        delete_missing: false,
        confirm_delete_count: None,
        archive_stale_attachments: (route.stale_attachment_policy == MissingPolicy::Archive).then(
            || {
                route
                    .stale_attachment_archive
                    .as_deref()
                    .expect("validated archive policy")
                    .to_string_lossy()
                    .replace('\\', "/")
            },
        ),
        delete_stale_attachments: false,
        confirm_stale_attachment_delete_count: None,
        no_commit,
    };
    let publish = PublishCommand::Outline {
        profile: route.profile.clone(),
        dry_run,
        overwrite_conflicts: route.authority == Authority::Local,
        overwrite_conflict: Vec::new(),
        adopt_pulled: true,
        adopt_pulled_from: None,
        adopt_map: None,
        adopt_unmanaged: false,
        interactive: interactive && route.authority == Authority::Review,
        create_collection: false,
        skip_violations: false,
    };
    let run_pull = || {
        if cli.output == OutputFormat::Human && !cli.verbosity().is_quiet() {
            eprintln!(
                "{}",
                AnsiPalette::new(resolve_use_color(cli.color, io::stderr().is_terminal())).cyan(
                    &format!(
                        "Route `{name}`: pulling from Outline{}",
                        if dry_run { " (dry run)" } else { "" }
                    )
                )
            );
        }
        run_pull_command(cli, paths, &pull, false, Some(route), Some(name))
    };
    let run_push = || {
        if cli.output == OutputFormat::Human && !cli.verbosity().is_quiet() {
            eprintln!(
                "{}",
                AnsiPalette::new(resolve_use_color(cli.color, io::stderr().is_terminal())).cyan(
                    &format!(
                        "Route `{name}`: publishing to Outline{}",
                        if dry_run { " (dry run)" } else { "" }
                    )
                )
            );
        }
        let read_filter = selected_read_permission_filter(cli, paths)?;
        run_publish_command(
            cli,
            paths,
            &publish,
            read_filter.as_ref(),
            false,
            Some(name),
            route.permissions.as_deref(),
        )
    };
    let result = match (route.direction, route.authority) {
        (Direction::Mirror, Authority::Local) => run_push().and_then(|()| run_pull()),
        (Direction::Pull, _) => run_pull(),
        (Direction::Push, _) => run_push(),
        (Direction::Mirror, _) => run_pull().and_then(|()| run_push()),
    };
    if let Some(run_lock) = run_lock {
        let outcome = if result.is_ok() {
            "completed"
        } else {
            "failed"
        };
        let message = result.as_ref().err().map(|error| error.message.clone());
        run_lock
            .finish(outcome, message)
            .map_err(CliError::operation)?;
    }
    result
}

#[cfg(not(feature = "web"))]
#[allow(clippy::too_many_arguments)]
fn run_configured_integration_route(
    cli: &Cli,
    paths: &VaultPaths,
    config: &vulcan_core::VaultConfig,
    name: &str,
    dry_run: bool,
    _interactive: bool,
    _no_commit: bool,
) -> Result<(), CliError> {
    if config
        .integrations
        .routes
        .get(name)
        .is_some_and(|route| route.connector.is_reference_source())
    {
        // Dry runs work; a live refresh reports that it needs the `web` feature.
        return commands::calendar::run_reference_route(cli, paths, config, name, dry_run);
    }
    Err(CliError::operation(
        "Outline integration routes require the `web` feature",
    ))
}

/// Name the permission profile a publication ran as and what its gate left
/// out, ahead of the plan, so a dry run shows them before a live run.
fn print_publication_audience(
    permissions: &vulcan_app::publication::PublicationAudienceSummary,
    gate: Option<&vulcan_app::publication::PublicationGateReport>,
) {
    match permissions.bound_profile.as_deref() {
        Some(bound) if bound != permissions.profile => println!(
            "permissions={} (narrowed from bound profile {bound})",
            permissions.profile
        ),
        Some(_) => println!("permissions={} (bound)", permissions.profile),
        None => println!("permissions={}", permissions.profile),
    }
    let Some(gate) = gate else {
        return;
    };
    for path in &gate.hidden_by_permissions {
        println!("hidden_by_permissions\t{path}");
    }
    for violation in &gate.violations {
        println!("skipped\t{}\t{}", violation.path, violation.message);
    }
}

#[cfg(feature = "web")]
fn prompt_outline_conflicts(
    actions: &[OutlinePublishAction],
    input: &mut impl io::BufRead,
    output: &mut impl io::Write,
) -> Result<Option<Vec<String>>, CliError> {
    let conflicts = actions
        .iter()
        .filter(|action| {
            action.kind == vulcan_app::publish::outline::OutlinePublishActionKind::Conflict
        })
        .collect::<Vec<_>>();
    let mut approved = Vec::with_capacity(conflicts.len());
    for (index, action) in conflicts.iter().enumerate() {
        let path = action.source_path.as_deref().unwrap_or("-");
        writeln!(
            output,
            "\nConflict {}/{}: {path}\n  {}",
            index + 1,
            conflicts.len(),
            action.reason
        )
        .map_err(CliError::operation)?;
        if let Some(conflict) = &action.conflict {
            writeln!(
                output,
                "  kind={:?}; local={}; remote={}",
                conflict.kind,
                outline_conflict_side_summary(&conflict.local),
                outline_conflict_side_summary(&conflict.remote)
            )
            .map_err(CliError::operation)?;
        }
        loop {
            write!(
                output,
                "Overwrite this managed document with the local version? [y]es/[n]o/[a]ll: "
            )
            .map_err(CliError::operation)?;
            output.flush().map_err(CliError::operation)?;
            let mut answer = String::new();
            if input.read_line(&mut answer).map_err(CliError::operation)? == 0 {
                return Ok(None);
            }
            match answer.trim().to_ascii_lowercase().as_str() {
                "y" | "yes" => {
                    approved.push(path.to_string());
                    break;
                }
                "a" | "all" => {
                    approved.extend(
                        conflicts[index..]
                            .iter()
                            .filter_map(|remaining| remaining.source_path.clone()),
                    );
                    return Ok(Some(approved));
                }
                "" | "n" | "no" | "q" | "quit" => return Ok(None),
                _ => writeln!(output, "Enter y, n, or a.").map_err(CliError::operation)?,
            }
        }
    }
    Ok(Some(approved))
}

#[cfg(feature = "web")]
fn outline_conflict_policy(
    overwrite_all: bool,
    overwrite_paths: &[String],
) -> OutlineConflictPolicy {
    if overwrite_all {
        OutlineConflictPolicy::overwrite_all()
    } else if overwrite_paths.is_empty() {
        OutlineConflictPolicy::abort()
    } else {
        OutlineConflictPolicy::overwrite_paths(overwrite_paths.iter().cloned())
    }
}

/// Fails a publish or pull that stopped on conflicts. JSON output already
/// carries the report with its `conflicts` count; a second JSON document
/// after it would make stdout unparseable, so only the exit code reports it.
#[cfg(feature = "web")]
fn outline_conflict_outcome(
    output: OutputFormat,
    conflicts: usize,
    operation: &str,
    noun: &str,
) -> Result<(), CliError> {
    if conflicts == 0 {
        Ok(())
    } else if output == OutputFormat::Json {
        Err(CliError::reported_failure())
    } else {
        Err(CliError::operation(format!(
            "Outline {operation} stopped with {conflicts} {noun}"
        )))
    }
}

#[cfg(feature = "web")]
fn print_outline_publish_report(
    output: OutputFormat,
    report: &vulcan_app::publish::outline::OutlinePublishReport,
    verbosity: Verbosity,
) -> Result<(), CliError> {
    match output {
        OutputFormat::Json => print_json(&report)?,
        OutputFormat::Human | OutputFormat::Markdown => {
            if let Some(permissions) = &report.permissions {
                print_publication_audience(permissions, report.gate.as_ref());
            }
            print_outline_diagnostics(&report.diagnostics);
            println!("{}", outline_publish_action_summary(report));
            // Renames are listed even without --verbose, so they can be
            // reviewed before a live run.
            for action in &report.plan.actions {
                if let (Some(title), Some(remote_title)) = (&action.title, &action.remote_title) {
                    println!(
                        "rename\t{}\t{remote_title:?} -> {title:?}",
                        action.source_path.as_deref().unwrap_or("-")
                    );
                }
            }
            for action in &report.plan.actions {
                if !should_print_outline_publish_action(action.kind, verbosity) {
                    continue;
                }
                println!(
                    "{:?}\t{}\t{}",
                    action.kind,
                    action.source_path.as_deref().unwrap_or("-"),
                    action.reason
                );
                if let Some(conflict) = action.conflict.as_ref().filter(|conflict| {
                    conflict.kind
                        != vulcan_app::publish::outline::OutlineConflictKind::UnmanagedRemoteDuplicate
                }) {
                    println!(
                        "  conflict={:?}; local={}; remote={}",
                        conflict.kind,
                        outline_conflict_side_summary(&conflict.local),
                        outline_conflict_side_summary(&conflict.remote),
                    );
                    println!(
                        "  review this item, then use --overwrite-conflict <SOURCE_PATH> to replace only this managed document"
                    );
                }
            }
            if report.adopted_pull_bindings > 0 {
                println!("adopted_pull_bindings={}", report.adopted_pull_bindings);
            }
            for adopted in &report.adopted_unmanaged_documents {
                println!(
                    "adopt\t{}\t{}",
                    adopted.source_path, adopted.remote_document_id
                );
            }
        }
    }
    outline_conflict_outcome(
        output,
        report.conflicts,
        "publication",
        "remote conflict(s)",
    )
}

#[cfg(feature = "web")]
#[derive(Default)]
struct OutlinePublishActionSummary {
    created: usize,
    updated: usize,
    moved: usize,
    updated_and_moved: usize,
    attachments: usize,
    archived: usize,
    adopted: usize,
    unchanged: usize,
    conflicts: usize,
}

#[cfg(feature = "web")]
fn summarize_outline_publish_actions(
    kinds: impl IntoIterator<Item = OutlinePublishActionKind>,
) -> OutlinePublishActionSummary {
    let mut summary = OutlinePublishActionSummary::default();
    for kind in kinds {
        match kind {
            OutlinePublishActionKind::Create => summary.created += 1,
            OutlinePublishActionKind::Update => summary.updated += 1,
            OutlinePublishActionKind::Move => summary.moved += 1,
            OutlinePublishActionKind::UpdateAndMove => summary.updated_and_moved += 1,
            OutlinePublishActionKind::UploadAttachment => summary.attachments += 1,
            OutlinePublishActionKind::Archive => summary.archived += 1,
            OutlinePublishActionKind::AdoptRemoteResult => summary.adopted += 1,
            OutlinePublishActionKind::Unchanged => summary.unchanged += 1,
            OutlinePublishActionKind::Conflict => summary.conflicts += 1,
        }
    }
    summary
}

#[cfg(feature = "web")]
fn outline_publish_action_summary(
    report: &vulcan_app::publish::outline::OutlinePublishReport,
) -> String {
    let summary =
        summarize_outline_publish_actions(report.plan.actions.iter().map(|action| action.kind));
    render_outline_publish_action_summary(&summary, report.plan.unmanaged_remote_documents)
}

#[cfg(feature = "web")]
fn render_outline_publish_action_summary(
    summary: &OutlinePublishActionSummary,
    unmanaged_remote_documents: usize,
) -> String {
    format!(
        "Outline publication summary: created={}, updated={}, moved={}, updated_and_moved={}, attachments={}, archived={}, adopted={}, unchanged={}, conflicts={}, unmanaged={}",
        summary.created,
        summary.updated,
        summary.moved,
        summary.updated_and_moved,
        summary.attachments,
        summary.archived,
        summary.adopted,
        summary.unchanged,
        summary.conflicts,
        unmanaged_remote_documents,
    )
}

#[cfg(feature = "web")]
fn should_print_outline_publish_action(
    kind: OutlinePublishActionKind,
    verbosity: Verbosity,
) -> bool {
    verbosity.is_verbose() || kind == OutlinePublishActionKind::Conflict
}

#[cfg(feature = "web")]
#[allow(clippy::too_many_lines)]
fn run_pull_command(
    cli: &Cli,
    paths: &VaultPaths,
    command: &PullCommand,
    use_stderr_color: bool,
    route: Option<&vulcan_core::config::IntegrationRouteConfig>,
    state_profile: Option<&str>,
) -> Result<(), CliError> {
    let PullCommand::Outline {
        profile,
        into,
        dry_run,
        conflict_operation,
        overwrite_conflicts,
        conflict_markers,
        interactive,
        apply_remote_moves,
        root_document,
        max_depth,
        exclude_document,
        max_documents,
        max_content_bytes,
        max_attachments,
        max_attachment_bytes,
        max_total_attachment_bytes,
        archive_missing,
        delete_missing,
        confirm_delete_count,
        archive_stale_attachments,
        delete_stale_attachments,
        confirm_stale_attachment_delete_count,
        no_commit,
    } = command;
    let state_profile = state_profile.unwrap_or(profile);
    if *interactive
        && (cli.output != OutputFormat::Human
            || !io::stdin().is_terminal()
            || !io::stderr().is_terminal())
    {
        return Err(CliError::operation(
            "interactive Outline pull conflict handling requires human output and terminal stdin/stderr",
        ));
    }
    let loaded = load_vault_config(paths);
    let profile_config = loaded
        .config
        .publish
        .outline
        .profiles
        .get(profile)
        .ok_or_else(|| unknown_outline_profile(&loaded.config, profile))?;
    let required = |value: &Option<String>, name: &str| {
        value
            .as_deref()
            .filter(|value| !value.trim().is_empty())
            .map(str::to_string)
            .ok_or_else(|| {
                CliError::operation(format!("Outline profile `{profile}` requires `{name}`"))
            })
    };
    let collection_id = required(&profile_config.collection_id, "collection_id")?;
    if let Some(operation) = conflict_operation {
        let status = outline_pull_conflict_status(paths, state_profile, &collection_id, into)
            .map_err(CliError::operation)?;
        match operation {
            OutlinePullConflictOperationArg::Status => {
                return print_outline_pull_conflict_status(cli.output, &status);
            }
            OutlinePullConflictOperationArg::Continue => {
                if status.found_conflict_files > 0 {
                    return Err(CliError::operation(format!(
                        "cannot continue Outline pull while {} managed file(s) still contain conflict markers",
                        status.found_conflict_files
                    )));
                }
            }
            OutlinePullConflictOperationArg::Abort => {
                let guard = selected_permission_guard(cli, paths)?;
                let authorize_write = |path: &str| {
                    guard
                        .check_write_path(path)
                        .map_err(vulcan_app::AppError::operation)
                };
                let report = abort_outline_pull_conflicts(
                    paths,
                    state_profile,
                    &collection_id,
                    into,
                    *dry_run,
                    &authorize_write,
                )
                .map_err(CliError::operation)?;
                if report.applied && report.restored_local_files > 0 {
                    let auto_commit = AutoCommitPolicy::for_mutation(paths, *no_commit);
                    warn_auto_commit_if_needed(&auto_commit, cli.verbosity());
                    let changed_paths = report
                        .files
                        .iter()
                        .map(|file| file.local_path.clone())
                        .collect::<Vec<_>>();
                    auto_commit
                        .commit(
                            paths,
                            "pull-outline-abort-conflicts",
                            &changed_paths,
                            cli.permissions.as_deref(),
                            cli.verbosity(),
                        )
                        .map_err(CliError::operation)?;
                }
                return print_outline_pull_conflict_status(cli.output, &report);
            }
        }
    }
    let base_url = required(&profile_config.base_url, "base_url")?;
    let token_env = required(&profile_config.token_env, "token_env")?;
    let token = std::env::var(&token_env).map_err(|_| {
        CliError::operation(format!(
            "Outline token environment variable `{token_env}` is not set"
        ))
    })?;
    let client = HttpOutlineClient::new(
        &base_url,
        token,
        Duration::from_secs(profile_config.timeout_seconds.unwrap_or(30).clamp(1, 300)),
        profile_config.max_retries.unwrap_or(3),
        profile_config.page_size.unwrap_or(100),
    )
    .map_err(CliError::operation)?;
    let mut policy = if *overwrite_conflicts {
        OutlinePullConflictPolicy::overwrite_all()
    } else if *conflict_markers {
        OutlinePullConflictPolicy::markers_all()
    } else {
        OutlinePullConflictPolicy::abort()
    };
    let missing_policy = if let Some(directory) = archive_missing {
        OutlinePullMissingPolicy::archive_all(directory.clone())
    } else if *delete_missing {
        OutlinePullMissingPolicy::delete_all()
    } else {
        OutlinePullMissingPolicy::retain()
    };
    let mut options = OutlinePullOptions {
        apply_remote_moves: *apply_remote_moves,
        missing_policy,
        confirmed_delete_count: *confirm_delete_count,
        scope: OutlinePullScope {
            root_document_ids: root_document.iter().cloned().collect(),
            excluded_document_ids: exclude_document.iter().cloned().collect(),
            max_depth: *max_depth,
        },
        stale_attachment_policy: if let Some(directory) = archive_stale_attachments {
            OutlinePullStaleAttachmentPolicy::Archive {
                directory: directory.clone(),
            }
        } else if *delete_stale_attachments {
            OutlinePullStaleAttachmentPolicy::Delete
        } else {
            OutlinePullStaleAttachmentPolicy::Retain
        },
        confirmed_stale_attachment_delete_count: *confirm_stale_attachment_delete_count,
        connector_identity: Some(client.connector_identity()),
        path_overrides: route.map_or_else(BTreeMap::new, |route| {
            route
                .document_bindings
                .iter()
                .map(|(remote_id, path)| {
                    (remote_id.clone(), path.to_string_lossy().replace('\\', "/"))
                })
                .collect()
        }),
        new_note_frontmatter: route
            .map(|route| vulcan_app::pull::outline::render_pull_properties(&route.pull_properties))
            .transpose()
            .map_err(CliError::operation)?
            .flatten(),
        paths_from_scope_roots: route.is_some(),
        max_remote_documents: *max_documents,
        max_remote_content_bytes: *max_content_bytes,
        max_attachments: *max_attachments,
        max_attachment_bytes: *max_attachment_bytes,
        max_total_attachment_bytes: *max_total_attachment_bytes,
    };
    let mut progress = (cli.output == OutputFormat::Human && !cli.verbosity().is_quiet())
        .then(|| OutlinePullProgressReporter::new(use_stderr_color));
    let plan = if *dry_run {
        pull_outline_with_options_progress_and_write_authorizer(
            paths,
            &client,
            state_profile,
            &collection_id,
            into,
            true,
            &policy,
            &options,
            &|_| Ok(()),
            &mut |event| {
                if let Some(progress) = progress.as_mut() {
                    progress.record(event);
                }
            },
            &|| false,
        )
    } else {
        pull_outline_with_options_and_write_authorizer(
            paths,
            &client,
            state_profile,
            &collection_id,
            into,
            true,
            &policy,
            &options,
            &|_| Ok(()),
        )
    }
    .map_err(CliError::operation)?;
    if *dry_run {
        return print_outline_pull_report(cli.output, &plan);
    }
    if *interactive && plan.conflicts > 0 {
        let decisions = {
            let stdin = io::stdin();
            let mut input = stdin.lock();
            let stderr = io::stderr();
            let mut output = stderr.lock();
            prompt_outline_pull_conflicts(&plan.actions, &mut input, &mut output)?
        };
        let Some(decisions) = decisions else {
            return print_outline_pull_report(cli.output, &plan);
        };
        policy = OutlinePullConflictPolicy::selected(decisions);
    } else if plan.conflicts > 0 {
        return print_outline_pull_report(cli.output, &plan);
    }
    if *interactive && plan.remote_missing > 0 {
        let decisions = {
            let stdin = io::stdin();
            let mut input = stdin.lock();
            let stderr = io::stderr();
            let mut output = stderr.lock();
            prompt_outline_missing_documents(
                &plan.actions,
                &format!("{}/_removed", into.trim_end_matches(['/', '\\'])),
                &mut input,
                &mut output,
            )?
        };
        let Some(decisions) = decisions else {
            return print_outline_pull_report(cli.output, &plan);
        };
        options.confirmed_delete_count = Some(
            decisions
                .iter()
                .filter(|(_, resolution)| {
                    matches!(resolution, OutlinePullMissingResolution::Delete)
                })
                .count(),
        );
        options.missing_policy = OutlinePullMissingPolicy::selected(decisions);
    }
    let guard = selected_permission_guard(cli, paths)?;
    for action in &plan.actions {
        if matches!(
            action.kind,
            OutlinePullActionKind::Create
                | OutlinePullActionKind::Update
                | OutlinePullActionKind::Move
                | OutlinePullActionKind::WriteConflictMarkers
                | OutlinePullActionKind::AutoMerge
                | OutlinePullActionKind::ArchiveMissing
                | OutlinePullActionKind::DeleteMissing
                | OutlinePullActionKind::ArchiveStaleAttachment
                | OutlinePullActionKind::DeleteStaleAttachment
        ) {
            if let Some(source_path) = action.source_local_path.as_deref() {
                guard
                    .check_write_path(source_path)
                    .map_err(CliError::operation)?;
            }
            guard
                .check_write_path(&action.local_path)
                .map_err(CliError::operation)?;
            for rewritten_path in &action.rewritten_local_paths {
                guard
                    .check_write_path(rewritten_path)
                    .map_err(CliError::operation)?;
            }
            for attachment_path in &action.attachment_paths {
                guard
                    .check_write_path(attachment_path)
                    .map_err(CliError::operation)?;
            }
        }
    }
    let auto_commit = AutoCommitPolicy::for_mutation(paths, *no_commit);
    warn_auto_commit_if_needed(&auto_commit, cli.verbosity());
    let authorize_write = |path: &str| {
        guard
            .check_write_path(path)
            .map_err(vulcan_app::AppError::operation)
    };
    let report = pull_outline_with_options_progress_and_write_authorizer(
        paths,
        &client,
        state_profile,
        &collection_id,
        into,
        false,
        &policy,
        &options,
        &authorize_write,
        &mut |event| {
            if let Some(progress) = progress.as_mut() {
                progress.record(event);
            }
        },
        &|| false,
    )
    .map_err(CliError::operation)?;
    if report.applied {
        let changed_paths = report
            .actions
            .iter()
            .filter(|action| {
                matches!(
                    action.kind,
                    OutlinePullActionKind::Create
                        | OutlinePullActionKind::Update
                        | OutlinePullActionKind::Move
                        | OutlinePullActionKind::WriteConflictMarkers
                        | OutlinePullActionKind::AutoMerge
                        | OutlinePullActionKind::ArchiveMissing
                        | OutlinePullActionKind::DeleteMissing
                        | OutlinePullActionKind::ArchiveStaleAttachment
                        | OutlinePullActionKind::DeleteStaleAttachment
                )
            })
            .map(|action| action.local_path.clone())
            .chain(
                report
                    .actions
                    .iter()
                    .filter_map(|action| action.source_local_path.clone()),
            )
            .chain(
                report
                    .actions
                    .iter()
                    .flat_map(|action| action.rewritten_local_paths.iter().cloned()),
            )
            .chain(
                report
                    .actions
                    .iter()
                    .flat_map(|action| action.downloaded_attachment_paths.iter().cloned()),
            )
            .chain(
                report
                    .actions
                    .iter()
                    .filter(|action| action.kind == OutlinePullActionKind::DeleteMissing)
                    .flat_map(|action| action.attachment_paths.iter().cloned()),
            )
            .collect::<Vec<_>>();
        auto_commit
            .commit(
                paths,
                "pull-outline",
                &changed_paths,
                cli.permissions.as_deref(),
                cli.verbosity(),
            )
            .map_err(CliError::operation)?;
    }
    print_outline_pull_report(cli.output, &report)
}

#[cfg(feature = "web")]
fn prompt_outline_pull_conflicts(
    actions: &[OutlinePullAction],
    input: &mut impl io::BufRead,
    output: &mut impl io::Write,
) -> Result<Option<Vec<(String, OutlinePullConflictResolution)>>, CliError> {
    let conflicts = actions
        .iter()
        .filter(|action| action.kind == OutlinePullActionKind::Conflict)
        .map(|action| OutlinePullPromptItem {
            local_path: action.local_path.clone(),
            reason: action.reason.clone(),
            local_changed: action.local_changed,
            remote_changed: action.remote_changed,
            conflict_markers_available: action.conflict_markers_available,
        })
        .collect::<Vec<_>>();
    prompt_outline_pull_items(&conflicts, input, output)
}

#[cfg(feature = "web")]
struct OutlinePullPromptItem {
    local_path: String,
    reason: String,
    local_changed: bool,
    remote_changed: bool,
    conflict_markers_available: bool,
}

#[cfg(feature = "web")]
fn prompt_outline_pull_items(
    conflicts: &[OutlinePullPromptItem],
    input: &mut impl io::BufRead,
    output: &mut impl io::Write,
) -> Result<Option<Vec<(String, OutlinePullConflictResolution)>>, CliError> {
    let mut decisions = Vec::with_capacity(conflicts.len());
    for (index, action) in conflicts.iter().enumerate() {
        writeln!(
            output,
            "\nPull conflict {}/{}: {}\n  {}\n  local_changed={}; remote_changed={}",
            index + 1,
            conflicts.len(),
            action.local_path,
            action.reason,
            action.local_changed,
            action.remote_changed
        )
        .map_err(CliError::operation)?;
        loop {
            let all_remaining_support_markers = conflicts[index..]
                .iter()
                .all(|item| item.conflict_markers_available);
            let prompt = if action.conflict_markers_available {
                if all_remaining_support_markers {
                    "Choose [o]verwrite local/[m]arkers/[ao] overwrite all/[am] markers all/[q]uit: "
                } else {
                    "Choose [o]verwrite local/[m]arkers/[ao] overwrite all/[q]uit: "
                }
            } else {
                "Choose [o]verwrite local/[ao] overwrite all/[q]uit: "
            };
            write!(output, "{prompt}").map_err(CliError::operation)?;
            output.flush().map_err(CliError::operation)?;
            let mut answer = String::new();
            if input.read_line(&mut answer).map_err(CliError::operation)? == 0 {
                return Ok(None);
            }
            match answer.trim().to_ascii_lowercase().as_str() {
                "o" | "overwrite" => {
                    decisions.push((
                        action.local_path.clone(),
                        OutlinePullConflictResolution::OverwriteLocal,
                    ));
                    break;
                }
                "m" | "markers" if action.conflict_markers_available => {
                    decisions.push((
                        action.local_path.clone(),
                        OutlinePullConflictResolution::ConflictMarkers,
                    ));
                    break;
                }
                "ao" => {
                    decisions.extend(conflicts[index..].iter().map(|remaining| {
                        (
                            remaining.local_path.clone(),
                            OutlinePullConflictResolution::OverwriteLocal,
                        )
                    }));
                    return Ok(Some(decisions));
                }
                "am" if all_remaining_support_markers => {
                    decisions.extend(conflicts[index..].iter().map(|remaining| {
                        (
                            remaining.local_path.clone(),
                            OutlinePullConflictResolution::ConflictMarkers,
                        )
                    }));
                    return Ok(Some(decisions));
                }
                "" | "q" | "quit" => return Ok(None),
                _ => writeln!(output, "Enter o, m, ao, am, or q.").map_err(CliError::operation)?,
            }
        }
    }
    Ok(Some(decisions))
}

#[cfg(feature = "web")]
fn prompt_outline_missing_documents(
    actions: &[OutlinePullAction],
    archive_directory: &str,
    input: &mut impl io::BufRead,
    output: &mut impl io::Write,
) -> Result<Option<Vec<(String, OutlinePullMissingResolution)>>, CliError> {
    let missing = actions
        .iter()
        .filter(|action| action.kind == OutlinePullActionKind::RemoteMissing)
        .map(|action| OutlineMissingPromptItem {
            remote_document_id: action.remote_document_id.clone(),
            local_path: action.local_path.clone(),
            local_changed: action.local_changed,
        })
        .collect::<Vec<_>>();
    prompt_outline_missing_items(&missing, archive_directory, input, output)
}

#[cfg(feature = "web")]
struct OutlineMissingPromptItem {
    remote_document_id: String,
    local_path: String,
    local_changed: bool,
}

#[cfg(feature = "web")]
fn prompt_outline_missing_items(
    missing: &[OutlineMissingPromptItem],
    archive_directory: &str,
    input: &mut impl io::BufRead,
    output: &mut impl io::Write,
) -> Result<Option<Vec<(String, OutlinePullMissingResolution)>>, CliError> {
    let mut decisions = Vec::with_capacity(missing.len());
    for (index, action) in missing.iter().enumerate() {
        writeln!(
            output,
            "\nMissing Outline document {}/{}: {}\n  remote_id={}\n  local_changed={}",
            index + 1,
            missing.len(),
            action.local_path,
            action.remote_document_id,
            action.local_changed
        )
        .map_err(CliError::operation)?;
        loop {
            write!(
                output,
                "Choose [r]etain/[a]rchive/[d]elete/[ar] retain all/[aa] archive all/[ad] delete all/[q]uit: "
            )
            .map_err(CliError::operation)?;
            output.flush().map_err(CliError::operation)?;
            let mut answer = String::new();
            if input.read_line(&mut answer).map_err(CliError::operation)? == 0 {
                return Ok(None);
            }
            let resolution = |answer: &str| match answer {
                "r" | "retain" => Some(OutlinePullMissingResolution::Retain),
                "a" | "archive" => Some(OutlinePullMissingResolution::Archive {
                    directory: archive_directory.to_string(),
                }),
                "d" | "delete" => Some(OutlinePullMissingResolution::Delete),
                _ => None,
            };
            let answer = answer.trim().to_ascii_lowercase();
            if let Some(resolution) = resolution(&answer) {
                decisions.push((action.remote_document_id.clone(), resolution));
                break;
            }
            let all = match answer.as_str() {
                "ar" => Some(OutlinePullMissingResolution::Retain),
                "aa" => Some(OutlinePullMissingResolution::Archive {
                    directory: archive_directory.to_string(),
                }),
                "ad" => Some(OutlinePullMissingResolution::Delete),
                "" | "q" | "quit" => return Ok(None),
                _ => None,
            };
            if let Some(resolution) = all {
                decisions.extend(
                    missing[index..].iter().map(|remaining| {
                        (remaining.remote_document_id.clone(), resolution.clone())
                    }),
                );
                return Ok(Some(decisions));
            }
            writeln!(output, "Enter r, a, d, ar, aa, ad, or q.").map_err(CliError::operation)?;
        }
    }
    Ok(Some(decisions))
}

#[cfg(feature = "web")]
fn print_outline_pull_report(
    output: OutputFormat,
    report: &OutlinePullReport,
) -> Result<(), CliError> {
    match output {
        OutputFormat::Json => print_json(report)?,
        OutputFormat::Human | OutputFormat::Markdown => {
            for action in &report.actions {
                println!(
                    "{:?}\t{}\t{}",
                    action.kind, action.local_path, action.reason
                );
            }
            for diagnostic in &report.diagnostics {
                println!(
                    "Warning\t{}\t{:?}\t{}",
                    diagnostic.remote_document_id, diagnostic.kind, diagnostic.message
                );
            }
            println!(
                "created={}; updated={}; moved={}; unchanged={}; auto_merged={}; markers={}; conflicts={}; remote_missing={}; archived_missing={}; deleted_missing={}; out_of_scope={}; attachments_downloaded={}; stale_attachments={}; archived_stale_attachments={}; deleted_stale_attachments={}",
                report.created,
                report.updated,
                report.moved,
                report.unchanged,
                report.auto_merged,
                report.conflict_markers_written,
                report.conflicts,
                report.remote_missing,
                report.archived_missing,
                report.deleted_missing,
                report.out_of_scope,
                report.attachments_downloaded,
                report.stale_attachments,
                report.archived_stale_attachments,
                report.deleted_stale_attachments
            );
            if let Some(operation_id) = report.operation_id.as_deref() {
                println!(
                    "operation_id={operation_id}; resumed_operation={}",
                    report.resumed_operation
                );
            }
        }
    }
    outline_conflict_outcome(output, report.conflicts, "pull", "local/remote conflict(s)")
}

#[cfg(feature = "web")]
fn print_outline_pull_conflict_status(
    output: OutputFormat,
    report: &OutlinePullConflictStatusReport,
) -> Result<(), CliError> {
    match output {
        OutputFormat::Json => print_json(report),
        OutputFormat::Human | OutputFormat::Markdown => {
            for file in &report.files {
                println!(
                    "Conflict\t{}\tremote={}; marker_blocks={}; malformed={}",
                    file.local_path, file.remote_document_id, file.marker_blocks, file.malformed
                );
            }
            println!(
                "conflict_files={}; malformed={}; restored_local_files={}; applied={}",
                report.found_conflict_files,
                report.malformed_conflict_files,
                report.restored_local_files,
                report.applied
            );
            if let Some(operation_id) = report.incomplete_operation_id.as_deref() {
                println!("incomplete_operation_id={operation_id}");
            }
            Ok(())
        }
    }
}

#[cfg(feature = "web")]
fn outline_conflict_side_summary(side: &OutlineConflictSide) -> String {
    match side.state {
        OutlineConflictSideState::Unchanged => "unchanged".to_string(),
        OutlineConflictSideState::Missing => "missing".to_string(),
        OutlineConflictSideState::Removed => "removed".to_string(),
        OutlineConflictSideState::Changed => side
            .changed_fields
            .iter()
            .map(|field| match field {
                OutlineConflictField::Content => "content",
                OutlineConflictField::Title => "title",
                OutlineConflictField::Parent => "parent",
            })
            .collect::<Vec<_>>()
            .join(", "),
    }
}

fn outline_publication_options(
    paths: &VaultPaths,
    profile: &vulcan_core::config::OutlinePublishProfileConfig,
) -> Result<OutlinePublicationOptions, CliError> {
    Ok(OutlinePublicationOptions {
        block_reference_policy: profile.block_reference_policy.unwrap_or_default(),
        excluded_target_policy: profile.excluded_target_policy.unwrap_or_default(),
        redaction: vulcan_app::export::LinkRedaction::new(
            profile.excluded_target_placeholder.as_deref(),
            profile.excluded_target_keep_alias,
        ),
        link_transform: profile
            .link_transform
            .as_deref()
            .map(|path| load_outline_link_transform(paths, path))
            .transpose()
            .map_err(CliError::operation)?,
        local_roots: profile.local_roots.clone().unwrap_or_default(),
        external_documents: BTreeMap::new(),
    })
}

#[allow(clippy::too_many_arguments)]
fn run_outline_zip_export(
    output: OutputFormat,
    paths: &VaultPaths,
    request: ExportContentRequest<'_>,
    collection_title: &str,
    remove_toc: bool,
    publication_options: OutlinePublicationOptions,
    path: &Path,
    dry_run: bool,
) -> Result<(), CliError> {
    let query_report = execute_export_selection(
        paths,
        request.query,
        request.query_json,
        request.selection,
        request.read_filter,
    )
    .map_err(CliError::operation)?;
    let prepared = prepare_outline_export_data(
        paths,
        &query_report,
        request.read_filter,
        request.transforms,
        OutlineMarkdownOptions { remove_toc },
    )
    .map_err(CliError::operation)?;
    let plan = plan_outline_publication_with_options(
        paths,
        collection_title,
        &prepared.notes,
        &prepared.links,
        publication_options,
    )
    .map_err(CliError::operation)?;
    finish_outline_zip_export(output, paths, plan, path, dry_run)
}

fn finish_outline_zip_export(
    output: OutputFormat,
    paths: &VaultPaths,
    plan: vulcan_app::export::outline::OutlinePublicationPlan,
    path: &Path,
    dry_run: bool,
) -> Result<(), CliError> {
    let report = write_outline_zip(paths, path, plan, dry_run).map_err(CliError::operation)?;
    let valid = report.plan.is_valid();
    match output {
        OutputFormat::Json => print_json(&report)?,
        OutputFormat::Human | OutputFormat::Markdown => {
            print_outline_diagnostics(&report.plan.diagnostics);
            if valid {
                if report.wrote_archive {
                    println!("{}", report.path);
                } else {
                    for document in &report.plan.documents {
                        println!("{}", document.archive_path);
                    }
                    for attachment in &report.plan.attachments {
                        println!("{}", attachment.archive_path);
                    }
                }
            }
        }
    }
    if valid {
        Ok(())
    } else {
        Err(CliError::operation(
            "Outline publication plan contains unsafe diagnostics",
        ))
    }
}

#[cfg(not(feature = "web"))]
fn run_publish_command(
    _cli: &Cli,
    _paths: &VaultPaths,
    _command: &PublishCommand,
    _read_filter: Option<&PermissionFilter>,
    _use_stderr_color: bool,
    _adoption_profile: Option<&str>,
    _route_permissions: Option<&str>,
) -> Result<(), CliError> {
    Err(CliError::operation(
        "Outline publishing requires the `web` feature",
    ))
}

fn run_incremental_scan(
    paths: &VaultPaths,
    output: OutputFormat,
    use_stderr_color: bool,
    verbosity: Verbosity,
) -> Result<ScanSummary, CliError> {
    let mut progress = (output == OutputFormat::Human && !verbosity.is_quiet())
        .then(|| ScanProgressReporter::new(use_stderr_color));
    refresh_cache_incrementally_with_progress(paths, |event| {
        if let Some(progress) = progress.as_mut() {
            progress.record(&event);
        }
    })
    .map_err(CliError::operation)
}

/// Refreshes the cache after a write for exactly the paths it changed,
/// without discovering every file in the vault; see
/// [`vulcan_app::scan::refresh_cache_for_paths`].
pub(crate) fn refresh_after_write(paths: &VaultPaths, changed: &[String]) -> Result<(), CliError> {
    vulcan_app::scan::refresh_cache_for_paths(paths, changed)
        .map(drop)
        .map_err(CliError::operation)
}

/// Whether this command's refresh mode asks for a current cache.
pub(crate) fn refresh_requested(paths: &VaultPaths, cli: &Cli) -> bool {
    refresh_mode_for_target(paths, cli, RefreshTarget::Command) != AutoScanMode::Off
}

fn refresh_mode_for_target(paths: &VaultPaths, cli: &Cli, target: RefreshTarget) -> AutoScanMode {
    if let Some(mode) = cli.refresh {
        return match mode {
            RefreshMode::Off => AutoScanMode::Off,
            RefreshMode::Blocking => AutoScanMode::Blocking,
            RefreshMode::Background => AutoScanMode::Background,
        };
    }

    let scan_config = load_vault_config(paths).config.scan;
    match target {
        RefreshTarget::Command => scan_config.default_mode,
        RefreshTarget::Browse => scan_config.browse_mode,
    }
}

fn command_uses_auto_refresh(command: &Command) -> bool {
    match command {
        Command::Backlinks { .. }
        | Command::Graph { .. }
        | Command::Open { .. }
        | Command::Doctor { .. }
        | Command::Move { .. }
        | Command::RenameProperty { .. }
        | Command::MergeTags { .. }
        | Command::RenameAlias { .. }
        | Command::RenameHeading { .. }
        | Command::RenameBlockRef { .. }
        | Command::Links { .. }
        | Command::Ls { .. }
        | Command::Tags { .. }
        | Command::Properties { .. }
        | Command::Query { .. }
        | Command::Dataview { .. }
        | Command::Tasks { .. }
        | Command::Kanban { .. }
        | Command::Numerals { .. }
        | Command::Metabind { .. }
        | Command::Update { .. }
        | Command::Unset { .. }
        | Command::Search { .. }
        | Command::Changes { .. }
        | Command::Diff { .. }
        | Command::LinkMentions { .. }
        | Command::Rewrite { .. }
        | Command::Suggest { .. }
        | Command::Refactor { .. }
        | Command::Checkpoint { .. }
        | Command::Export { .. }
        | Command::Publish { .. }
        | Command::Pull { .. }
        | Command::Site { .. } => true,
        Command::Daily { command } => matches!(
            command,
            None | Some(
                DailyCommand::Latest
                    | DailyCommand::Calendar { .. }
                    | DailyCommand::Show { .. }
                    | DailyCommand::List { .. }
                    | DailyCommand::ExportIcs { .. }
            )
        ),
        Command::Periodic { command, .. } => {
            matches!(command, Some(PeriodicSubcommand::List { .. }))
        }
        Command::Edit { new, .. } => !new,
        Command::Bases { command } => matches!(
            command,
            BasesCommand::Eval { .. } | BasesCommand::Tui { .. }
        ),
        Command::Saved { command } => matches!(command, SavedCommand::Run { .. }),
        Command::Vectors { command } => matches!(
            command,
            VectorsCommand::Cluster { .. }
                | VectorsCommand::Related { .. }
                | VectorsCommand::Neighbors { .. }
                | VectorsCommand::Duplicates { .. }
        ),
        Command::Template { command, .. } => {
            matches!(command, Some(TemplateSubcommand::Insert { .. }))
        }
        Command::Note { command } => matches!(
            command,
            NoteCommand::Links { .. }
                | NoteCommand::Backlinks { .. }
                | NoteCommand::Update { .. }
                | NoteCommand::Unset { .. }
                | NoteCommand::Delete { .. }
                | NoteCommand::Info { .. }
                | NoteCommand::Doctor { .. }
                | NoteCommand::Diff { .. }
        ),
        _ => false,
    }
}

/// Whether a command in the auto-refresh set writes a new note without
/// reading the cache first, so proving the whole cache fresh beforehand
/// only costs time; it refreshes the paths it wrote afterwards. `tasks add`
/// is one unless `TaskNotes` auto-archive is configured, whose upkeep reads
/// the task index before the command runs.
fn writes_without_reading_cache(paths: &VaultPaths, command: &Command) -> bool {
    matches!(
        command,
        Command::Tasks {
            command: TasksCommand::Add { .. }
        }
    ) && !vulcan_app::tasks::tasknote_auto_archive_enabled(
        &load_vault_config(paths).config.tasknotes,
    )
}

pub(crate) fn maybe_auto_refresh_command_cache(
    paths: &VaultPaths,
    cli: &Cli,
    use_stderr_color: bool,
) -> Result<(), CliError> {
    if !command_uses_auto_refresh(&cli.command) || writes_without_reading_cache(paths, &cli.command)
    {
        return Ok(());
    }

    match refresh_mode_for_target(paths, cli, RefreshTarget::Command) {
        AutoScanMode::Off => Ok(()),
        AutoScanMode::Blocking | AutoScanMode::Background => {
            // A read-only freshness proof (QRY.4) avoids the scan's write lock
            // and transaction when nothing changed; any doubt falls back to it.
            if matches!(
                vulcan_core::prove_note_store_fresh(paths),
                Ok(vulcan_core::NoteStoreFreshness::Fresh)
            ) {
                return Ok(());
            }
            run_incremental_scan(paths, cli.output, use_stderr_color, cli.verbosity())?;
            Ok(())
        }
    }
}

/// Global arguments a Vulcan child process launched by this invocation must
/// inherit: the diagnostic level and color choice. Output format, vault, and
/// scoping flags are deliberately not forwarded because children keep their
/// own output contract and scope. Place them before the subcommand.
pub(crate) fn inherited_global_args(verbosity: Verbosity, color: ColorMode) -> Vec<String> {
    let mut args = verbosity
        .cli_args()
        .iter()
        .map(|arg| (*arg).to_string())
        .collect::<Vec<_>>();
    if color != ColorMode::Auto {
        let value = color
            .to_possible_value()
            .expect("color modes are not skipped");
        args.extend(["--color".to_string(), value.get_name().to_string()]);
    }
    args
}

fn warn_auto_commit_if_needed(policy: &AutoCommitPolicy, verbosity: Verbosity) {
    if !verbosity.is_quiet() {
        if let Some(message) = policy.warning() {
            eprintln!("warning: {message}");
        }
    }
}

fn refactor_changed_files(report: &RefactorReport) -> Vec<String> {
    report.files.iter().map(|file| file.path.clone()).collect()
}

fn bulk_mutation_changed_files(report: &BulkMutationReport) -> Vec<String> {
    report.files.iter().map(|file| file.path.clone()).collect()
}

fn move_changed_files(summary: &MoveSummary) -> Vec<String> {
    std::iter::once(summary.source_path.clone())
        .chain(std::iter::once(summary.destination_path.clone()))
        .chain(summary.rewritten_files.iter().map(|file| file.path.clone()))
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// CLI adapter for the shared Bases note-create workflow.
pub(crate) fn create_note_from_bases_view(
    paths: &VaultPaths,
    file: &str,
    view_index: usize,
    title: Option<&str>,
    dry_run: bool,
    guard: Option<&ProfilePermissionGuard>,
) -> Result<BasesCreateReport, CliError> {
    vulcan_app::bases::apply_bases_note_create(
        paths,
        file,
        view_index,
        title,
        dry_run,
        guard,
        Verbosity::Quiet,
    )
    .map_err(CliError::operation)
}

pub(crate) fn inbox_input_text(
    text: Option<&str>,
    file: Option<&PathBuf>,
) -> Result<String, CliError> {
    if let Some(file) = file {
        return fs::read_to_string(file).map_err(CliError::operation);
    }

    match text {
        Some("-") => {
            let mut buffer = String::new();
            io::stdin()
                .read_to_string(&mut buffer)
                .map_err(CliError::operation)?;
            Ok(buffer)
        }
        Some(text) => Ok(text.to_string()),
        None => Err(CliError::operation(
            "`inbox` requires text, `-`, or --file <path>",
        )),
    }
}

#[cfg(test)]
fn render_template_contents(
    template: &str,
    variables: &TemplateVariables,
    config: &TemplatesConfig,
) -> String {
    let mut rendered = String::with_capacity(template.len());
    let mut remaining = template;

    while let Some(start) = remaining.find("{{") {
        rendered.push_str(&remaining[..start]);
        let rest = &remaining[start + 2..];
        let Some(end) = rest.find("}}") else {
            rendered.push_str(&remaining[start..]);
            return rendered;
        };

        let expression = rest[..end].trim();
        let replacement =
            render_template_variable(expression, variables, config).unwrap_or_else(|| {
                let mut original = String::with_capacity(expression.len() + 4);
                original.push_str("{{");
                original.push_str(expression);
                original.push_str("}}");
                original
            });
        rendered.push_str(&replacement);
        remaining = &rest[end + 2..];
    }

    rendered.push_str(remaining);
    rendered
}

pub(crate) fn append_at_end(contents: &str, entry: &str) -> String {
    append_entry_at_end(contents, entry).updated
}

pub(crate) fn append_under_heading(contents: &str, heading: &str, entry: &str) -> String {
    vulcan_app::notes::insert_entry_under_heading(contents, heading, entry).updated
}

fn append_entry_at_end(contents: &str, entry: &str) -> NoteEntryInsertion {
    let mut prefix = contents.trim_end_matches('\n').to_string();
    if !prefix.is_empty() {
        prefix.push_str("\n\n");
    }
    let line_number = i64::try_from(prefix.lines().count().saturating_add(1))
        .expect("line count should fit in i64");
    let mut updated = prefix;
    updated.push_str(entry.trim_end());
    updated.push('\n');

    NoteEntryInsertion {
        updated,
        line_number,
        change: RefactorChange {
            before: String::new(),
            after: entry.trim_end().to_string(),
        },
    }
}

pub(crate) fn resolve_bulk_note_selection(
    filters: &[String],
    stdin: bool,
) -> Result<BulkNoteSelection, CliError> {
    if stdin {
        return Ok(BulkNoteSelection::Paths(read_note_paths_from_stdin()?));
    }
    Ok(BulkNoteSelection::Filters(filters.to_vec()))
}

pub(crate) fn read_note_paths_from_stdin() -> Result<Vec<String>, CliError> {
    if io::stdin().is_terminal() {
        return Err(CliError::operation(
            "`--stdin` requires newline-delimited note paths on stdin",
        ));
    }

    let mut buffer = String::new();
    io::stdin()
        .read_to_string(&mut buffer)
        .map_err(CliError::operation)?;

    let mut seen = HashSet::new();
    let mut paths = Vec::new();
    for line in buffer.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let normalized = trimmed.strip_prefix("./").unwrap_or(trimmed).to_string();
        if seen.insert(normalized.clone()) {
            paths.push(normalized);
        }
    }
    Ok(paths)
}

fn saved_export_format(format: ExportFormat) -> SavedExportFormat {
    match format {
        ExportFormat::Csv => SavedExportFormat::Csv,
        ExportFormat::Jsonl => SavedExportFormat::Jsonl,
    }
}

pub(crate) fn export_rows(
    rows: &[Value],
    fields: Option<&[String]>,
    export: Option<&ResolvedExport>,
) -> Result<(), CliError> {
    let Some(export) = export else {
        return Ok(());
    };

    if let Some(parent) = export.path.parent() {
        fs::create_dir_all(parent).map_err(CliError::operation)?;
    }

    match export.format {
        SavedExportFormat::Jsonl => {
            let rendered = rows
                .iter()
                .map(|row| {
                    serde_json::to_string(&select_fields(row.clone(), fields))
                        .map_err(CliError::operation)
                })
                .collect::<Result<Vec<_>, _>>()?
                .join("\n");
            let mut payload = rendered;
            if !payload.is_empty() {
                payload.push('\n');
            }
            fs::write(&export.path, payload).map_err(CliError::operation)?;
        }
        SavedExportFormat::Csv => {
            let mut writer = csv::Writer::from_path(&export.path).map_err(CliError::operation)?;
            let headers = csv_headers(rows, fields);
            writer
                .write_record(headers.iter().map(String::as_str))
                .map_err(CliError::operation)?;
            for row in rows {
                let selected = select_fields(row.clone(), fields);
                let record = headers
                    .iter()
                    .map(|header| csv_cell_for_value(selected.get(header)))
                    .collect::<Vec<_>>();
                writer.write_record(record).map_err(CliError::operation)?;
            }
            writer.flush().map_err(CliError::operation)?;
        }
    }

    Ok(())
}

fn csv_headers(rows: &[Value], fields: Option<&[String]>) -> Vec<String> {
    if let Some(fields) = fields {
        return fields.to_vec();
    }

    let mut headers = rows
        .iter()
        .filter_map(Value::as_object)
        .flat_map(|object| object.keys().cloned())
        .collect::<Vec<_>>();
    headers.sort();
    headers.dedup();
    if headers.is_empty() {
        headers.push("value".to_string());
    }
    headers
}

fn csv_cell_for_value(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(value)) => value.clone(),
        Some(Value::Bool(value)) => value.to_string(),
        Some(Value::Number(value)) => value.to_string(),
        Some(other) => serde_json::to_string(other).unwrap_or_else(|_| other.to_string()),
    }
}

fn execute_saved_report(
    paths: &VaultPaths,
    definition: &SavedReportDefinition,
    provider: Option<String>,
    controls: &ListOutputControls,
    read_filter: Option<&PermissionFilter>,
    guard: &ProfilePermissionGuard,
) -> Result<SavedExecution, CliError> {
    match &definition.query {
        SavedReportQuery::Search {
            query,
            mode,
            tag,
            path_prefix,
            has_property,
            filters,
            context_size,
            sort,
            match_case,
            raw_query,
            fuzzy,
        } => Ok(SavedExecution::Search(
            search_vault_with_filter(
                paths,
                &SearchQuery {
                    text: query.clone(),
                    tag: tag.clone(),
                    path_prefix: path_prefix.clone(),
                    has_property: has_property.clone(),
                    filters: filters.clone(),
                    provider,
                    mode: *mode,
                    sort: *sort,
                    match_case: *match_case,
                    limit: controls.requested_result_limit(),
                    context_size: *context_size,
                    raw_query: *raw_query,
                    fuzzy: *fuzzy,
                    explain: false,
                },
                read_filter,
            )
            .map_err(CliError::operation)?,
        )),
        SavedReportQuery::Notes {
            filters,
            sort_by,
            sort_descending,
        } => Ok(SavedExecution::Notes(
            query_notes_with_filter(
                paths,
                &NoteQuery {
                    filters: filters.clone(),
                    sort_by: sort_by.clone(),
                    sort_descending: *sort_descending,
                },
                read_filter,
            )
            .map_err(CliError::operation)?,
        )),
        SavedReportQuery::Bases { file } => Ok(SavedExecution::Bases(
            vulcan_app::browse::evaluate_base_file_with_guard(paths, file, guard)
                .map_err(CliError::operation)?,
        )),
    }
}

fn saved_execution_rows(execution: &SavedExecution, controls: &ListOutputControls) -> Vec<Value> {
    match execution {
        SavedExecution::Search(report) => {
            search_hit_rows(report, paginated_items(&report.hits, controls))
        }
        SavedExecution::Notes(report) => {
            note_rows(report, paginated_items(&report.notes, controls))
        }
        SavedExecution::Bases(report) => {
            let rows = bases_rows(report);
            let start = controls.offset.min(rows.len());
            let end = controls.limit.map_or(rows.len(), |limit| {
                start.saturating_add(limit).min(rows.len())
            });
            rows[start..end].to_vec()
        }
    }
}

fn run_saved_reports_batch(
    paths: &VaultPaths,
    provider: Option<&String>,
    controls: &ListOutputControls,
    names: &[String],
    all: bool,
    guard: &ProfilePermissionGuard,
) -> Result<BatchRunReport, CliError> {
    let read_filter = restricted_read_filter(guard);
    if all && !names.is_empty() {
        return Err(CliError::operation(
            "batch accepts either explicit report names or --all, not both",
        ));
    }

    let selected_names = if all {
        list_saved_reports(paths)
            .map_err(CliError::operation)?
            .into_iter()
            .map(|report| report.name)
            .collect::<Vec<_>>()
    } else {
        names.to_vec()
    };

    if selected_names.is_empty() {
        return Err(CliError::operation(
            "no saved reports selected; pass names or use --all",
        ));
    }

    let mut items = Vec::new();
    let mut succeeded = 0_usize;
    for name in selected_names {
        match load_saved_report(paths, &name).map_err(CliError::operation) {
            Ok(definition) => {
                let effective_controls =
                    controls.with_saved_defaults(definition.fields.clone(), definition.limit);
                let result = match definition.export.as_ref() {
                    Some(saved_export) => {
                        let resolved_export = resolve_saved_export(paths, saved_export);
                        execute_saved_report(
                            paths,
                            &definition,
                            provider.cloned(),
                            &effective_controls,
                            read_filter.as_ref(),
                            guard,
                        )
                        .and_then(|execution| {
                            let rows = saved_execution_rows(&execution, &effective_controls);
                            export_rows(
                                &rows,
                                effective_controls.fields.as_deref(),
                                Some(&resolved_export),
                            )?;
                            Ok(BatchRunItemReport {
                                name: definition.name.clone(),
                                kind: Some(execution.kind()),
                                ok: true,
                                row_count: Some(rows.len()),
                                export_format: Some(resolved_export.format),
                                export_path: Some(resolved_export.path.display().to_string()),
                                error: None,
                            })
                        })
                    }
                    None => Err(CliError::operation(
                        "batch mode requires each saved report to define an export target",
                    )),
                };

                match result {
                    Ok(item) => {
                        succeeded += 1;
                        items.push(item);
                    }
                    Err(error) => {
                        items.push(BatchRunItemReport {
                            name: definition.name,
                            kind: Some(definition.query.kind()),
                            ok: false,
                            row_count: None,
                            export_format: None,
                            export_path: None,
                            error: Some(error.to_string()),
                        });
                    }
                }
            }
            Err(error) => {
                items.push(BatchRunItemReport {
                    name,
                    kind: None,
                    ok: false,
                    row_count: None,
                    export_format: None,
                    export_path: None,
                    error: Some(error.to_string()),
                });
            }
        }
    }

    Ok(BatchRunReport {
        total: items.len(),
        succeeded,
        failed: items.len().saturating_sub(succeeded),
        items,
    })
}

fn doctor_summary_has_issues(summary: &vulcan_core::DoctorSummary) -> bool {
    summary.unresolved_links > 0
        || summary.ambiguous_links > 0
        || summary.broken_embeds > 0
        || summary.parse_failures > 0
        || summary.type_mismatches > 0
        || summary.unsupported_syntax > 0
        || summary.stale_index_rows > 0
        || summary.missing_index_rows > 0
        || summary.orphan_notes > 0
        || summary.orphan_assets > 0
        || summary.html_links > 0
        || summary.sync_conflict_copies > 0
        || summary.plugin_settings > 0
        || summary.audience > 0
}

fn cli_search_mode(mode: SearchMode) -> vulcan_core::search::SearchMode {
    match mode {
        SearchMode::Keyword => vulcan_core::search::SearchMode::Keyword,
        SearchMode::Hybrid => vulcan_core::search::SearchMode::Hybrid,
    }
}

fn cli_search_sort(sort: SearchSortArg) -> SearchSort {
    match sort {
        SearchSortArg::Relevance => SearchSort::Relevance,
        SearchSortArg::PathAsc => SearchSort::PathAsc,
        SearchSortArg::PathDesc => SearchSort::PathDesc,
        SearchSortArg::ModifiedNewest => SearchSort::ModifiedNewest,
        SearchSortArg::ModifiedOldest => SearchSort::ModifiedOldest,
        SearchSortArg::CreatedNewest => SearchSort::CreatedNewest,
        SearchSortArg::CreatedOldest => SearchSort::CreatedOldest,
    }
}

fn display_search_sort(sort: SearchSort) -> &'static str {
    match sort {
        SearchSort::Relevance => "relevance",
        SearchSort::PathAsc => "path-asc",
        SearchSort::PathDesc => "path-desc",
        SearchSort::ModifiedNewest => "modified-newest",
        SearchSort::ModifiedOldest => "modified-oldest",
        SearchSort::CreatedNewest => "created-newest",
        SearchSort::CreatedOldest => "created-oldest",
    }
}

fn execute_automation_run(
    paths: &VaultPaths,
    provider: Option<&String>,
    output: OutputFormat,
    use_stderr_color: bool,
    controls: &ListOutputControls,
    command: &AutomationCommand,
    guard: &ProfilePermissionGuard,
) -> Result<AutomationRunReport, CliError> {
    let AutomationCommand::Run {
        reports,
        all_reports,
        scan,
        doctor,
        doctor_fix: doctor_fix_requested,
        verify_cache: verify_cache_requested,
        repair_fts: repair_fts_requested,
        fail_on_issues: _,
    } = command
    else {
        return Err(CliError::operation(
            "automation list does not execute scans or report runs",
        ));
    };

    if !*scan
        && !*doctor
        && !*doctor_fix_requested
        && !*verify_cache_requested
        && !*repair_fts_requested
        && !*all_reports
        && reports.is_empty()
    {
        return Err(CliError::operation(
            "automation run requires at least one action",
        ));
    }

    let mut actions = Vec::new();
    let mut scan_report = None;
    if *scan {
        actions.push("scan".to_string());
        let mut progress =
            (output == OutputFormat::Human).then(|| ScanProgressReporter::new(use_stderr_color));
        scan_report = Some(
            scan_vault_with_progress(paths, ScanMode::Incremental, |event| {
                if let Some(progress) = progress.as_mut() {
                    progress.record(&event);
                }
            })
            .map_err(CliError::operation)?,
        );
    }

    let mut doctor_issues = None;
    let mut doctor_fix_report = None;
    if *doctor {
        actions.push("doctor".to_string());
        doctor_issues = Some(doctor_vault(paths).map_err(CliError::operation)?.summary);
    } else if *doctor_fix_requested {
        actions.push("doctor_fix".to_string());
        doctor_fix_report = Some(doctor_fix(paths, false).map_err(CliError::operation)?);
    }

    let mut cache_verify_report = None;
    if *verify_cache_requested {
        actions.push("cache_verify".to_string());
        cache_verify_report = Some(verify_cache(paths).map_err(CliError::operation)?);
    }

    let mut repair_fts_report = None;
    if *repair_fts_requested {
        actions.push("repair_fts".to_string());
        repair_fts_report = Some(
            repair_fts(paths, &RepairFtsQuery { dry_run: false }).map_err(CliError::operation)?,
        );
    }

    let batch_report = if *all_reports || !reports.is_empty() {
        actions.push(if *all_reports {
            "saved_reports_all".to_string()
        } else {
            "saved_reports".to_string()
        });
        Some(run_saved_reports_batch(
            paths,
            provider,
            controls,
            reports,
            *all_reports,
            guard,
        )?)
    } else {
        None
    };

    let issues_detected = doctor_issues
        .as_ref()
        .is_some_and(doctor_summary_has_issues)
        || doctor_fix_report
            .as_ref()
            .and_then(|report| report.issues_after.as_ref())
            .is_some_and(doctor_summary_has_issues)
        || cache_verify_report
            .as_ref()
            .is_some_and(|report| !report.healthy);

    Ok(AutomationRunReport {
        actions,
        reports: batch_report,
        scan: scan_report,
        doctor_issues,
        doctor_fix: doctor_fix_report,
        cache_verify: cache_verify_report,
        repair_fts: repair_fts_report,
        issues_detected,
    })
}

pub fn run() -> Result<(), CliError> {
    run_from(std::env::args_os())
}

const NOTE_SUBCOMMAND_HINTS: &[&str] = &[
    "get", "set", "create", "append", "update", "unset", "patch", "delete", "rename", "info",
    "history",
];

/// Return a human-readable hint when the user has likely mixed up `note` and `notes`.
fn detect_command_confusion(args: &[OsString]) -> Option<String> {
    let strs: Vec<&str> = args.iter().filter_map(|a| a.to_str()).collect();
    // Skip the binary name at index 0; look at index 1 for the subcommand.
    let subcommand = strs.get(1).copied().unwrap_or("");
    let rest = strs.get(2..).unwrap_or(&[]);
    if subcommand == "notes" {
        if let Some(&sub) = rest.first() {
            if NOTE_SUBCOMMAND_HINTS.contains(&sub) {
                return Some(format!(
                    "`vulcan notes {sub}` is not valid — did you mean `vulcan note {sub}`?\n\
                     `vulcan query --where ...` handles note-set queries; `vulcan note` operates on a single note."
                ));
            }
        }
    }

    // `vulcan note --where …` → should be `vulcan query --where …`
    if subcommand == "note" && rest.contains(&"--where") {
        return Some(
            "`vulcan note --where` is not valid — did you mean `vulcan query --where ...`?\n\
             `vulcan query --where ...` queries matching notes; `vulcan note` operates on a single note."
                .to_string(),
        );
    }

    None
}

fn command_index_for_alias_expansion(args: &[OsString]) -> Option<usize> {
    let mut index = 1;
    while index < args.len() {
        let rendered = args[index].to_string_lossy();
        let takes_value = takes_global_value(&rendered);
        let is_global_flag = takes_value
            || matches!(
                rendered.as_ref(),
                "--verbose" | "--quiet" | "-q" | "--no-header"
            );

        if takes_value {
            index += 2;
            continue;
        }
        if (rendered.starts_with("-C") && rendered.len() > 2)
            || rendered.starts_with("--vault=")
            || rendered.starts_with("--root=")
            || rendered.starts_with("--directory=")
            || rendered.starts_with("--output=")
            || rendered.starts_with("--refresh=")
            || rendered.starts_with("--fields=")
            || rendered.starts_with("--provider=")
            || rendered.starts_with("--permissions=")
            || rendered.starts_with("--limit=")
            || rendered.starts_with("--offset=")
            || rendered.starts_with("--color=")
        {
            index += 1;
            continue;
        }
        if is_global_flag {
            index += 1;
            continue;
        }
        return Some(index);
    }
    None
}

/// Best-effort vault root for alias expansion, which runs before clap parses
/// the arguments; it mirrors `Cli::vault_selection` and `-C` handling.
fn extract_vault_root_from_args(args: &[OsString]) -> PathBuf {
    let mut current = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let mut changed_directory = false;
    let mut selection = None;
    let mut index = 1;
    while index < args.len() {
        let rendered = args[index].to_string_lossy();
        let (flag, inline) = match rendered.split_once('=') {
            Some((flag, value)) if flag.starts_with("--") => (flag, Some(value.to_string())),
            _ => (rendered.as_ref(), None),
        };
        let attached_directory = flag
            .strip_prefix("-C")
            .filter(|value| !value.is_empty() && !flag.starts_with("--"));
        let value = || {
            inline.clone().or_else(|| {
                args.get(index + 1)
                    .map(|v| v.to_string_lossy().into_owned())
            })
        };
        match (flag, attached_directory) {
            (_, Some(directory)) => {
                current = join_directory(&current, Path::new(directory));
                changed_directory = true;
            }
            ("-C" | "--directory", None) => {
                if let Some(directory) = value() {
                    current = join_directory(&current, Path::new(&directory));
                    changed_directory = true;
                }
            }
            ("--root", None) => {
                selection = value().map(|root| VaultSelection::Root(PathBuf::from(root)));
            }
            ("--vault", None) => selection = value().map(VaultSelection::Registered),
            _ => {}
        }
        if inline.is_none() && attached_directory.is_none() && takes_global_value(flag) {
            index += 1;
        }
        index += 1;
    }
    if selection.is_none() && !changed_directory {
        selection = vault_selection_from_env(
            std::env::var_os("VULCAN_ROOT"),
            std::env::var_os("VULCAN_VAULT"),
        )
        .ok()
        .flatten();
    }
    match selection {
        Some(VaultSelection::Root(root)) => {
            let root = expand_home_path(&root).unwrap_or(root);
            named_vault_root(join_directory(&current, &root))
        }
        Some(VaultSelection::Registered(name)) => {
            registered_vault_root(&name).map_or_else(|_| current.clone(), named_vault_root)
        }
        // Alias expansion is best-effort; an invalid pointer is reported later
        // by regular vault resolution.
        None => discover_vault_root(&current).map_or(current, |discovery| discovery.root),
    }
}

fn join_directory(current: &Path, directory: &Path) -> PathBuf {
    let directory = expand_home_path(directory).unwrap_or_else(|| directory.to_path_buf());
    current.join(directory)
}

/// Global options that take a separate value argument.
fn takes_global_value(flag: &str) -> bool {
    matches!(
        flag,
        "--vault"
            | "--root"
            | "-C"
            | "--directory"
            | "--output"
            | "--refresh"
            | "--fields"
            | "--provider"
            | "--permissions"
            | "--limit"
            | "--offset"
            | "--color"
    )
}

/// Best-effort pointer resolution for an explicitly named vault during alias
/// expansion; regular vault resolution reports invalid pointers.
fn named_vault_root(path: PathBuf) -> PathBuf {
    resolve_named_vault(&path).map_or(path, |discovery| discovery.root)
}

fn split_alias_words(source: &str) -> Option<Vec<OsString>> {
    let mut words = Vec::new();
    let mut current = String::new();
    let mut chars = source.chars().peekable();
    let mut in_single = false;
    let mut in_double = false;

    while let Some(ch) = chars.next() {
        match ch {
            '\'' if !in_double => in_single = !in_single,
            '"' if !in_single => in_double = !in_double,
            '\\' if !in_single => {
                if let Some(next) = chars.next() {
                    current.push(next);
                }
            }
            _ if ch.is_whitespace() && !in_single && !in_double => {
                if !current.is_empty() {
                    words.push(OsString::from(current.clone()));
                    current.clear();
                }
            }
            _ => current.push(ch),
        }
    }

    if in_single || in_double {
        return None;
    }
    if !current.is_empty() {
        words.push(OsString::from(current));
    }
    Some(words)
}

fn should_skip_alias_expansion(args: &[OsString], command_index: usize) -> bool {
    args.get(command_index)
        .and_then(|value| value.to_str())
        .is_some_and(|command| {
            command == "notes"
                && args
                    .get(command_index + 1)
                    .and_then(|value| value.to_str())
                    .is_some_and(|next| NOTE_SUBCOMMAND_HINTS.contains(&next))
        })
}

fn expand_cli_aliases(args: &[OsString]) -> Vec<OsString> {
    let aliases = load_vault_config(&VaultPaths::new(extract_vault_root_from_args(args)))
        .config
        .aliases;
    if aliases.is_empty() {
        return args.to_vec();
    }

    let mut expanded = args.to_vec();
    for _ in 0..8 {
        let Some(command_index) = command_index_for_alias_expansion(&expanded) else {
            break;
        };
        if should_skip_alias_expansion(&expanded, command_index) {
            break;
        }
        let Some(command_name) = expanded[command_index].to_str() else {
            break;
        };
        let Some(alias) = aliases.get(command_name) else {
            break;
        };
        let Some(replacement) = split_alias_words(alias) else {
            break;
        };
        if replacement.is_empty() {
            break;
        }
        eprintln!("expanded command alias `{command_name}` as `{alias}`");
        let mut rewritten = expanded[..command_index].to_vec();
        rewritten.extend(replacement);
        rewritten.extend_from_slice(&expanded[command_index + 1..]);
        expanded = rewritten;
    }
    expanded
}

pub fn run_from<I, T>(args: I) -> Result<(), CliError>
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
{
    let args = args.into_iter().map(Into::into).collect::<Vec<OsString>>();
    let expanded_args = expand_cli_aliases(&args);
    let matches = match Cli::command()
        .subcommand_required(false)
        .arg_required_else_help(false)
        .try_get_matches_from(&expanded_args)
    {
        Ok(matches) => matches,
        Err(error) => match error.kind() {
            ErrorKind::DisplayHelp | ErrorKind::DisplayVersion => {
                error.print().map_err(CliError::operation)?;
                return Ok(());
            }
            _ => {
                if let Some(hint) = detect_command_confusion(&args) {
                    eprintln!("hint: {hint}");
                }
                return Err(CliError::clap(&error));
            }
        },
    };
    if matches.subcommand_name().is_none() {
        Cli::command().print_help().map_err(CliError::operation)?;
        println!();
        return Ok(());
    }
    let cli = Cli::from_arg_matches(&matches).map_err(|error| CliError::clap(&error))?;
    change_directories(&cli.directory)?;
    vulcan_app::daemon_config_file::allow_managed_edits(cli.force_local_edit);
    let result = if command_allows_template_prompts(&cli.command)
        && template_prompt::interactive_prompts_available()
    {
        vulcan_app::templates::with_template_prompter(
            std::rc::Rc::new(template_prompt::TerminalTemplatePrompter),
            || dispatch(&cli),
        )
    } else {
        dispatch(&cli)
    };
    for warning in vulcan_app::daemon_config_file::take_warnings() {
        eprintln!("warning: {warning}");
    }
    result
}

/// Long-running servers never stop to ask the terminal; templates they render
/// must be answered with `--var` or defaults.
fn command_allows_template_prompts(command: &Command) -> bool {
    !matches!(
        command,
        Command::Serve { .. }
            | Command::Mcp { .. }
            | Command::Lsp
            | Command::Daemon { .. }
            | Command::Site { .. }
            | Command::Editor { .. }
    )
}

/// Finish an interrupted mdbase write under the caller's profile before the
/// command runs. A failure is not reported here: the command then meets the
/// pending transaction and reports it with the repair commands. `repair`
/// commands skip this so they can inspect the transaction as found.
fn recover_interrupted_mdbase_write_before_command(cli: &Cli, paths: &VaultPaths) {
    let quiet = cli.verbosity() == Verbosity::Quiet;
    if !quiet {
        // Ids only: the files are shown by `repair mdbase-write status` to a
        // profile allowed to see them.
        for id in vulcan_core::mdbase::mdbase_write_blocked_transactions(paths) {
            eprintln!(
                "warning: mdbase write {id} is blocked: a file it touched changed since; \
                 its files stay as they are until reviewed with `vulcan repair mdbase-write status`"
            );
        }
    }
    let Ok(Some(report)) =
        vulcan_app::mdbase::recover_interrupted_mdbase_write(paths, cli.permissions.as_deref())
    else {
        return;
    };
    if quiet {
        return;
    }
    if let Some(review) = report.review {
        let action = if report.outcome.is_some() {
            "completed"
        } else {
            "rolled back"
        };
        eprintln!(
            "Recovered interrupted mdbase write {} ({action}).",
            review.transaction_id
        );
    }
}

#[allow(clippy::too_many_lines)]
fn dispatch(cli: &Cli) -> Result<(), CliError> {
    let vault_discovery = cli.vault_discovery()?;
    require_registered_knowledge_profile(&vault_discovery.root, &cli.command)?;
    // Handle `complete` before vault resolution: vault-independent contexts (e.g.
    // daily-date) must work when invoked from outside a vault by shell completion
    // hooks.  Vault-dependent contexts silently return empty output rather than
    // erroring so the shell gets a clean exit.
    if let Command::Complete {
        ref context,
        ref prefix,
    } = cli.command
    {
        if context == "daily-date" {
            // Emit vault-free candidates (keywords + last 14 days) first, then
            // supplement with existing note dates from the vault if available.
            let mut seen = std::collections::HashSet::new();
            for candidate in collect_complete_candidates_no_vault(context, prefix.as_deref()) {
                if seen.insert(candidate.clone()) {
                    println!("{candidate}");
                }
            }
            if let Ok(paths) = cli.vault_root().map(VaultPaths::new) {
                for candidate in collect_complete_candidates(&paths, context, prefix.as_deref()) {
                    if seen.insert(candidate.clone()) {
                        println!("{candidate}");
                    }
                }
            }
            return Ok(());
        }
        // All other contexts need a vault; if we can't find one, return empty.
        let Ok(paths) = cli.vault_root().map(VaultPaths::new) else {
            return Ok(());
        };
        run_complete_command(&paths, context, prefix.as_deref());
        return Ok(());
    }

    if let Command::Render(RenderArgs {
        ref file,
        mode,
        raw,
        dataview_js,
    }) = cli.command
    {
        let stdout_is_tty = io::stdout().is_terminal();
        let use_stdout_color = resolve_use_color(cli.color, stdout_is_tty);
        let render_paths = VaultPaths::new(vault_discovery.root.clone());
        // `render` also works outside a vault, where only an explicitly
        // requested profile is an error.
        let guard = match selected_permission_guard(cli, &render_paths) {
            Ok(guard) => Some(guard),
            Err(error) if cli.permissions.is_some() => return Err(error),
            Err(_) => None,
        };
        let report = commands::render::run_render_command(
            &render_paths,
            file.as_ref(),
            commands::render::RenderOptions {
                mode,
                evaluate: !raw,
                dataview_js: DataviewJsArg::resolve(dataview_js, &render_paths),
                guard: guard
                    .as_ref()
                    .map(|guard| guard as &dyn vulcan_core::PermissionGuard),
            },
        )?;
        return commands::render::print_render_report(
            cli.output,
            &report,
            stdout_is_tty,
            use_stdout_color,
        );
    }

    if let Command::SelfUpdate { ref command } = cli.command {
        return commands::update::handle_update_command(cli, command.as_ref());
    }

    if let Command::Editor { ref command } = cli.command {
        return commands::editor::handle_editor_command(cli, command);
    }

    if let Command::Device { ref command } = cli.command {
        return commands::device::handle_device_command(cli, command);
    }

    if let Command::Devices { ref command } = cli.command {
        return commands::devices::handle_devices_command(cli, command);
    }

    // The language server owns stdout and finds its vault from the client's
    // workspace unless one is named, so it skips the shared auto-refresh.
    if let Command::Lsp = cli.command {
        let vault = cli.explicit_vault_root()?;
        return vulcan_lsp::run_stdio(&vulcan_lsp::LspOptions {
            vault,
            permissions: cli.permissions.clone(),
            on_vault_open: Some(signal_session_activity),
        })
        .map_err(CliError::operation);
    }

    let paths = VaultPaths::new(vault_discovery.root.clone());
    // `--permissions` is this caller's ceiling: refuse one the vault's synced
    // configuration defines or widens before any command resolves it by name.
    // An unknown name is left to the command, which reports it as before.
    check_selected_permissions(cli, &paths)?;
    if !matches!(cli.command, Command::Repair { .. }) {
        recover_interrupted_mdbase_write_before_command(cli, &paths);
    }
    let list_controls = ListOutputControls::from_cli(cli);
    let stdout_is_tty = io::stdout().is_terminal();
    let stderr_is_tty = io::stderr().is_terminal();
    let use_stdout_color = resolve_use_color(cli.color, stdout_is_tty);
    let use_stderr_color = resolve_use_color(cli.color, stderr_is_tty);
    // A routable read decides between the daemon and this process first; it
    // refreshes the cache only if it runs here.
    if !routing::defers_refresh(cli) {
        maybe_auto_refresh_command_cache(&paths, cli, use_stderr_color)?;
    }
    let interactive_note_selection = interactive_note_selection_allowed(cli, stdout_is_tty);

    match cli.command {
        Command::Render(_) => unreachable!("render handled before vault resolution"),
        Command::SelfUpdate { .. } => unreachable!("self-update handled before vault resolution"),
        Command::Lsp => unreachable!("lsp handled before vault resolution"),
        Command::Index { ref command } => commands::index::handle_index_command(
            cli,
            &paths,
            command,
            stdout_is_tty,
            use_stderr_color,
            use_stdout_color,
        ),
        Command::Backlinks {
            ref note,
            ref export,
        } => commands::query::handle_backlinks_command(
            cli,
            &paths,
            note.as_deref(),
            export,
            interactive_note_selection,
            &list_controls,
            stdout_is_tty,
            use_stdout_color,
        ),
        Command::Graph { ref command } => commands::graph::handle_graph_command(
            cli,
            &paths,
            command,
            interactive_note_selection,
            &list_controls,
            stdout_is_tty,
            use_stdout_color,
        ),
        Command::Edit {
            ref note,
            new,
            no_commit,
        } => {
            let auto_commit = AutoCommitPolicy::for_mutation(&paths, no_commit);
            warn_auto_commit_if_needed(&auto_commit, cli.verbosity());
            let report = run_edit_command(
                &paths,
                cli,
                stdout_is_tty,
                use_stderr_color,
                note.as_deref(),
                new,
            )?;
            auto_commit
                .commit(
                    &paths,
                    "edit",
                    std::slice::from_ref(&report.path),
                    cli.permissions.as_deref(),
                    cli.verbosity(),
                )
                .map_err(CliError::operation)?;
            print_edit_report(cli.output, &report);
            Ok(())
        }
        Command::Open { ref note } => {
            let report = commands::open::run_open_command(
                &paths,
                note.as_deref(),
                interactive_note_selection,
            )?;
            commands::open::print_open_report(cli.output, &report)
        }
        Command::Browse { no_commit } => {
            commands::browse::handle_browse_command(cli, &paths, stdout_is_tty, no_commit)
        }
        Command::Note { ref command } => commands::note::handle_note_command(
            cli,
            &paths,
            command,
            interactive_note_selection,
            &list_controls,
            stdout_is_tty,
            use_stdout_color,
        ),
        Command::Completions { shell } => {
            let mut buf = Vec::new();
            let mut command = Cli::command();
            generate(shell, &mut command, "vulcan", &mut buf);
            let static_script = String::from_utf8_lossy(&buf).into_owned();
            let dynamic = generate_dynamic_completions(shell);
            // clap_complete doesn't add "not __fish_seen_subcommand_from" guards
            // for nested subcommand candidates — patch the script so subcommand
            // names stop cycling once one has been selected.
            let patched = if matches!(shell, clap_complete::Shell::Fish) {
                fix_fish_nested_subcommand_guards(&static_script)
            } else {
                static_script
            };
            if matches!(shell, clap_complete::Shell::Fish) {
                // Fish accumulates `complete -c vulcan ...` definitions when a refreshed
                // script is sourced into an existing shell session, so clear them first.
                println!("complete -c vulcan -e");
            }
            print!("{patched}");
            if !dynamic.is_empty() {
                println!("{dynamic}");
            }
            Ok(())
        }
        Command::Complete {
            ref context,
            ref prefix,
        } => {
            run_complete_command(&paths, context, prefix.as_deref());
            Ok(())
        }
        Command::Plugin { ref command } => commands::plugin::handle_plugin_command(
            cli,
            &paths,
            command,
            stdout_is_tty,
            use_stdout_color,
        ),
        Command::Tool { ref command } => commands::tool::handle_tool_command(cli, &paths, command),
        Command::Site { ref command } => {
            handle_site_command(cli, &paths, command, use_stderr_color)
        }
        Command::Agent { ref command } => {
            commands::agent::handle_agent_command(cli, &paths, command)
        }
        Command::Skill { ref command } => {
            commands::skill::handle_skill_command(cli, &paths, command)
        }
        Command::Status => {
            let report = commands::status::run_status_command(&paths)?;
            commands::status::print_status_report(cli.output, &report, use_stdout_color)
        }
        Command::Mdbase { ref command } => {
            commands::mdbase::handle_mdbase_command(cli, &paths, command)
        }
        Command::Mcp {
            ref command,
            ref removed_tool_pack,
            ref removed_tool_pack_mode,
            transport,
            ref request_timeout,
            ref bind,
            ref endpoint,
            ref auth_token,
            ref removed_oauth,
        } => {
            reject_removed_tool_pack_flags(
                removed_tool_pack.as_ref(),
                removed_tool_pack_mode.as_ref(),
            )?;
            reject_removed_mcp_oauth_flags(removed_oauth)?;
            if let Some(command) = command {
                return commands::mcp_remote::handle_mcp_command(cli, command);
            }
            let request_timeout =
                commands::runtime::parse_run_timeout(Some(request_timeout.as_str()))?
                    .unwrap_or(mcp::DEFAULT_MCP_REQUEST_TIMEOUT);
            mcp::run_mcp(
                &paths,
                cli.permissions.as_deref(),
                transport,
                &mcp::McpHttpOptions {
                    bind: bind.clone(),
                    endpoint: endpoint.clone(),
                    auth_token: auth_token.clone(),
                    public_url: None,
                    oauth_local_client_secret: None,
                    oauth_local_subject: None,
                    oauth_dcr_allowed_redirect_host: Vec::new(),
                    oauth_indieauth_authorization_endpoint: None,
                    oauth_indieauth_token_endpoint: None,
                    oauth_indieauth_me: None,
                    instance_id: None,
                    oauth_storage_dir: None,
                    oauth_credentials: None,
                    request_timeout,
                },
            )
        }
        Command::Trust { ref command } => {
            commands::runtime::handle_trust_command(cli, &paths, command.as_ref())
        }
        Command::Bases { ref command } => commands::bases::handle_bases_command(
            cli,
            &paths,
            command,
            &list_controls,
            stdout_is_tty,
            use_stdout_color,
        ),
        Command::Help {
            ref search,
            ref topic,
        } => commands::docs::handle_help_command(
            cli.output,
            topic,
            search.as_deref(),
            stdout_is_tty,
            use_stdout_color,
        ),
        Command::Describe {
            format,
            ref removed_tool_pack,
            ref removed_tool_pack_mode,
        } => {
            reject_removed_tool_pack_flags(
                removed_tool_pack.as_ref(),
                removed_tool_pack_mode.as_ref(),
            )?;
            commands::docs::handle_describe_command(
                &paths,
                cli.output,
                format,
                cli.permissions.as_deref(),
            )
        }
        Command::Doctor {
            fix,
            dry_run,
            fail_on_issues,
        } => {
            if fix {
                let report = doctor_fix(&paths, dry_run).map_err(CliError::operation)?;
                print_doctor_fix_report(cli.output, &paths, &report)?;
                if fail_on_issues {
                    let summary = report
                        .issues_after
                        .as_ref()
                        .unwrap_or(&report.issues_before);
                    if doctor_summary_has_issues(summary) {
                        return Err(CliError::issues("doctor found remaining issues"));
                    }
                }
            } else {
                let report = doctor_vault(&paths)
                    .map_err(CliError::operation)?
                    .with_audience_issues(
                        vulcan_app::publication::audience_diagnostics(&paths)
                            .map_err(CliError::operation)?,
                    );
                print_doctor_report(cli.output, &paths, &report)?;
                if fail_on_issues && doctor_summary_has_issues(&report.summary) {
                    return Err(CliError::issues("doctor found issues"));
                }
            }
            Ok(())
        }
        Command::Init(ref args) => {
            selected_permission_guard(cli, &paths)?
                .check_index()
                .map_err(CliError::operation)?;
            let report = run_init_command(&paths, args, &vault_discovery)?;
            print_init_summary(cli.output, &paths, &report)?;
            Ok(())
        }
        Command::Rebuild { dry_run } => {
            selected_permission_guard(cli, &paths)?
                .check_index()
                .map_err(CliError::operation)?;
            let mut progress = (cli.output == OutputFormat::Human)
                .then(|| ScanProgressReporter::new(use_stderr_color));
            let report = rebuild_vault_with_progress(&paths, &RebuildQuery { dry_run }, |event| {
                if let Some(progress) = progress.as_mut() {
                    progress.record(&event);
                }
            })
            .map_err(CliError::operation)?;
            print_rebuild_report(cli.output, &report, use_stdout_color)
        }
        Command::Move {
            ref source,
            ref dest,
            stdin,
            dry_run,
            no_commit,
        } => crate::commands::refactor::run_move_command(
            cli,
            &paths,
            source.as_deref(),
            dest.as_deref(),
            stdin,
            dry_run,
            no_commit,
        ),
        Command::RenameProperty {
            ref old,
            ref new,
            dry_run,
            no_commit,
        } => {
            let guard = selected_permission_guard(cli, &paths)?;
            if !guard.refactor_filter().path_permission().is_unrestricted() {
                return Err(CliError::operation(
                    "permission denied: rename-property requires unrestricted refactor scope under the selected profile",
                ));
            }
            let auto_commit = AutoCommitPolicy::for_mutation(&paths, no_commit);
            warn_auto_commit_if_needed(&auto_commit, cli.verbosity());
            let report = rename_property(&paths, old, new, dry_run, cli.permissions.as_deref())
                .map_err(CliError::operation)?;
            if !dry_run {
                let changed_paths = refactor_changed_files(&report);
                auto_commit
                    .commit(
                        &paths,
                        "rename-property",
                        &changed_paths,
                        cli.permissions.as_deref(),
                        cli.verbosity(),
                    )
                    .map_err(CliError::operation)?;
                let _ = crate::plugins::dispatch_plugin_event(
                    &paths,
                    cli.permissions.as_deref(),
                    PluginEvent::OnRefactor,
                    &serde_json::json!({
                        "kind": PluginEvent::OnRefactor,
                        "action": "rename-property",
                        "paths": changed_paths,
                    }),
                    cli.verbosity(),
                );
            }
            print_refactor_report(cli.output, &report)?;
            Ok(())
        }
        Command::MergeTags {
            ref source,
            ref dest,
            dry_run,
            no_commit,
        } => {
            let guard = selected_permission_guard(cli, &paths)?;
            if !guard.refactor_filter().path_permission().is_unrestricted() {
                return Err(CliError::operation(
                    "permission denied: merge-tags requires unrestricted refactor scope under the selected profile",
                ));
            }
            let auto_commit = AutoCommitPolicy::for_mutation(&paths, no_commit);
            warn_auto_commit_if_needed(&auto_commit, cli.verbosity());
            let report = merge_tags(&paths, source, dest, dry_run, cli.permissions.as_deref())
                .map_err(CliError::operation)?;
            if !dry_run {
                let changed_paths = refactor_changed_files(&report);
                auto_commit
                    .commit(
                        &paths,
                        "merge-tags",
                        &changed_paths,
                        cli.permissions.as_deref(),
                        cli.verbosity(),
                    )
                    .map_err(CliError::operation)?;
                let _ = crate::plugins::dispatch_plugin_event(
                    &paths,
                    cli.permissions.as_deref(),
                    PluginEvent::OnRefactor,
                    &serde_json::json!({
                        "kind": PluginEvent::OnRefactor,
                        "action": "merge-tags",
                        "paths": changed_paths,
                    }),
                    cli.verbosity(),
                );
            }
            print_refactor_report(cli.output, &report)?;
            Ok(())
        }
        Command::RenameAlias {
            ref note,
            ref old,
            ref new,
            dry_run,
            no_commit,
        } => {
            let auto_commit = AutoCommitPolicy::for_mutation(&paths, no_commit);
            warn_auto_commit_if_needed(&auto_commit, cli.verbosity());
            let note = resolve_note_argument(
                &paths,
                Some(note.as_str()),
                interactive_note_selection,
                "note to update",
            )?;
            selected_permission_guard(cli, &paths)?
                .check_refactor_path(&note)
                .map_err(CliError::operation)?;
            let report = rename_alias(&paths, &note, old, new, dry_run, cli.permissions.as_deref())
                .map_err(CliError::operation)?;
            if !dry_run {
                let changed_paths = refactor_changed_files(&report);
                auto_commit
                    .commit(
                        &paths,
                        "rename-alias",
                        &changed_paths,
                        cli.permissions.as_deref(),
                        cli.verbosity(),
                    )
                    .map_err(CliError::operation)?;
                let _ = crate::plugins::dispatch_plugin_event(
                    &paths,
                    cli.permissions.as_deref(),
                    PluginEvent::OnRefactor,
                    &serde_json::json!({
                        "kind": PluginEvent::OnRefactor,
                        "action": "rename-alias",
                        "paths": changed_paths,
                    }),
                    cli.verbosity(),
                );
            }
            print_refactor_report(cli.output, &report)?;
            Ok(())
        }
        Command::RenameHeading {
            ref note,
            ref old,
            ref new,
            dry_run,
            no_commit,
        } => {
            let auto_commit = AutoCommitPolicy::for_mutation(&paths, no_commit);
            warn_auto_commit_if_needed(&auto_commit, cli.verbosity());
            let note = resolve_note_argument(
                &paths,
                Some(note.as_str()),
                interactive_note_selection,
                "note containing heading",
            )?;
            selected_permission_guard(cli, &paths)?
                .check_refactor_path(&note)
                .map_err(CliError::operation)?;
            let report =
                rename_heading(&paths, &note, old, new, dry_run, cli.permissions.as_deref())
                    .map_err(CliError::operation)?;
            if !dry_run {
                let changed_paths = refactor_changed_files(&report);
                auto_commit
                    .commit(
                        &paths,
                        "rename-heading",
                        &changed_paths,
                        cli.permissions.as_deref(),
                        cli.verbosity(),
                    )
                    .map_err(CliError::operation)?;
                let _ = crate::plugins::dispatch_plugin_event(
                    &paths,
                    cli.permissions.as_deref(),
                    PluginEvent::OnRefactor,
                    &serde_json::json!({
                        "kind": PluginEvent::OnRefactor,
                        "action": "rename-heading",
                        "paths": changed_paths,
                    }),
                    cli.verbosity(),
                );
            }
            print_refactor_report(cli.output, &report)?;
            Ok(())
        }
        Command::RenameBlockRef {
            ref note,
            ref old,
            ref new,
            dry_run,
            no_commit,
        } => {
            let auto_commit = AutoCommitPolicy::for_mutation(&paths, no_commit);
            warn_auto_commit_if_needed(&auto_commit, cli.verbosity());
            let note = resolve_note_argument(
                &paths,
                Some(note.as_str()),
                interactive_note_selection,
                "note containing block ref",
            )?;
            selected_permission_guard(cli, &paths)?
                .check_refactor_path(&note)
                .map_err(CliError::operation)?;
            let report =
                rename_block_ref(&paths, &note, old, new, dry_run, cli.permissions.as_deref())
                    .map_err(CliError::operation)?;
            if !dry_run {
                let changed_paths = refactor_changed_files(&report);
                auto_commit
                    .commit(
                        &paths,
                        "rename-block-ref",
                        &changed_paths,
                        cli.permissions.as_deref(),
                        cli.verbosity(),
                    )
                    .map_err(CliError::operation)?;
                let _ = crate::plugins::dispatch_plugin_event(
                    &paths,
                    cli.permissions.as_deref(),
                    PluginEvent::OnRefactor,
                    &serde_json::json!({
                        "kind": PluginEvent::OnRefactor,
                        "action": "rename-block-ref",
                        "paths": changed_paths,
                    }),
                    cli.verbosity(),
                );
            }
            print_refactor_report(cli.output, &report)?;
            Ok(())
        }
        Command::Cache { ref command } => {
            commands::cache::handle_cache_command(&paths, cli.output, command)
        }
        Command::Repair { ref command } => {
            commands::index::handle_repair_command(cli, &paths, command)
        }
        Command::Serve {
            ref bind,
            no_watch,
            debounce_ms,
            ref auth_token,
        } => {
            selected_permission_guard(cli, &paths)?
                .check_index()
                .map_err(CliError::operation)?;
            serve_forever(
                &paths,
                &ServeOptions {
                    bind: bind.clone(),
                    watch: !no_watch,
                    debounce_ms,
                    auth_token: auth_token.clone(),
                    permissions: cli.permissions.clone(),
                },
            )
        }
        Command::Watch {
            debounce_ms,
            no_commit,
        } => {
            selected_permission_guard(cli, &paths)?
                .check_index()
                .map_err(CliError::operation)?;
            let auto_commit = AutoCommitPolicy::for_scan(&paths, no_commit);
            let trigger_guard = selected_permission_guard(cli, &paths)?;
            warn_auto_commit_if_needed(&auto_commit, cli.verbosity());
            if cli.output == OutputFormat::Human && stdout_is_tty {
                println!(
                    "Watching {} (debounce {}ms)",
                    paths.vault_root().display(),
                    debounce_ms
                );
            }
            watch_vault(&paths, &WatchOptions { debounce_ms }, |report| {
                let triggered_paths = run_template_creation_triggers(
                    &paths,
                    &report.created_paths,
                    cli.permissions.as_deref(),
                    cli.verbosity(),
                    &trigger_guard,
                )?;
                if !triggered_paths.is_empty() {
                    scan_vault(&paths, ScanMode::Incremental).map_err(CliError::operation)?;
                }
                print_watch_report(cli.output, &report)?;
                if !report.startup
                    && report.summary.added + report.summary.updated + report.summary.deleted > 0
                {
                    let mut changed_paths = report.paths.clone();
                    changed_paths.extend(triggered_paths);
                    changed_paths.sort();
                    changed_paths.dedup();
                    auto_commit
                        .commit(
                            &paths,
                            "scan",
                            &changed_paths,
                            cli.permissions.as_deref(),
                            cli.verbosity(),
                        )
                        .map_err(CliError::operation)?;
                }
                let _ = crate::plugins::dispatch_plugin_event(
                    &paths,
                    cli.permissions.as_deref(),
                    PluginEvent::OnScanComplete,
                    &serde_json::json!({
                        "kind": PluginEvent::OnScanComplete,
                        "mode": "watch",
                        "summary": &report.summary,
                        "paths": &report.paths,
                    }),
                    cli.verbosity(),
                );
                Ok::<(), CliError>(())
            })
            .map_err(CliError::operation)
        }
        Command::Links {
            ref note,
            ref export,
        } => commands::query::handle_links_command(
            cli,
            &paths,
            note.as_deref(),
            export,
            interactive_note_selection,
            &list_controls,
            stdout_is_tty,
            use_stdout_color,
        ),
        Command::Query {
            ref dsl,
            ref json,
            ref filters,
            ref sort,
            desc,
            list_fields,
            engine,
            format,
            ref glob,
            explain,
            exit_code,
            ref export,
        } => commands::query::handle_query_command(
            cli,
            &paths,
            dsl.as_deref(),
            json.as_deref(),
            filters,
            sort.as_ref(),
            desc,
            list_fields,
            engine,
            format,
            glob.as_deref(),
            explain,
            exit_code,
            export,
            &list_controls,
            stdout_is_tty,
            use_stdout_color,
        ),
        Command::Ls {
            ref filters,
            ref glob,
            ref tag,
            format,
            ref export,
        } => commands::query::handle_ls_command(
            cli,
            &paths,
            filters,
            glob.as_deref(),
            tag.as_deref(),
            format,
            export,
            &list_controls,
            stdout_is_tty,
            use_stdout_color,
        ),
        Command::Update {
            ref filters,
            stdin,
            ref key,
            ref value,
            dry_run,
            no_commit,
        } => commands::query::handle_update_command(
            cli, &paths, filters, stdin, key, value, dry_run, no_commit,
        ),
        Command::Unset {
            ref filters,
            stdin,
            ref key,
            dry_run,
            no_commit,
        } => commands::query::handle_unset_command(
            cli, &paths, filters, stdin, key, dry_run, no_commit,
        ),
        Command::Tags {
            ref filters,
            sort,
            count,
        } => {
            commands::query::handle_tags_command(cli, &paths, filters, sort, count, &list_controls)
        }
        Command::Properties {
            count,
            r#type,
            sort,
        } => commands::query::handle_properties_command(
            cli,
            &paths,
            sort,
            count,
            r#type,
            &list_controls,
        ),
        Command::Dataview { ref command } => commands::dataview::handle_dataview_command(
            cli,
            &paths,
            command,
            stdout_is_tty,
            use_stdout_color,
        ),
        Command::Tasks { ref command } => commands::tasks::handle_tasks_command(
            cli,
            &paths,
            command,
            &list_controls,
            stdout_is_tty,
            use_stdout_color,
            use_stderr_color,
        ),
        Command::Kanban { ref command } => commands::kanban::handle_kanban_command(
            cli,
            &paths,
            command,
            &list_controls,
            stdout_is_tty,
            use_stdout_color,
        ),
        Command::Numerals { ref command } => {
            commands::numerals::handle_numerals_command(cli, &paths, command)
        }
        Command::Metabind { ref command } => {
            commands::metabind::handle_metabind_command(cli, &paths, command)
        }
        Command::Search {
            ref query,
            ref regex,
            ref filters,
            mode,
            ref tag,
            ref path_prefix,
            ref has_property,
            sort,
            match_case,
            context_size,
            raw_query,
            fuzzy,
            explain,
            exit_code,
            ref export,
        } => commands::query::handle_search_command(
            cli,
            &paths,
            query.as_deref(),
            regex.as_deref(),
            filters,
            mode,
            tag.as_deref(),
            path_prefix.as_deref(),
            has_property.as_deref(),
            sort,
            match_case,
            context_size,
            raw_query,
            fuzzy,
            explain,
            exit_code,
            export,
            &list_controls,
            stdout_is_tty,
            use_stdout_color,
        ),
        Command::Refactor { ref command } => commands::refactor::handle_refactor_command(
            cli,
            &paths,
            command,
            &list_controls,
            stdout_is_tty,
            use_stdout_color,
        ),
        Command::Artifact { ref command } => {
            commands::artifact::handle_artifact_command(cli, &paths, command)
        }
        Command::Calendar { ref command } => {
            commands::calendar::handle_calendar_command(cli, &paths, command)
        }
        Command::Contact { ref command } => {
            commands::calendar::handle_contact_command(cli, &paths, command)
        }
        Command::Exchange { ref command } => match command {
            ExchangeCommand::Textbundle { command } => {
                commands::textbundle::handle_textbundle_command(cli, &paths, command)
            }
            ExchangeCommand::Wiki { command } => {
                commands::wiki_package::handle_wiki_package_command(cli, &paths, command)
            }
        },
        Command::Suggest { ref command } => commands::refactor::handle_suggest_command(
            cli,
            &paths,
            command,
            interactive_note_selection,
            &list_controls,
            stdout_is_tty,
            use_stdout_color,
        ),
        Command::Saved { ref command } => match command {
            SavedCommand::List => {
                let reports = list_saved_reports(&paths).map_err(CliError::operation)?;
                print_saved_report_list(
                    cli.output,
                    &reports,
                    &list_controls,
                    stdout_is_tty,
                    use_stdout_color,
                )
            }
            SavedCommand::Show { name } => {
                let definition = load_saved_report(&paths, name).map_err(CliError::operation)?;
                print_saved_report_definition(cli.output, &definition)
            }
            SavedCommand::Create { command } => {
                let definition = saved_report_definition_from_create(cli, command)?;
                save_saved_report(&paths, &definition).map_err(CliError::operation)?;
                print_saved_report_definition(cli.output, &definition)
            }
            SavedCommand::Delete { name } => {
                let path = delete_saved_report(&paths, name).map_err(CliError::operation)?;
                let report = SavedReportDeleteReport {
                    name: name.clone(),
                    path,
                    deleted: true,
                };
                print_saved_report_delete_report(cli.output, &report)
            }
            SavedCommand::Run { name, export } => {
                let read_filter = selected_read_permission_filter(cli, &paths)?;
                let guard = selected_permission_guard(cli, &paths)?;
                let definition = load_saved_report(&paths, name).map_err(CliError::operation)?;
                let effective_controls =
                    list_controls.with_saved_defaults(definition.fields.clone(), definition.limit);
                let resolved_export = resolve_runtime_export(&paths, &definition, export)?;
                let execution = execute_saved_report(
                    &paths,
                    &definition,
                    cli.provider.clone(),
                    &effective_controls,
                    read_filter.as_ref(),
                    &guard,
                )?;
                match execution {
                    SavedExecution::Search(report) => print_search_report(
                        cli.output,
                        &report,
                        &effective_controls,
                        stdout_is_tty,
                        use_stdout_color,
                        resolved_export.as_ref(),
                    ),
                    SavedExecution::Notes(report) => print_notes_report(
                        cli.output,
                        &report,
                        &effective_controls,
                        stdout_is_tty,
                        use_stdout_color,
                        resolved_export.as_ref(),
                    ),
                    SavedExecution::Bases(report) => print_bases_report(
                        cli.output,
                        &report,
                        &effective_controls,
                        stdout_is_tty,
                        use_stdout_color,
                        resolved_export.as_ref(),
                    ),
                }
            }
        },
        Command::Checkpoint { ref command } => match command {
            CheckpointCommand::Create { name } => {
                let record = create_checkpoint(&paths, name).map_err(CliError::operation)?;
                print_checkpoint_record(cli.output, &record)
            }
            CheckpointCommand::List { export } => {
                let records = list_checkpoints(&paths).map_err(CliError::operation)?;
                let export = resolve_cli_export(export)?;
                print_checkpoint_list(
                    cli.output,
                    &records,
                    &list_controls,
                    stdout_is_tty,
                    use_stdout_color,
                    export.as_ref(),
                )
            }
        },
        Command::Publish { ref command } => {
            let read_filter = selected_read_permission_filter(cli, &paths)?;
            run_publish_command(
                cli,
                &paths,
                command,
                read_filter.as_ref(),
                use_stderr_color,
                None,
                None,
            )
        }
        Command::Pull { ref command } => {
            run_pull_command(cli, &paths, command, use_stderr_color, None, None)
        }
        Command::Integration { ref command } => run_integration_command(cli, &paths, command),
        Command::Outline { ref command } => run_outline_command(cli, &paths, command),
        Command::Export { ref command } => {
            let read_filter = selected_read_permission_filter(cli, &paths)?;
            match command {
                ExportCommand::Profile { command } => match command {
                    ExportProfileCommand::List => {
                        let profiles = list_export_profiles(&paths);
                        print_export_profile_list(cli.output, &profiles)
                    }
                    ExportProfileCommand::Run { name } => {
                        run_export_profile(cli, &paths, name, read_filter.as_ref())
                    }
                    ExportProfileCommand::Serve {
                        name,
                        port,
                        debounce_ms,
                    } => run_export_profile_serve(&paths, name, *port, *debounce_ms),
                    ExportProfileCommand::Show { name } => {
                        run_export_profile_show(&paths, cli.output, name)
                    }
                    ExportProfileCommand::Create {
                        name,
                        format,
                        query,
                        query_json,
                        selection_json,
                        path,
                        site_profile,
                        title,
                        author,
                        toc,
                        backlinks,
                        frontmatter,
                        pretty,
                        graph_format,
                        replace,
                        dry_run,
                        no_commit,
                    } => {
                        let request = ExportProfileCreateRequest {
                            format: export_profile_format_from_arg(*format),
                            query: query.clone(),
                            query_json: query_json.clone(),
                            selection: parse_selection_json(selection_json.as_deref())?,
                            path: path.clone(),
                            site_profile: site_profile.clone(),
                            title: title.clone(),
                            author: author.clone(),
                            toc: export_epub_toc_style_config_from_cli(*toc),
                            backlinks: *backlinks,
                            frontmatter: *frontmatter,
                            pretty: *pretty,
                            graph_format: export_graph_format_config_from_cli(*graph_format),
                        };
                        run_export_profile_create(
                            &paths,
                            cli.output,
                            name,
                            &request,
                            *replace,
                            ConfigMutationOptions {
                                apply_mode: if *dry_run {
                                    ApplyMode::DryRun
                                } else {
                                    ApplyMode::Apply
                                },
                                commit_mode: if *no_commit {
                                    CommitMode::Skip
                                } else {
                                    CommitMode::Auto
                                },
                                verbosity: cli.verbosity(),
                            },
                        )
                    }
                    ExportProfileCommand::Set {
                        name,
                        format,
                        query,
                        query_json,
                        selection_json,
                        clear_query,
                        clear_selection,
                        path,
                        clear_path,
                        site_profile,
                        clear_site_profile,
                        title,
                        clear_title,
                        author,
                        clear_author,
                        toc,
                        clear_toc,
                        backlinks,
                        no_backlinks,
                        frontmatter,
                        no_frontmatter,
                        pretty,
                        no_pretty,
                        graph_format,
                        clear_graph_format,
                        dry_run,
                        no_commit,
                    } => {
                        let request = ExportProfileSetRequest {
                            format: format.map(export_profile_format_from_arg),
                            query: query.clone(),
                            query_json: query_json.clone(),
                            clear_query: *clear_query,
                            selection: if *clear_selection {
                                ConfigValueUpdate::Clear
                            } else if let Some(selection_json) = selection_json {
                                ConfigValueUpdate::Set(
                                    parse_selection_json(Some(selection_json))?
                                        .expect("selection JSON should parse to a value"),
                                )
                            } else {
                                ConfigValueUpdate::Keep
                            },
                            path: if *clear_path {
                                ConfigValueUpdate::Clear
                            } else if let Some(path) = path {
                                ConfigValueUpdate::Set(path.clone())
                            } else {
                                ConfigValueUpdate::Keep
                            },
                            site_profile: if *clear_site_profile {
                                ConfigValueUpdate::Clear
                            } else if let Some(site_profile) = site_profile {
                                ConfigValueUpdate::Set(site_profile.clone())
                            } else {
                                ConfigValueUpdate::Keep
                            },
                            title: if *clear_title {
                                ConfigValueUpdate::Clear
                            } else if let Some(title) = title {
                                ConfigValueUpdate::Set(title.clone())
                            } else {
                                ConfigValueUpdate::Keep
                            },
                            author: if *clear_author {
                                ConfigValueUpdate::Clear
                            } else if let Some(author) = author {
                                ConfigValueUpdate::Set(author.clone())
                            } else {
                                ConfigValueUpdate::Keep
                            },
                            toc: if *clear_toc {
                                ConfigValueUpdate::Clear
                            } else if let Some(toc) = *toc {
                                ConfigValueUpdate::Set(
                                    export_epub_toc_style_config_from_cli(Some(toc))
                                        .expect("toc setting should convert"),
                                )
                            } else {
                                ConfigValueUpdate::Keep
                            },
                            backlinks: if *backlinks {
                                BoolConfigUpdate::SetTrue
                            } else if *no_backlinks {
                                BoolConfigUpdate::Clear
                            } else {
                                BoolConfigUpdate::Keep
                            },
                            frontmatter: if *frontmatter {
                                BoolConfigUpdate::SetTrue
                            } else if *no_frontmatter {
                                BoolConfigUpdate::Clear
                            } else {
                                BoolConfigUpdate::Keep
                            },
                            pretty: if *pretty {
                                BoolConfigUpdate::SetTrue
                            } else if *no_pretty {
                                BoolConfigUpdate::Clear
                            } else {
                                BoolConfigUpdate::Keep
                            },
                            graph_format: if *clear_graph_format {
                                ConfigValueUpdate::Clear
                            } else if let Some(graph_format) = *graph_format {
                                ConfigValueUpdate::Set(
                                    export_graph_format_config_from_cli(Some(graph_format))
                                        .expect("graph format should convert"),
                                )
                            } else {
                                ConfigValueUpdate::Keep
                            },
                        };
                        run_export_profile_set(
                            &paths,
                            cli.output,
                            name,
                            &request,
                            ConfigMutationOptions {
                                apply_mode: if *dry_run {
                                    ApplyMode::DryRun
                                } else {
                                    ApplyMode::Apply
                                },
                                commit_mode: if *no_commit {
                                    CommitMode::Skip
                                } else {
                                    CommitMode::Auto
                                },
                                verbosity: cli.verbosity(),
                            },
                        )
                    }
                    ExportProfileCommand::Delete {
                        name,
                        dry_run,
                        no_commit,
                    } => run_export_profile_delete(
                        &paths,
                        cli.output,
                        name,
                        ConfigMutationOptions {
                            apply_mode: if *dry_run {
                                ApplyMode::DryRun
                            } else {
                                ApplyMode::Apply
                            },
                            commit_mode: if *no_commit {
                                CommitMode::Skip
                            } else {
                                CommitMode::Auto
                            },
                            verbosity: cli.verbosity(),
                        },
                    ),
                    ExportProfileCommand::Rule { command } => match command {
                        ExportProfileRuleCommand::List { profile } => {
                            run_export_profile_rule_list(&paths, cli.output, profile)
                        }
                        ExportProfileRuleCommand::Add {
                            profile,
                            before,
                            query,
                            query_json,
                            transforms,
                            dry_run,
                            no_commit,
                        } => {
                            let request = ExportProfileRuleRequest {
                                query: query.clone(),
                                query_json: query_json.clone(),
                                exclude_callouts: transforms.exclude_callouts.clone(),
                                exclude_headings: transforms.exclude_headings.clone(),
                                exclude_frontmatter_keys: transforms
                                    .exclude_frontmatter_keys
                                    .clone(),
                                exclude_inline_fields: transforms.exclude_inline_fields.clone(),
                                replacement_rules: transforms.replace_rules.clone(),
                            };
                            run_export_profile_rule_add(
                                &paths,
                                cli.output,
                                profile,
                                *before,
                                &request,
                                ConfigMutationOptions {
                                    apply_mode: if *dry_run {
                                        ApplyMode::DryRun
                                    } else {
                                        ApplyMode::Apply
                                    },
                                    commit_mode: if *no_commit {
                                        CommitMode::Skip
                                    } else {
                                        CommitMode::Auto
                                    },
                                    verbosity: cli.verbosity(),
                                },
                            )
                        }
                        ExportProfileRuleCommand::Update {
                            profile,
                            index,
                            query,
                            query_json,
                            transforms,
                            dry_run,
                            no_commit,
                        } => {
                            let request = ExportProfileRuleRequest {
                                query: query.clone(),
                                query_json: query_json.clone(),
                                exclude_callouts: transforms.exclude_callouts.clone(),
                                exclude_headings: transforms.exclude_headings.clone(),
                                exclude_frontmatter_keys: transforms
                                    .exclude_frontmatter_keys
                                    .clone(),
                                exclude_inline_fields: transforms.exclude_inline_fields.clone(),
                                replacement_rules: transforms.replace_rules.clone(),
                            };
                            run_export_profile_rule_update(
                                &paths,
                                cli.output,
                                profile,
                                *index,
                                &request,
                                ConfigMutationOptions {
                                    apply_mode: if *dry_run {
                                        ApplyMode::DryRun
                                    } else {
                                        ApplyMode::Apply
                                    },
                                    commit_mode: if *no_commit {
                                        CommitMode::Skip
                                    } else {
                                        CommitMode::Auto
                                    },
                                    verbosity: cli.verbosity(),
                                },
                            )
                        }
                        ExportProfileRuleCommand::Delete {
                            profile,
                            index,
                            dry_run,
                            no_commit,
                        } => run_export_profile_rule_delete(
                            &paths,
                            cli.output,
                            profile,
                            *index,
                            ConfigMutationOptions {
                                apply_mode: if *dry_run {
                                    ApplyMode::DryRun
                                } else {
                                    ApplyMode::Apply
                                },
                                commit_mode: if *no_commit {
                                    CommitMode::Skip
                                } else {
                                    CommitMode::Auto
                                },
                                verbosity: cli.verbosity(),
                            },
                        ),
                        ExportProfileRuleCommand::Move {
                            profile,
                            index,
                            before,
                            after,
                            last,
                            dry_run,
                            no_commit,
                        } => run_export_profile_rule_move(
                            &paths,
                            cli.output,
                            profile,
                            ExportProfileRuleMoveRequest {
                                index: *index,
                                before: *before,
                                after: *after,
                                last: *last,
                            },
                            ConfigMutationOptions {
                                apply_mode: if *dry_run {
                                    ApplyMode::DryRun
                                } else {
                                    ApplyMode::Apply
                                },
                                commit_mode: if *no_commit {
                                    CommitMode::Skip
                                } else {
                                    CommitMode::Auto
                                },
                                verbosity: cli.verbosity(),
                            },
                        ),
                    },
                },
                ExportCommand::Markdown {
                    query,
                    transforms,
                    evaluate,
                    path,
                    title,
                } => {
                    let report = execute_export_query_args(&paths, query, read_filter.as_ref())?;
                    let transform_rules = build_content_transform_rules(
                        &transforms.exclude_callouts,
                        &transforms.exclude_headings,
                        &transforms.exclude_frontmatter_keys,
                        &transforms.exclude_inline_fields,
                        &transforms.replace_rules,
                    )
                    .map_err(CliError::operation)?;
                    let evaluation_guard = export_evaluation_guard(cli, &paths, evaluate)?;
                    let prepared = prepare_evaluated_export_data(
                        &paths,
                        &report,
                        read_filter.as_ref(),
                        transform_rules.as_deref(),
                        export_evaluation(&paths, evaluate, evaluation_guard.as_ref()),
                    )
                    .map_err(CliError::operation)?;
                    let payload = render_markdown_export_payload(&prepared.notes, title.as_deref());
                    let summary = MarkdownExportSummary {
                        path: path
                            .as_ref()
                            .map_or_else(String::new, |path| path.display().to_string()),
                        result_count: prepared.notes.len(),
                    };
                    write_text_export(cli.output, path.as_ref(), &payload, &summary)
                }
                ExportCommand::Json {
                    query,
                    transforms,
                    evaluate,
                    path,
                    pretty,
                } => {
                    let report = execute_export_query_args(&paths, query, read_filter.as_ref())?;
                    let transform_rules = build_content_transform_rules(
                        &transforms.exclude_callouts,
                        &transforms.exclude_headings,
                        &transforms.exclude_frontmatter_keys,
                        &transforms.exclude_inline_fields,
                        &transforms.replace_rules,
                    )
                    .map_err(CliError::operation)?;
                    let evaluation_guard = export_evaluation_guard(cli, &paths, evaluate)?;
                    let prepared = prepare_evaluated_export_data(
                        &paths,
                        &report,
                        read_filter.as_ref(),
                        transform_rules.as_deref(),
                        export_evaluation(&paths, evaluate, evaluation_guard.as_ref()),
                    )
                    .map_err(CliError::operation)?;
                    let payload = render_json_export_payload(&report, &prepared.notes, *pretty)
                        .map_err(CliError::operation)?;
                    let summary = JsonExportSummary {
                        path: path
                            .as_ref()
                            .map_or_else(String::new, |path| path.display().to_string()),
                        result_count: prepared.notes.len(),
                    };
                    write_text_export(cli.output, path.as_ref(), &payload, &summary)
                }
                ExportCommand::Csv { query, path } => {
                    let report = execute_export_query_args(&paths, query, read_filter.as_ref())?;
                    let payload =
                        render_csv_export_payload(&report).map_err(CliError::operation)?;
                    let summary = CsvExportSummary {
                        path: path
                            .as_ref()
                            .map_or_else(String::new, |path| path.display().to_string()),
                        result_count: report.notes.len(),
                    };
                    write_text_export(cli.output, path.as_ref(), &payload, &summary)
                }
                ExportCommand::Graph {
                    query,
                    format,
                    path,
                } => {
                    let selection = parse_selection_json(query.selection_json.as_deref())?;
                    let report = execute_graph_export_selection(
                        &paths,
                        query.query.as_deref(),
                        query.query_json.as_deref(),
                        selection.as_ref(),
                        read_filter.as_ref(),
                    )
                    .map_err(CliError::operation)?;
                    write_graph_export(cli.output, &report, *format, path.as_ref())
                }
                ExportCommand::Epub {
                    query,
                    transforms,
                    path,
                    title,
                    author,
                    toc,
                    backlinks,
                    frontmatter,
                } => {
                    let guard = selected_permission_guard(cli, &paths)?;
                    let report = execute_export_query_args(&paths, query, read_filter.as_ref())?;
                    let transform_rules = build_content_transform_rules(
                        &transforms.exclude_callouts,
                        &transforms.exclude_headings,
                        &transforms.exclude_frontmatter_keys,
                        &transforms.exclude_inline_fields,
                        &transforms.replace_rules,
                    )
                    .map_err(CliError::operation)?;
                    let prepared = prepare_export_data(
                        &paths,
                        &report,
                        read_filter.as_ref(),
                        transform_rules.as_deref(),
                    )
                    .map_err(CliError::operation)?;
                    let summary = app_write_epub_export(
                        &paths,
                        path,
                        &prepared.notes,
                        &prepared.links,
                        AppEpubExportOptions {
                            title: title.as_deref(),
                            author: author.as_deref(),
                            backlinks: *backlinks,
                            frontmatter: *frontmatter,
                            toc_style: export_epub_toc_style_config_from_cli(Some(*toc))
                                .unwrap_or(ExportEpubTocStyleConfig::Tree),
                        },
                        AppEpubRenderCallbacks {
                            render_dataview_block: &|paths, note, language, source| {
                                render_epub_dataview_block_markdown(
                                    paths, note, language, source, &guard,
                                )
                            },
                            render_base_embed: &|paths, base, view| {
                                render_epub_base_embed_markdown(paths, base, view, &guard)
                            },
                            render_inline_value: &render_dataview_inline_value,
                        },
                    )
                    .map_err(CliError::operation)?;
                    match cli.output {
                        OutputFormat::Human | OutputFormat::Markdown => {
                            println!("{}", summary.path);
                            Ok(())
                        }
                        OutputFormat::Json => print_json(&summary),
                    }
                }
                ExportCommand::Zip {
                    query,
                    transforms,
                    evaluate,
                    path,
                } => {
                    let report = execute_export_query_args(&paths, query, read_filter.as_ref())?;
                    let transform_rules = build_content_transform_rules(
                        &transforms.exclude_callouts,
                        &transforms.exclude_headings,
                        &transforms.exclude_frontmatter_keys,
                        &transforms.exclude_inline_fields,
                        &transforms.replace_rules,
                    )
                    .map_err(CliError::operation)?;
                    let evaluation_guard = export_evaluation_guard(cli, &paths, evaluate)?;
                    let prepared = prepare_evaluated_export_data(
                        &paths,
                        &report,
                        read_filter.as_ref(),
                        transform_rules.as_deref(),
                        export_evaluation(&paths, evaluate, evaluation_guard.as_ref()),
                    )
                    .map_err(CliError::operation)?;
                    let summary =
                        write_zip_export(&paths, path, &report, &prepared.notes, &prepared.links)
                            .map_err(CliError::operation)?;
                    match cli.output {
                        OutputFormat::Human | OutputFormat::Markdown => {
                            println!("{}", summary.path);
                            Ok(())
                        }
                        OutputFormat::Json => print_json(&summary),
                    }
                }
                ExportCommand::OutlineZip {
                    profile,
                    query,
                    transforms,
                    collection_title,
                    remove_toc,
                    block_reference_policy,
                    excluded_target_policy,
                    link_transform,
                    path,
                    dry_run,
                } => {
                    if let Some(profile_name) = profile.as_deref() {
                        let loaded = load_vault_config(&paths);
                        let profile_config = loaded
                            .config
                            .publish
                            .outline
                            .profiles
                            .get(profile_name)
                            .ok_or_else(|| unknown_outline_profile(&loaded.config, profile_name))?;
                        let prepared = prepare_outline_profile_publication(
                            cli,
                            &paths,
                            profile_name,
                            profile_config,
                            read_filter.as_ref(),
                            OutlineProfileGate {
                                remote_base_url: profile_config.base_url.as_deref(),
                                dry_run: *dry_run,
                                ..OutlineProfileGate::default()
                            },
                        )?;
                        if let (Some(audience), OutputFormat::Human | OutputFormat::Markdown) =
                            (prepared.audience.as_ref(), cli.output)
                        {
                            print_publication_audience(&audience.summary(), prepared.gate.as_ref());
                        }
                        finish_outline_zip_export(
                            cli.output,
                            &paths,
                            prepared.publication,
                            path,
                            *dry_run,
                        )
                    } else {
                        let collection_title = collection_title.as_deref().ok_or_else(|| {
                            CliError::operation(
                                "Outline ZIP export requires --collection-title unless --profile is used",
                            )
                        })?;
                        let selection = parse_selection_json(query.selection_json.as_deref())?;
                        let transform_rules = build_content_transform_rules(
                            &transforms.exclude_callouts,
                            &transforms.exclude_headings,
                            &transforms.exclude_frontmatter_keys,
                            &transforms.exclude_inline_fields,
                            &transforms.replace_rules,
                        )
                        .map_err(CliError::operation)?;
                        let request = ExportContentRequest {
                            query: query.query.as_deref(),
                            query_json: query.query_json.as_deref(),
                            selection: selection.as_ref(),
                            read_filter: read_filter.as_ref(),
                            transforms: transform_rules.as_deref(),
                            evaluation: None,
                            audience: None,
                        };
                        run_outline_zip_export(
                            cli.output,
                            &paths,
                            request,
                            collection_title,
                            *remove_toc,
                            OutlinePublicationOptions {
                                block_reference_policy: match block_reference_policy
                                    .unwrap_or(OutlineBlockReferencePolicyArg::Error)
                                {
                                    OutlineBlockReferencePolicyArg::Error => {
                                        OutlineBlockReferencePolicyConfig::Error
                                    }
                                    OutlineBlockReferencePolicyArg::PlainText => {
                                        OutlineBlockReferencePolicyConfig::PlainText
                                    }
                                    OutlineBlockReferencePolicyArg::AnnotatedText => {
                                        OutlineBlockReferencePolicyConfig::AnnotatedText
                                    }
                                    OutlineBlockReferencePolicyArg::Custom => {
                                        OutlineBlockReferencePolicyConfig::Custom
                                    }
                                },
                                excluded_target_policy: match excluded_target_policy
                                    .unwrap_or(OutlineExcludedTargetPolicyArg::Error)
                                {
                                    OutlineExcludedTargetPolicyArg::Error => {
                                        OutlineExcludedTargetPolicyConfig::Error
                                    }
                                    OutlineExcludedTargetPolicyArg::PlainText => {
                                        OutlineExcludedTargetPolicyConfig::PlainText
                                    }
                                    OutlineExcludedTargetPolicyArg::AnnotatedText => {
                                        OutlineExcludedTargetPolicyConfig::AnnotatedText
                                    }
                                    OutlineExcludedTargetPolicyArg::Custom => {
                                        OutlineExcludedTargetPolicyConfig::Custom
                                    }
                                    OutlineExcludedTargetPolicyArg::Redact => {
                                        OutlineExcludedTargetPolicyConfig::Redact
                                    }
                                },
                                redaction: vulcan_app::export::LinkRedaction::default(),
                                link_transform: link_transform
                                    .as_deref()
                                    .map(|path| load_outline_link_transform(&paths, path))
                                    .transpose()
                                    .map_err(CliError::operation)?,
                                local_roots: Vec::new(),
                                external_documents: BTreeMap::new(),
                            },
                            path,
                            *dry_run,
                        )
                    }
                }
                ExportCommand::Sqlite {
                    query,
                    evaluate,
                    path,
                } => {
                    let report = execute_export_query_args(&paths, query, read_filter.as_ref())?;
                    let evaluation_guard = export_evaluation_guard(cli, &paths, evaluate)?;
                    let PreparedExportData { notes, links } = prepare_evaluated_export_data(
                        &paths,
                        &report,
                        read_filter.as_ref(),
                        None,
                        export_evaluation(&paths, evaluate, evaluation_guard.as_ref()),
                    )
                    .map_err(CliError::operation)?;
                    let summary = write_sqlite_export(path, &report, &notes, &links)
                        .map_err(CliError::operation)?;
                    match cli.output {
                        OutputFormat::Human | OutputFormat::Markdown => {
                            println!("{}", summary.path);
                            Ok(())
                        }
                        OutputFormat::Json => print_json(&summary),
                    }
                }
                ExportCommand::SearchIndex { path, pretty } => {
                    let report =
                        export_static_search_index_with_filter(&paths, read_filter.as_ref())
                            .map_err(CliError::operation)?;
                    print_static_search_index_report(cli.output, &report, path.as_ref(), *pretty)
                }
            }
        }
        Command::Config { ref command } => {
            commands::config::handle_config_command(cli, &paths, command, stdout_is_tty)
        }
        Command::Daily { ref command } => commands::periodic::handle_daily_command(
            cli,
            &paths,
            command.as_ref(),
            interactive_note_selection,
            &list_controls,
            stdout_is_tty,
            use_stdout_color,
        ),
        Command::Today { no_edit, no_commit } => commands::periodic::handle_today_command(
            cli,
            &paths,
            no_edit,
            no_commit,
            interactive_note_selection,
        ),
        Command::Git { ref command } => commands::runtime::handle_git_command(cli, &paths, command),
        Command::Sync { ref command } => commands::sync::handle_sync_command(cli, &paths, command),
        Command::Editor { .. } => unreachable!("editor handled before vault resolution"),
        Command::Device { .. } => unreachable!("device handled before vault resolution"),
        Command::Devices { .. } => unreachable!("devices handled before vault resolution"),
        Command::Daemon { ref command } => commands::daemon::handle_daemon_command(cli, command),
        Command::Vault { ref command } => commands::vault::handle_vault_command(cli, command),
        Command::Schedule { ref command } => {
            commands::schedule::handle_schedule_command(cli, &paths, command)
        }
        Command::Run {
            ref script,
            script_mode,
            ref eval,
            ref eval_file,
            ref timeout,
            ref sandbox,
            no_startup,
        } => commands::runtime::handle_run_command(
            cli,
            &paths,
            &commands::runtime::RunArgs {
                script: script.as_deref(),
                script_mode,
                eval,
                eval_file: eval_file.as_deref(),
                timeout: timeout.as_deref(),
                sandbox: sandbox.as_deref(),
                no_startup,
            },
            stdout_is_tty,
            use_stdout_color,
        ),
        Command::Web { ref command } => commands::runtime::handle_web_command(
            cli,
            &paths,
            command,
            stdout_is_tty,
            use_stdout_color,
        ),
        Command::Periodic {
            ref command,
            ref period_type,
            ref date,
            no_edit,
            no_commit,
        } => commands::periodic::handle_periodic_command(
            cli,
            &paths,
            command.as_ref(),
            period_type.as_deref(),
            date.as_deref(),
            no_edit,
            no_commit,
            interactive_note_selection,
            &list_controls,
            stdout_is_tty,
            use_stdout_color,
        ),
        Command::Changes {
            ref checkpoint,
            ref export,
        } => {
            let report = query_change_report(
                &paths,
                &checkpoint.as_ref().map_or(ChangeAnchor::LastScan, |name| {
                    ChangeAnchor::Checkpoint(name.clone())
                }),
            )
            .map_err(CliError::operation)?;
            let export = resolve_cli_export(export)?;
            print_change_report(
                cli.output,
                &report,
                &list_controls,
                stdout_is_tty,
                use_stdout_color,
                export.as_ref(),
            )
        }
        Command::Diff {
            ref note,
            ref since,
        } => {
            if let Some(note) = note.as_deref() {
                let guard = selected_permission_guard(cli, &paths)?;
                let resolved = resolve_note_reference(&paths, note).map_err(CliError::operation)?;
                guard
                    .check_read_path(&resolved.path)
                    .map_err(CliError::operation)?;
                guard.check_git().map_err(CliError::operation)?;
            }
            let report = run_diff_command(
                &paths,
                note.as_deref(),
                since.as_deref(),
                interactive_note_selection,
            )?;
            print_diff_report(cli.output, &report)
        }
        Command::Inbox {
            ref text,
            ref file,
            no_commit,
        } => {
            let report = run_inbox_command(
                &paths,
                text.as_deref(),
                file.as_ref(),
                no_commit,
                cli.verbosity(),
            )?;
            print_inbox_report(cli.output, &report)
        }
        Command::Template {
            ref command,
            ref name,
            list,
            ref path,
            ref render,
            no_commit,
        } => {
            let read_filter = selected_read_permission_filter(cli, &paths)?;
            let result = match command {
                Some(TemplateSubcommand::List) => run_template_command(
                    &paths,
                    None,
                    true,
                    None,
                    render.engine,
                    &render.vars,
                    no_commit,
                    cli.verbosity(),
                    stdout_is_tty,
                    read_filter.as_ref(),
                )?,
                Some(TemplateSubcommand::Show { name: tname }) => {
                    return run_template_show_command(&paths, tname, cli.output);
                }
                Some(TemplateSubcommand::Insert {
                    template,
                    note,
                    prepend,
                    append: _,
                    render,
                    no_commit,
                }) => TemplateCommandResult::Insert(run_template_insert_command(
                    &paths,
                    template,
                    note.as_deref(),
                    if *prepend {
                        TemplateInsertMode::Prepend
                    } else {
                        TemplateInsertMode::Append
                    },
                    render.engine,
                    &render.vars,
                    *no_commit,
                    cli.verbosity(),
                    interactive_note_selection,
                    read_filter.as_ref(),
                    cli.permissions.as_deref(),
                )?),
                Some(TemplateSubcommand::Preview {
                    template,
                    path,
                    render,
                }) => TemplateCommandResult::Preview(run_template_preview_command(
                    &paths,
                    template,
                    path.as_deref(),
                    render.engine,
                    &render.vars,
                    read_filter.as_ref(),
                )?),
                None => run_template_command(
                    &paths,
                    name.as_deref(),
                    list,
                    path.as_deref(),
                    render.engine,
                    &render.vars,
                    no_commit,
                    cli.verbosity(),
                    stdout_is_tty,
                    read_filter.as_ref(),
                )?,
            };

            match result {
                TemplateCommandResult::List(report) => {
                    print_template_list_report(cli.output, &report)
                }
                TemplateCommandResult::Create(report) => {
                    print_template_create_report(cli.output, &report)
                }
                TemplateCommandResult::Insert(report) => {
                    print_template_insert_report(cli.output, &report)
                }
                TemplateCommandResult::Preview(report) => print_template_preview_report(
                    cli.output,
                    &report,
                    stdout_is_tty,
                    use_stdout_color,
                ),
            }
        }
        Command::LinkMentions {
            ref note,
            dry_run,
            no_commit,
        } => {
            let auto_commit = AutoCommitPolicy::for_mutation(&paths, no_commit);
            warn_auto_commit_if_needed(&auto_commit, cli.verbosity());
            let report =
                link_mentions(&paths, note.as_deref(), dry_run, cli.permissions.as_deref())
                    .map_err(CliError::operation)?;
            if !dry_run {
                let changed_paths = refactor_changed_files(&report);
                auto_commit
                    .commit(
                        &paths,
                        "link-mentions",
                        &changed_paths,
                        cli.permissions.as_deref(),
                        cli.verbosity(),
                    )
                    .map_err(CliError::operation)?;
                let _ = crate::plugins::dispatch_plugin_event(
                    &paths,
                    cli.permissions.as_deref(),
                    PluginEvent::OnRefactor,
                    &serde_json::json!({
                        "kind": PluginEvent::OnRefactor,
                        "action": "link-mentions",
                        "paths": changed_paths,
                    }),
                    cli.verbosity(),
                );
            }
            print_refactor_report(cli.output, &report)
        }
        Command::Rewrite {
            ref filters,
            stdin,
            ref find,
            ref replace,
            dry_run,
            no_commit,
        } => {
            let auto_commit = AutoCommitPolicy::for_mutation(&paths, no_commit);
            warn_auto_commit_if_needed(&auto_commit, cli.verbosity());
            let selection = resolve_bulk_note_selection(filters, stdin)?;
            let report = match &selection {
                BulkNoteSelection::Filters(filters) => bulk_replace(
                    &paths,
                    filters,
                    find,
                    replace,
                    dry_run,
                    cli.permissions.as_deref(),
                ),
                BulkNoteSelection::Paths(note_paths) => {
                    vulcan_app::refactor::bulk_replace_on_paths(
                        &paths,
                        note_paths,
                        find,
                        replace,
                        dry_run,
                        cli.permissions.as_deref(),
                    )
                }
            }
            .map_err(CliError::operation)?;
            if !dry_run {
                let changed_paths = refactor_changed_files(&report);
                auto_commit
                    .commit(
                        &paths,
                        "rewrite",
                        &changed_paths,
                        cli.permissions.as_deref(),
                        cli.verbosity(),
                    )
                    .map_err(CliError::operation)?;
                let _ = crate::plugins::dispatch_plugin_event(
                    &paths,
                    cli.permissions.as_deref(),
                    PluginEvent::OnRefactor,
                    &serde_json::json!({
                        "kind": PluginEvent::OnRefactor,
                        "action": "rewrite",
                        "paths": changed_paths,
                    }),
                    cli.verbosity(),
                );
            }
            print_refactor_report(cli.output, &report)
        }
        Command::Automation { ref command } => match command {
            AutomationCommand::List => {
                let reports = list_saved_reports(&paths).map_err(CliError::operation)?;
                print_saved_report_list(
                    cli.output,
                    &reports,
                    &list_controls,
                    stdout_is_tty,
                    use_stdout_color,
                )
            }
            AutomationCommand::Run { fail_on_issues, .. } => {
                let guard = selected_permission_guard(cli, &paths)?;
                let report = execute_automation_run(
                    &paths,
                    cli.provider.as_ref(),
                    cli.output,
                    use_stderr_color,
                    &list_controls,
                    command,
                    &guard,
                )?;
                let report_failures = report
                    .reports
                    .as_ref()
                    .is_some_and(|batch| batch.failed > 0);
                print_automation_run_report(cli.output, &report)?;
                if report_failures {
                    Err(CliError::operation(
                        "one or more automation report actions failed",
                    ))
                } else if *fail_on_issues && report.issues_detected {
                    Err(CliError::issues("automation detected issues"))
                } else {
                    Ok(())
                }
            }
        },
        Command::Vectors { ref command } => commands::vectors::handle_vectors_command(
            cli,
            &paths,
            command,
            interactive_note_selection,
            &list_controls,
            stdout_is_tty,
            use_stdout_color,
            use_stderr_color,
        ),
        Command::Scan { full, no_commit } => {
            selected_permission_guard(cli, &paths)?
                .check_index()
                .map_err(CliError::operation)?;
            let auto_commit = AutoCommitPolicy::for_scan(&paths, no_commit);
            warn_auto_commit_if_needed(&auto_commit, cli.verbosity());
            let mut progress = (cli.output == OutputFormat::Human)
                .then(|| ScanProgressReporter::new(use_stderr_color));
            let summary = scan_vault_with_progress(
                &paths,
                if full {
                    ScanMode::Full
                } else {
                    ScanMode::Incremental
                },
                |event| {
                    if let Some(progress) = progress.as_mut() {
                        progress.record(&event);
                    }
                },
            )
            .map_err(CliError::operation)?;
            if summary.added + summary.updated + summary.deleted > 0 {
                auto_commit
                    .commit(
                        &paths,
                        "scan",
                        &[],
                        cli.permissions.as_deref(),
                        cli.verbosity(),
                    )
                    .map_err(CliError::operation)?;
            }
            let _ = crate::plugins::dispatch_plugin_event(
                &paths,
                cli.permissions.as_deref(),
                PluginEvent::OnScanComplete,
                &serde_json::json!({
                    "kind": PluginEvent::OnScanComplete,
                    "mode": if full { "full" } else { "incremental" },
                    "summary": &summary,
                }),
                cli.verbosity(),
            );
            print_scan_summary(cli.output, &summary, use_stdout_color);
            Ok(())
        }
    }
}

/// A registered files-only directory never acquires note services merely
/// because a CLI invocation points at its path (or a nested path).
fn require_registered_knowledge_profile(vault: &Path, command: &Command) -> Result<(), CliError> {
    if matches!(
        command,
        Command::Git { .. }
            | Command::Sync { .. }
            | Command::Vault { .. }
            | Command::Daemon { .. }
            | Command::Device { .. }
            | Command::Devices { .. }
            | Command::Editor { .. }
            | Command::SelfUpdate { .. }
            | Command::Help { .. }
            | Command::Describe { .. }
            | Command::Completions { .. }
    ) {
        return Ok(());
    }
    let Some(registration) = registered_directory_for_path(vault)? else {
        return Ok(());
    };
    if registration.capabilities().knowledge_services {
        return Ok(());
    }
    Err(CliError::operation(format!(
        "registered directory `{}` uses the files-only profile; this command requires knowledge services. Change it with `vulcan vault set {} --profile knowledge` before running this command",
        registration.id, registration.id
    )))
}

/// Tell a running daemon, in the background, that a session is starting in
/// `vault_root` so the wiki syncs before work begins. Best effort and silent:
/// unregistered vaults, a stopped daemon, and failures are all ignored, and
/// the caller never waits.
pub(crate) fn signal_session_activity(vault_root: &Path) {
    if cfg!(test) {
        return;
    }
    let root = vault_root.to_path_buf();
    let _ = std::thread::Builder::new()
        .name("vulcan-activity".to_string())
        .spawn(move || {
            let Ok(Some(registration)) = registered_directory_for_path(&root) else {
                return;
            };
            let Ok(context) = vulcan_daemon::process::DaemonProcessContext::user_default() else {
                return;
            };
            let _ =
                vulcan_daemon::process::request_wiki_activity(&context, registration.id.as_str());
        });
}

pub(crate) fn registered_directory_for_path(
    vault: &Path,
) -> Result<Option<vulcan_daemon::registry::WikiRegistration>, CliError> {
    let Some(registry) = vulcan_daemon::registry::WikiRegistry::user_default().ok() else {
        // An unregistered direct invocation has no daemon registry requirement.
        return Ok(None);
    };
    let path = resolve_vault_root(vault)?;
    let Ok(path) = std::fs::canonicalize(path) else {
        return Ok(None);
    };
    let config = registry.load().map_err(CliError::operation)?;
    Ok(config
        .vaults
        .into_iter()
        .filter(|registration| path.starts_with(&registration.path))
        .max_by_key(|registration| registration.path.as_os_str().len()))
}

fn print_search_report(
    output: OutputFormat,
    report: &SearchReport,
    list_controls: &ListOutputControls,
    stdout_is_tty: bool,
    use_color: bool,
    export: Option<&ResolvedExport>,
) -> Result<(), CliError> {
    let visible_hits = paginated_items(&report.hits, list_controls);
    let palette = AnsiPalette::new(use_color);
    let rows = search_hit_rows(report, visible_hits);

    match output {
        OutputFormat::Human | OutputFormat::Markdown => {
            if stdout_is_tty {
                println!(
                    "{} {} {}",
                    palette.cyan("Search hits for"),
                    palette.bold(&report.query),
                    palette.dim(match report.mode {
                        vulcan_core::search::SearchMode::Keyword => "keyword",
                        vulcan_core::search::SearchMode::Hybrid => "hybrid",
                    }),
                );
            }
            if let Some(plan) = report.plan.as_ref() {
                print_search_plan(plan, palette);
            }
            if visible_hits.is_empty() {
                println!("No search hits.");
                return Ok(());
            }

            if let Some(fields) = list_controls.fields.as_deref() {
                for row in &rows {
                    print_selected_human_fields(row, fields);
                }
            } else {
                for (index, hit) in visible_hits.iter().enumerate() {
                    print_search_hit(index, hit, palette);
                }
            }
            export_rows(&rows, list_controls.fields.as_deref(), export)?;
            Ok(())
        }
        OutputFormat::Json => {
            export_rows(&rows, list_controls.fields.as_deref(), export)?;
            print_json_lines(rows, list_controls.fields.as_deref())
        }
    }
}

pub(crate) fn print_markdown_output(
    output: OutputFormat,
    markdown: &str,
    stdout_is_tty: bool,
    use_color: bool,
) -> Result<(), CliError> {
    print_markdown_output_with(output, markdown, stdout_is_tty, use_color, None)
}

/// [`print_markdown_output`] for vault notes, showing line breaks inside
/// paragraphs as Obsidian does under the vault's `strict_line_breaks`.
pub(crate) fn print_note_markdown_output(
    output: OutputFormat,
    markdown: &str,
    stdout_is_tty: bool,
    use_color: bool,
    strict_line_breaks: bool,
) -> Result<(), CliError> {
    print_markdown_output_with(
        output,
        markdown,
        stdout_is_tty,
        use_color,
        Some(strict_line_breaks),
    )
}

/// `note_strict_line_breaks` is `Some` for vault notes and `None` for prose.
fn print_markdown_output_with(
    output: OutputFormat,
    markdown: &str,
    stdout_is_tty: bool,
    use_color: bool,
    note_strict_line_breaks: Option<bool>,
) -> Result<(), CliError> {
    match output {
        OutputFormat::Json => Err(CliError::operation(
            "markdown helper cannot print JSON output directly",
        )),
        OutputFormat::Human => {
            let rendered = if stdout_is_tty {
                match note_strict_line_breaks {
                    Some(strict) => terminal_markdown::render_note_markdown_for_stdout(
                        markdown, use_color, strict,
                    ),
                    None => {
                        terminal_markdown::render_terminal_markdown_for_stdout(markdown, use_color)
                    }
                }
            } else {
                markdown.to_string()
            };
            if rendered.is_empty() {
                return Ok(());
            }
            print!("{rendered}");
            if !rendered.ends_with('\n') {
                println!();
            }
            Ok(())
        }
        OutputFormat::Markdown => {
            if markdown.is_empty() {
                return Ok(());
            }
            print!("{markdown}");
            if !markdown.ends_with('\n') {
                println!();
            }
            Ok(())
        }
    }
}

fn print_saved_report_list(
    output: OutputFormat,
    reports: &[SavedReportSummary],
    list_controls: &ListOutputControls,
    stdout_is_tty: bool,
    use_color: bool,
) -> Result<(), CliError> {
    let visible_reports = paginated_items(reports, list_controls);
    let rows = saved_report_summary_rows(visible_reports);
    let palette = AnsiPalette::new(use_color);

    match output {
        OutputFormat::Human | OutputFormat::Markdown => {
            if stdout_is_tty {
                println!("{}", palette.cyan("Saved reports"));
            }
            if visible_reports.is_empty() {
                println!("No saved reports.");
                return Ok(());
            }

            if let Some(fields) = list_controls.fields.as_deref() {
                for row in &rows {
                    print_selected_human_fields(row, fields);
                }
            } else {
                for report in visible_reports {
                    let description = report
                        .description
                        .as_deref()
                        .map_or_default(|description| format!(": {description}"));
                    let export = report
                        .export
                        .as_ref()
                        .map_or_default(|export| format!(" -> {}", export.path));
                    println!(
                        "- {} [{:?}]{}{}",
                        report.name, report.kind, description, export
                    );
                }
            }
            Ok(())
        }
        OutputFormat::Json => print_json_lines(rows, list_controls.fields.as_deref()),
    }
}

fn print_saved_report_definition(
    output: OutputFormat,
    definition: &SavedReportDefinition,
) -> Result<(), CliError> {
    match output {
        OutputFormat::Human | OutputFormat::Markdown => {
            println!("Saved report: {}", definition.name);
            println!("Kind: {:?}", definition.query.kind());
            if let Some(description) = definition.description.as_deref() {
                println!("Description: {description}");
            }
            if let Some(fields) = definition.fields.as_deref() {
                println!("Fields: {}", fields.join(", "));
            }
            if let Some(limit) = definition.limit {
                println!("Limit: {limit}");
            }
            if let Some(export) = definition.export.as_ref() {
                println!("Export: {:?} -> {}", export.format, export.path);
            }
            match &definition.query {
                SavedReportQuery::Search {
                    query,
                    mode,
                    tag,
                    path_prefix,
                    has_property,
                    filters,
                    context_size,
                    sort,
                    match_case,
                    raw_query,
                    fuzzy,
                } => {
                    println!("Query: {query}");
                    println!("Mode: {mode:?}");
                    if let Some(tag) = tag.as_deref() {
                        println!("Tag: {tag}");
                    }
                    if let Some(path_prefix) = path_prefix.as_deref() {
                        println!("Path prefix: {path_prefix}");
                    }
                    if let Some(has_property) = has_property.as_deref() {
                        println!("Has property: {has_property}");
                    }
                    if !filters.is_empty() {
                        println!("Filters: {}", filters.join(" | "));
                    }
                    println!("Context size: {context_size}");
                    if let Some(sort) = sort {
                        println!("Sort: {}", display_search_sort(*sort));
                    }
                    if *match_case == Some(true) {
                        println!("Match case: true");
                    }
                    if *raw_query {
                        println!("Raw query: true");
                    }
                    if *fuzzy {
                        println!("Fuzzy fallback: true");
                    }
                }
                SavedReportQuery::Notes {
                    filters,
                    sort_by,
                    sort_descending,
                } => {
                    if !filters.is_empty() {
                        println!("Filters: {}", filters.join(" | "));
                    }
                    if let Some(sort_by) = sort_by.as_deref() {
                        println!(
                            "Sort: {}{}",
                            sort_by,
                            if *sort_descending { " desc" } else { "" }
                        );
                    }
                }
                SavedReportQuery::Bases { file } => {
                    println!("Base file: {file}");
                }
            }
            Ok(())
        }
        OutputFormat::Json => print_json(definition),
    }
}

fn print_saved_report_delete_report(
    output: OutputFormat,
    report: &SavedReportDeleteReport,
) -> Result<(), CliError> {
    match output {
        OutputFormat::Human | OutputFormat::Markdown => {
            println!(
                "Deleted saved report {} ({})",
                report.name,
                report.path.display()
            );
            Ok(())
        }
        OutputFormat::Json => print_json(report),
    }
}

fn print_notes_report(
    output: OutputFormat,
    report: &NotesReport,
    list_controls: &ListOutputControls,
    stdout_is_tty: bool,
    use_color: bool,
    export: Option<&ResolvedExport>,
) -> Result<(), CliError> {
    let visible_notes = paginated_items(&report.notes, list_controls);
    let palette = AnsiPalette::new(use_color);
    let rows = note_rows(report, visible_notes);

    match output {
        OutputFormat::Human | OutputFormat::Markdown => {
            if stdout_is_tty {
                println!("{}", palette.cyan("Notes query"));
            }
            if visible_notes.is_empty() {
                println!("No notes matched.");
                return Ok(());
            }

            if let Some(fields) = list_controls.fields.as_deref() {
                for row in &rows {
                    print_selected_human_fields(row, fields);
                }
            } else {
                for note in visible_notes {
                    print_note(note);
                }
            }
            export_rows(&rows, list_controls.fields.as_deref(), export)?;
            Ok(())
        }
        OutputFormat::Json => {
            export_rows(&rows, list_controls.fields.as_deref(), export)?;
            print_json_lines(rows, list_controls.fields.as_deref())
        }
    }
}

fn query_report_rows(report: &QueryReport, notes: &[&NoteRecord]) -> Vec<Value> {
    let query_value = serde_json::to_value(&report.query).unwrap_or(Value::Null);
    notes
        .iter()
        .map(|note| {
            serde_json::json!({
                "document_path": note.document_path,
                "file_name": note.file_name,
                "file_ext": note.file_ext,
                "file_mtime": note.file_mtime,
                "tags": note.tags,
                "starred": note.starred,
                "properties": note.properties,
                "inline_expressions": note.inline_expressions,
                "query": query_value,
            })
        })
        .collect()
}

fn query_path_rows(notes: &[&NoteRecord]) -> Vec<Value> {
    notes
        .iter()
        .map(|note| Value::String(note.document_path.clone()))
        .collect()
}

fn query_detail_rows(
    paths: &VaultPaths,
    report: &QueryReport,
    notes: &[&NoteRecord],
) -> Vec<Value> {
    let query_value = serde_json::to_value(&report.query).unwrap_or(Value::Null);
    notes
        .iter()
        .map(|note| {
            serde_json::json!({
                "document_path": note.document_path,
                "properties": note.properties,
                "preview_lines": load_note_preview_lines(paths, note.document_path.as_str(), 5),
                "query": query_value,
            })
        })
        .collect()
}

fn load_note_preview_lines(paths: &VaultPaths, document_path: &str, limit: usize) -> Vec<String> {
    fs::read_to_string(paths.vault_root().join(document_path))
        .ok()
        .map_or_default(|content| {
            content
                .lines()
                .map(str::trim_end)
                .filter(|line| !line.trim().is_empty())
                .take(limit)
                .map(ToOwned::to_owned)
                .collect()
        })
}

fn print_query_detail_human(paths: &VaultPaths, notes: &[&NoteRecord]) {
    for note in notes {
        println!("- {}", note.document_path);
        if let Some(properties) = note.properties.as_object() {
            if !properties.is_empty() {
                let summary = properties
                    .iter()
                    .take(6)
                    .map(|(key, value)| format!("{key}={}", render_human_value(value)))
                    .collect::<Vec<_>>();
                if !summary.is_empty() {
                    println!("  properties: {}", summary.join(" | "));
                }
            }
        }
        for line in load_note_preview_lines(paths, note.document_path.as_str(), 5) {
            println!("  {line}");
        }
        println!();
    }
}

fn glob_pattern_regex(pattern: &str) -> Result<Regex, CliError> {
    let mut regex = String::from("^");
    let mut chars = pattern.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '*' => {
                if chars.peek().is_some_and(|next| *next == '*') {
                    chars.next();
                    regex.push_str(".*");
                } else {
                    regex.push_str("[^/]*");
                }
            }
            '?' => regex.push_str("[^/]"),
            other => regex.push_str(&regex::escape(&other.to_string())),
        }
    }
    regex.push('$');
    Regex::new(&regex)
        .map_err(|error| CliError::operation(format!("invalid glob pattern: {error}")))
}

fn filter_notes_by_glob<'a>(
    notes: &'a [NoteRecord],
    glob: Option<&str>,
) -> Result<Vec<&'a NoteRecord>, CliError> {
    let Some(glob) = glob else {
        return Ok(notes.iter().collect());
    };
    let matcher = glob_pattern_regex(glob)?;
    Ok(notes
        .iter()
        .filter(|note| matcher.is_match(&note.document_path))
        .collect())
}

#[allow(clippy::struct_excessive_bools)]
#[derive(Clone, Copy)]
struct QueryReportRenderOptions<'a> {
    format: QueryFormatArg,
    glob: Option<&'a str>,
    explain: bool,
    verbosity: Verbosity,
    stdout_is_tty: bool,
    use_color: bool,
    no_header: bool,
    export: Option<&'a ResolvedExport>,
}

fn should_render_query_ast(output: OutputFormat, explain: bool, verbosity: Verbosity) -> bool {
    explain
        || (verbosity.is_verbose()
            && matches!(output, OutputFormat::Human | OutputFormat::Markdown))
}

#[allow(clippy::too_many_lines)]
/// Human lines for a note plan (`--explain`, QRY.5).
pub(crate) fn render_query_plan_lines(plan: &vulcan_core::plan::QueryPlanExplain) -> Vec<String> {
    let millis = |micros: u64| {
        #[allow(clippy::cast_precision_loss)]
        let millis = micros as f64 / 1000.0;
        format!("{millis:.1} ms")
    };
    vec![
        format!("frontend: {}", plan.frontend),
        format!(
            "candidates: {} via {}",
            plan.candidates, plan.candidate_path
        ),
        format!(
            "decided: {} matches, {} excluded; {} left to the {} evaluator",
            plan.decided_matches, plan.decided_out, plan.residual, plan.frontend
        ),
        format!(
            "loaded: {} notes with stored fields only, {} hydrated",
            plan.stored, plan.hydrated
        ),
        format!(
            "stages: {}",
            plan.stages
                .iter()
                .map(|stage| format!("{} {}", stage.name, millis(stage.micros)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    ]
}

#[allow(clippy::too_many_lines)]
fn print_query_report(
    paths: &VaultPaths,
    output: OutputFormat,
    report: &QueryReport,
    list_controls: &ListOutputControls,
    options: QueryReportRenderOptions<'_>,
) -> Result<(), CliError> {
    let filtered_notes = filter_notes_by_glob(&report.notes, options.glob)?;
    let start = list_controls.offset.min(filtered_notes.len());
    let end = list_controls.limit.map_or(filtered_notes.len(), |limit| {
        start.saturating_add(limit).min(filtered_notes.len())
    });
    let visible_notes = &filtered_notes[start..end];
    let palette = AnsiPalette::new(options.use_color);

    // TSV/CSV: write directly to stdout regardless of --output mode.
    if matches!(options.format, QueryFormatArg::Tsv | QueryFormatArg::Csv) {
        let rows = query_report_rows(report, visible_notes);
        let fields = list_controls.fields.as_deref();
        let headers = csv_headers(&rows, fields);
        let delimiter = if matches!(options.format, QueryFormatArg::Tsv) {
            b'\t'
        } else {
            b','
        };
        let mut writer = csv::WriterBuilder::new()
            .delimiter(delimiter)
            .from_writer(io::stdout().lock());
        if !options.no_header {
            writer
                .write_record(headers.iter().map(String::as_str))
                .map_err(CliError::operation)?;
        }
        for row in &rows {
            let selected = select_fields(row.clone(), fields);
            let record = headers
                .iter()
                .map(|h| csv_cell_for_value(selected.get(h)))
                .collect::<Vec<_>>();
            writer.write_record(record).map_err(CliError::operation)?;
        }
        writer.flush().map_err(CliError::operation)?;
        export_rows(&rows, fields, options.export)?;
        return Ok(());
    }

    match output {
        OutputFormat::Human | OutputFormat::Markdown => {
            if should_render_query_ast(output, options.explain, options.verbosity) {
                let ast_json = serde_json::to_string_pretty(&report.query)
                    .unwrap_or_else(|_| "{}".to_string());
                println!("{}", palette.cyan("Query AST:"));
                println!("{ast_json}");
                println!();
            }
            if let (true, Some(plan)) = (options.explain, report.plan.as_ref()) {
                println!("{}", palette.cyan("Query plan:"));
                for line in render_query_plan_lines(plan) {
                    println!("  {line}");
                }
                println!();
            }
            match options.format {
                QueryFormatArg::Count => {
                    println!("{}", visible_notes.len());
                    return Ok(());
                }
                QueryFormatArg::Paths => {
                    let rows = query_path_rows(visible_notes);
                    for note in visible_notes {
                        println!("{}", note.document_path);
                    }
                    export_rows(&rows, list_controls.fields.as_deref(), options.export)?;
                    return Ok(());
                }
                QueryFormatArg::Detail => {
                    if visible_notes.is_empty() {
                        println!("No notes matched.");
                        return Ok(());
                    }
                    let rows = query_detail_rows(paths, report, visible_notes);
                    print_query_detail_human(paths, visible_notes);
                    export_rows(&rows, list_controls.fields.as_deref(), options.export)?;
                    return Ok(());
                }
                QueryFormatArg::Table => {}
                QueryFormatArg::Tsv | QueryFormatArg::Csv => {
                    unreachable!("tsv/csv handled above")
                }
            }
            let rows = query_report_rows(report, visible_notes);
            if visible_notes.is_empty() {
                println!("No notes matched.");
                return Ok(());
            }
            if let Some(fields) = list_controls.fields.as_deref() {
                if options.stdout_is_tty
                    && matches!(options.format, QueryFormatArg::Table)
                    && !fields.is_empty()
                {
                    print_aligned_table(&rows, fields, options.no_header, options.use_color);
                } else {
                    for row in &rows {
                        print_selected_human_fields(row, fields);
                    }
                }
            } else {
                for note in visible_notes {
                    print_note(note);
                }
            }
            export_rows(&rows, list_controls.fields.as_deref(), options.export)?;
            Ok(())
        }
        OutputFormat::Json => {
            if matches!(options.format, QueryFormatArg::Count) {
                let payload = serde_json::json!({ "count": visible_notes.len() });
                export_rows(
                    std::slice::from_ref(&payload),
                    list_controls.fields.as_deref(),
                    options.export,
                )?;
                return print_json(&payload);
            }
            let rows = match options.format {
                QueryFormatArg::Table => query_report_rows(report, visible_notes),
                QueryFormatArg::Paths => query_path_rows(visible_notes),
                QueryFormatArg::Detail => query_detail_rows(paths, report, visible_notes),
                QueryFormatArg::Count => unreachable!("count handled above"),
                QueryFormatArg::Tsv | QueryFormatArg::Csv => {
                    unreachable!("tsv/csv handled above")
                }
            };
            if should_render_query_ast(output, options.explain, options.verbosity) {
                let mut payload = serde_json::json!({
                    "query": report.query,
                    "notes": rows,
                });
                if let (true, Some(plan)) = (options.explain, report.plan.as_ref()) {
                    payload["plan"] = serde_json::to_value(plan).unwrap_or(Value::Null);
                }
                export_rows(
                    std::slice::from_ref(&payload),
                    list_controls.fields.as_deref(),
                    options.export,
                )?;
                print_json(&payload)
            } else {
                export_rows(&rows, list_controls.fields.as_deref(), options.export)?;
                print_json_lines(rows, list_controls.fields.as_deref())
            }
        }
    }
}

fn print_rebuild_report(
    output: OutputFormat,
    report: &RebuildReport,
    use_color: bool,
) -> Result<(), CliError> {
    let palette = AnsiPalette::new(use_color);
    match output {
        OutputFormat::Human | OutputFormat::Markdown => {
            if report.dry_run {
                println!(
                    "{}: would rebuild {} discovered files with {} cached documents",
                    palette.cyan("Dry run"),
                    report.discovered,
                    report.existing_documents
                );
            } else if let Some(summary) = report.summary.as_ref() {
                println!(
                    "{} from {} files: {} added, {} updated, {} unchanged, {} deleted",
                    palette.cyan("Rebuilt cache"),
                    summary.discovered,
                    palette.green(&summary.added.to_string()),
                    palette.yellow(&summary.updated.to_string()),
                    summary.unchanged,
                    palette.red(&summary.deleted.to_string())
                );
            }
            Ok(())
        }
        OutputFormat::Json => print_json(&report),
    }
}

fn print_repair_fts_report(output: OutputFormat, report: &RepairFtsReport) -> Result<(), CliError> {
    match output {
        OutputFormat::Human | OutputFormat::Markdown => {
            if report.dry_run {
                println!(
                    "Dry run: would rebuild FTS rows for {} chunks across {} documents",
                    report.indexed_chunks, report.indexed_documents
                );
            } else {
                println!(
                    "Rebuilt FTS rows for {} chunks across {} documents",
                    report.indexed_chunks, report.indexed_documents
                );
            }
            Ok(())
        }
        OutputFormat::Json => print_json(&report),
    }
}

fn print_watch_report(output: OutputFormat, report: &WatchReport) -> Result<(), CliError> {
    match output {
        OutputFormat::Human | OutputFormat::Markdown => {
            if report.startup {
                println!(
                    "Initial scan: {} added, {} updated, {} unchanged, {} deleted",
                    report.summary.added,
                    report.summary.updated,
                    report.summary.unchanged,
                    report.summary.deleted
                );
            } else {
                println!(
                    "Watch update ({} events, {} paths): {} added, {} updated, {} unchanged, {} deleted",
                    report.event_count,
                    report.paths.len(),
                    report.summary.added,
                    report.summary.updated,
                    report.summary.unchanged,
                    report.summary.deleted
                );
            }
            Ok(())
        }
        OutputFormat::Json => print_json(report),
    }
}

fn print_mention_suggestions_report(
    output: OutputFormat,
    report: &MentionSuggestionsReport,
    list_controls: &ListOutputControls,
    stdout_is_tty: bool,
    use_color: bool,
    export: Option<&ResolvedExport>,
) -> Result<(), CliError> {
    let visible_suggestions = paginated_items(&report.suggestions, list_controls);
    let rows = mention_suggestion_rows(visible_suggestions);
    let palette = AnsiPalette::new(use_color);

    match output {
        OutputFormat::Human | OutputFormat::Markdown => {
            if stdout_is_tty {
                println!("{}", palette.cyan("Mention suggestions"));
            }
            if visible_suggestions.is_empty() {
                println!("No mention suggestions.");
                return Ok(());
            }

            if let Some(fields) = list_controls.fields.as_deref() {
                for row in &rows {
                    print_selected_human_fields(row, fields);
                }
            } else {
                for suggestion in visible_suggestions {
                    print_mention_suggestion(suggestion, palette);
                }
            }
            export_rows(&rows, list_controls.fields.as_deref(), export)?;
            Ok(())
        }
        OutputFormat::Json => {
            export_rows(&rows, list_controls.fields.as_deref(), export)?;
            print_json_lines(rows, list_controls.fields.as_deref())
        }
    }
}

fn print_link_suggestions_report(
    output: OutputFormat,
    report: &LinkSuggestionsReport,
    list_controls: &ListOutputControls,
    stdout_is_tty: bool,
    use_color: bool,
    export: Option<&ResolvedExport>,
) -> Result<(), CliError> {
    let visible_suggestions = paginated_items(&report.suggestions, list_controls);
    let rows = link_suggestion_rows(visible_suggestions);
    let palette = AnsiPalette::new(use_color);
    match output {
        OutputFormat::Human | OutputFormat::Markdown => {
            if stdout_is_tty {
                println!("{}", palette.cyan("Link suggestions"));
            }
            if visible_suggestions.is_empty() {
                println!("No link suggestions.");
                return Ok(());
            }
            if let Some(fields) = list_controls.fields.as_deref() {
                for row in &rows {
                    print_selected_human_fields(row, fields);
                }
            } else {
                for suggestion in visible_suggestions {
                    println!(
                        "- {} -> {} [{:.3}, {}, id {}]",
                        suggestion.source_path,
                        suggestion.target_path,
                        suggestion.display_score,
                        suggestion.status.as_str(),
                        suggestion.id
                    );
                }
            }
            export_rows(&rows, list_controls.fields.as_deref(), export)?;
            Ok(())
        }
        OutputFormat::Json => {
            export_rows(&rows, list_controls.fields.as_deref(), export)?;
            print_json_lines(rows, list_controls.fields.as_deref())
        }
    }
}

fn print_duplicate_suggestions_report(
    output: OutputFormat,
    report: &DuplicateSuggestionsReport,
    list_controls: &ListOutputControls,
    stdout_is_tty: bool,
    use_color: bool,
    export: Option<&ResolvedExport>,
) -> Result<(), CliError> {
    let rows = duplicate_suggestion_rows(report);
    let visible_rows = paginated_items(&rows, list_controls);
    let palette = AnsiPalette::new(use_color);

    match output {
        OutputFormat::Human | OutputFormat::Markdown => {
            if stdout_is_tty {
                println!("{}", palette.cyan("Duplicate suggestions"));
            }
            if rows.is_empty() {
                println!("No duplicate suggestions.");
                return Ok(());
            }

            if let Some(fields) = list_controls.fields.as_deref() {
                for row in visible_rows {
                    print_selected_human_fields(row, fields);
                }
            } else {
                print_duplicate_groups("Duplicate titles", &report.duplicate_titles);
                print_duplicate_groups("Alias collisions", &report.alias_collisions);
                print_merge_candidates(&report.merge_candidates, palette);
            }
            export_rows(visible_rows, list_controls.fields.as_deref(), export)?;
            Ok(())
        }
        OutputFormat::Json => {
            export_rows(visible_rows, list_controls.fields.as_deref(), export)?;
            print_json_lines(visible_rows.to_vec(), list_controls.fields.as_deref())
        }
    }
}

fn print_links_report(
    output: OutputFormat,
    report: &OutgoingLinksReport,
    list_controls: &ListOutputControls,
    stdout_is_tty: bool,
    use_color: bool,
    export: Option<&ResolvedExport>,
) -> Result<(), CliError> {
    let visible_links = paginated_items(&report.links, list_controls);
    let palette = AnsiPalette::new(use_color);
    let rows = outgoing_link_rows(report, visible_links);

    match output {
        OutputFormat::Human | OutputFormat::Markdown => {
            if stdout_is_tty {
                println!(
                    "{} {} {}",
                    palette.cyan("Links for"),
                    palette.bold(&report.note_path),
                    palette.dim(&format!("({:?})", report.matched_by))
                );
            }
            if visible_links.is_empty() {
                println!("No outgoing links.");
                return Ok(());
            }

            if let Some(fields) = list_controls.fields.as_deref() {
                for row in &rows {
                    print_selected_human_fields(row, fields);
                }
            } else {
                for link in visible_links {
                    print_outgoing_link(link);
                }
            }
            export_rows(&rows, list_controls.fields.as_deref(), export)?;
            Ok(())
        }
        OutputFormat::Json => {
            export_rows(&rows, list_controls.fields.as_deref(), export)?;
            print_json_lines(rows, list_controls.fields.as_deref())
        }
    }
}

fn print_backlinks_report(
    output: OutputFormat,
    report: &BacklinksReport,
    list_controls: &ListOutputControls,
    stdout_is_tty: bool,
    use_color: bool,
    export: Option<&ResolvedExport>,
) -> Result<(), CliError> {
    let visible_backlinks = paginated_items(&report.backlinks, list_controls);
    let palette = AnsiPalette::new(use_color);
    let rows = backlink_rows(report, visible_backlinks);

    match output {
        OutputFormat::Human | OutputFormat::Markdown => {
            if stdout_is_tty {
                println!(
                    "{} {} {}",
                    palette.cyan("Backlinks for"),
                    palette.bold(&report.note_path),
                    palette.dim(&format!("({:?})", report.matched_by))
                );
            }
            if visible_backlinks.is_empty() {
                println!("No backlinks.");
                return Ok(());
            }

            if let Some(fields) = list_controls.fields.as_deref() {
                for row in &rows {
                    print_selected_human_fields(row, fields);
                }
            } else {
                for backlink in visible_backlinks {
                    print_backlink(backlink);
                }
            }
            export_rows(&rows, list_controls.fields.as_deref(), export)?;
            Ok(())
        }
        OutputFormat::Json => {
            export_rows(&rows, list_controls.fields.as_deref(), export)?;
            print_json_lines(rows, list_controls.fields.as_deref())
        }
    }
}

pub(crate) fn wrap_config_section_toml(section: &str, value: TomlValue) -> TomlValue {
    let mut wrapped = value;
    for part in section.split('.').rev() {
        let mut table = toml::map::Map::new();
        table.insert(part.to_string(), wrapped);
        wrapped = TomlValue::Table(table);
    }
    wrapped
}

fn export_profile_format_from_arg(format: ExportProfileFormatArg) -> ExportProfileFormat {
    match format {
        ExportProfileFormatArg::Markdown => ExportProfileFormat::Markdown,
        ExportProfileFormatArg::Json => ExportProfileFormat::Json,
        ExportProfileFormatArg::Csv => ExportProfileFormat::Csv,
        ExportProfileFormatArg::Graph => ExportProfileFormat::Graph,
        ExportProfileFormatArg::Epub => ExportProfileFormat::Epub,
        ExportProfileFormatArg::Zip => ExportProfileFormat::Zip,
        ExportProfileFormatArg::Sqlite => ExportProfileFormat::Sqlite,
        ExportProfileFormatArg::SearchIndex => ExportProfileFormat::SearchIndex,
        ExportProfileFormatArg::FrontendBundle => ExportProfileFormat::FrontendBundle,
    }
}

fn export_graph_format_config_from_cli(
    format: Option<GraphExportFormat>,
) -> Option<ExportGraphFormatConfig> {
    format.map(|format| match format {
        GraphExportFormat::Json => ExportGraphFormatConfig::Json,
        GraphExportFormat::Dot => ExportGraphFormatConfig::Dot,
        GraphExportFormat::Graphml => ExportGraphFormatConfig::Graphml,
    })
}

fn export_epub_toc_style_config_from_cli(
    style: Option<EpubTocStyle>,
) -> Option<ExportEpubTocStyleConfig> {
    style.map(|style| match style {
        EpubTocStyle::Tree => ExportEpubTocStyleConfig::Tree,
        EpubTocStyle::Flat => ExportEpubTocStyleConfig::Flat,
    })
}

fn print_export_profile_show_report(
    output: OutputFormat,
    report: &ExportProfileShowReport,
) -> Result<(), CliError> {
    match output {
        OutputFormat::Human | OutputFormat::Markdown => {
            print!("{}", report.rendered_toml);
            for diagnostic in &report.diagnostics {
                eprintln!(
                    "warning: {}: {}",
                    diagnostic.path.display(),
                    diagnostic.message
                );
            }
            Ok(())
        }
        OutputFormat::Json => print_json(report),
    }
}

fn print_export_profile_write_report(
    output: OutputFormat,
    report: &ExportProfileWriteReport,
) -> Result<(), CliError> {
    match output {
        OutputFormat::Human | OutputFormat::Markdown => {
            if report.dry_run {
                if report.action == ExportProfileWriteAction::Unchanged {
                    println!(
                        "No changes for export profile `{}` in {}",
                        report.name,
                        report.config_path.display()
                    );
                } else {
                    match report.action {
                        ExportProfileWriteAction::Created => println!(
                            "Would create export profile `{}` in {}",
                            report.name,
                            report.config_path.display()
                        ),
                        ExportProfileWriteAction::Replaced => println!(
                            "Would replace export profile `{}` in {}",
                            report.name,
                            report.config_path.display()
                        ),
                        ExportProfileWriteAction::Updated => println!(
                            "Would update export profile `{}` in {}",
                            report.name,
                            report.config_path.display()
                        ),
                        ExportProfileWriteAction::Unchanged => {}
                    }
                    print!("{}", report.rendered_toml);
                }
            } else {
                match report.action {
                    ExportProfileWriteAction::Created => {
                        println!(
                            "Created export profile `{}` in {}",
                            report.name,
                            report.config_path.display()
                        );
                        print!("{}", report.rendered_toml);
                    }
                    ExportProfileWriteAction::Replaced => {
                        println!(
                            "Replaced export profile `{}` in {}",
                            report.name,
                            report.config_path.display()
                        );
                        print!("{}", report.rendered_toml);
                    }
                    ExportProfileWriteAction::Updated => {
                        println!(
                            "Updated export profile `{}` in {}",
                            report.name,
                            report.config_path.display()
                        );
                        print!("{}", report.rendered_toml);
                    }
                    ExportProfileWriteAction::Unchanged => {
                        println!(
                            "No changes for export profile `{}` in {}",
                            report.name,
                            report.config_path.display()
                        );
                    }
                }
            }
            for diagnostic in &report.diagnostics {
                eprintln!(
                    "warning: {}: {}",
                    diagnostic.path.display(),
                    diagnostic.message
                );
            }
            Ok(())
        }
        OutputFormat::Json => print_json(report),
    }
}

fn print_export_profile_delete_report(
    output: OutputFormat,
    report: &ExportProfileDeleteReport,
) -> Result<(), CliError> {
    match output {
        OutputFormat::Human | OutputFormat::Markdown => {
            if report.dry_run {
                if report.deleted {
                    println!(
                        "Would delete export profile `{}` from {}",
                        report.name,
                        report.config_path.display()
                    );
                } else {
                    println!(
                        "Export profile `{}` was not present in {}",
                        report.name,
                        report.config_path.display()
                    );
                }
            } else if report.deleted {
                println!(
                    "Deleted export profile `{}` from {}",
                    report.name,
                    report.config_path.display()
                );
            } else {
                println!(
                    "Export profile `{}` was not present in {}",
                    report.name,
                    report.config_path.display()
                );
            }
            for diagnostic in &report.diagnostics {
                eprintln!(
                    "warning: {}: {}",
                    diagnostic.path.display(),
                    diagnostic.message
                );
            }
            Ok(())
        }
        OutputFormat::Json => print_json(report),
    }
}

fn print_export_profile_rule_list(
    output: OutputFormat,
    name: &str,
    entries: &[ExportProfileRuleListEntry],
) -> Result<(), CliError> {
    match output {
        OutputFormat::Json => print_json(&entries.to_vec()),
        OutputFormat::Human | OutputFormat::Markdown => {
            if entries.is_empty() {
                println!("No content transform rules configured for export profile `{name}`");
                return Ok(());
            }
            for entry in entries {
                let rule = entry.rule.as_object().ok_or_else(|| {
                    CliError::operation("export profile rule did not serialize to an object")
                })?;
                let query = rule
                    .get("query")
                    .and_then(Value::as_str)
                    .or_else(|| rule.get("query_json").and_then(Value::as_str))
                    .unwrap_or("<all exported notes>");
                println!(
                    "{}  query={}  callouts={}  headings={}  frontmatter_keys={}  inline_fields={}  replace={}",
                    entry.index,
                    query,
                    rule.get("exclude_callouts")
                        .and_then(Value::as_array)
                        .map_or(0, Vec::len),
                    rule.get("exclude_headings")
                        .and_then(Value::as_array)
                        .map_or(0, Vec::len),
                    rule.get("exclude_frontmatter_keys")
                        .and_then(Value::as_array)
                        .map_or(0, Vec::len),
                    rule.get("exclude_inline_fields")
                        .and_then(Value::as_array)
                        .map_or(0, Vec::len),
                    rule.get("replace")
                        .and_then(Value::as_array)
                        .map_or(0, Vec::len),
                );
            }
            Ok(())
        }
    }
}

fn handle_site_command(
    cli: &Cli,
    paths: &VaultPaths,
    command: &SiteCommand,
    use_stderr_color: bool,
) -> Result<(), CliError> {
    let output = cli.output;
    let read_filter = selected_read_permission_filter(cli, paths)?;
    match command {
        SiteCommand::Build {
            profile,
            output_dir,
            clean,
            dry_run,
            watch,
            debounce_ms,
            strict,
            fail_on_warning,
        } => {
            let request = SiteBuildRequest {
                profile: profile.clone(),
                output_dir: output_dir.clone(),
                clean: *clean,
                dry_run: *dry_run,
            };
            let mut progress = (output == OutputFormat::Human)
                .then(|| SiteBuildProgressReporter::new(use_stderr_color));
            let report = build_site_with_policy_and_progress(
                paths,
                &request,
                *strict,
                *fail_on_warning,
                read_filter.as_ref(),
                |event| {
                    if let Some(progress) = progress.as_mut() {
                        progress.record(event);
                    }
                },
            )?;
            print_site_build_report(output, &report)?;
            if *watch {
                watch_site_builds_forever(
                    output,
                    paths,
                    &request,
                    *debounce_ms,
                    (*strict, *fail_on_warning),
                    read_filter.as_ref(),
                    use_stderr_color,
                )?;
            }
            Ok(())
        }
        SiteCommand::Serve {
            profile,
            output_dir,
            port,
            watch,
            debounce_ms,
            strict,
            fail_on_warning,
        } => {
            let handle = spawn_site_server(
                paths.clone(),
                SiteServeOptions {
                    profile: profile.clone(),
                    output_dir: output_dir.clone(),
                    port: *port,
                    watch: *watch,
                    debounce_ms: *debounce_ms,
                    strict: *strict,
                    fail_on_warning: *fail_on_warning,
                    read_filter: read_filter.clone(),
                },
            )?;
            let addr = handle.addr();
            match output {
                OutputFormat::Json => print_json(&json!({
                    "ok": true,
                    "profile": profile.clone().unwrap_or_else(|| "default".to_string()),
                    "url": format!("http://{addr}/"),
                    "watch": watch,
                    "strict": *strict || *fail_on_warning,
                }))?,
                OutputFormat::Human | OutputFormat::Markdown => {
                    println!(
                        "Serving static site at http://{addr}/{}",
                        if *watch { " (watch enabled)" } else { "" }
                    );
                }
            }
            handle.join()
        }
        SiteCommand::Profiles => {
            let report = app_build_site_profiles_report(paths).map_err(CliError::operation)?;
            print_site_profile_list_report(output, &report)
        }
        SiteCommand::Doctor { profile } => {
            let report = app_build_site_doctor_report(paths, profile.as_deref())
                .map_err(CliError::operation)?;
            print_site_doctor_report(output, &report)
        }
    }
}

fn print_export_profile_rule_write_report(
    output: OutputFormat,
    report: &ExportProfileRuleWriteReport,
) -> Result<(), CliError> {
    match output {
        OutputFormat::Json => print_json(report),
        OutputFormat::Human | OutputFormat::Markdown => {
            let message = match (report.dry_run, report.action) {
                (true, ExportProfileRuleWriteAction::Added) => "Would add",
                (true, ExportProfileRuleWriteAction::Updated) => "Would update",
                (true, ExportProfileRuleWriteAction::Moved) => "Would move",
                (true, ExportProfileRuleWriteAction::Deleted) => "Would delete",
                (true | false, ExportProfileRuleWriteAction::Unchanged) => "No changes for",
                (false, ExportProfileRuleWriteAction::Added) => "Added",
                (false, ExportProfileRuleWriteAction::Updated) => "Updated",
                (false, ExportProfileRuleWriteAction::Moved) => "Moved",
                (false, ExportProfileRuleWriteAction::Deleted) => "Deleted",
            };
            match report.action {
                ExportProfileRuleWriteAction::Deleted | ExportProfileRuleWriteAction::Unchanged => {
                    if let Some(rule_index) = report.rule_index {
                        println!(
                            "{message} content_transforms rule {} in export profile `{}` in {}",
                            rule_index,
                            report.name,
                            report.config_path.display()
                        );
                    } else {
                        println!(
                            "{message} content_transforms for export profile `{}` in {}",
                            report.name,
                            report.config_path.display()
                        );
                    }
                }
                ExportProfileRuleWriteAction::Moved => {
                    println!(
                        "{message} content_transforms rule {} to rule {} in export profile `{}` in {}",
                        report.previous_rule_index.unwrap_or_default(),
                        report.rule_index.unwrap_or_default(),
                        report.name,
                        report.config_path.display()
                    );
                }
                ExportProfileRuleWriteAction::Added | ExportProfileRuleWriteAction::Updated => {
                    println!(
                        "{message} content_transforms rule {} in export profile `{}` in {}",
                        report.rule_index.unwrap_or_default(),
                        report.name,
                        report.config_path.display()
                    );
                }
            }
            if report.action != ExportProfileRuleWriteAction::Unchanged {
                print!("{}", report.rendered_toml);
            }
            for diagnostic in &report.diagnostics {
                eprintln!(
                    "warning: {}: {}",
                    diagnostic.path.display(),
                    diagnostic.message
                );
            }
            Ok(())
        }
    }
}

fn config_changed_files(
    paths: &VaultPaths,
    config_path: &Path,
    had_gitignore: bool,
) -> Vec<String> {
    let mut changed = vec![config_path.to_string_lossy().replace('\\', "/")];
    if !had_gitignore && paths.gitignore_file().exists() {
        changed.push(".vulcan/.gitignore".to_string());
    }
    changed
}

fn config_target(target: ConfigTargetArg) -> app_config::ConfigTarget {
    match target {
        ConfigTargetArg::Shared => app_config::ConfigTarget::Shared,
        ConfigTargetArg::Local => app_config::ConfigTarget::Local,
        ConfigTargetArg::Device => app_config::ConfigTarget::Device,
    }
}

fn watch_site_builds_forever(
    output: OutputFormat,
    paths: &VaultPaths,
    request: &SiteBuildRequest,
    debounce_ms: u64,
    policy: (bool, bool),
    read_filter: Option<&PermissionFilter>,
    use_stderr_color: bool,
) -> Result<(), CliError> {
    watch_vault(paths, &WatchOptions { debounce_ms }, |watch_report| {
        if watch_report.startup {
            return Ok(());
        }
        let mut progress = (output == OutputFormat::Human)
            .then(|| SiteBuildProgressReporter::new(use_stderr_color));
        let report = build_site_with_policy_and_progress(
            paths,
            &SiteBuildRequest {
                profile: request.profile.clone(),
                output_dir: request.output_dir.clone(),
                clean: false,
                dry_run: request.dry_run,
            },
            policy.0,
            policy.1,
            read_filter,
            |event| {
                if let Some(progress) = progress.as_mut() {
                    progress.record(event);
                }
            },
        )?;
        print_site_build_report(output, &report)
    })
    .map_err(CliError::operation)
}

fn print_site_profile_list_report(
    output: OutputFormat,
    entries: &[SiteProfileListEntry],
) -> Result<(), CliError> {
    match output {
        OutputFormat::Json => print_json(&entries.to_vec()),
        OutputFormat::Markdown => {
            for entry in entries {
                let implicit = if entry.implicit { " (implicit)" } else { "" };
                println!(
                    "- `{}`{}: {} note(s), theme `{}`, output `{}`",
                    entry.name, implicit, entry.note_count, entry.theme, entry.output_dir
                );
            }
            Ok(())
        }
        OutputFormat::Human => {
            if entries.is_empty() {
                println!("No site profiles configured.");
                return Ok(());
            }
            for entry in entries {
                let implicit = if entry.implicit { " (implicit)" } else { "" };
                println!(
                    "{}{}	{} notes	{}",
                    entry.name, implicit, entry.note_count, entry.output_dir
                );
            }
            Ok(())
        }
    }
}

fn print_site_build_report(output: OutputFormat, report: &SiteBuildReport) -> Result<(), CliError> {
    match output {
        OutputFormat::Json => print_json(report),
        OutputFormat::Markdown => {
            println!(
                "# Site Build
"
            );
            println!("- Profile: `{}`", report.profile);
            println!("- Output: `{}`", report.output_dir);
            println!("- Notes: {}", report.note_count);
            println!("- Pages: {}", report.page_count);
            println!("- Assets: {}", report.asset_count);
            if !report.diagnostics.is_empty() {
                println!(
                    "
## Diagnostics"
                );
                for diagnostic in &report.diagnostics {
                    println!(
                        "- {} {} {}",
                        diagnostic.level, diagnostic.kind, diagnostic.message
                    );
                }
            }
            Ok(())
        }
        OutputFormat::Human => {
            println!(
                "Built {} note(s) into {} ({} pages, {} assets)",
                report.note_count, report.output_dir, report.page_count, report.asset_count
            );
            if !report.diagnostics.is_empty() {
                println!("Diagnostics:");
                for diagnostic in &report.diagnostics {
                    match diagnostic.source_path.as_deref() {
                        Some(path) => println!(
                            "- [{}] {} {} ({})",
                            diagnostic.level, diagnostic.kind, diagnostic.message, path
                        ),
                        None => println!(
                            "- [{}] {} {}",
                            diagnostic.level, diagnostic.kind, diagnostic.message
                        ),
                    }
                }
            }
            Ok(())
        }
    }
}

fn print_site_doctor_report(
    output: OutputFormat,
    report: &SiteDoctorReport,
) -> Result<(), CliError> {
    match output {
        OutputFormat::Json => print_json(report),
        OutputFormat::Markdown => {
            println!(
                "# Site Doctor
"
            );
            println!("- Profile: `{}`", report.profile);
            println!("- Published notes: {}", report.note_count);
            println!("- Diagnostics: {}", report.diagnostics.len());
            for diagnostic in &report.diagnostics {
                println!(
                    "- [{}] {} {}",
                    diagnostic.level, diagnostic.kind, diagnostic.message
                );
            }
            Ok(())
        }
        OutputFormat::Human => {
            if report.diagnostics.is_empty() {
                println!(
                    "No publish diagnostics for profile `{}` ({} note(s)).",
                    report.profile, report.note_count
                );
                return Ok(());
            }
            println!(
                "Publish diagnostics for profile `{}` ({} note(s)):",
                report.profile, report.note_count
            );
            for diagnostic in &report.diagnostics {
                match diagnostic.source_path.as_deref() {
                    Some(path) => println!(
                        "- [{}] {} {} ({})",
                        diagnostic.level, diagnostic.kind, diagnostic.message, path
                    ),
                    None => println!(
                        "- [{}] {} {}",
                        diagnostic.level, diagnostic.kind, diagnostic.message
                    ),
                }
            }
            Ok(())
        }
    }
}

fn print_scan_summary(output: OutputFormat, summary: &ScanSummary, use_color: bool) {
    let palette = AnsiPalette::new(use_color);
    match output {
        OutputFormat::Human | OutputFormat::Markdown => {
            println!(
                "{} {} files: {} added, {} updated, {} unchanged, {} deleted",
                palette.cyan("Scanned"),
                summary.discovered,
                palette.green(&summary.added.to_string()),
                palette.yellow(&summary.updated.to_string()),
                summary.unchanged,
                palette.red(&summary.deleted.to_string())
            );
        }
        OutputFormat::Json => {
            print_json(summary).expect("scan summary JSON serialization should succeed");
        }
    }
}

fn print_move_summary(output: OutputFormat, summary: &MoveSummary) -> Result<(), CliError> {
    match output {
        OutputFormat::Human | OutputFormat::Markdown => {
            if summary.dry_run {
                println!(
                    "Dry run: move {} -> {}",
                    summary.source_path, summary.destination_path
                );
            } else {
                println!(
                    "Moved {} -> {}",
                    summary.source_path, summary.destination_path
                );
            }

            if summary.rewritten_files.is_empty() {
                println!("No link rewrites.");
                return Ok(());
            }

            for file in &summary.rewritten_files {
                println!("- {}", file.path);
                for change in &file.changes {
                    println!("  {} -> {}", change.before, change.after);
                }
            }

            Ok(())
        }
        OutputFormat::Json => print_json(summary),
    }
}

fn print_refactor_report(output: OutputFormat, report: &RefactorReport) -> Result<(), CliError> {
    match output {
        OutputFormat::Human | OutputFormat::Markdown => {
            if report.dry_run {
                println!("Dry run for {}", report.action);
            } else {
                println!("Applied {}", report.action);
            }

            if report.files.is_empty() {
                println!("No files changed.");
                return Ok(());
            }

            for file in &report.files {
                println!("- {}", file.path);
                for change in &file.changes {
                    println!("  {} -> {}", change.before, change.after);
                }
            }

            Ok(())
        }
        OutputFormat::Json => print_json(report),
    }
}

fn print_bulk_mutation_report(
    output: OutputFormat,
    report: &BulkMutationReport,
) -> Result<(), CliError> {
    match output {
        OutputFormat::Human | OutputFormat::Markdown => {
            if report.dry_run {
                println!("Dry run for {}", report.action);
            } else {
                println!("Applied {}", report.action);
            }

            if report.files.is_empty() {
                println!("No files changed.");
                return Ok(());
            }

            for file in &report.files {
                if file.changes.is_empty() {
                    println!("- {} (no change)", file.path);
                } else {
                    println!("- {}", file.path);
                }
            }

            Ok(())
        }
        OutputFormat::Json => print_json(report),
    }
}

fn print_doctor_report(
    output: OutputFormat,
    paths: &VaultPaths,
    report: &DoctorReport,
) -> Result<(), CliError> {
    match output {
        OutputFormat::Human | OutputFormat::Markdown => {
            println!("Doctor summary for {}", paths.vault_root().display());
            println!("- unresolved links: {}", report.summary.unresolved_links);
            println!(
                "- ambiguous link targets: {}",
                report.summary.ambiguous_links
            );
            println!("- broken embeds: {}", report.summary.broken_embeds);
            println!("- parse failures: {}", report.summary.parse_failures);
            println!("- type mismatches: {}", report.summary.type_mismatches);
            println!(
                "- unsupported syntax: {}",
                report.summary.unsupported_syntax
            );
            println!("- stale index rows: {}", report.summary.stale_index_rows);
            println!(
                "- missing index rows: {}",
                report.summary.missing_index_rows
            );
            println!("- orphan notes: {}", report.summary.orphan_notes);
            println!("- orphan assets: {}", report.summary.orphan_assets);
            println!("- HTML links: {}", report.summary.html_links);
            println!(
                "- sync conflict copies: {}",
                report.summary.sync_conflict_copies
            );
            println!("- plugin settings: {}", report.summary.plugin_settings);
            if report.summary.audience > 0 {
                println!("- audience issues: {}", report.summary.audience);
            }

            if report.summary == zero_summary() {
                println!("No issues found.");
                return Ok(());
            }

            print_link_section("Unresolved links", &report.unresolved_links);
            print_link_section("Ambiguous link targets", &report.ambiguous_links);
            print_link_section("Broken embeds", &report.broken_embeds);
            print_diagnostic_section("Parse failures", &report.parse_failures);
            print_diagnostic_section("Type mismatches", &report.type_mismatches);
            print_diagnostic_section("Unsupported syntax", &report.unsupported_syntax);
            print_path_section("Stale index rows", &report.stale_index_rows);
            print_path_section("Missing index rows", &report.missing_index_rows);
            print_path_section("Orphan notes", &report.orphan_notes);
            print_path_section("Orphan assets", &report.orphan_assets);
            print_diagnostic_section("HTML links", &report.html_links);
            print_path_section(
                "Sync conflict copies (merge into the original, then delete)",
                &report.sync_conflict_copies,
            );
            print_diagnostic_section("Plugin settings", &report.plugin_settings);
            if !report.audience.is_empty() {
                println!();
                println!("Audience issues (publication rules would refuse these):");
                for issue in &report.audience {
                    println!(
                        "- [{}] {}: {}",
                        issue.profile, issue.document_path, issue.message
                    );
                }
            }
            Ok(())
        }
        OutputFormat::Json => print_json(report),
    }
}

fn print_doctor_fix_report(
    output: OutputFormat,
    paths: &VaultPaths,
    report: &DoctorFixReport,
) -> Result<(), CliError> {
    match output {
        OutputFormat::Human | OutputFormat::Markdown => {
            if report.dry_run {
                println!("Doctor fix plan for {}", paths.vault_root().display());
            } else {
                println!("Doctor fix run for {}", paths.vault_root().display());
            }
            if report.fixes.is_empty() {
                println!("No deterministic fixes needed.");
            } else {
                for fix in &report.fixes {
                    println!("- {}: {}", fix.kind, fix.description);
                }
            }

            if !report.suggestions.is_empty() {
                println!("Suggestions:");
                for suggestion in &report.suggestions {
                    println!("- {suggestion}");
                }
            }

            Ok(())
        }
        OutputFormat::Json => print_json(report),
    }
}

fn print_checkpoint_record(
    output: OutputFormat,
    record: &CheckpointRecord,
) -> Result<(), CliError> {
    match output {
        OutputFormat::Human | OutputFormat::Markdown => {
            println!(
                "Checkpoint {} [{}]: {} notes, {} orphan, {} stale, {} links",
                record.name.as_deref().unwrap_or(&record.id),
                record.source,
                record.note_count,
                record.orphan_notes,
                record.stale_notes,
                record.resolved_links
            );
            Ok(())
        }
        OutputFormat::Json => print_json(record),
    }
}

fn print_checkpoint_list(
    output: OutputFormat,
    records: &[CheckpointRecord],
    list_controls: &ListOutputControls,
    stdout_is_tty: bool,
    use_color: bool,
    export: Option<&ResolvedExport>,
) -> Result<(), CliError> {
    let visible = paginated_items(records, list_controls);
    let rows = checkpoint_rows(visible);
    let palette = AnsiPalette::new(use_color);
    match output {
        OutputFormat::Human | OutputFormat::Markdown => {
            if stdout_is_tty {
                println!("{}", palette.cyan("Checkpoints"));
            }
            if visible.is_empty() {
                println!("No checkpoints.");
                return Ok(());
            }
            if let Some(fields) = list_controls.fields.as_deref() {
                for row in &rows {
                    print_selected_human_fields(row, fields);
                }
            } else {
                for record in visible {
                    println!(
                        "- {} [{}] notes={}, orphan={}, stale={}, links={}",
                        record.name.as_deref().unwrap_or(&record.id),
                        record.source,
                        record.note_count,
                        record.orphan_notes,
                        record.stale_notes,
                        record.resolved_links
                    );
                }
            }
            export_rows(&rows, list_controls.fields.as_deref(), export)?;
            Ok(())
        }
        OutputFormat::Json => {
            export_rows(&rows, list_controls.fields.as_deref(), export)?;
            print_json_lines(rows, list_controls.fields.as_deref())
        }
    }
}

fn print_change_report(
    output: OutputFormat,
    report: &ChangeReport,
    list_controls: &ListOutputControls,
    stdout_is_tty: bool,
    use_color: bool,
    export: Option<&ResolvedExport>,
) -> Result<(), CliError> {
    let rows = change_rows(report);
    let visible = paginated_items(&rows, list_controls);
    let palette = AnsiPalette::new(use_color);
    match output {
        OutputFormat::Human | OutputFormat::Markdown => {
            if stdout_is_tty {
                println!(
                    "{} {}",
                    palette.cyan("Changes since"),
                    palette.bold(&report.anchor)
                );
            }
            if visible.is_empty() {
                println!("No recorded changes.");
                return Ok(());
            }
            if let Some(fields) = list_controls.fields.as_deref() {
                for row in visible {
                    print_selected_human_fields(row, fields);
                }
            } else {
                for row in visible {
                    println!(
                        "- {} {} ({})",
                        row["status"].as_str().unwrap_or("updated"),
                        row["path"].as_str().unwrap_or_default(),
                        row["kind"].as_str().unwrap_or_default()
                    );
                }
            }
            export_rows(visible, list_controls.fields.as_deref(), export)?;
            Ok(())
        }
        OutputFormat::Json => {
            export_rows(visible, list_controls.fields.as_deref(), export)?;
            print_json_lines(visible.to_vec(), list_controls.fields.as_deref())
        }
    }
}

fn print_dataview_js_result(
    output: OutputFormat,
    result: &DataviewJsResult,
    show_result_count: bool,
    stdout_is_tty: bool,
    use_color: bool,
) -> Result<(), CliError> {
    match output {
        OutputFormat::Human | OutputFormat::Markdown => print_markdown_output(
            output,
            &render_dataview_js_markdown(result, show_result_count),
            stdout_is_tty,
            use_color,
        ),
        OutputFormat::Json => print_json(result),
    }
}

fn print_dql_query_result(
    output: OutputFormat,
    result: &DqlQueryResult,
    show_result_count: bool,
    stdout_is_tty: bool,
    use_color: bool,
) -> Result<(), CliError> {
    match output {
        OutputFormat::Human | OutputFormat::Markdown => print_markdown_output(
            output,
            &render_dql_query_markdown(result, show_result_count),
            stdout_is_tty,
            use_color,
        ),
        OutputFormat::Json => print_json(result),
    }
}

fn render_dql_query_markdown(result: &DqlQueryResult, show_result_count: bool) -> String {
    let mut rendered = vulcan_core::dql_result_markdown(
        result,
        vulcan_core::DataviewMarkdownOptions {
            show_result_count,
            empty_placeholder: false,
        },
    );
    if let Some(plan) = result.plan.as_ref() {
        let mut lines = vec!["**Query plan**".to_string(), String::new()];
        lines.extend(
            render_query_plan_lines(plan)
                .into_iter()
                .map(|line| format!("- {line}")),
        );
        rendered.push_str("\n\n");
        rendered.push_str(&lines.join("\n"));
    }
    rendered
}

fn render_dataview_block_markdown(result: &DataviewBlockResult, show_result_count: bool) -> String {
    match result {
        DataviewBlockResult::Dql(result) => render_dql_query_markdown(result, show_result_count),
        DataviewBlockResult::Js(result) => render_dataview_js_markdown(result, show_result_count),
    }
}

pub(crate) fn render_dataview_eval_markdown(
    report: &DataviewEvalReport,
    show_result_count: bool,
) -> String {
    if report.blocks.is_empty() {
        return format!("No Dataview blocks in {}", report.file);
    }

    let mut sections = vec![format!("# Dataview blocks for {}", report.file)];
    for block in &report.blocks {
        let mut section = vec![format!(
            "## Block {} (`{}`, line {})",
            block.block_index, block.language, block.line_number
        )];
        if let Some(error) = &block.error {
            section.push(format!("error: {error}"));
        } else if let Some(result) = &block.result {
            let rendered = render_dataview_block_markdown(result, show_result_count);
            if !rendered.is_empty() {
                section.push(rendered);
            }
        }
        sections.push(section.join("\n\n"));
    }
    sections.join("\n\n")
}

fn render_dataview_js_markdown(result: &DataviewJsResult, show_result_count: bool) -> String {
    vulcan_core::dataview_js_result_markdown(
        result,
        vulcan_core::DataviewMarkdownOptions {
            show_result_count,
            empty_placeholder: false,
        },
    )
}

fn print_static_search_index_report(
    output: OutputFormat,
    report: &vulcan_core::StaticSearchIndexReport,
    path: Option<&PathBuf>,
    pretty: bool,
) -> Result<(), CliError> {
    let rendered = if pretty {
        serde_json::to_string_pretty(report).map_err(CliError::operation)?
    } else {
        serde_json::to_string(report).map_err(CliError::operation)?
    };

    if let Some(path) = path {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(CliError::operation)?;
        }
        fs::write(path, format!("{rendered}\n")).map_err(CliError::operation)?;
        match output {
            OutputFormat::Human | OutputFormat::Markdown => {
                println!(
                    "Exported static search index: {} documents, {} chunks -> {}",
                    report.documents,
                    report.chunks,
                    path.display()
                );
                Ok(())
            }
            OutputFormat::Json => print_json(&serde_json::json!({
                "path": path.display().to_string(),
                "documents": report.documents,
                "chunks": report.chunks,
            })),
        }
    } else {
        println!("{rendered}");
        Ok(())
    }
}

// ────────────────────────────────────────────────────────────────────────────
// export targets
// ────────────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize)]
struct GraphExportSummary {
    path: String,
    format: String,
    nodes: usize,
    edges: usize,
}

#[derive(Debug, Clone, Serialize)]
struct ExportProfileRunSummary {
    name: String,
    format: String,
    summary: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    permissions: Option<vulcan_app::publication::PublicationAudienceSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    gate: Option<vulcan_app::publication::PublicationGateReport>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ApplyMode {
    DryRun,
    Apply,
}

impl ApplyMode {
    fn is_dry_run(self) -> bool {
        matches!(self, Self::DryRun)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CommitMode {
    Auto,
    Skip,
}

impl CommitMode {
    fn is_disabled(self) -> bool {
        matches!(self, Self::Skip)
    }
}

#[derive(Debug, Clone, Copy)]
struct ConfigMutationOptions {
    apply_mode: ApplyMode,
    commit_mode: CommitMode,
    verbosity: Verbosity,
}

#[derive(Debug, Clone, Copy)]
struct ExportContentRequest<'a> {
    query: Option<&'a str>,
    query_json: Option<&'a str>,
    selection: Option<&'a SelectionPlan>,
    read_filter: Option<&'a PermissionFilter>,
    transforms: Option<&'a [ContentTransformRuleConfig]>,
    /// Evaluate dynamic content after transforms.
    evaluation: Option<ExportEvaluation<'a>>,
    /// A permission profile the export runs as, with its gated selection.
    audience: Option<ProfileExportAudience<'a>>,
}

#[derive(Debug, Clone, Copy)]
struct ProfileExportAudience<'a> {
    export: ExportAudience<'a>,
    /// The selection the publication gate passed.
    report: &'a QueryReport,
}

/// Select and prepare an export's notes: as its bound audience (gated
/// selection, redacted links) when it has one, as before otherwise.
fn select_and_prepare_export(
    paths: &VaultPaths,
    request: &ExportContentRequest<'_>,
) -> Result<(QueryReport, PreparedExportData), CliError> {
    if let Some(audience) = request.audience {
        let prepared = prepare_audience_export_data(
            paths,
            audience.report,
            audience.export,
            request.transforms,
            request.evaluation.is_some(),
            request
                .evaluation
                .map_or(vulcan_core::DataviewJsRenderPolicy::Off, |evaluation| {
                    evaluation.dataview_js
                }),
        )
        .map_err(CliError::operation)?;
        return Ok((audience.report.clone(), prepared));
    }
    let report = execute_export_selection(
        paths,
        request.query,
        request.query_json,
        request.selection,
        request.read_filter,
    )
    .map_err(CliError::operation)?;
    let prepared = prepare_evaluated_export_data(
        paths,
        &report,
        request.read_filter,
        request.transforms,
        request.evaluation,
    )
    .map_err(CliError::operation)?;
    Ok((report, prepared))
}

fn parse_selection_json(value: Option<&str>) -> Result<Option<SelectionPlan>, CliError> {
    value
        .map(|value| serde_json::from_str(value).map_err(CliError::operation))
        .transpose()
}

fn execute_export_query_args(
    paths: &VaultPaths,
    args: &ExportQueryArgs,
    read_filter: Option<&PermissionFilter>,
) -> Result<QueryReport, CliError> {
    let selection = parse_selection_json(args.selection_json.as_deref())?;
    execute_export_selection(
        paths,
        args.query.as_deref(),
        args.query_json.as_deref(),
        selection.as_ref(),
        read_filter,
    )
    .map_err(CliError::operation)
}

fn write_text_export(
    output: OutputFormat,
    path: Option<&PathBuf>,
    payload: &str,
    summary: &impl Serialize,
) -> Result<(), CliError> {
    if let Some(path) = path {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(CliError::operation)?;
        }
        fs::write(path, payload).map_err(CliError::operation)?;
        match output {
            OutputFormat::Human | OutputFormat::Markdown => {
                println!("{}", path.display());
                Ok(())
            }
            OutputFormat::Json => print_json(summary),
        }
    } else {
        print!("{payload}");
        if !payload.ends_with('\n') {
            println!();
        }
        Ok(())
    }
}

fn write_text_file(path: &Path, payload: &str) -> Result<(), CliError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(CliError::operation)?;
    }
    fs::write(path, payload).map_err(CliError::operation)
}

fn graph_export_format_from_config(format: Option<ExportGraphFormatConfig>) -> GraphExportFormat {
    match format.unwrap_or(ExportGraphFormatConfig::Json) {
        ExportGraphFormatConfig::Json => GraphExportFormat::Json,
        ExportGraphFormatConfig::Dot => GraphExportFormat::Dot,
        ExportGraphFormatConfig::Graphml => GraphExportFormat::Graphml,
    }
}

fn list_export_profiles(paths: &VaultPaths) -> Vec<ExportProfileListEntry> {
    build_export_profile_list(paths)
}

fn print_export_profile_list(
    output: OutputFormat,
    entries: &[ExportProfileListEntry],
) -> Result<(), CliError> {
    match output {
        OutputFormat::Json => print_json(&entries.to_vec()),
        OutputFormat::Human | OutputFormat::Markdown => {
            if entries.is_empty() {
                println!("No export profiles configured");
                return Ok(());
            }
            for entry in entries {
                let format = entry.format.as_deref().unwrap_or("?");
                let path = entry.path.as_deref().unwrap_or("<missing path>");
                println!("{}  {}  {}", entry.name, format, path);
            }
            Ok(())
        }
    }
}

fn run_export_profile_show(
    paths: &VaultPaths,
    output: OutputFormat,
    name: &str,
) -> Result<(), CliError> {
    let report = build_export_profile_show_report(paths, name).map_err(CliError::operation)?;
    print_export_profile_show_report(output, &report)
}

fn commit_export_profile_changes(
    paths: &VaultPaths,
    commit_scope: &str,
    changed_paths: &[String],
    mutation: ConfigMutationOptions,
) -> Result<(), CliError> {
    if mutation.apply_mode.is_dry_run() || changed_paths.is_empty() {
        return Ok(());
    }
    let auto_commit = AutoCommitPolicy::for_mutation(paths, mutation.commit_mode.is_disabled());
    warn_auto_commit_if_needed(&auto_commit, mutation.verbosity);
    auto_commit
        .commit(paths, commit_scope, changed_paths, None, mutation.verbosity)
        .map_err(CliError::operation)?;
    Ok(())
}

fn run_export_profile_create(
    paths: &VaultPaths,
    output: OutputFormat,
    name: &str,
    request: &ExportProfileCreateRequest,
    replace_existing: bool,
    mutation: ConfigMutationOptions,
) -> Result<(), CliError> {
    let report = apply_export_profile_create(
        paths,
        name,
        request,
        replace_existing,
        mutation.apply_mode.is_dry_run(),
    )
    .map_err(CliError::operation)?;
    commit_export_profile_changes(
        paths,
        "export-profile-create",
        &report.changed_paths,
        mutation,
    )?;
    print_export_profile_write_report(output, &report)
}

fn run_export_profile_set(
    paths: &VaultPaths,
    output: OutputFormat,
    name: &str,
    request: &ExportProfileSetRequest,
    mutation: ConfigMutationOptions,
) -> Result<(), CliError> {
    let report = apply_export_profile_set(paths, name, request, mutation.apply_mode.is_dry_run())
        .map_err(CliError::operation)?;
    commit_export_profile_changes(paths, "export-profile-set", &report.changed_paths, mutation)?;
    print_export_profile_write_report(output, &report)
}

fn run_export_profile_delete(
    paths: &VaultPaths,
    output: OutputFormat,
    name: &str,
    mutation: ConfigMutationOptions,
) -> Result<(), CliError> {
    let report = apply_export_profile_delete(paths, name, mutation.apply_mode.is_dry_run())
        .map_err(CliError::operation)?;
    commit_export_profile_changes(
        paths,
        "export-profile-delete",
        &report.changed_paths,
        mutation,
    )?;
    print_export_profile_delete_report(output, &report)
}

fn run_export_profile_rule_list(
    paths: &VaultPaths,
    output: OutputFormat,
    name: &str,
) -> Result<(), CliError> {
    let rules = build_export_profile_rule_list(paths, name).map_err(CliError::operation)?;
    print_export_profile_rule_list(output, name, &rules)
}

fn run_export_profile_rule_add(
    paths: &VaultPaths,
    output: OutputFormat,
    name: &str,
    before: Option<usize>,
    request: &ExportProfileRuleRequest,
    mutation: ConfigMutationOptions,
) -> Result<(), CliError> {
    let report = apply_export_profile_rule_add(
        paths,
        name,
        before,
        request,
        mutation.apply_mode.is_dry_run(),
    )
    .map_err(CliError::operation)?;
    commit_export_profile_changes(
        paths,
        "export-profile-rule-add",
        &report.changed_paths,
        mutation,
    )?;
    print_export_profile_rule_write_report(output, &report)
}

fn run_export_profile_rule_update(
    paths: &VaultPaths,
    output: OutputFormat,
    name: &str,
    index: usize,
    request: &ExportProfileRuleRequest,
    mutation: ConfigMutationOptions,
) -> Result<(), CliError> {
    let report = apply_export_profile_rule_update(
        paths,
        name,
        index,
        request,
        mutation.apply_mode.is_dry_run(),
    )
    .map_err(CliError::operation)?;
    commit_export_profile_changes(
        paths,
        "export-profile-rule-update",
        &report.changed_paths,
        mutation,
    )?;
    print_export_profile_rule_write_report(output, &report)
}

fn run_export_profile_rule_delete(
    paths: &VaultPaths,
    output: OutputFormat,
    name: &str,
    index: usize,
    mutation: ConfigMutationOptions,
) -> Result<(), CliError> {
    let report =
        apply_export_profile_rule_delete(paths, name, index, mutation.apply_mode.is_dry_run())
            .map_err(CliError::operation)?;
    commit_export_profile_changes(
        paths,
        "export-profile-rule-delete",
        &report.changed_paths,
        mutation,
    )?;
    print_export_profile_rule_write_report(output, &report)
}

fn run_export_profile_rule_move(
    paths: &VaultPaths,
    output: OutputFormat,
    name: &str,
    request: ExportProfileRuleMoveRequest,
    mutation: ConfigMutationOptions,
) -> Result<(), CliError> {
    let report =
        apply_export_profile_rule_move(paths, name, request, mutation.apply_mode.is_dry_run())
            .map_err(CliError::operation)?;
    commit_export_profile_changes(
        paths,
        "export-profile-rule-move",
        &report.changed_paths,
        mutation,
    )?;
    print_export_profile_rule_write_report(output, &report)
}

fn require_export_profile_config(
    paths: &VaultPaths,
    name: &str,
) -> Result<ExportProfileConfig, CliError> {
    load_vault_config(paths)
        .config
        .export
        .profiles
        .get(name)
        .cloned()
        .ok_or_else(|| CliError::operation(format!("unknown export profile `{name}`")))
}

fn finish_export_profile_text<T: Serialize>(
    output: OutputFormat,
    output_path: &Path,
    payload: &str,
    summary: &T,
) -> Result<Value, CliError> {
    write_text_file(output_path, payload)?;
    if output != OutputFormat::Json {
        println!("{}", output_path.display());
    }
    serde_json::to_value(summary).map_err(CliError::operation)
}

fn finish_export_profile_binary<T: Serialize>(
    output: OutputFormat,
    path: &str,
    summary: &T,
) -> Result<Value, CliError> {
    if output != OutputFormat::Json {
        println!("{path}");
    }
    serde_json::to_value(summary).map_err(CliError::operation)
}

/// The guard `export --evaluate` evaluates under, when it is set.
fn export_evaluation_guard(
    cli: &Cli,
    paths: &VaultPaths,
    args: &ExportEvaluateArgs,
) -> Result<Option<ProfilePermissionGuard>, CliError> {
    args.evaluate
        .then(|| selected_permission_guard(cli, paths))
        .transpose()
}

fn export_evaluation<'a>(
    paths: &VaultPaths,
    args: &ExportEvaluateArgs,
    guard: Option<&'a ProfilePermissionGuard>,
) -> Option<ExportEvaluation<'a>> {
    guard.map(|guard| ExportEvaluation {
        guard: Some(guard),
        dataview_js: DataviewJsArg::resolve(args.dataview_js, paths),
    })
}

fn run_markdown_export_profile(
    output: OutputFormat,
    paths: &VaultPaths,
    output_path: &Path,
    title: Option<&str>,
    request: ExportContentRequest<'_>,
) -> Result<Value, CliError> {
    let (_report, prepared) = select_and_prepare_export(paths, &request)?;
    let payload = render_markdown_export_payload(&prepared.notes, title);
    let summary = MarkdownExportSummary {
        path: output_path.display().to_string(),
        result_count: prepared.notes.len(),
    };
    finish_export_profile_text(output, output_path, &payload, &summary)
}

fn run_json_export_profile(
    output: OutputFormat,
    paths: &VaultPaths,
    output_path: &Path,
    pretty: bool,
    request: ExportContentRequest<'_>,
) -> Result<Value, CliError> {
    let (report, prepared) = select_and_prepare_export(paths, &request)?;
    let payload = render_json_export_payload(&report, &prepared.notes, pretty)
        .map_err(CliError::operation)?;
    let summary = JsonExportSummary {
        path: output_path.display().to_string(),
        result_count: prepared.notes.len(),
    };
    finish_export_profile_text(output, output_path, &payload, &summary)
}

fn run_csv_export_profile(
    output: OutputFormat,
    paths: &VaultPaths,
    output_path: &Path,
    request: ExportContentRequest<'_>,
) -> Result<Value, CliError> {
    let report = execute_export_selection(
        paths,
        request.query,
        request.query_json,
        request.selection,
        request.read_filter,
    )
    .map_err(CliError::operation)?;
    let payload = render_csv_export_payload(&report).map_err(CliError::operation)?;
    let summary = CsvExportSummary {
        path: output_path.display().to_string(),
        result_count: report.notes.len(),
    };
    finish_export_profile_text(output, output_path, &payload, &summary)
}

fn run_graph_export_profile(
    output: OutputFormat,
    paths: &VaultPaths,
    output_path: &Path,
    graph_format: Option<ExportGraphFormatConfig>,
    request: ExportContentRequest<'_>,
) -> Result<Value, CliError> {
    let report = execute_graph_export_selection(
        paths,
        request.query,
        request.query_json,
        request.selection,
        request.read_filter,
    )
    .map_err(CliError::operation)?;
    let graph_format = graph_export_format_from_config(graph_format);
    let payload = render_graph_export_payload(&report, graph_format)?;
    let summary = GraphExportSummary {
        path: output_path.display().to_string(),
        format: match graph_format {
            GraphExportFormat::Json => "json",
            GraphExportFormat::Dot => "dot",
            GraphExportFormat::Graphml => "graphml",
        }
        .to_string(),
        nodes: report.nodes.len(),
        edges: report.edges.len(),
    };
    finish_export_profile_text(output, output_path, &payload, &summary)
}

fn run_epub_export_profile(
    output: OutputFormat,
    paths: &VaultPaths,
    output_path: &Path,
    request: ExportContentRequest<'_>,
    profile: &ExportProfileConfig,
    guard: &ProfilePermissionGuard,
) -> Result<Value, CliError> {
    let report = execute_export_selection(
        paths,
        request.query,
        request.query_json,
        request.selection,
        request.read_filter,
    )
    .map_err(CliError::operation)?;
    let prepared = prepare_export_data(paths, &report, request.read_filter, request.transforms)
        .map_err(CliError::operation)?;
    let summary = app_write_epub_export(
        paths,
        output_path,
        &prepared.notes,
        &prepared.links,
        AppEpubExportOptions {
            title: profile.title.as_deref(),
            author: profile.author.as_deref(),
            backlinks: profile.backlinks.unwrap_or(false),
            frontmatter: profile.frontmatter.unwrap_or(false),
            toc_style: profile.toc.unwrap_or(ExportEpubTocStyleConfig::Tree),
        },
        AppEpubRenderCallbacks {
            render_dataview_block: &|paths, note, language, source| {
                render_epub_dataview_block_markdown(paths, note, language, source, guard)
            },
            render_base_embed: &|paths, base, view| {
                render_epub_base_embed_markdown(paths, base, view, guard)
            },
            render_inline_value: &render_dataview_inline_value,
        },
    )
    .map_err(CliError::operation)?;
    finish_export_profile_binary(output, &summary.path, &summary)
}

fn run_zip_export_profile(
    output: OutputFormat,
    paths: &VaultPaths,
    output_path: &Path,
    request: ExportContentRequest<'_>,
) -> Result<Value, CliError> {
    let (report, prepared) = select_and_prepare_export(paths, &request)?;
    let summary = write_zip_export(
        paths,
        output_path,
        &report,
        &prepared.notes,
        &prepared.links,
    )
    .map_err(CliError::operation)?;
    finish_export_profile_binary(output, &summary.path, &summary)
}

fn run_sqlite_export_profile(
    output: OutputFormat,
    paths: &VaultPaths,
    output_path: &Path,
    request: ExportContentRequest<'_>,
) -> Result<Value, CliError> {
    let report = execute_export_selection(
        paths,
        request.query,
        request.query_json,
        request.selection,
        request.read_filter,
    )
    .map_err(CliError::operation)?;
    let PreparedExportData { notes, links } = prepare_evaluated_export_data(
        paths,
        &report,
        request.read_filter,
        None,
        request.evaluation,
    )
    .map_err(CliError::operation)?;
    let summary =
        write_sqlite_export(output_path, &report, &notes, &links).map_err(CliError::operation)?;
    finish_export_profile_binary(output, &summary.path, &summary)
}

fn run_search_index_export_profile(
    output: OutputFormat,
    paths: &VaultPaths,
    output_path: &Path,
    pretty: bool,
    read_filter: Option<&PermissionFilter>,
) -> Result<Value, CliError> {
    let report =
        export_static_search_index_with_filter(paths, read_filter).map_err(CliError::operation)?;
    let rendered = if pretty {
        serde_json::to_string_pretty(&report).map_err(CliError::operation)?
    } else {
        serde_json::to_string(&report).map_err(CliError::operation)?
    };
    if let Some(parent) = output_path.parent() {
        fs::create_dir_all(parent).map_err(CliError::operation)?;
    }
    fs::write(output_path, format!("{rendered}\n")).map_err(CliError::operation)?;
    if output != OutputFormat::Json {
        println!(
            "Exported static search index: {} documents, {} chunks -> {}",
            report.documents,
            report.chunks,
            output_path.display()
        );
    }
    Ok(serde_json::json!({
        "path": output_path.display().to_string(),
        "documents": report.documents,
        "chunks": report.chunks,
    }))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct FrontendBundleExportSummary {
    path: String,
    site_profile: String,
    contract_path: String,
    note_count: usize,
    asset_count: usize,
    search_enabled: bool,
    graph_enabled: bool,
    diagnostic_count: usize,
}

fn require_frontend_bundle_site_profile<'a>(
    name: &str,
    profile: &'a ExportProfileConfig,
) -> Result<&'a str, CliError> {
    profile.site_profile.as_deref().ok_or_else(|| {
        CliError::operation(format!(
            "export profile `{name}` requires `site_profile` for frontend-bundle exports"
        ))
    })
}

fn run_frontend_bundle_export_profile(
    output: OutputFormat,
    paths: &VaultPaths,
    profile_name: &str,
    output_path: &Path,
    profile: &ExportProfileConfig,
) -> Result<Value, CliError> {
    let site_profile = require_frontend_bundle_site_profile(profile_name, profile)?;
    let report = app_build_frontend_bundle(
        paths,
        &FrontendBundleRequest {
            profile: Some(site_profile.to_string()),
            output_dir: output_path.to_path_buf(),
            clean: false,
            dry_run: false,
            pretty: profile.pretty.unwrap_or(true),
        },
    )
    .map_err(CliError::operation)?;
    let contract_path = PathBuf::from(&report.output_dir).join("frontend-bundle.json");
    let summary = FrontendBundleExportSummary {
        path: report.output_dir.clone(),
        site_profile: site_profile.to_string(),
        contract_path: slash_display_path(&contract_path),
        note_count: report.note_count,
        asset_count: report.asset_count,
        search_enabled: report.contract.profile.search,
        graph_enabled: report.contract.profile.graph,
        diagnostic_count: report.diagnostics.len(),
    };
    finish_export_profile_binary(output, &summary.path, &summary)
}

fn run_export_profile_serve(
    paths: &VaultPaths,
    name: &str,
    port: u16,
    debounce_ms: u64,
) -> Result<(), CliError> {
    let profile = require_export_profile_config(paths, name)?;
    validate_export_profile_config(name, &profile).map_err(CliError::operation)?;
    let format = require_export_profile_format(name, &profile).map_err(CliError::operation)?;
    if format != ExportProfileFormat::FrontendBundle {
        return Err(CliError::operation(format!(
            "export profile `{name}` must use format `frontend-bundle` for `export profile serve`"
        )));
    }
    let output_path =
        require_export_profile_path(paths, name, &profile).map_err(CliError::operation)?;
    let site_profile = require_frontend_bundle_site_profile(name, &profile)?;
    serve_frontend_bundle_profile(
        paths,
        &FrontendBundleServeOptions {
            export_profile_name: name.to_string(),
            site_profile_name: site_profile.to_string(),
            output_dir: output_path,
            port,
            debounce_ms,
            pretty: profile.pretty.unwrap_or(true),
        },
    )
}

#[allow(clippy::too_many_lines)]
fn run_export_profile(
    cli: &Cli,
    paths: &VaultPaths,
    name: &str,
    read_filter: Option<&PermissionFilter>,
) -> Result<(), CliError> {
    let profile = require_export_profile_config(paths, name)?;
    validate_export_profile_config(name, &profile).map_err(CliError::operation)?;
    let format = require_export_profile_format(name, &profile).map_err(CliError::operation)?;
    let output_path =
        require_export_profile_path(paths, name, &profile).map_err(CliError::operation)?;
    let (query, query_json, selection) =
        export_profile_query_args(name, format, &profile).map_err(CliError::operation)?;
    let supports_audience = matches!(
        format,
        ExportProfileFormat::Markdown | ExportProfileFormat::Json | ExportProfileFormat::Zip
    );
    if profile.permissions.is_some() && !supports_audience {
        return Err(CliError::operation(format!(
            "export profile `{name}` binds permission profile `{}`, but `{}` exports cannot redact links yet; use markdown, json, or zip",
            profile.permissions.as_deref().unwrap_or_default(),
            export_profile_format_label(format)
        )));
    }
    let audience = if supports_audience {
        PublicationAudience::resolve(
            paths,
            profile.permissions.as_deref(),
            cli.permissions.as_deref(),
        )
        .map_err(CliError::operation)?
    } else {
        None
    };
    let gated = audience
        .as_ref()
        .map(|audience| {
            gate_publication_selection(
                paths,
                audience,
                PublicationSource {
                    query,
                    query_json,
                    selection,
                },
                GateOptions {
                    target: "export",
                    profile: name,
                    remote_base_url: None,
                    skip_violations: false,
                    dry_run: false,
                },
            )
            .map_err(CliError::operation)
        })
        .transpose()?;
    let redaction = vulcan_app::export::LinkRedaction::new(
        profile.excluded_target_placeholder.as_deref(),
        profile.excluded_target_keep_alias,
    );
    let read_filter = audience
        .as_ref()
        .map_or(read_filter, |audience| Some(audience.filter()));
    let evaluation_guard = if audience.is_some() {
        None
    } else {
        profile
            .evaluate
            .unwrap_or(false)
            .then(|| selected_permission_guard(cli, paths))
            .transpose()?
    };
    let dataview_js = vulcan_core::vault_dataview_js_policy(paths, profile.dataview_js);
    let request = ExportContentRequest {
        query,
        query_json,
        selection,
        read_filter,
        transforms: profile.content_transform_rules.as_deref(),
        evaluation: match (&audience, evaluation_guard.as_ref()) {
            (Some(audience), _) if profile.evaluate.unwrap_or(false) => Some(ExportEvaluation {
                guard: Some(audience.guard()),
                dataview_js,
            }),
            (None, Some(guard)) => Some(ExportEvaluation {
                guard: Some(guard),
                // A profile's policy is vault content, so its `on` needs trust.
                dataview_js,
            }),
            _ => None,
        },
        audience: audience
            .as_ref()
            .zip(gated.as_ref())
            .map(|(audience, gated)| ProfileExportAudience {
                export: ExportAudience {
                    audience,
                    redaction: &redaction,
                },
                report: &gated.report,
            }),
    };

    let summary = match format {
        ExportProfileFormat::Markdown => run_markdown_export_profile(
            cli.output,
            paths,
            &output_path,
            profile.title.as_deref(),
            request,
        )?,
        ExportProfileFormat::Json => run_json_export_profile(
            cli.output,
            paths,
            &output_path,
            profile.pretty.unwrap_or(false),
            request,
        )?,
        ExportProfileFormat::Csv => {
            run_csv_export_profile(cli.output, paths, &output_path, request)?
        }
        ExportProfileFormat::Graph => run_graph_export_profile(
            cli.output,
            paths,
            &output_path,
            profile.graph_format,
            request,
        )?,
        ExportProfileFormat::Epub => {
            let guard = selected_permission_guard(cli, paths)?;
            run_epub_export_profile(cli.output, paths, &output_path, request, &profile, &guard)?
        }
        ExportProfileFormat::Zip => {
            run_zip_export_profile(cli.output, paths, &output_path, request)?
        }
        ExportProfileFormat::Sqlite => {
            run_sqlite_export_profile(cli.output, paths, &output_path, request)?
        }
        ExportProfileFormat::SearchIndex => run_search_index_export_profile(
            cli.output,
            paths,
            &output_path,
            profile.pretty.unwrap_or(false),
            read_filter,
        )?,
        ExportProfileFormat::FrontendBundle => {
            run_frontend_bundle_export_profile(cli.output, paths, name, &output_path, &profile)?
        }
    };

    if cli.output == OutputFormat::Json {
        print_json(&ExportProfileRunSummary {
            name: name.to_string(),
            format: export_profile_format_label(format).to_string(),
            summary,
            permissions: audience.as_ref().map(PublicationAudience::summary),
            gate: gated.map(|gated| gated.gate),
        })?;
    } else if let Some(audience) = audience.as_ref() {
        print_publication_audience(&audience.summary(), gated.as_ref().map(|gated| &gated.gate));
    }

    Ok(())
}

fn render_epub_message_html(title: &str, message: &str) -> String {
    format!(
        "<div class=\"render-message\"><strong>{}</strong> {}</div>",
        escape_xml_text(title),
        escape_xml_text(message)
    )
}

fn escape_xml_text(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&apos;"),
            _ => escaped.push(character),
        }
    }
    escaped
}

/// Render an EPUB Dataview block with the exporter's read authority, matching
/// `dataview eval`: DQL uses the static read filter and `DataviewJS` runs under
/// the selected profile.
fn render_epub_dataview_block_markdown(
    paths: &VaultPaths,
    note_path: &str,
    language: &str,
    source: &str,
    guard: &ProfilePermissionGuard,
) -> String {
    if language == "dataview" {
        match vulcan_app::browse::build_dataview_query_report_with_guard(
            paths,
            source,
            Some(note_path),
            guard,
        ) {
            Ok(result) => render_dql_query_markdown(&result, false),
            Err(error) => render_epub_message_html("Dataview error:", &error.to_string()),
        }
    } else if language == "dataviewjs" {
        match commands::dataview::run_dataview_query_js_command(
            paths,
            source,
            Some(note_path),
            Some(guard.profile_name()),
        ) {
            Ok(result) => render_dataview_js_markdown(&result, false),
            Err(error) => render_epub_message_html("DataviewJS error:", &error.to_string()),
        }
    } else {
        render_epub_message_html(
            "Dataview error:",
            &format!("unsupported block language `{language}`"),
        )
    }
}

fn render_epub_base_embed_markdown(
    paths: &VaultPaths,
    base_path: &str,
    view_name: Option<&str>,
    guard: &ProfilePermissionGuard,
) -> String {
    match vulcan_app::browse::evaluate_base_file_with_guard(paths, base_path, guard) {
        Ok(mut report) => {
            if let Some(view_name) = view_name.map(str::trim).filter(|value| !value.is_empty()) {
                if let Some(view) = report
                    .views
                    .iter()
                    .find(|view| view.name.as_deref() == Some(view_name))
                    .cloned()
                {
                    report.views = vec![view];
                } else {
                    return render_epub_message_html(
                        "Bases error:",
                        &format!("view `{view_name}` was not found in {base_path}"),
                    );
                }
            }

            render_bases_markdown(
                &report,
                &ListOutputControls {
                    fields: None,
                    limit: None,
                    offset: 0,
                },
            )
        }
        Err(error) => render_epub_message_html("Bases error:", &error.to_string()),
    }
}

fn render_graph_export_payload(
    report: &vulcan_core::GraphExportReport,
    format: GraphExportFormat,
) -> Result<String, CliError> {
    match format {
        GraphExportFormat::Json => serde_json::to_string(report).map_err(CliError::operation),
        GraphExportFormat::Dot => {
            let mut rendered = String::from("digraph vault {\n");
            for node in &report.nodes {
                let label = node.path.trim_end_matches(".md").replace('"', "\\\"");
                let id = node.path.replace('"', "\\\"");
                writeln!(rendered, "  \"{id}\" [label=\"{label}\"];")
                    .expect("writing to string cannot fail");
            }
            for edge in &report.edges {
                let source = edge.source.replace('"', "\\\"");
                let target = edge.target.replace('"', "\\\"");
                writeln!(
                    rendered,
                    "  \"{source}\" -> \"{target}\" [confidence=\"{}\", confidence_score=\"{:.3}\"];",
                    edge.confidence.as_str(),
                    edge.confidence_score
                )
                    .expect("writing to string cannot fail");
            }
            rendered.push_str("}\n");
            Ok(rendered)
        }
        GraphExportFormat::Graphml => {
            let mut rendered = String::from(
                "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<graphml xmlns=\"http://graphml.graphdrawing.org/graphml\">\n  <graph id=\"vault\" edgedefault=\"directed\">\n",
            );
            for node in &report.nodes {
                let id = node.path.replace('"', "&quot;");
                writeln!(rendered, "    <node id=\"{id}\"/>")
                    .expect("writing to string cannot fail");
            }
            for (index, edge) in report.edges.iter().enumerate() {
                let source = edge.source.replace('"', "&quot;");
                let target = edge.target.replace('"', "&quot;");
                writeln!(
                    rendered,
                    "    <edge id=\"e{index}\" source=\"{source}\" target=\"{target}\"><data key=\"confidence\">{}</data><data key=\"confidence_score\">{:.3}</data></edge>",
                    edge.confidence.as_str(),
                    edge.confidence_score
                )
                .expect("writing to string cannot fail");
            }
            rendered.push_str("  </graph>\n</graphml>\n");
            Ok(rendered)
        }
    }
}

fn write_graph_export(
    output: OutputFormat,
    report: &vulcan_core::GraphExportReport,
    format: GraphExportFormat,
    path: Option<&PathBuf>,
) -> Result<(), CliError> {
    let payload = render_graph_export_payload(report, format)?;
    let summary = path.map(|path| GraphExportSummary {
        path: path.display().to_string(),
        format: match format {
            GraphExportFormat::Json => "json",
            GraphExportFormat::Dot => "dot",
            GraphExportFormat::Graphml => "graphml",
        }
        .to_string(),
        nodes: report.nodes.len(),
        edges: report.edges.len(),
    });
    match summary.as_ref() {
        Some(summary) => write_text_export(output, path, &payload, summary),
        None => write_text_export(output, path, &payload, &serde_json::json!({})),
    }
}

fn print_automation_run_report(
    output: OutputFormat,
    report: &AutomationRunReport,
) -> Result<(), CliError> {
    match output {
        OutputFormat::Human | OutputFormat::Markdown => {
            println!("Automation actions: {}", report.actions.join(", "));
            if let Some(scan) = report.scan.as_ref() {
                println!(
                    "- scan: {} added, {} updated, {} unchanged, {} deleted",
                    scan.added, scan.updated, scan.unchanged, scan.deleted
                );
            }
            if let Some(summary) = report.doctor_issues.as_ref() {
                println!(
                    "- doctor: unresolved={}, ambiguous={}, parse_failures={}, type_mismatches={}, unsupported_syntax={}, stale={}, missing={}",
                    summary.unresolved_links,
                    summary.ambiguous_links,
                    summary.parse_failures,
                    summary.type_mismatches,
                    summary.unsupported_syntax,
                    summary.stale_index_rows,
                    summary.missing_index_rows
                );
            }
            if let Some(fix) = report.doctor_fix.as_ref() {
                let summary = fix.issues_after.as_ref().unwrap_or(&fix.issues_before);
                println!(
                    "- doctor-fix: {} actions, unresolved={}, ambiguous={}, parse_failures={}, type_mismatches={}, unsupported_syntax={}, stale={}, missing={}",
                    fix.fixes.len(),
                    summary.unresolved_links,
                    summary.ambiguous_links,
                    summary.parse_failures,
                    summary.type_mismatches,
                    summary.unsupported_syntax,
                    summary.stale_index_rows,
                    summary.missing_index_rows
                );
            }
            if let Some(cache) = report.cache_verify.as_ref() {
                println!("- cache-verify: healthy={}", cache.healthy);
            }
            if let Some(fts) = report.repair_fts.as_ref() {
                println!(
                    "- repair-fts: {} chunks across {} documents",
                    fts.indexed_chunks, fts.indexed_documents
                );
            }
            if let Some(batch) = report.reports.as_ref() {
                println!(
                    "- saved-reports: {} succeeded, {} failed",
                    batch.succeeded, batch.failed
                );
            }
            if report.issues_detected {
                println!("Issues detected.");
            } else {
                println!("No issues detected.");
            }
            Ok(())
        }
        OutputFormat::Json => print_json(report),
    }
}

impl Cli {
    /// How this invocation names its vault: `--root`, then `--vault`, then
    /// (unless `-C` was given) `VULCAN_ROOT` or `VULCAN_VAULT`.
    pub(crate) fn vault_selection(&self) -> Result<Option<VaultSelection>, CliError> {
        if let Some(root) = &self.root {
            return Ok(Some(VaultSelection::Root(root.clone())));
        }
        if let Some(name) = &self.vault {
            return Ok(Some(VaultSelection::Registered(name.clone())));
        }
        if !self.directory.is_empty() {
            return Ok(None);
        }
        vault_selection_from_env(
            std::env::var_os("VULCAN_ROOT"),
            std::env::var_os("VULCAN_VAULT"),
        )
    }

    /// The vault root this invocation names explicitly, if any, before
    /// `.vulcan.toml` pointer resolution.
    pub(crate) fn explicit_vault_root(&self) -> Result<Option<PathBuf>, CliError> {
        self.vault_selection()?
            .map(|selection| selection.root())
            .transpose()
    }

    /// Resolves the vault root for this invocation: the explicit `--root` /
    /// `--vault` selection, otherwise discovery from the current directory.
    pub(crate) fn vault_discovery(&self) -> Result<VaultRootDiscovery, CliError> {
        if let Some(vault) = self.explicit_vault_root()? {
            return resolve_named_vault(&vault).map_err(CliError::operation);
        }
        let current = std::env::current_dir().map_err(|error| CliError::io(&error))?;
        let initializing = matches!(
            self.command,
            Command::Init(_)
                | Command::Index {
                    command: IndexCommand::Init(_)
                }
        );
        if initializing {
            discover_init_root(&current)
        } else {
            discover_vault_root(&current)
        }
        .map_err(CliError::operation)
    }

    pub(crate) fn vault_root(&self) -> Result<PathBuf, CliError> {
        self.vault_discovery().map(|discovery| discovery.root)
    }
}

/// A vault named on the command line or in the environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum VaultSelection {
    /// A directory used as the vault root (`--root`, `VULCAN_ROOT`).
    Root(PathBuf),
    /// A vault ID in this device's registry (`--vault`, `VULCAN_VAULT`).
    Registered(String),
}

impl VaultSelection {
    fn root(&self) -> Result<PathBuf, CliError> {
        match self {
            Self::Root(path) => resolve_vault_root(path),
            Self::Registered(name) => registered_vault_root(name),
        }
    }
}

fn vault_selection_from_env(
    root: Option<OsString>,
    vault: Option<OsString>,
) -> Result<Option<VaultSelection>, CliError> {
    let root = root.filter(|value| !value.is_empty());
    let vault = vault.filter(|value| !value.is_empty());
    match (root, vault) {
        (Some(_), Some(_)) => Err(CliError::operation(
            "VULCAN_ROOT and VULCAN_VAULT are both set; unset one, or pass --root or --vault",
        )),
        (Some(root), None) => Ok(Some(VaultSelection::Root(PathBuf::from(root)))),
        (None, Some(name)) => Ok(Some(VaultSelection::Registered(
            name.to_string_lossy().into_owned(),
        ))),
        (None, None) => Ok(None),
    }
}

/// Looks up a registered vault by ID in this device's registry.
pub(crate) fn registered_vault_root(name: &str) -> Result<PathBuf, CliError> {
    let registry =
        vulcan_daemon::registry::WikiRegistry::user_default().map_err(CliError::operation)?;
    registered_vault_root_in(&registry, name)
}

fn registered_vault_root_in(
    registry: &vulcan_daemon::registry::WikiRegistry,
    name: &str,
) -> Result<PathBuf, CliError> {
    let vaults = registry.load().map_err(CliError::operation)?.vaults;
    if let Some(registration) = vaults.iter().find(|wiki| wiki.id.as_str() == name) {
        return Ok(registration.path.clone());
    }
    let mut message = format!("no registered vault `{name}`");
    if Path::new(name).is_dir() {
        message.push_str("; it is a directory here: pass it with --root, or run from it with -C");
    } else if name.contains(['/', '\\']) || name.starts_with(['.', '~']) {
        message.push_str("; --vault takes a registered vault ID, --root takes a directory");
    }
    if vaults.is_empty() {
        message.push_str(" (no vaults are registered; see `vulcan vault add`)");
    } else {
        let ids = vaults
            .iter()
            .map(|wiki| wiki.id.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        message.push_str(" (registered: ");
        message.push_str(&ids);
        message.push(')');
    }
    Err(CliError::operation(message))
}

/// Applies `-C` options in order, like `git -C`.
fn change_directories(directories: &[PathBuf]) -> Result<(), CliError> {
    for directory in directories {
        let target = expand_home_path(directory).unwrap_or_else(|| directory.clone());
        std::env::set_current_dir(&target).map_err(|error| {
            CliError::operation(format!(
                "cannot change to directory {}: {error}",
                target.display()
            ))
        })?;
    }
    Ok(())
}

fn resolve_vault_root(vault: &Path) -> Result<PathBuf, CliError> {
    let expanded = expand_home_path(vault).unwrap_or_else(|| vault.to_path_buf());

    if expanded.is_absolute() {
        return Ok(expanded);
    }

    Ok(std::env::current_dir()
        .map_err(|error| CliError::io(&error))?
        .join(expanded))
}

fn expand_home_path(path: &Path) -> Option<PathBuf> {
    let path_str = path.to_str()?;
    if path_str == "~" {
        return current_home_dir();
    }
    if let Some(rest) = path_str.strip_prefix("~/") {
        return current_home_dir().map(|home| home.join(rest));
    }
    #[cfg(windows)]
    if let Some(rest) = path_str.strip_prefix("~\\") {
        return current_home_dir().map(|home| home.join(rest));
    }
    None
}

fn current_home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("USERPROFILE").map(PathBuf::from))
        .or_else(|| {
            let drive = std::env::var_os("HOMEDRIVE")?;
            let path = std::env::var_os("HOMEPATH")?;
            let mut home = PathBuf::from(drive);
            home.push(path);
            Some(home)
        })
}

fn print_link_section(title: &str, issues: &[DoctorLinkIssue]) {
    if issues.is_empty() {
        return;
    }

    println!();
    println!("{title}:");
    for issue in issues {
        let path = issue.document_path.as_deref().unwrap_or("<unknown>");
        if issue.matches.is_empty() {
            if let Some(target) = issue.target.as_deref() {
                println!("- {path}: {target} ({})", issue.message);
            } else {
                println!("- {path}: {}", issue.message);
            }
        } else if let Some(target) = issue.target.as_deref() {
            println!(
                "- {path}: {target} ({}) [{}]",
                issue.message,
                issue.matches.join(", ")
            );
        } else {
            println!("- {path}: {} [{}]", issue.message, issue.matches.join(", "));
        }
    }
}

pub(crate) fn print_diagnostic_section(title: &str, issues: &[DoctorDiagnosticIssue]) {
    if issues.is_empty() {
        return;
    }

    println!();
    println!("{title}:");
    for issue in issues {
        let path = issue.document_path.as_deref().unwrap_or("<unknown>");
        if let Some(byte_range) = issue.byte_range.as_ref() {
            println!(
                "- {path}: {} (bytes {}-{})",
                issue.message, byte_range.start, byte_range.end
            );
        } else {
            println!("- {path}: {}", issue.message);
        }
    }
}

fn print_path_section(title: &str, paths: &[String]) {
    if paths.is_empty() {
        return;
    }

    println!();
    println!("{title}:");
    for path in paths {
        println!("- {path}");
    }
}

fn outgoing_link_rows(report: &OutgoingLinksReport, links: &[OutgoingLinkRecord]) -> Vec<Value> {
    links
        .iter()
        .map(|link| {
            serde_json::json!({
                "note_path": report.note_path,
                "matched_by": report.matched_by,
                "raw_text": link.raw_text,
                "link_kind": link.link_kind,
                "display_text": link.display_text,
                "target_path_candidate": link.target_path_candidate,
                "target_heading": link.target_heading,
                "target_block": link.target_block,
                "resolved_target_path": link.resolved_target_path,
                "resolution_status": link.resolution_status,
                "context": link.context,
            })
        })
        .collect()
}

fn backlink_rows(report: &BacklinksReport, backlinks: &[BacklinkRecord]) -> Vec<Value> {
    backlinks
        .iter()
        .map(|backlink| {
            serde_json::json!({
                "note_path": report.note_path,
                "matched_by": report.matched_by,
                "source_path": backlink.source_path,
                "raw_text": backlink.raw_text,
                "link_kind": backlink.link_kind,
                "display_text": backlink.display_text,
                "context": backlink.context,
            })
        })
        .collect()
}

fn search_hit_rows(report: &SearchReport, hits: &[SearchHit]) -> Vec<Value> {
    if hits.is_empty() && report.plan.is_some() {
        return vec![serde_json::json!({
            "query": report.query,
            "mode": report.mode,
            "tag": report.tag,
            "path_prefix": report.path_prefix,
            "has_property": report.has_property,
            "filters": report.filters,
            "effective_query": report.plan.as_ref().map(|plan| plan.effective_query.clone()),
            "parsed_query_explanation": report
                .plan
                .as_ref()
                .map(|plan| plan.parsed_query_explanation.clone()),
            "document_path": Value::Null,
            "chunk_id": Value::Null,
            "heading_path": Vec::<String>::new(),
            "snippet": Value::Null,
            "matched_line": Value::Null,
            "section_id": Value::Null,
            "line_spans": Vec::<vulcan_core::NoteLineSpan>::new(),
            "rank": Value::Null,
            "explain": Value::Null,
            "no_results": true,
        })];
    }

    hits.iter()
        .map(|hit| {
            serde_json::json!({
                "query": report.query,
                "mode": report.mode,
                "tag": report.tag,
                "path_prefix": report.path_prefix,
                "has_property": report.has_property,
                "filters": report.filters,
                "effective_query": report.plan.as_ref().map(|plan| plan.effective_query.clone()),
                "parsed_query_explanation": report
                    .plan
                    .as_ref()
                    .map(|plan| plan.parsed_query_explanation.clone()),
                "document_path": hit.document_path,
                "chunk_id": hit.chunk_id,
                "heading_path": hit.heading_path,
                "snippet": hit.snippet,
                "matched_line": hit.matched_line,
                "section_id": hit.section_id,
                "line_spans": hit.line_spans,
                "rank": hit.rank,
                "explain": hit.explain,
            })
        })
        .collect()
}

fn note_rows(report: &NotesReport, notes: &[NoteRecord]) -> Vec<Value> {
    notes
        .iter()
        .map(|note| {
            serde_json::json!({
                "filters": report.filters,
                "sort_by": report.sort_by,
                "sort_descending": report.sort_descending,
                "document_path": note.document_path,
                "file_name": note.file_name,
                "file_ext": note.file_ext,
                "file_mtime": note.file_mtime,
                "tags": note.tags,
                "starred": note.starred,
                "properties": note.properties,
                "inline_expressions": note.inline_expressions,
            })
        })
        .collect()
}

fn mention_suggestion_rows(suggestions: &[MentionSuggestion]) -> Vec<Value> {
    suggestions
        .iter()
        .map(|suggestion| {
            serde_json::json!({
                "kind": if suggestion.target_path.is_some() { "mention" } else { "ambiguous_mention" },
                "status": if suggestion.target_path.is_some() { "unambiguous" } else { "ambiguous" },
                "source_path": suggestion.source_path,
                "matched_text": suggestion.matched_text,
                "target_path": suggestion.target_path,
                "candidate_paths": suggestion.candidate_paths,
                "candidate_count": suggestion.candidate_paths.len(),
                "line": suggestion.line,
                "column": suggestion.column,
                "context": suggestion.context,
            })
        })
        .collect()
}

fn link_suggestion_rows(suggestions: &[LinkSuggestion]) -> Vec<Value> {
    suggestions
        .iter()
        .map(|suggestion| {
            serde_json::json!({
                "id": suggestion.id,
                "source_path": suggestion.source_path,
                "target_path": suggestion.target_path,
                "score": suggestion.score,
                "display_score": suggestion.display_score,
                "status": suggestion.status.as_str(),
                "created_at": suggestion.created_at,
                "accepted_at": suggestion.accepted_at,
                "rejected_at": suggestion.rejected_at,
                "embedding_score": suggestion.signals.embedding_score,
                "graph_score": suggestion.signals.graph_score,
                "mention_score": suggestion.signals.mention_score,
                "tag_score": suggestion.signals.tag_score,
                "cross_community_bonus": suggestion.signals.cross_community_bonus,
                "signals": suggestion.signals,
            })
        })
        .collect()
}

fn duplicate_suggestion_rows(report: &DuplicateSuggestionsReport) -> Vec<Value> {
    let mut rows = Vec::new();
    rows.extend(report.duplicate_titles.iter().map(|group| {
        serde_json::json!({
            "kind": "duplicate_title",
            "value": group.value,
            "paths": group.paths,
            "path_count": group.paths.len(),
            "left_path": Value::Null,
            "right_path": Value::Null,
            "score": Value::Null,
            "reasons": Value::Null,
        })
    }));
    rows.extend(report.alias_collisions.iter().map(|group| {
        serde_json::json!({
            "kind": "alias_collision",
            "value": group.value,
            "paths": group.paths,
            "path_count": group.paths.len(),
            "left_path": Value::Null,
            "right_path": Value::Null,
            "score": Value::Null,
            "reasons": Value::Null,
        })
    }));
    rows.extend(report.merge_candidates.iter().map(|candidate| {
        serde_json::json!({
            "kind": "merge_candidate",
            "value": Value::Null,
            "paths": Value::Null,
            "path_count": 2,
            "left_path": candidate.left_path,
            "right_path": candidate.right_path,
            "score": candidate.score,
            "reasons": candidate.reasons,
        })
    }));
    rows
}

fn saved_report_summary_rows(reports: &[SavedReportSummary]) -> Vec<Value> {
    reports
        .iter()
        .map(|report| {
            serde_json::json!({
                "name": report.name,
                "kind": report.kind,
                "description": report.description,
                "fields": report.fields,
                "limit": report.limit,
                "export_format": report.export.as_ref().map(|export| export.format),
                "export_path": report.export.as_ref().map(|export| export.path.clone()),
            })
        })
        .collect()
}

fn print_outgoing_link(link: &OutgoingLinkRecord) {
    let target = link
        .resolved_target_path
        .as_deref()
        .or(link.target_path_candidate.as_deref())
        .unwrap_or("(self)");

    if let Some(context) = link.context.as_ref() {
        println!(
            "- {} [{} {:?}] line {}: {}",
            target, link.link_kind, link.resolution_status, context.line, link.raw_text
        );
    } else {
        println!(
            "- {} [{} {:?}]: {}",
            target, link.link_kind, link.resolution_status, link.raw_text
        );
    }
}

fn print_backlink(backlink: &BacklinkRecord) {
    if let Some(context) = backlink.context.as_ref() {
        println!(
            "- {} [{}] line {}: {}",
            backlink.source_path, backlink.link_kind, context.line, backlink.raw_text
        );
    } else {
        println!(
            "- {} [{}]: {}",
            backlink.source_path, backlink.link_kind, backlink.raw_text
        );
    }
}

fn print_mention_suggestion(suggestion: &MentionSuggestion, palette: AnsiPalette) {
    let location = format!(
        "{}:{}:{}",
        suggestion.source_path, suggestion.line, suggestion.column
    );
    let summary = match suggestion.target_path.as_deref() {
        Some(target_path) => format!(
            "{} -> {}",
            palette.bold(&suggestion.matched_text),
            target_path
        ),
        None => format!(
            "{} -> {}",
            palette.bold(&suggestion.matched_text),
            suggestion.candidate_paths.join(", ")
        ),
    };
    let label = if suggestion.target_path.is_some() {
        palette.green("link")
    } else {
        palette.yellow("review")
    };
    println!("- {location} [{label}] {summary}");
    println!("  {}", suggestion.context.trim());
}

fn print_duplicate_groups(title: &str, groups: &[vulcan_core::DuplicateGroup]) {
    if groups.is_empty() {
        return;
    }

    println!("{title}:");
    for group in groups {
        println!("- {} -> {}", group.value, group.paths.join(", "));
    }
    println!();
}

fn print_merge_candidates(candidates: &[MergeCandidate], palette: AnsiPalette) {
    if candidates.is_empty() {
        return;
    }

    println!("Merge candidates:");
    for candidate in candidates {
        println!(
            "- {} <-> {} ({:.2})",
            candidate.left_path, candidate.right_path, candidate.score
        );
        println!("  {}", palette.dim(&candidate.reasons.join(", ")));
    }
}

fn print_search_hit(index: usize, hit: &SearchHit, palette: AnsiPalette) {
    let location = if hit.heading_path.is_empty() {
        hit.document_path.clone()
    } else {
        format!("{} > {}", hit.document_path, hit.heading_path.join(" > "))
    };

    println!("{}. {}", index + 1, palette.bold(&location));
    println!("   {}: {:.3}", palette.cyan("Rank"), hit.rank);
    if let Some(line) = hit.matched_line {
        println!("   {}: {line}", palette.cyan("Line"));
    }

    if let Some(explain) = hit.explain.as_ref() {
        println!(
            "   {}: {}",
            palette.cyan("Explain"),
            render_search_hit_explain(explain)
        );
    }

    let lines = hit
        .snippet
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>();
    if let Some((first, rest)) = lines.split_first() {
        println!("   {}: {first}", palette.cyan("Snippet"));
        for line in rest {
            println!("            {line}");
        }
    } else {
        println!("   {}: <empty>", palette.cyan("Snippet"));
    }

    println!();
}

fn print_search_plan(plan: &vulcan_core::SearchPlan, palette: AnsiPalette) {
    println!("{}: {}", palette.cyan("Plan"), plan.effective_query);
    if !plan.semantic_text.is_empty() && plan.semantic_text != plan.effective_query {
        println!("{}: {}", palette.cyan("Vector text"), plan.semantic_text);
    }
    if let Some(tag) = plan.tag.as_deref() {
        println!("{}: {tag}", palette.cyan("Tag"));
    }
    if let Some(path_prefix) = plan.path_prefix.as_deref() {
        println!("{}: {path_prefix}", palette.cyan("Path prefix"));
    }
    if let Some(has_property) = plan.has_property.as_deref() {
        println!("{}: {has_property}", palette.cyan("Has property"));
    }
    if !plan.property_filters.is_empty() {
        println!(
            "{}: {}",
            palette.cyan("Filters"),
            plan.property_filters.join(" | ")
        );
    }
    if !plan.parsed_query_explanation.is_empty() {
        println!("{}:", palette.cyan("Query plan"));
        for line in &plan.parsed_query_explanation {
            println!("  {line}");
        }
    }
    if plan.fuzzy_fallback_used {
        for expansion in &plan.fuzzy_expansions {
            println!(
                "{}: {} -> {}",
                palette.cyan("Fuzzy"),
                expansion.term,
                expansion.candidates.join(", ")
            );
        }
    }
    println!();
}

fn render_search_hit_explain(explain: &vulcan_core::SearchHitExplain) -> String {
    match explain.strategy.as_str() {
        "keyword" => format!(
            "bm25={:.3}, keyword_rank={}",
            explain.bm25.unwrap_or(explain.score),
            explain.keyword_rank.unwrap_or(1)
        ),
        "hybrid" => {
            let mut parts = vec![format!("score={:.3}", explain.score)];
            if let Some(rank) = explain.keyword_rank {
                parts.push(format!(
                    "keyword#{} ({:.3})",
                    rank,
                    explain.keyword_contribution.unwrap_or_default()
                ));
            }
            if let Some(rank) = explain.vector_rank {
                parts.push(format!(
                    "vector#{} ({:.3})",
                    rank,
                    explain.vector_contribution.unwrap_or_default()
                ));
            }
            parts.join(", ")
        }
        _ => format!("score={:.3}", explain.score),
    }
}

/// Format a slice of JSON objects as an aligned text table.
///
/// The first row is used as column headers. Each column is padded to the widest
/// value (header or data) in that column.  When `use_color` is true the header
/// row is rendered in bold.
fn print_aligned_table(rows: &[Value], fields: &[String], no_header: bool, use_color: bool) {
    if rows.is_empty() {
        return;
    }

    // Collect cell strings for every row.
    let data: Vec<Vec<String>> = rows
        .iter()
        .map(|row| {
            fields
                .iter()
                .map(|f| {
                    let v = select_fields(row.clone(), Some(std::slice::from_ref(f)));
                    match v.get(f) {
                        Some(Value::String(s)) => s.clone(),
                        Some(Value::Null) | None => String::new(),
                        Some(other) => render_human_value(other),
                    }
                })
                .collect()
        })
        .collect();

    // Compute column widths.
    let mut widths: Vec<usize> = fields.iter().map(String::len).collect();
    for row in &data {
        for (i, cell) in row.iter().enumerate() {
            widths[i] = widths[i].max(cell.len());
        }
    }

    let palette = AnsiPalette::new(use_color);

    // Print header.
    if !no_header {
        let header: String = fields
            .iter()
            .enumerate()
            .map(|(i, f)| {
                let padded = format!("{:<width$}", f, width = widths[i]);
                palette.bold(&padded)
            })
            .collect::<Vec<_>>()
            .join("  ");
        println!("{header}");
        let sep: String = widths
            .iter()
            .map(|w| "-".repeat(*w))
            .collect::<Vec<_>>()
            .join("  ");
        println!("{}", palette.dim(&sep));
    }

    // Print data rows.
    for row in &data {
        let line: String = row
            .iter()
            .enumerate()
            .map(|(i, cell)| format!("{:<width$}", cell, width = widths[i]))
            .collect::<Vec<_>>()
            .join("  ");
        println!("{line}");
    }
}

fn print_note(note: &NoteRecord) {
    println!("- {}", note.document_path);
}

fn zero_summary() -> vulcan_core::DoctorSummary {
    vulcan_core::DoctorSummary {
        unresolved_links: 0,
        ambiguous_links: 0,
        broken_embeds: 0,
        parse_failures: 0,
        type_mismatches: 0,
        unsupported_syntax: 0,
        stale_index_rows: 0,
        missing_index_rows: 0,
        orphan_notes: 0,
        orphan_assets: 0,
        html_links: 0,
        sync_conflict_copies: 0,
        plugin_settings: 0,
        audience: 0,
    }
}

fn checkpoint_rows(records: &[CheckpointRecord]) -> Vec<Value> {
    records
        .iter()
        .map(|record| {
            serde_json::json!({
                "id": record.id,
                "name": record.name,
                "source": record.source,
                "created_at": record.created_at,
                "note_count": record.note_count,
                "orphan_notes": record.orphan_notes,
                "stale_notes": record.stale_notes,
                "resolved_links": record.resolved_links,
            })
        })
        .collect()
}

fn change_rows(report: &ChangeReport) -> Vec<Value> {
    let mut rows = Vec::new();
    append_change_rows(&mut rows, &report.anchor, ChangeKind::Note, &report.notes);
    append_change_rows(&mut rows, &report.anchor, ChangeKind::Link, &report.links);
    append_change_rows(
        &mut rows,
        &report.anchor,
        ChangeKind::Property,
        &report.properties,
    );
    append_change_rows(
        &mut rows,
        &report.anchor,
        ChangeKind::Embedding,
        &report.embeddings,
    );
    rows
}

fn append_change_rows(rows: &mut Vec<Value>, anchor: &str, kind: ChangeKind, items: &[ChangeItem]) {
    let kind_name = serde_json::to_value(kind)
        .expect("change kind should serialize")
        .as_str()
        .expect("change kind should serialize to a string")
        .to_string();
    for item in items {
        rows.push(serde_json::json!({
            "anchor": anchor,
            "kind": kind_name,
            "path": item.path,
            "status": item.status,
        }));
    }
}

#[cfg(test)]
mod tests;

/// Direct OAuth on `vulcan mcp --transport http` was removed: Vulcan's issuer
/// is served by named remotes, and external resource-server mode is gone.
fn reject_removed_mcp_oauth_flags(removed: &cli::RemovedMcpOAuthArgs) -> Result<(), CliError> {
    if removed.any() {
        return Err(CliError::operation(
            "`--public-url` and the `--oauth-*` flags were removed from `vulcan mcp`: OAuth (IndieAuth sign-in and consent) is served by named remotes. Set one up with `vulcan mcp remote init <name> --wiki <id> --public-url <https-url> --identity <indieauth-url>` and run it with `vulcan mcp remote run <name>` (see `vulcan help mcp-remotes`), or keep `vulcan mcp --transport http` with `--auth-token` for scripts.",
        ));
    }
    Ok(())
}

/// `--tool-pack` and `--tool-pack-mode` were removed with tool packs; say so
/// instead of failing on an unknown flag, since MCP client configurations
/// often still pass them.
fn reject_removed_tool_pack_flags(
    tool_pack: Option<&Vec<String>>,
    tool_pack_mode: Option<&String>,
) -> Result<(), CliError> {
    if tool_pack.is_some() || tool_pack_mode.is_some() {
        return Err(CliError::operation(
            "`--tool-pack` and `--tool-pack-mode` were removed: the permission profile alone decides which MCP tools are listed. Drop them and choose a profile with `--permissions <profile>` (see `vulcan help sandbox`).",
        ));
    }
    Ok(())
}
