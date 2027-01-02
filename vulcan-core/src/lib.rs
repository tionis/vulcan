//! Command-agnostic vault semantics and shared backend logic for Vulcan.
//!
//! `vulcan-core` owns parsing, indexing, cache abstractions, config models,
//! query/evaluation logic, and reusable domain types that can be shared across
//! CLI, daemon, assistant, and other entrypoints.
//!
//! Depend on this crate when you need parser/index/query/render functionality
//! without CLI or app workflow adapters. It is intentionally synchronous so
//! async callers can put it behind their own runtime boundary.
//!
//! Common entrypoints:
//!
//! - Parser/index/query only: use [`VaultPaths`], [`scan_vault`],
//!   [`query_notes`], [`execute_query_report`], graph helpers, and note readers.
//! - Local Markdown rendering: use [`render_markdown_html`] for standalone
//!   Markdown or [`render_note_html`] when vault-relative links should resolve.
//! - Plugin-compatible semantics: use the `bases`, `dql`, `tasks`,
//!   `tasknotes`, `kanban`, `periodic`, and `properties` modules.
//! - Feature-gated backends: enable `vectors`, `web`, or `oauth` only when
//!   vector search, web fetch/search, or OAuth helpers are required.
//!   `default-features = false` gives a parser/index/query build without those
//!   backends; the embedded JavaScript runtime is always included.
//!
//! Minimal library consumer sketch:
//!
//! ```no_run
//! use std::path::Path;
//! use vulcan_core::{
//!     paths::initialize_vulcan_dir, query_notes, render_markdown_html, scan_vault,
//!     NoteQuery, ScanMode, VaultPaths,
//! };
//!
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let paths = VaultPaths::new(Path::new("/path/to/vault"));
//! initialize_vulcan_dir(&paths)?;
//! scan_vault(&paths, ScanMode::Full)?;
//! let notes = query_notes(
//!     &paths,
//!     &NoteQuery {
//!         filters: vec!["file.tags has_tag #project".to_string()],
//!         sort_by: None,
//!         sort_descending: false,
//!     },
//! )?;
//! let html = render_markdown_html("# Preview");
//! # let _ = (notes, html);
//! # Ok(())
//! # }
//! ```

pub mod artifact;
pub mod assets;
pub mod assistant;
pub mod bases;
pub mod bases_calendar;
pub mod bases_canvas;
pub mod bases_chart_plugins;
pub mod bases_chart_render;
pub mod bases_chart_svg;
pub(crate) mod bases_chart_vega;
pub mod bases_charts;
pub mod binding_graph;
pub mod bindings;
pub mod cache;
pub mod canvas;
pub mod canvas_query;
pub mod chunking;
pub mod config;
pub mod contacts;
pub mod content_transforms;
pub mod customjs;
pub mod data_templates;
pub mod dataview_js;
pub mod decomposition;
pub mod doctor;
pub mod document_kinds;
pub mod dql;
pub mod durable;
pub mod dynamic_content;
pub mod editor;
pub mod emit;
pub mod excalidraw;
pub mod exchange;
pub mod expression;
mod extraction;
mod file_metadata;
pub mod file_stamp;
pub mod fingerprint;
pub mod folder_notes;
pub mod frontmatter_yaml;
pub mod git;
pub mod graph;
mod graph_confidence;
pub mod history;
pub mod html;
pub mod index_owner;
pub mod init;
pub mod interchange_props;
pub mod js_transform;
pub mod json_schema;
pub mod kanban;
pub mod knap;
pub mod knowledge;
pub mod language_check;
pub mod link_diagnostics;
mod link_feedback;
pub mod link_titles;
pub mod lz_string;
pub mod maintenance;
pub mod mdbase;
pub mod metabind;
pub mod mkdocs;
pub mod move_rewrite;
pub mod navigation;
pub mod net_address;
pub mod note;
pub mod note_lookup;
pub mod note_session;
pub mod note_store;
pub mod note_titles;
pub mod numerals;
#[cfg(feature = "oauth")]
pub mod oauth;
pub mod ordinary_write;
pub mod parser;
pub mod paths;
pub mod periodic;
pub mod permissions;
pub mod pim;
pub mod pinned_files;
pub mod plan;
pub(crate) mod predicate;
pub mod properties;
pub mod props_shape;
pub mod query;
pub mod refactor;
pub mod relationships;
pub mod render;
pub mod render_inputs;
pub mod resolver;
mod resource_limits;
pub mod rewrite_journal;
pub mod saved_queries;
pub mod scan;
pub mod scan_journal;
pub mod schedules;
pub mod search;
pub mod selection;
pub mod silverbullet;
pub mod sites;
pub(crate) mod source;
pub mod suggestions;
pub mod tasknotes;
pub mod tasknotes_calendar;
pub mod tasks;
pub mod textbundle;
pub mod timefmt;
pub mod vault_app;
pub mod vault_discovery;
#[cfg(feature = "vectors")]
pub mod vector;
pub mod verbosity;
pub mod watch;
#[cfg(feature = "web")]
pub mod web;
pub mod web_archive;
pub mod wiki_package;
pub(crate) mod work_counters;
pub mod worldbuilding;
pub mod write_lock;

/// Moment.js 2.30.1, the version Obsidian exposes to scripts as `moment`
/// (see `src/vendor/README.md`); `DataviewJS` and Templater load it.
pub const MOMENT_JS: &str = include_str!("vendor/moment.min.js");

pub use assistant::{
    assistant_config_summary, assistant_prompts_root, assistant_skills_root,
    default_assistant_tool_reserved_names, list_assistant_prompts, list_assistant_skills,
    load_assistant_prompt, load_assistant_skill, parse_assistant_skill_source,
    read_vault_agents_file, render_assistant_prompt, skill_frontmatter_json,
    skill_source_is_vulcan_managed, AssistantConfigSummary, AssistantError, AssistantPrompt,
    AssistantPromptArgument, AssistantPromptSummary, AssistantSkill, AssistantSkillCommandCli,
    AssistantSkillCommandCliArg, AssistantSkillCommandCliArgAction, AssistantSkillCommandExample,
    AssistantSkillCommandSummary, AssistantSkillSummary, AssistantTool, AssistantToolRuntime,
    AssistantToolSecretSpec, AssistantToolSummary,
};
pub use bases::{
    bases_view_add, bases_view_delete, bases_view_edit, bases_view_rename, check_view_option_key,
    evaluate_base_file, evaluate_base_file_with_filter, evaluate_base_file_with_guard,
    inspect_base_file, parse_view_option, plan_base_note_create, BaseViewGroupBy, BaseViewPatch,
    BaseViewSpec, BasesColumn, BasesCreateContext, BasesDiagnostic, BasesDiagnosticSeverity,
    BasesError, BasesEvalReport, BasesEvaluatedView, BasesEvaluator, BasesFileInfo,
    BasesFileViewInfo, BasesGroupBy, BasesRow, BasesSource, BasesSourceRequest,
    BasesViewEditReport, FileSource, TaskNotesSource,
};
pub use cache::{
    keep_wal_files, open_cache_connection, CacheDatabase, CacheError, Migration, MigrationRegistry,
    BUSY_TIMEOUT_MS,
};
pub use config::{
    all_importers, annotate_import_conflicts, create_default_config, default_config_template,
    import_auto_link_title_plugin_config, import_core_plugin_config, import_dataview_plugin_config,
    import_folder_notes_plugin_config, import_kanban_plugin_config,
    import_languagetool_plugin_config, import_periodic_notes_plugin_config,
    import_tasknotes_plugin_config, import_tasks_plugin_config, import_templater_plugin_config,
    import_vcf_contacts_plugin_config, import_wayback_archiver_plugin_config,
    import_waypoint_plugin_config, import_wikilink_types_plugin_config,
    load_device_permission_profiles, load_permission_profiles,
    load_permission_profiles_with_overrides, load_vault_config, load_vault_config_with_overrides,
    valid_hub_name, validate_vulcan_overrides_toml, AssistantConfig, AttachmentExtractionConfig,
    AutoLinkTitleImporter, AutoScanMode, ChunkingConfig, ChunkingStrategy, ConfigDiagnostic,
    ConfigDiagnosticKind, ConfigImportError, ConfigImportMapping, ConfigImportReport,
    ConfigLoadResult, ConfigPermissionMode, ContentTransformConfig, ContentTransformRuleConfig,
    CoreImporter, CustomJsConfig, CustomJsImporter, DataTemplatesConfig, DataviewConfig,
    DataviewImporter, EmbeddingProviderConfig, FolderNotesImporter, GitBatchMessages,
    GitCommitStrategy, GitConfig, GitScope, GitTrigger, HubAccess, HubConfig, HubHumanConfig,
    HubLimitsConfig, HubNameScopeConfig, HubPermissionConfig, HubPermissionRules,
    HubProjectsConfig, HubRemindersConfig, HubRemoteConfig, HubRoleConfig, HubScopeKeyword,
    HubStoreBackend, HubStoreConfig, HubTopicConfig, HubWebhooksConfig, ImportConflict,
    ImportMigratedFile, ImportMigratedFileAction, ImportSkippedSetting, ImportTarget, InboxConfig,
    JsRuntimeConfig, JsRuntimeSandbox, KanbanConfig, KanbanImporter, LanguageToolImporter,
    LinkResolutionMode, LinkStylePreference, LocalImagesPlusImporter, MetaBindConfig,
    MetaBindImporter, MetaBindInputTemplate, NetworkPermissionConfig, NumeralsConfig,
    NumeralsCurrencyDisplay, NumeralsCurrencyPrecision, NumeralsImporter, NumeralsNumberFormat,
    NumeralsRenderStyle, PathPermissionConfig, PathPermissionKeyword, PathPermissionRules,
    PeriodicCadenceUnit, PeriodicConfig, PeriodicNoteConfig, PeriodicNotesImporter,
    PeriodicStartOfWeek, PermissionLimit, PermissionLimitKeyword, PermissionMode,
    PermissionProfile, PermissionProfilesLoadResult, PermissionsConfig, PluginEvent,
    PluginImporter, PluginRegistration, ScanConfig, SearchBackendKind, SyncConfig, TaskNotesConfig,
    TaskNotesDateDefault, TaskNotesFieldMapping, TaskNotesFilenameFormat,
    TaskNotesIdentificationMethod, TaskNotesImporter, TaskNotesNlpTriggerConfig,
    TaskNotesPriorityConfig, TaskNotesRecurrenceDefault, TaskNotesSavedViewCondition,
    TaskNotesSavedViewConfig, TaskNotesSavedViewFilterValue, TaskNotesSavedViewGroup,
    TaskNotesSavedViewNode, TaskNotesSavedViewOptionValue, TaskNotesSavedViewQuery,
    TaskNotesStatusConfig, TaskNotesTaskCreationDefaults, TaskNotesUserFieldConfig,
    TaskNotesUserFieldType, TasksImporter, TemplaterCommandPairConfig, TemplaterFileCreationMode,
    TemplaterFileTemplateConfig, TemplaterFolderTemplateConfig, TemplaterIgnoredFolderConfig,
    TemplaterImporter, TemplatesConfig, VaultConfig, VcfContactsImporter, WaybackArchiverImporter,
    WaypointImporter, WikilinkTypesImporter, DEFAULT_GIT_BATCH_INTERVAL_SECONDS,
};
pub use content_transforms::apply_content_transforms;
pub use dataview_js::{
    evaluate_dataview_js, evaluate_dataview_js_query, evaluate_dataview_js_with_options,
    register_dataview_js_coedit_host, register_dataview_js_pim_host, DataviewJsCoeditHost,
    DataviewJsError, DataviewJsEvalOptions, DataviewJsHoldRelease, DataviewJsMoveFinish,
    DataviewJsMutationChange, DataviewJsMutationCommitter, DataviewJsOutput, DataviewJsPimHost,
    DataviewJsResult, DataviewJsSession, DataviewJsToolDefinition, DataviewJsToolDescriptor,
    DataviewJsToolRegistry, DataviewJsUniverse,
};
pub use decomposition::{
    plan_document_decomposition, plan_document_decomposition_with_aligned_outline,
    portable_note_segment, AlignedOutlineHeading, DecompositionDiagnostic, DecompositionError,
    DecompositionLinkPlacement, DecompositionNotePlan, DecompositionOptions, DecompositionPlan,
    DecompositionSubpathTarget, SourceByteSpan,
};
pub use doctor::{
    diagnostic_candidate_documents, doctor_fix, doctor_vault, link_target_key, DoctorAudienceIssue,
    DoctorByteRange, DoctorDiagnosticIssue, DoctorError, DoctorFilter, DoctorFixAction,
    DoctorFixReport, DoctorGroupedLinkIssue, DoctorLinkGroup, DoctorLinkGroupBy, DoctorLinkGroups,
    DoctorLinkIssue, DoctorReport, DoctorSummary, DoctorTaskIdentity, DOCTOR_LINK_CODES,
};
pub use document_kinds::{count_document_kinds, DocumentKindCounts};
pub use dql::{
    evaluate_dql, evaluate_dql_with_filter, evaluate_dql_with_guard, evaluate_parsed_dql,
    evaluate_parsed_dql_with_filter, load_dataview_blocks, parse_dql_with_diagnostics,
    DataviewBlockRecord, DqlDiagnostic, DqlEvalError, DqlParseOutput, DqlQueryResult,
};
pub use dynamic_content::{
    dataview_js_result_markdown, dql_result_markdown, render_evaluated_markdown,
    render_policy_options, vault_dataview_js_policy, DataviewJsRenderPolicy,
    DataviewMarkdownOptions, EvaluatedInlineJsExpression, EvaluatedMarkdown,
    EvaluatedMarkdownOptions, EvaluatedMarkdownRenderer, EvaluatedRegion, EvaluatedRegions,
    RenderDiagnostic,
};
pub use extraction::ExtractionOutcome;
pub use folder_notes::{FolderNotePlacement, FolderNotesConfig};
pub use git::{
    auto_commit, batch_commit_candidates, batch_commit_patches, commit_batch_groups,
    configured_branch_mismatch, git_blame, git_commit, git_commit_files, git_commit_with, git_diff,
    git_diff_revisions, git_file_versions, git_head_commit, git_line_changes_since, git_log,
    git_recent_log, git_repository_layout, git_show_file_at, git_snapshot, git_status, is_git_repo,
    render_auto_commit_message, AutoCommitReport, BatchCommitCandidates, BatchCommitGroup,
    BatchCommitOutcome, BatchCommitRecord, CommitWriter, GitBlameLine, GitCommitFiles,
    GitCommitReport, GitCommitRequest, GitError, GitFileVersion, GitLineChange, GitLogEntry,
    GitRepositoryLayout, GitSnapshotError, GitSnapshotKind, GitSnapshotReport, GitSnapshotRequest,
    GitStatusReport, DEFAULT_COMMIT_PROFILE, LOCAL_COMMIT_GRANT,
};
pub use graph::{
    export_graph, export_graph_with_filter, list_canvas_paths, list_note_identities,
    list_note_identities_with_filter, list_tagged_note_identities,
    list_tagged_note_identities_with_filter, list_tags, list_tags_with_filter, query_backlinks,
    query_backlinks_with_filter, query_graph_analytics, query_graph_analytics_with_filter,
    query_graph_communities, query_graph_communities_with_filter, query_graph_components,
    query_graph_components_with_filter, query_graph_confidence, query_graph_dead_ends,
    query_graph_dead_ends_with_filter, query_graph_hubs, query_graph_hubs_with_filter,
    query_graph_moc_candidates, query_graph_moc_candidates_with_filter, query_graph_path,
    query_graph_path_with_filter, query_links, query_links_with_filter,
    query_note_link_confidence_with_filter, resolve_graph_node_reference, resolve_note_reference,
    resolve_note_reference_with_filter, BacklinkRecord, BacklinksReport, GraphAnalyticsReport,
    GraphBridgeNote, GraphCommunitiesReport, GraphCommunity, GraphComponent, GraphComponentsReport,
    GraphConfidenceBreakdown, GraphDeadEndsReport, GraphExportEdge, GraphExportNode,
    GraphExportReport, GraphHubsReport, GraphMocCandidate, GraphMocReport, GraphNodeScore,
    GraphOrphanCommunityHint, GraphPathHop, GraphPathReport, GraphQueryError, LineContext,
    LinkConfidence, LoadedGraph, NamedCount, NoteIdentity, NoteMatchKind, NoteReference,
    OutgoingLinkRecord, OutgoingLinksReport, ResolutionStatus,
};
pub use history::{
    create_checkpoint, list_checkpoints, query_change_report, query_graph_trends, ChangeAnchor,
    ChangeItem, ChangeKind, ChangeReport, ChangeStatus, CheckpointError, CheckpointRecord,
    GraphTrendPoint, GraphTrendsReport,
};
pub use html::{
    render_note_fragment_html, render_note_html, render_vault_html, slugify_fragment,
    HtmlDataviewJsPolicy, HtmlLinkTargets, HtmlRenderDiagnostic, HtmlRenderHeading,
    HtmlRenderOptions, HtmlRenderResult, VaultHtmlRenderer,
};
pub use init::{initialize_vault, InitError, InitSummary};
pub use js_transform::{PureJsTransform, PureJsTransformError, PureJsTransformOptions};
pub use json_schema::{validate_json_value_against_schema, JsonSchemaValidationError};
pub use kanban::{
    add_kanban_card, archive_kanban_card, list_kanban_boards, load_kanban_board, move_kanban_card,
    KanbanAddReport, KanbanArchiveReport, KanbanBoardRecord, KanbanBoardSummary, KanbanCardRecord,
    KanbanColumnRecord, KanbanError, KanbanMoveReport, KanbanTaskStatus,
};
pub use link_titles::LinkTitlesConfig;
pub use maintenance::{
    cache_vacuum, inspect_cache, rebuild_vault, rebuild_vault_with_progress, repair_fts,
    verify_cache, CacheInspectReport, CacheVacuumQuery, CacheVacuumReport, CacheVerifyCheck,
    CacheVerifyReport, MaintenanceError, RebuildQuery, RebuildReport, RepairFtsQuery,
    RepairFtsReport,
};
pub use mdbase::{
    load_mdbase_collection, MdbaseCollection, MdbaseConfig, MdbaseConfigDiagnostic,
    MdbaseConfigError, MdbaseDiagnosticSeverity, MdbaseSettings, MdbaseValidationLevel,
    MDBASE_CONFIG_FILE_NAME, SUPPORTED_MDBASE_SPEC_MINOR,
};
pub use move_rewrite::{move_note, move_notes, LinkChange, MoveError, MoveSummary, RewrittenFile};
pub use navigation::NavigationConfig;
pub use note::{
    byte_range_for_line_span, locate_note_range, outline_note, read_note, select_note_outline,
    NoteLineSpan, NoteLocatedRange, NoteOutline, NoteOutlineBlockRef, NoteOutlineOptions,
    NoteOutlineSection, NoteOutlineSelection, NoteReadOptions, NoteReadSelection, NoteSelectedLine,
    NoteSelectionError,
};
pub use note_titles::{
    indexed_note_headings, indexed_note_title, indexed_note_titles, note_title, NoteTitle,
};
#[cfg(feature = "oauth")]
pub use oauth::{
    check_indieauth_endpoints, discover_indieauth_endpoints, exchange_indieauth_code,
    fetch_client_id_metadata, pkce_s256_challenge, subjects_match, ClientIdMetadataDocument,
    IndieAuthEndpoints, LocalOAuthIssuer, LocalOAuthIssuerConfig, LocalOAuthTokenIdentity,
    OAuthError,
};
pub use parser::{
    dialect_at, fragment_parser_options, parse_document, parse_document_at,
    parse_document_in_dialect, strip_comments, ChunkText, InlineNumeralsMode, LinkKind,
    MarkdownDialect, MetaBindSourceKind, OriginContext, ParseDiagnostic, ParseDiagnosticKind,
    ParsedDocument, RawBlockRef, RawDataviewBlock, RawHeading, RawInlineExpression, RawInlineField,
    RawInlineNumerals, RawLink, RawListItem, RawMetaBindField, RawNumeralsBlock, RawTag, RawTask,
    RawTaskField, RawTasksBlock,
};
pub use paths::{
    ensure_vulcan_dir, initialize_vulcan_dir, trusted_vaults_file, user_config_dir, user_data_dir,
    user_state_dir, vulcan_user_config_dir, vulcan_user_data_dir, vulcan_user_state_dir,
    VaultPaths, CACHE_DB_NAME, CONFIG_FILE_NAME, DEFAULT_ATTACHMENT_FOLDER, LOCAL_CONFIG_FILE_NAME,
    MAX_TRUSTED_VAULTS_FILE_BYTES, REPORTS_DIR_NAME, TRUSTED_VAULTS_FILE_NAME, VULCAN_DIR_NAME,
};
pub use periodic::{
    expected_periodic_note_path, export_daily_events_to_ics, list_daily_note_events,
    list_events_between, load_events_for_periodic_note, match_periodic_note_path,
    period_range_for_date, resolve_daily_note, resolve_periodic_note, step_period_start,
    DailyNoteEvents, PeriodicError, PeriodicEvent, PeriodicEventOccurrence, PeriodicIcsExport,
    PeriodicNoteMatch,
};
pub use permissions::{
    combine_cte_fragments, resolve_device_permission_profile, resolve_permission_profile,
    resolve_permission_profile_with_overrides, resolve_selected_permission_profile, HubGrant,
    PathPermission, PermissionError, PermissionFilter, PermissionGrant, PermissionGuard,
    PermissionSql, ProfilePermissionGuard, ResolvedPermissionProfile, ResourceLimits,
    ResourceSpecifier, SourceScope,
};
pub use properties::{
    evaluate_note_inline_expressions, evaluate_note_inline_expressions_with_functions,
    extract_indexed_properties, list_properties, list_properties_with_filter,
    list_property_values_with_filter, list_query_fields, load_note_index_with_filter, query_notes,
    query_notes_with_filter, EvaluatedInlineExpression, IndexedProperties, IndexedPropertyListItem,
    IndexedPropertyValue, NotePage, NoteQuery, NoteRecord, NotesReport, PropertyCatalogEntry,
    PropertyError, PropertyTypeDiagnostic, PropertyValueEntry, QueryFieldCatalogEntry,
};
pub use query::{
    execute_query, execute_query_dsl, execute_query_json, execute_query_report,
    execute_query_report_explained, execute_query_report_in, execute_query_report_page_in,
    execute_query_report_with_filter, execute_query_with_filter, QueryAst, QueryError,
    QueryExpressionLanguage, QueryExpressionSpec, QueryFilter, QueryFrontmatterMode,
    QueryNamedExpression, QueryOperator, QueryOrderKey, QueryPredicate, QueryProjection,
    QueryReport, QuerySelection, QuerySort, QuerySource, QuerySummarySpec, QueryValue,
    StructuredQueryGroupMeta, StructuredQueryPageMeta, StructuredQueryPlan,
};
pub use refactor::{
    bulk_set_property, bulk_set_property_on_paths, merge_tags, plan_property_mutations_on_paths,
    rename_alias, rename_block_ref, rename_heading, rename_property, set_note_property,
    BulkMutationReport, PlannedPropertyMutation, RefactorChange, RefactorError, RefactorFileReport,
    RefactorReport,
};
pub use relationships::RelationshipsConfig;
pub use render::{render_markdown_fragment_html, render_markdown_html};
pub use resolver::{
    resolve_link, LinkResolutionProblem, LinkResolutionResult, ResolverDocument, ResolverIndex,
    ResolverLink,
};
pub use saved_queries::{
    delete_saved_report, list_saved_reports, load_saved_report, normalize_saved_report_name,
    report_definition_path, save_saved_report, SavedExport, SavedExportFormat,
    SavedReportDefinition, SavedReportError, SavedReportKind, SavedReportQuery, SavedReportSummary,
};
pub use scan::{
    detect_document_kind, prove_note_store_fresh, scan_vault, scan_vault_with_progress,
    scan_vault_with_progress_until, DocumentKind, NoteStoreFreshness, ScanError,
    ScanExtractionFailure, ScanMode, ScanPhase, ScanProgress, ScanSummary,
};
pub use search::{
    export_static_search_index, export_static_search_index_with_filter, search_vault,
    search_vault_scoped, search_vault_with_filter, SearchDocumentType, SearchError,
    SearchFuzzyExpansion, SearchHit, SearchHitExplain, SearchMode, SearchPlan, SearchQuery,
    SearchReport, SearchSort, StaticSearchIndexEntry, StaticSearchIndexReport, SEARCH_OPERATORS,
};
pub use selection::{
    execute_selection_plan, execute_site_selection, selection_report_as_query_report,
    validate_selection_plan, validate_site_selection_plan, GraphSelectionDirection,
    SelectionClause, SelectionError, SelectionExclusions, SelectionPlan, SelectionProvenance,
    SelectionReport, DEFAULT_SELECTION_MAX_NODES,
};
pub use suggestions::{
    accept_link_suggestion, accept_link_suggestion_with_guard, bulk_replace, bulk_replace_on_paths,
    link_mentions, link_target_text, reject_link_suggestion, reject_link_suggestion_with_guard,
    suggest_duplicates, suggest_links, suggest_mentions, DuplicateGroup,
    DuplicateSuggestionsReport, LinkSuggestion, LinkSuggestionSignals, LinkSuggestionStatus,
    LinkSuggestionsReport, MentionSuggestion, MentionSuggestionsReport, MergeCandidate,
    SuggestionError,
};
pub use tasknotes::{
    active_tasknote_time_entry, extract_tasknote, is_tasknote_document, parse_iso8601_duration_ms,
    parse_tasknote_natural_language, parse_tasknote_reminders, parse_tasknote_time_entries,
    tasknote_reminder_from_spec, tasknotes_default_date_value, tasknotes_default_recurrence_rule,
    tasknotes_default_reminder_values, tasknotes_priority_weight, tasknotes_reminder_notify_at,
    tasknotes_status_definition, tasknotes_status_state, tasknotes_total_time_minutes,
    IndexedTaskNote, ParsedTaskNoteInput, TaskNotesReminder, TaskNotesStatusState,
    TaskNotesTimeEntry,
};
pub use tasks::{
    evaluate_parsed_tasks_query, evaluate_parsed_tasks_query_with_filter, evaluate_tasks_query,
    evaluate_tasks_query_with_filter, load_tasks_blocks, parse_recurrence_text,
    parse_task_recurrence, parse_tasks_query, shape_tasks_query_result, task_recurrence_anchor,
    task_upcoming_occurrences, TaskRecurrence, TasksBlockRecord, TasksDateField, TasksDateRelation,
    TasksError, TasksFilter, TasksQuery, TasksQueryCommand, TasksQueryGroup, TasksQueryResult,
    TasksTextField,
};
#[cfg(feature = "vectors")]
pub use vector::{
    cluster_vectors, cluster_vectors_with_filter, drop_vector_model, embedding_endpoint,
    index_vectors, index_vectors_with_progress, inspect_vector_queue, list_vector_models,
    query_related_notes, query_related_notes_with_filter, query_vector_neighbors,
    query_vector_neighbors_with_filter, rebuild_vectors, rebuild_vectors_with_progress,
    repair_vectors, repair_vectors_with_progress, vector_duplicates,
    vector_duplicates_with_progress, ClusterAssignment, ClusterDocumentCount, ClusterError,
    ClusterQuery, ClusterReport, ClusterSummary, RelatedNoteHit, RelatedNotesQuery,
    RelatedNotesReport, StoredModelInfo, VectorDuplicatePair, VectorDuplicatesError,
    VectorDuplicatesQuery, VectorDuplicatesReport, VectorError, VectorIndexError, VectorIndexPhase,
    VectorIndexProgress, VectorIndexQuery, VectorIndexReport, VectorNeighborHit,
    VectorNeighborsQuery, VectorNeighborsReport, VectorQueueReport, VectorRebuildQuery,
    VectorRepairQuery, VectorRepairReport,
};
pub use verbosity::Verbosity;
pub use watch::{watch_vault, watch_vault_until, WatchError, WatchOptions, WatchReport};
#[cfg(feature = "web")]
pub use web::{
    fetch_page_title, fetch_web, fetch_web_content, html_page_title,
    html_to_markdown as convert_web_html_to_markdown, normalize_page_title, prepare_search_backend,
    search_web, FetchedWebContent, PageTitle, PageTitleError, PageTitleFetch, PageTitleOptions,
    PageTitleSource, PreparedWebSearchBackend, WebFetchReport, WebSearchReport, WebSearchResult,
};

const FIXED_NOW_ENV: &str = "VULCAN_FIXED_NOW";

#[must_use]
pub fn current_utc_timestamp_ms() -> i64 {
    current_time_override_ms().unwrap_or_else(|| {
        let duration = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        i64::try_from(duration.as_millis()).unwrap_or_default()
    })
}

#[must_use]
pub fn current_time_override_ms() -> Option<i64> {
    let value = std::env::var(FIXED_NOW_ENV).ok()?;
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    expression::functions::parse_date_like_string(trimmed).or_else(|| trimmed.parse::<i64>().ok())
}

pub const PARSER_VERSION: u32 = 24;
pub const EXTRACTION_VERSION: u32 = 1;
pub const SCHEMA_VERSION: u32 = 48;
