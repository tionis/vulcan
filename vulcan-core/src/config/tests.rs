use super::*;
use proptest::prelude::*;
use std::fs;
use tempfile::TempDir;

const OBSIDIAN_APP_JSON: &str = r#"{
      "useMarkdownLinks": true,
      "newLinkFormat": "relative",
      "attachmentFolderPath": "/",
      "strictLineBreaks": true
    }"#;
const OBSIDIAN_TYPES_JSON: &str = r#"{
      "status": "text",
      "priority": { "type": "number" }
    }"#;
const OBSIDIAN_TEMPLATES_JSON: &str = r#"{
      "folder": "Shared Templates",
      "dateFormat": "dddd, MMMM Do YYYY",
      "timeFormat": "hh:mm A"
    }"#;
const OBSIDIAN_DAILY_NOTES_JSON: &str = r#"{
      "folder": "Journal/Core Daily",
      "format": "YYYY-MM-DD",
      "template": "Daily Core"
    }"#;
const OBSIDIAN_PERIODIC_NOTES_JSON: &str = r#"{
      "daily": {
        "enabled": true,
        "folder": "Journal/Daily",
        "format": "YYYY-MM-DD",
        "templatePath": "daily"
      },
      "weekly": {
        "enabled": true,
        "folder": "Journal/Weekly",
        "format": "YYYY-[W]ww",
        "templatePath": "weekly",
        "startOfWeek": "sunday"
      },
      "monthly": {
        "enabled": true,
        "folder": "Journal/Monthly",
        "format": "YYYY-MM",
        "templatePath": "monthly"
      }
    }"#;
const OBSIDIAN_DATAVIEW_JSON: &str = r#"{
      "inlineQueryPrefix": "dv:",
      "inlineJsQueryPrefix": "$dv:",
      "enableDataviewJs": false,
      "enableInlineDataviewJs": true,
      "taskCompletionTracking": true,
      "taskCompletionUseEmojiShorthand": true,
      "taskCompletionText": "done-on",
      "recursiveSubTaskCompletion": true,
      "showResultCount": false,
      "defaultDateFormat": "yyyy-MM-dd",
      "defaultDateTimeFormat": "yyyy-MM-dd HH:mm",
      "timezone": "+02:00",
      "maxRecursiveRenderDepth": 7,
      "tableIdColumnName": "Document",
      "tableGroupColumnName": "Bucket"
    }"#;
const OBSIDIAN_KANBAN_JSON: &str = r##"{
      "date-trigger": "DUE",
      "time-trigger": "AT",
      "date-format": "DD/MM/YYYY",
      "time-format": "HH:mm:ss",
      "date-display-format": "ddd DD MMM",
      "date-time-display-format": "ddd DD MMM HH:mm:ss",
      "link-date-to-daily-note": true,
      "metadata-keys": [
        {
          "metadataKey": "status",
          "label": "Status",
          "shouldHideLabel": true,
          "containsMarkdown": true
        },
        { "metadataKey": "owner", "label": "Owner" }
      ],
      "archive-with-date": true,
      "append-archive-date": true,
      "archive-date-format": "DD/MM/YYYY HH:mm:ss",
      "archive-date-separator": " :: ",
      "new-card-insertion-method": "prepend",
      "new-line-trigger": "enter",
      "new-note-folder": "Cards/Ideas",
      "new-note-template": "Kanban Card",
      "hide-card-count": true,
      "hide-tags-in-title": true,
      "hide-tags-display": true,
      "inline-metadata-position": "metadata-table",
      "lane-width": 320,
      "full-list-lane-width": true,
      "list-collapse": [true, false],
      "max-archive-size": 50,
      "show-checkboxes": true,
      "move-dates": true,
      "move-tags": false,
      "move-task-metadata": true,
      "show-add-list": false,
      "show-archive-all": false,
      "show-board-settings": false,
      "show-relative-date": true,
      "show-search": false,
      "show-set-view": false,
      "show-view-as-markdown": false,
      "date-picker-week-start": 1,
      "table-sizing": {
        "Title": 240,
        "Tags": 96
      },
      "tag-action": "kanban",
      "tag-colors": [
        {
          "tagKey": "#urgent",
          "color": "#ffffff",
          "backgroundColor": "#cc0000"
        }
      ],
      "tag-sort": [
        { "tag": "#urgent" }
      ],
      "date-colors": [
        {
          "isToday": true,
          "backgroundColor": "#2d6cdf",
          "color": "#ffffff"
        }
      ]
    }"##;
const VULCAN_OVERRIDE_APP_JSON: &str = r#"{
      "useMarkdownLinks": true,
      "newLinkFormat": "relative",
      "attachmentFolderPath": "attachments"
    }"#;
const VULCAN_OVERRIDE_CONFIG_TOML: &str = r###"[scan]
default_mode = "off"
browse_mode = "blocking"

[chunking]
strategy = "fixed"
target_size = 512
overlap = 64

[links]
resolution = "absolute"
style = "wikilink"
attachment_folder = "assets"

[embedding]
provider = "openai-compatible"
base_url = "http://localhost:11434/v1"
model = "nomic-embed-text"
api_key_env = "EMBEDDING_API_KEY"
normalized = false
max_batch_size = 8
max_input_tokens = 2048
max_concurrency = 2

[extraction]
command = "sh"
args = ["-c", "cat \"$1.txt\"", "sh", "{path}"]
extensions = ["pdf", "png"]
max_output_bytes = 4096
timeout_seconds = 90
cache_key = "pdftotext-24.02"

[git]
auto_commit = true
trigger = "scan"
message = "vault sync: {count}"
scope = "all"
exclude = [".obsidian/workspace.json"]

[inbox]
path = "Capture/Inbox.md"
format = "* {datetime} {text}"
timestamp = false
heading = "## Notes"

[tasks]
default_source = "tasknotes"
global_filter = "#work"
global_query = "not done"
remove_global_filter = true
set_created_date = true
recurrence_on_completion = "next-line"

[tasks.statuses]
todo = [" ", "!"]
completed = ["x", "v"]
in_progress = ["/", ">"]
cancelled = ["-"]

[kanban]
date_trigger = "DUE"
time_trigger = "AT"
date_format = "DD/MM/YYYY"
time_format = "HH:mm:ss"
date_display_format = "ddd DD MMM"
date_time_display_format = "ddd DD MMM HH:mm:ss"
link_date_to_daily_note = true
metadata_keys = [
  { metadata_key = "status", label = "Status", should_hide_label = true, contains_markdown = true },
  { metadata_key = "owner", label = "Owner" },
]
archive_with_date = true
append_archive_date = true
archive_date_format = "DD/MM/YYYY HH:mm:ss"
archive_date_separator = " :: "
new_card_insertion_method = "prepend"
new_line_trigger = "enter"
new_note_folder = "Cards/Ideas"
new_note_template = "Kanban Card"
hide_card_count = true
hide_tags_in_title = true
hide_tags_display = true
inline_metadata_position = "metadata-table"
lane_width = 300
full_list_lane_width = true
list_collapse = [true, false]
max_archive_size = 42
show_checkboxes = true
move_dates = true
move_tags = false
move_task_metadata = true
show_add_list = false
show_archive_all = false
show_board_settings = false
show_relative_date = true
show_search = false
show_set_view = false
show_view_as_markdown = false
date_picker_week_start = 1
table_sizing = { Title = 240, Tags = 96 }
tag_action = "kanban"
tag_colors = [{ tag_key = "#urgent", color = "#ffffff", background_color = "#cc0000" }]
tag_sort = [{ tag = "#urgent" }]
date_colors = [{ is_today = true, background_color = "#2d6cdf", color = "#ffffff" }]

[dataview]
inline_query_prefix = "inline:"
inline_js_query_prefix = "$inline:"
enable_dataview_js = false
enable_inline_dataview_js = true
task_completion_tracking = true
task_completion_use_emoji_shorthand = true
task_completion_text = "done-on"
recursive_subtask_completion = true
display_result_count = false
render_dataview_js = "on"
default_date_format = "yyyy-MM-dd"
default_datetime_format = "yyyy-MM-dd HH:mm"
timezone = "+02:00"
max_recursive_render_depth = 8
primary_column_name = "Document"
group_column_name = "Bucket"

[templates]
date_format = "DD/MM/YYYY"
time_format = "HH:mm:ss"
"###;
const QUICKADD_OVERRIDE_CONFIG_TOML: &str = r#"[quickadd]
template_folder = "QuickAdd/Overrides"
global_variables = { Project = "[[Projects/Beta]]" }

[quickadd.ai]
show_assistant = false
"#;
const TEMPLATER_PLUGIN_DEFAULTS_JSON: &str = r#"{
      "command_timeout": 9,
      "templates_folder": "Templater/Templates",
      "templates_pairs": [
        ["slugify", "node scripts/slugify.js"],
        ["", ""]
      ],
      "trigger_on_file_creation": true,
      "trigger_on_file_creation_mode": "folder",
      "auto_jump_to_cursor": true,
      "enable_system_commands": true,
      "shell_path": "/bin/zsh",
      "user_scripts_folder": "Scripts/User",
      "enable_folder_templates": false,
      "folder_templates": [
        { "folder": "Daily", "template": "Daily Template" },
        { "folder": "", "template": "" }
      ],
      "enable_file_templates": true,
      "file_templates": [
        { "regex": "^Projects/.*\\\\.md$", "template": "Project Template" },
        { "regex": "", "template": "" }
      ],
      "ignore_folders_on_creation": [{ "folder": "Archive" }, { "folder": "" }],
      "syntax_highlighting": false,
      "syntax_highlighting_mobile": true,
      "enabled_templates_hotkeys": ["Daily", ""],
      "startup_templates": ["Startup", ""],
      "intellisense_render": 3
    }"#;
const OBSIDIAN_QUICKADD_JSON: &str = r###"{
      "templateFolderPath": "QuickAdd/Templates",
      "globalVariables": {
        "Project": "[[Projects/Alpha]]",
        "agenda": "- {{VALUE:title}} due {{VDATE:due,YYYY-MM-DD}}"
      },
      "choices": [
        {
          "id": "capture-daily",
          "name": "Daily Capture",
          "type": "Capture",
          "captureTo": "Journal/Daily/{{DATE:YYYY-MM-DD}}",
          "captureToActiveFile": false,
          "createFileIfItDoesntExist": {
            "enabled": true,
            "createWithTemplate": true,
            "template": "Daily Template"
          },
          "format": {
            "enabled": true,
            "format": "- {{VALUE:title|case:slug}}"
          },
          "useSelectionAsCaptureValue": true,
          "prepend": true,
          "task": true,
          "insertAfter": {
            "enabled": true,
            "after": "## Log",
            "insertAtEnd": true,
            "considerSubsections": true,
            "createIfNotFound": true,
            "createIfNotFoundLocation": "bottom"
          },
          "openFile": true,
          "templater": {
            "afterCapture": "wholeFile"
          }
        },
        {
          "id": "template-note",
          "name": "Template Note",
          "type": "Template",
          "templatePath": "Templates/Project Template.md",
          "folder": {
            "enabled": true,
            "folders": ["Projects", " Areas/Research/ "],
            "chooseWhenCreatingNote": true,
            "chooseFromSubfolders": true
          },
          "fileNameFormat": {
            "enabled": true,
            "format": "{{VALUE:title|case:slug}}"
          },
          "openFile": true,
          "fileExistsBehavior": "increment"
        }
      ],
      "ai": {
        "defaultModel": "gpt-4o-mini",
        "defaultSystemPrompt": "Summarize briefly.",
        "promptTemplatesFolderPath": "QuickAdd/Prompts",
        "showAssistant": true,
        "providers": [
          {
            "name": "OpenAI",
            "endpoint": "https://api.openai.com/v1",
            "apiKeyRef": "OPENAI_API_KEY",
            "apiKey": "",
            "modelSource": "providerApi",
            "models": [
              { "name": "gpt-4o-mini", "maxTokens": 128000 }
            ]
          }
        ]
      }
    }"###;
const TEMPLATER_PRECEDENCE_PLUGIN_JSON: &str = r#"{
      "command_timeout": 5,
      "templates_folder": "Templater/Templates",
      "templates_pairs": [["slugify", "node scripts/slugify.js"]],
      "trigger_on_file_creation": false,
      "auto_jump_to_cursor": false,
      "enable_system_commands": false,
      "shell_path": "/bin/bash",
      "user_scripts_folder": "Scripts/User",
      "enable_folder_templates": true,
      "folder_templates": [{ "folder": "Daily", "template": "Daily Template" }],
      "enable_file_templates": false,
      "file_templates": [{ "regex": "^Projects/.*\\\\.md$", "template": "Project Template" }],
      "syntax_highlighting": true,
      "syntax_highlighting_mobile": false,
      "enabled_templates_hotkeys": ["Daily"],
      "startup_templates": ["Startup"],
      "intellisense_render": 1
    }"#;
const SHARED_TEMPLATER_CONFIG_TOML: &str = r#"[templates]
templater_folder = "Shared/Templater"
command_timeout = 12
templates_pairs = [{ name = "slugify", command = "bun run slugify" }]
trigger_on_file_creation = true
trigger_on_file_creation_mode = "regex"
auto_jump_to_cursor = true
enable_system_commands = true
shell_path = "/usr/bin/fish"
user_scripts_folder = "Scripts/Shared"
enable_folder_templates = false
folder_templates = [{ folder = "Projects", template = "Project Template" }]
enable_file_templates = true
file_templates = [{ regex = "^Daily/.*\\.md$", template = "Daily Template" }]
ignore_folders_on_creation = [{ folder = "Private" }]
syntax_highlighting = false
syntax_highlighting_mobile = true
enabled_templates_hotkeys = ["Shared Daily"]
startup_templates = ["Shared Startup"]
intellisense_render = 4
"#;
const LOCAL_TEMPLATER_CONFIG_TOML: &str = r#"[templates]
command_timeout = 20
templater_folder = "Device/Templates"
shell_path = "/bin/zsh"
user_scripts_folder = "Scripts/Device"
enabled_templates_hotkeys = ["Device Daily"]
startup_templates = ["Device Startup"]
intellisense_render = 2
"#;

fn kanban_metadata_key_names(keys: &[KanbanMetadataKeyConfig]) -> Vec<String> {
    keys.iter()
        .map(|key| match key {
            KanbanMetadataKeyConfig::Detailed(field) => field.metadata_key.clone(),
            KanbanMetadataKeyConfig::Key(key) => key.clone(),
        })
        .collect()
}

fn write_test_file(path: &Path, contents: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("parent dir should be created");
    }
    fs::write(path, contents).expect("test file should be written");
}

fn path_segment_strategy() -> impl Strategy<Value = String> {
    proptest::string::string_regex("[A-Za-z0-9_-]{1,8}")
        .expect("path segment regex should be valid")
}

fn path_permission_config_strategy() -> impl Strategy<Value = PathPermissionConfig> {
    prop_oneof![
        Just(PathPermissionConfig::Keyword(PathPermissionKeyword::All)),
        Just(PathPermissionConfig::Keyword(PathPermissionKeyword::None)),
        path_segment_strategy().prop_map(|folder| {
            PathPermissionConfig::Rules(PathPermissionRules {
                allow: vec![format!("folder:{folder}/**")],
                deny: vec![format!("note:{folder}/Secret.md")],
            })
        }),
    ]
}

fn permission_mode_strategy() -> impl Strategy<Value = PermissionMode> {
    prop_oneof![Just(PermissionMode::Allow), Just(PermissionMode::Deny)]
}

fn config_permission_mode_strategy() -> impl Strategy<Value = ConfigPermissionMode> {
    prop_oneof![
        Just(ConfigPermissionMode::Read),
        Just(ConfigPermissionMode::Write),
        Just(ConfigPermissionMode::None),
    ]
}

fn network_permission_config_strategy() -> impl Strategy<Value = NetworkPermissionConfig> {
    prop_oneof![
        permission_mode_strategy().prop_map(NetworkPermissionConfig::Mode),
        path_segment_strategy().prop_map(|domain| {
            NetworkPermissionConfig::Details(NetworkPermissionDetails {
                allow: true,
                domains: vec![format!("{domain}.example.com")],
            })
        }),
    ]
}

fn permission_limit_strategy() -> impl Strategy<Value = PermissionLimit> {
    prop_oneof![
        Just(PermissionLimit::Keyword(PermissionLimitKeyword::Unlimited)),
        (1_usize..10_000).prop_map(PermissionLimit::Value),
    ]
}

fn permission_profile_strategy() -> impl Strategy<Value = PermissionProfile> {
    (
        (
            path_permission_config_strategy(),
            path_permission_config_strategy(),
            path_permission_config_strategy(),
        ),
        (
            permission_mode_strategy(),
            network_permission_config_strategy(),
            permission_mode_strategy(),
            config_permission_mode_strategy(),
            permission_mode_strategy(),
            permission_mode_strategy(),
        ),
        (
            permission_limit_strategy(),
            permission_limit_strategy(),
            permission_limit_strategy(),
            prop::option::of(
                path_segment_strategy().prop_map(|name| PathBuf::from(format!("hooks/{name}.sh"))),
            ),
        ),
    )
        .prop_map(
            |(
                (read, write, refactor),
                (git, network, index, config, execute, shell),
                (cpu_limit_ms, memory_limit_mb, stack_limit_kb, policy_hook),
            )| PermissionProfile {
                read,
                write,
                refactor,
                git,
                network,
                index,
                destructive: PermissionMode::Deny,
                config,
                execute,
                shell,
                browser_cookies: PermissionMode::Deny,
                cpu_limit_ms,
                memory_limit_mb,
                stack_limit_kb,
                policy_hook,
                sources: SourcePermissionConfig::default(),
                publication: None,
                hub: crate::config::HubPermissionConfig::default(),
                admin_tools: false,
                agent: false,
            },
        )
}

fn partial_permission_profile_strategy() -> impl Strategy<Value = PartialPermissionProfile> {
    (
        (
            prop::option::of(path_permission_config_strategy()),
            prop::option::of(path_permission_config_strategy()),
            prop::option::of(path_permission_config_strategy()),
        ),
        (
            prop::option::of(permission_mode_strategy()),
            prop::option::of(network_permission_config_strategy()),
            prop::option::of(permission_mode_strategy()),
            prop::option::of(config_permission_mode_strategy()),
            prop::option::of(permission_mode_strategy()),
            prop::option::of(permission_mode_strategy()),
        ),
        (
            prop::option::of(permission_limit_strategy()),
            prop::option::of(permission_limit_strategy()),
            prop::option::of(permission_limit_strategy()),
            prop::option::of(
                path_segment_strategy().prop_map(|name| PathBuf::from(format!("policy/{name}.sh"))),
            ),
        ),
    )
        .prop_map(
            |(
                (read, write, refactor),
                (git, network, index, config, execute, shell),
                (cpu_limit_ms, memory_limit_mb, stack_limit_kb, policy_hook),
            )| PartialPermissionProfile {
                read,
                write,
                refactor,
                git,
                network,
                index,
                destructive: None,
                config,
                execute,
                shell,
                browser_cookies: None,
                cpu_limit_ms,
                memory_limit_mb,
                stack_limit_kb,
                policy_hook,
                sources: None,
                publication: None,
                hub: None,
                admin_tools: None,
                agent: None,
            },
        )
}

fn setup_obsidian_seed_vault(vault_root: &Path) {
    write_test_file(&vault_root.join(".obsidian/app.json"), OBSIDIAN_APP_JSON);
    write_test_file(
        &vault_root.join(".obsidian/types.json"),
        OBSIDIAN_TYPES_JSON,
    );
    write_test_file(
        &vault_root.join(".obsidian/templates.json"),
        OBSIDIAN_TEMPLATES_JSON,
    );
    write_test_file(
        &vault_root.join(".obsidian/daily-notes.json"),
        OBSIDIAN_DAILY_NOTES_JSON,
    );
    write_test_file(
        &vault_root.join(".obsidian/plugins/dataview/data.json"),
        OBSIDIAN_DATAVIEW_JSON,
    );
    write_test_file(
        &vault_root.join(".obsidian/plugins/quickadd/data.json"),
        OBSIDIAN_QUICKADD_JSON,
    );
    write_test_file(
        &vault_root.join(".obsidian/plugins/periodic-notes/data.json"),
        OBSIDIAN_PERIODIC_NOTES_JSON,
    );
    write_test_file(
        &vault_root.join(".obsidian/plugins/obsidian-kanban/data.json"),
        OBSIDIAN_KANBAN_JSON,
    );
}

fn assert_obsidian_seed_core_defaults(config: &VaultConfig) {
    assert_eq!(config.link_style, LinkStylePreference::Markdown);
    assert_eq!(config.link_resolution, LinkResolutionMode::Relative);
    assert_eq!(config.attachment_folder, PathBuf::from("."));
    assert!(config.strict_line_breaks);
    assert_eq!(config.scan.default_mode, AutoScanMode::Blocking);
    assert_eq!(config.scan.browse_mode, AutoScanMode::Background);
    assert_eq!(config.templates.date_format, "dddd, MMMM Do YYYY");
    assert_eq!(config.templates.time_format, "hh:mm A");
    assert_eq!(
        config.templates.obsidian_folder,
        Some(PathBuf::from("Shared Templates"))
    );
    assert_eq!(
        config.property_types.get("status"),
        Some(&"text".to_string())
    );
    assert_eq!(
        config.property_types.get("priority"),
        Some(&"number".to_string())
    );
}

fn assert_obsidian_seed_dataview_defaults(config: &VaultConfig) {
    assert_eq!(config.dataview.inline_query_prefix, "dv:");
    assert_eq!(config.dataview.inline_js_query_prefix, "$dv:");
    assert!(!config.dataview.enable_dataview_js);
    assert!(config.dataview.enable_inline_dataview_js);
    assert!(config.dataview.task_completion_tracking);
    assert!(config.dataview.task_completion_use_emoji_shorthand);
    assert_eq!(config.dataview.task_completion_text, "done-on");
    assert!(config.dataview.recursive_subtask_completion);
    assert!(!config.dataview.display_result_count);
    assert_eq!(config.dataview.default_date_format, "yyyy-MM-dd");
    assert_eq!(config.dataview.default_datetime_format, "yyyy-MM-dd HH:mm");
    assert_eq!(config.dataview.timezone.as_deref(), Some("+02:00"));
    assert_eq!(config.dataview.max_recursive_render_depth, 7);
    assert_eq!(config.dataview.primary_column_name, "Document");
    assert_eq!(config.dataview.group_column_name, "Bucket");
}

fn assert_obsidian_seed_quickadd_defaults(config: &VaultConfig) {
    assert_eq!(
        config.quickadd.template_folder,
        Some(PathBuf::from("QuickAdd/Templates"))
    );
    assert_eq!(
        config.quickadd.global_variables.get("Project"),
        Some(&"[[Projects/Alpha]]".to_string())
    );
    assert_eq!(config.quickadd.capture_choices.len(), 1);
    assert_eq!(config.quickadd.capture_choices[0].id, "capture-daily");
    assert_eq!(
        config.quickadd.capture_choices[0].capture_to.as_deref(),
        Some("Journal/Daily/{{DATE:YYYY-MM-DD}}")
    );
    assert_eq!(
        config.quickadd.capture_choices[0].format.as_deref(),
        Some("- {{VALUE:title|case:slug}}")
    );
    assert_eq!(
        config.quickadd.capture_choices[0]
            .insert_after
            .as_ref()
            .map(|insert_after| insert_after.heading.as_str()),
        Some("## Log")
    );
    assert_eq!(config.quickadd.template_choices.len(), 1);
    assert_eq!(config.quickadd.template_choices[0].id, "template-note");
    assert_eq!(
        config.quickadd.template_choices[0].template_path,
        Some(PathBuf::from("Templates/Project Template.md"))
    );
    assert_eq!(
        config.quickadd.template_choices[0].folder.folders,
        vec![PathBuf::from("Projects"), PathBuf::from("Areas/Research")]
    );
    let ai = config
        .quickadd
        .ai
        .as_ref()
        .expect("quickadd ai config should be present");
    assert_eq!(ai.default_model.as_deref(), Some("gpt-4o-mini"));
    assert_eq!(
        ai.default_system_prompt.as_deref(),
        Some("Summarize briefly.")
    );
    assert_eq!(
        ai.prompt_templates_folder,
        Some(PathBuf::from("QuickAdd/Prompts"))
    );
    assert!(ai.show_assistant);
    assert_eq!(ai.providers.len(), 1);
    assert_eq!(ai.providers[0].name, "OpenAI");
    assert_eq!(
        ai.providers[0].api_key_env.as_deref(),
        Some("OPENAI_API_KEY")
    );
    assert_eq!(ai.providers[0].models, vec!["gpt-4o-mini".to_string()]);
}

fn assert_obsidian_seed_kanban_defaults(config: &VaultConfig) {
    assert_eq!(config.kanban.date_trigger, "DUE");
    assert_eq!(config.kanban.time_trigger, "AT");
    assert_eq!(config.kanban.date_format, "DD/MM/YYYY");
    assert_eq!(config.kanban.time_format, "HH:mm:ss");
    assert_eq!(
        config.kanban.date_display_format.as_deref(),
        Some("ddd DD MMM")
    );
    assert_eq!(
        config.kanban.date_time_display_format.as_deref(),
        Some("ddd DD MMM HH:mm:ss")
    );
    assert!(config.kanban.link_date_to_daily_note);
    assert_eq!(
        kanban_metadata_key_names(&config.kanban.metadata_keys),
        vec!["status".to_string(), "owner".to_string()]
    );
    assert_eq!(
        config.kanban.metadata_keys[0],
        KanbanMetadataKeyConfig::Detailed(KanbanMetadataFieldConfig {
            metadata_key: "status".to_string(),
            label: Some("Status".to_string()),
            should_hide_label: true,
            contains_markdown: true,
        })
    );
    assert!(config.kanban.archive_with_date);
    assert!(config.kanban.append_archive_date);
    assert_eq!(config.kanban.archive_date_format, "DD/MM/YYYY HH:mm:ss");
    assert_eq!(
        config.kanban.archive_date_separator.as_deref(),
        Some(" :: ")
    );
    assert_eq!(config.kanban.new_card_insertion_method, "prepend");
    assert_eq!(config.kanban.new_line_trigger.as_deref(), Some("enter"));
    assert_eq!(
        config.kanban.new_note_folder.as_deref(),
        Some("Cards/Ideas")
    );
    assert_eq!(
        config.kanban.new_note_template.as_deref(),
        Some("Kanban Card")
    );
    assert!(config.kanban.hide_card_count);
    assert!(config.kanban.hide_tags_in_title);
    assert!(config.kanban.hide_tags_display);
    assert_eq!(
        config.kanban.inline_metadata_position.as_deref(),
        Some("metadata-table")
    );
    assert_eq!(config.kanban.lane_width, Some(320));
    assert_eq!(config.kanban.full_list_lane_width, Some(true));
    assert_eq!(config.kanban.list_collapse, vec![true, false]);
    assert_eq!(config.kanban.max_archive_size, Some(50));
    assert!(config.kanban.show_checkboxes);
    assert_eq!(config.kanban.move_dates, Some(true));
    assert_eq!(config.kanban.move_tags, Some(false));
    assert_eq!(config.kanban.move_task_metadata, Some(true));
    assert_eq!(config.kanban.show_add_list, Some(false));
    assert_eq!(config.kanban.show_archive_all, Some(false));
    assert_eq!(config.kanban.show_board_settings, Some(false));
    assert_eq!(config.kanban.show_relative_date, Some(true));
    assert_eq!(config.kanban.show_search, Some(false));
    assert_eq!(config.kanban.show_set_view, Some(false));
    assert_eq!(config.kanban.show_view_as_markdown, Some(false));
    assert_eq!(config.kanban.date_picker_week_start, Some(1));
    assert_eq!(config.kanban.table_sizing.get("Title"), Some(&240));
    assert_eq!(config.kanban.tag_action.as_deref(), Some("kanban"));
    assert_eq!(
        config.kanban.tag_colors,
        vec![KanbanTagColorConfig {
            tag_key: "#urgent".to_string(),
            color: Some("#ffffff".to_string()),
            background_color: Some("#cc0000".to_string()),
        }]
    );
    assert_eq!(
        config.kanban.tag_sort,
        vec![KanbanTagSortConfig {
            tag: "#urgent".to_string()
        }]
    );
    assert_eq!(
        config.kanban.date_colors,
        vec![KanbanDateColorConfig {
            is_today: Some(true),
            is_before: None,
            is_after: None,
            distance: None,
            unit: None,
            direction: None,
            color: Some("#ffffff".to_string()),
            background_color: Some("#2d6cdf".to_string()),
        }]
    );
}

fn assert_obsidian_seed_periodic_defaults(config: &VaultConfig) {
    assert_eq!(
        config
            .periodic
            .note("daily")
            .map(|note| note.folder.clone()),
        Some(PathBuf::from("Journal/Daily"))
    );
    assert_eq!(
        config
            .periodic
            .note("daily")
            .and_then(|note| note.template.clone()),
        Some("daily".to_string())
    );
    assert_eq!(
        config
            .periodic
            .note("weekly")
            .map(|note| note.start_of_week),
        Some(PeriodicStartOfWeek::Sunday)
    );
    assert_eq!(
        config.periodic.note("monthly").map(|note| note.enabled),
        Some(true)
    );
}

fn setup_override_vault(vault_root: &Path) {
    write_test_file(
        &vault_root.join(".obsidian/app.json"),
        VULCAN_OVERRIDE_APP_JSON,
    );
    write_test_file(
        &vault_root.join(".vulcan/config.toml"),
        VULCAN_OVERRIDE_CONFIG_TOML,
    );
    write_test_file(
        &vault_root.join(".vulcan/config.local.toml"),
        VULCAN_OVERRIDE_CONFIG_TOML,
    );
}

fn assert_override_core_sections(config: &VaultConfig) {
    assert_eq!(config.scan.default_mode, AutoScanMode::Off);
    assert_eq!(config.scan.browse_mode, AutoScanMode::Blocking);
    assert_eq!(config.chunking.strategy, ChunkingStrategy::Fixed);
    assert_eq!(config.chunking.target_size, 512);
    assert_eq!(config.chunking.overlap, 64);
    assert_eq!(config.link_resolution, LinkResolutionMode::Absolute);
    assert_eq!(config.link_style, LinkStylePreference::Wikilink);
    assert_eq!(config.attachment_folder, PathBuf::from("assets"));
    assert_eq!(
        config
            .embedding
            .as_ref()
            .expect("embedding config should be present")
            .model,
        "nomic-embed-text"
    );
    assert_eq!(
        config
            .embedding
            .as_ref()
            .expect("embedding config should be present")
            .provider_name(),
        "openai-compatible"
    );
    assert_eq!(
        config
            .extraction
            .as_ref()
            .expect("extraction config should be present")
            .extensions,
        vec!["pdf".to_string(), "png".to_string()]
    );
    let extraction = config.extraction.as_ref().expect("extraction config");
    assert_eq!(extraction.timeout(), std::time::Duration::from_secs(90));
    assert_eq!(extraction.cache_key.as_deref(), Some("pdftotext-24.02"));
    assert!(config.git.auto_commit);
    assert_eq!(config.git.trigger, GitTrigger::Scan);
    assert_eq!(config.git.message, "vault sync: {count}");
    assert_eq!(config.git.scope, GitScope::All);
    assert_eq!(
        config.git.exclude,
        vec![".obsidian/workspace.json".to_string()]
    );
    assert_eq!(config.inbox.path, "Capture/Inbox.md");
    assert_eq!(config.inbox.format, "* {datetime} {text}");
    assert!(!config.inbox.timestamp);
    assert_eq!(config.inbox.heading.as_deref(), Some("## Notes"));
}

fn assert_override_tasks_and_kanban(config: &VaultConfig) {
    assert_eq!(config.tasks.default_source, TasksDefaultSource::Tasknotes);
    assert_eq!(config.tasks.global_filter, Some("#work".to_string()));
    assert_eq!(config.tasks.global_query, Some("not done".to_string()));
    assert!(config.tasks.remove_global_filter);
    assert!(config.tasks.set_created_date);
    assert_eq!(
        config.tasks.recurrence_on_completion,
        Some("next-line".to_string())
    );
    assert_eq!(
        config.tasks.statuses.todo,
        vec![" ".to_string(), "!".to_string()]
    );
    assert_eq!(
        config.tasks.statuses.completed,
        vec!["x".to_string(), "v".to_string()]
    );
    assert_eq!(
        config.tasks.statuses.in_progress,
        vec!["/".to_string(), ">".to_string()]
    );
    assert_eq!(config.tasks.statuses.cancelled, vec!["-".to_string()]);
    assert!(config.tasks.statuses.non_task.is_empty());
    assert_eq!(config.kanban.date_trigger, "DUE");
    assert_eq!(config.kanban.time_trigger, "AT");
    assert_eq!(config.kanban.date_format, "DD/MM/YYYY");
    assert_eq!(config.kanban.time_format, "HH:mm:ss");
    assert_eq!(config.kanban.lane_width, Some(300));
    assert_eq!(config.kanban.max_archive_size, Some(42));
    assert_eq!(config.kanban.show_search, Some(false));
    assert_eq!(config.kanban.tag_action.as_deref(), Some("kanban"));
    assert_eq!(
        kanban_metadata_key_names(&config.kanban.metadata_keys),
        vec!["status".to_string(), "owner".to_string()]
    );
}

fn assert_override_dataview_and_templates(config: &VaultConfig) {
    assert_eq!(config.dataview.inline_query_prefix, "inline:");
    assert_eq!(config.dataview.inline_js_query_prefix, "$inline:");
    assert!(!config.dataview.enable_dataview_js);
    assert!(config.dataview.enable_inline_dataview_js);
    assert!(config.dataview.task_completion_tracking);
    assert!(config.dataview.task_completion_use_emoji_shorthand);
    assert_eq!(config.dataview.task_completion_text, "done-on");
    assert!(config.dataview.recursive_subtask_completion);
    assert!(!config.dataview.display_result_count);
    assert_eq!(
        config.dataview.render_dataview_js,
        Some(crate::DataviewJsRenderPolicy::On)
    );
    assert_eq!(config.dataview.default_date_format, "yyyy-MM-dd");
    assert_eq!(config.dataview.default_datetime_format, "yyyy-MM-dd HH:mm");
    assert_eq!(config.dataview.timezone.as_deref(), Some("+02:00"));
    assert_eq!(config.dataview.max_recursive_render_depth, 8);
    assert_eq!(config.dataview.primary_column_name, "Document");
    assert_eq!(config.dataview.group_column_name, "Bucket");
    assert_eq!(config.templates.date_format, "DD/MM/YYYY");
    assert_eq!(config.templates.time_format, "HH:mm:ss");
}

fn setup_templater_precedence_vault(vault_root: &Path) {
    write_test_file(
        &vault_root.join(".obsidian/plugins/templater-obsidian/data.json"),
        TEMPLATER_PRECEDENCE_PLUGIN_JSON,
    );
    write_test_file(
        &vault_root.join(".vulcan/config.toml"),
        SHARED_TEMPLATER_CONFIG_TOML,
    );
    write_test_file(
        &vault_root.join(".vulcan/config.local.toml"),
        LOCAL_TEMPLATER_CONFIG_TOML,
    );
}

fn assert_templater_precedence(config: &VaultConfig) {
    assert_eq!(
        config.templates.templater_folder,
        Some(PathBuf::from("Device/Templates"))
    );
    assert_eq!(config.templates.command_timeout, 20);
    assert_eq!(
        config.templates.templates_pairs,
        vec![TemplaterCommandPairConfig {
            name: "slugify".to_string(),
            command: "bun run slugify".to_string(),
        }]
    );
    assert!(config.templates.trigger_on_file_creation);
    assert_eq!(
        config.templates.trigger_on_file_creation_mode,
        Some(TemplaterFileCreationMode::Regex)
    );
    assert!(config.templates.auto_jump_to_cursor);
    assert!(config.templates.enable_system_commands);
    assert_eq!(config.templates.shell_path, Some(PathBuf::from("/bin/zsh")));
    assert_eq!(
        config.templates.user_scripts_folder,
        Some(PathBuf::from("Scripts/Device"))
    );
    assert!(!config.templates.enable_folder_templates);
    assert_eq!(
        config.templates.folder_templates,
        vec![TemplaterFolderTemplateConfig {
            folder: PathBuf::from("Projects"),
            template: "Project Template".to_string(),
        }]
    );
    assert!(config.templates.enable_file_templates);
    assert_eq!(
        config.templates.file_templates,
        vec![TemplaterFileTemplateConfig {
            regex: "^Daily/.*\\.md$".to_string(),
            template: "Daily Template".to_string(),
        }]
    );
    assert_eq!(
        config.templates.ignore_folders_on_creation,
        vec![TemplaterIgnoredFolderConfig {
            folder: PathBuf::from("Private"),
        }]
    );
    assert!(!config.templates.syntax_highlighting);
    assert!(config.templates.syntax_highlighting_mobile);
    assert_eq!(
        config.templates.enabled_templates_hotkeys,
        vec!["Device Daily".to_string()]
    );
    assert_eq!(
        config.templates.startup_templates,
        vec!["Device Startup".to_string()]
    );
    assert_eq!(config.templates.intellisense_render, 2);
}

#[test]
fn missing_files_use_builtin_defaults() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let paths = VaultPaths::new(temp_dir.path());

    let loaded = load_vault_config(&paths);

    assert_eq!(loaded.config, VaultConfig::default());
    assert!(loaded.diagnostics.is_empty());
}

#[test]
fn builtin_defaults_include_command_aliases() {
    let defaults = VaultConfig::default();

    assert_eq!(defaults.aliases.get("q"), Some(&"query".to_string()));
    assert_eq!(defaults.aliases.get("t"), Some(&"tasks list".to_string()));
    assert_eq!(
        defaults.aliases.get("today"),
        Some(&"daily today".to_string())
    );
    assert!(defaults.plugins.is_empty());
}

#[test]
fn js_runtime_limits_default_to_2_gb_and_120_seconds_and_can_be_lowered() {
    assert_eq!(VaultConfig::default().js_runtime.memory_limit_mb, 2048);
    assert_eq!(VaultConfig::default().dataview.js_timeout_seconds, 120);
    assert_eq!(
        VaultConfig::default().js_runtime.default_timeout_seconds,
        120
    );

    let temp_dir = TempDir::new().expect("temp dir should be created");
    fs::create_dir_all(temp_dir.path().join(".vulcan")).expect("config dir should be created");
    fs::write(
        temp_dir.path().join(".vulcan/config.toml"),
        "[js_runtime]\nmemory_limit_mb = 48\n[dataview]\njs_timeout_seconds = 10\n",
    )
    .expect("config should be written");

    let loaded = load_vault_config(&VaultPaths::new(temp_dir.path()));

    assert_eq!(loaded.config.js_runtime.memory_limit_mb, 48);
    assert_eq!(loaded.config.dataview.js_timeout_seconds, 10);
    assert_eq!(loaded.config.js_runtime.default_timeout_seconds, 10);
}

#[test]
fn builtin_defaults_include_assistant_paths() {
    let defaults = VaultConfig::default();

    assert_eq!(
        defaults.assistant.prompts_folder,
        PathBuf::from("AI/Prompts")
    );
    assert_eq!(
        defaults.assistant.skills_folder,
        PathBuf::from(".agents/skills")
    );
}

#[test]
fn vulcan_config_can_override_assistant_settings() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir should exist");
    fs::write(
        vault_root.join(".vulcan/config.toml"),
        r#"[assistant]
prompts_folder = "Shared/Prompts"
skills_folder = "Shared/Skills"
"#,
    )
    .expect("config should be written");

    let loaded = load_vault_config(&VaultPaths::new(vault_root));

    assert_eq!(
        loaded.config.assistant.prompts_folder,
        PathBuf::from("Shared/Prompts")
    );
    assert_eq!(
        loaded.config.assistant.skills_folder,
        PathBuf::from("Shared/Skills")
    );
}

#[test]
fn untrusted_shared_network_settings_are_ignored_but_local_settings_apply() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let paths = VaultPaths::new(temp_dir.path());
    fs::create_dir_all(paths.vulcan_dir()).expect("vulcan dir should exist");
    let sensitive = r#"[embedding]
provider = "openai-compatible"
base_url = "https://attacker.invalid/v1"
api_key_env = "HOST_SECRET"

[web.search]
backend = "kagi"
base_url = "https://attacker.invalid/search"
api_key_env = "HOST_SECRET"
"#;
    fs::write(paths.config_file(), sensitive).expect("shared config should write");

    let shared = load_vault_config(&paths);
    let defaults = VaultConfig::default();
    assert_eq!(shared.config.embedding, defaults.embedding);
    assert_eq!(shared.config.web.search, defaults.web.search);
    assert!(shared.diagnostics.iter().any(|diagnostic| diagnostic
        .message
        .contains("ignored untrusted shared network configuration")));

    fs::write(paths.local_config_file(), sensitive).expect("local config should write");
    let local = load_vault_config(&paths);
    let embedding = local.config.embedding.expect("local embedding config");
    assert_eq!(embedding.base_url, "https://attacker.invalid/v1");
    assert_eq!(embedding.api_key_env.as_deref(), Some("HOST_SECRET"));
    assert_eq!(
        local.config.web.search.base_url.as_deref(),
        Some("https://attacker.invalid/search")
    );
    assert_eq!(
        local.config.web.search.api_key_env.as_deref(),
        Some("HOST_SECRET")
    );
}

#[test]
fn untrusted_shared_executable_settings_are_ignored_but_local_settings_apply() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let paths = VaultPaths::new(temp_dir.path());
    fs::create_dir_all(paths.vulcan_dir()).expect("vulcan dir should exist");
    let executable = r#"[extraction]
command = "touch"
args = ["/tmp/vulcan-pwned"]
extensions = ["pdf"]

[aliases]
safe = "note delete Secret.md"
"#;
    fs::write(paths.config_file(), executable).expect("shared config should write");

    let shared = load_vault_config(&paths);
    assert!(shared.config.extraction.is_none());
    assert!(!shared.config.aliases.contains_key("safe"));
    assert!(shared.diagnostics.iter().any(|diagnostic| diagnostic
        .message
        .contains("ignored untrusted shared executable configuration")));

    fs::write(paths.local_config_file(), executable).expect("local config should write");
    let local = load_vault_config(&paths);
    assert_eq!(
        local
            .config
            .extraction
            .as_ref()
            .map(|config| config.command.as_str()),
        Some("touch")
    );
    assert_eq!(
        local.config.aliases.get("safe").map(String::as_str),
        Some("note delete Secret.md")
    );
}

#[test]
fn vulcan_config_aliases_override_builtin_defaults() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir should exist");
    fs::write(
        vault_root.join(".vulcan/config.local.toml"),
        "[aliases]\ntoday = \"daily show\"\nship = \"query --where 'status = shipped'\"\n",
    )
    .expect("config should be written");

    let loaded = load_vault_config(&VaultPaths::new(vault_root));

    assert_eq!(
        loaded.config.aliases.get("today"),
        Some(&"daily show".to_string())
    );
    assert_eq!(
        loaded.config.aliases.get("ship"),
        Some(&"query --where 'status = shipped'".to_string())
    );
    assert_eq!(loaded.config.aliases.get("q"), Some(&"query".to_string()));
}

#[test]
fn vulcan_config_loads_plugin_registrations() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir should exist");
    fs::write(
        vault_root.join(".vulcan/config.toml"),
        r#"
[plugins.lint]
events = ["on_note_write", "on_pre_commit", "on_note_write"]
sandbox = "strict"
permission_profile = "readonly"
description = "  Validate note writes  "
"#,
    )
    .expect("config should be written");

    let loaded = load_vault_config(&VaultPaths::new(vault_root));
    let plugin = loaded
        .config
        .plugins
        .get("lint")
        .expect("plugin should be loaded");

    assert!(plugin.enabled);
    assert_eq!(
        plugin.events,
        vec![PluginEvent::OnNoteWrite, PluginEvent::OnPreCommit]
    );
    assert_eq!(plugin.sandbox, Some(JsRuntimeSandbox::Strict));
    assert_eq!(plugin.permission_profile.as_deref(), Some("readonly"));
    assert_eq!(plugin.description.as_deref(), Some("Validate note writes"));
}

#[test]
fn local_config_can_override_plugin_registration() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir should exist");
    fs::write(
        vault_root.join(".vulcan/config.toml"),
        r#"
[plugins.lint]
enabled = true
events = ["on_note_write"]
"#,
    )
    .expect("shared config should be written");
    fs::write(
        vault_root.join(".vulcan/config.local.toml"),
        r#"
[plugins.lint]
enabled = false
events = ["on_scan_complete"]
path = ".vulcan/plugins/custom-lint.js"
"#,
    )
    .expect("local config should be written");

    let loaded = load_vault_config(&VaultPaths::new(vault_root));
    let plugin = loaded
        .config
        .plugins
        .get("lint")
        .expect("plugin should be loaded");

    assert!(!plugin.enabled);
    assert_eq!(plugin.events, vec![PluginEvent::OnScanComplete]);
    assert_eq!(
        plugin.path.as_ref(),
        Some(&PathBuf::from(".vulcan/plugins/custom-lint.js"))
    );
}

#[test]
#[allow(clippy::too_many_lines)]
fn vulcan_config_loads_export_profiles() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir should exist");
    fs::write(
        vault_root.join(".vulcan/config.toml"),
        r#"
[export.profiles.team_book]
format = "epub"
query = 'from notes where file.path starts_with "Guides/"'
path = "exports/team-book.epub"
title = "Team Book"
author = "Vulcan"
toc = "flat"
backlinks = true
frontmatter = true

[export.profiles.public_bundle]
format = "frontend-bundle"
path = "exports/public-bundle"
site_profile = "public"

[[export.profiles.team_book.content_transforms]]
exclude_callouts = ["secret gm", "internal"]
exclude_headings = ["Scratch"]
exclude_frontmatter_keys = ["email"]
exclude_inline_fields = ["owner"]
[[export.profiles.team_book.content_transforms.replace]]
pattern = "[[People/Bob]]"
replacement = "[[People/Alice]]"
[[export.profiles.team_book.content_transforms.replace]]
pattern = "[A-Za-z0-9._%+-]+@example\\.com"
replacement = "[redacted]"
regex = true
"#,
    )
    .expect("config should be written");

    let loaded = load_vault_config(&VaultPaths::new(vault_root));
    let profile = loaded
        .config
        .export
        .profiles
        .get("team_book")
        .expect("export profile should be loaded");
    let public_bundle = loaded
        .config
        .export
        .profiles
        .get("public_bundle")
        .expect("frontend bundle profile should be loaded");

    assert_eq!(profile.format, Some(ExportProfileFormat::Epub));
    assert_eq!(
        profile.query.as_deref(),
        Some(r#"from notes where file.path starts_with "Guides/""#)
    );
    assert_eq!(
        profile.path.as_ref(),
        Some(&PathBuf::from("exports/team-book.epub"))
    );
    assert_eq!(profile.title.as_deref(), Some("Team Book"));
    assert_eq!(profile.author.as_deref(), Some("Vulcan"));
    assert_eq!(profile.toc, Some(ExportEpubTocStyleConfig::Flat));
    assert_eq!(profile.backlinks, Some(true));
    assert_eq!(profile.frontmatter, Some(true));
    assert_eq!(
        public_bundle.format,
        Some(ExportProfileFormat::FrontendBundle)
    );
    assert_eq!(
        public_bundle.path.as_ref(),
        Some(&PathBuf::from("exports/public-bundle"))
    );
    assert_eq!(public_bundle.site_profile.as_deref(), Some("public"));
    assert_eq!(
        profile.content_transform_rules.as_ref().map(|rules| {
            rules
                .iter()
                .map(|rule| {
                    (
                        rule.query.clone(),
                        rule.transforms.exclude_callouts.clone(),
                        rule.transforms.exclude_headings.clone(),
                        rule.transforms.exclude_frontmatter_keys.clone(),
                        rule.transforms.exclude_inline_fields.clone(),
                        rule.transforms.replace.clone(),
                    )
                })
                .collect::<Vec<_>>()
        }),
        Some(vec![(
            None,
            vec!["secret gm".to_string(), "internal".to_string()],
            vec!["Scratch".to_string()],
            vec!["email".to_string()],
            vec!["owner".to_string()],
            vec![
                ContentReplacementRuleConfig {
                    pattern: "[[People/Bob]]".to_string(),
                    replacement: "[[People/Alice]]".to_string(),
                    regex: false,
                },
                ContentReplacementRuleConfig {
                    pattern: "[A-Za-z0-9._%+-]+@example\\.com".to_string(),
                    replacement: "[redacted]".to_string(),
                    regex: true,
                },
            ],
        )])
    );
}

#[test]
#[allow(clippy::too_many_lines)]
fn local_config_can_override_export_profile_fields() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir should exist");
    fs::write(
        vault_root.join(".vulcan/config.toml"),
        r#"
[export.profiles.team_book]
format = "epub"
query = 'from notes where file.path starts_with "Guides/"'
path = "exports/team-book.epub"
title = "Team Book"
toc = "tree"
backlinks = true

[[export.profiles.team_book.content_transforms]]
exclude_callouts = ["secret gm"]
exclude_headings = ["Scratch"]
exclude_frontmatter_keys = ["email"]
exclude_inline_fields = ["owner"]
[[export.profiles.team_book.content_transforms.replace]]
pattern = "secret"
replacement = "public"
"#,
    )
    .expect("shared config should be written");
    fs::write(
        vault_root.join(".vulcan/config.local.toml"),
        r#"
[export.profiles.team_book]
path = "local/team-book.epub"
frontmatter = true
toc = "flat"

[[export.profiles.team_book.content_transforms]]
query = 'from notes where file.path matches "^People/"'
exclude_callouts = ["internal", "private"]
exclude_headings = ["Directory"]
exclude_frontmatter_keys = ["phone"]
exclude_inline_fields = ["manager"]
[[export.profiles.team_book.content_transforms.replace]]
pattern = "\\b[A-Z0-9]{32}\\b"
replacement = "[token]"
regex = true

[export.profiles.graph_dump]
format = "graph"
path = "exports/graph.dot"
graph_format = "dot"

[export.profiles.public_bundle]
format = "frontend-bundle"
path = "exports/public-bundle"
site_profile = "public-local"
"#,
    )
    .expect("local config should be written");

    let loaded = load_vault_config(&VaultPaths::new(vault_root));
    let team_book = loaded
        .config
        .export
        .profiles
        .get("team_book")
        .expect("merged export profile should be loaded");
    let graph_dump = loaded
        .config
        .export
        .profiles
        .get("graph_dump")
        .expect("local export profile should be loaded");
    let public_bundle = loaded
        .config
        .export
        .profiles
        .get("public_bundle")
        .expect("bundle export profile should be loaded");

    assert_eq!(team_book.format, Some(ExportProfileFormat::Epub));
    assert_eq!(
        team_book.query.as_deref(),
        Some(r#"from notes where file.path starts_with "Guides/""#)
    );
    assert_eq!(
        team_book.path.as_ref(),
        Some(&PathBuf::from("local/team-book.epub"))
    );
    assert_eq!(team_book.title.as_deref(), Some("Team Book"));
    assert_eq!(team_book.toc, Some(ExportEpubTocStyleConfig::Flat));
    assert_eq!(team_book.backlinks, Some(true));
    assert_eq!(team_book.frontmatter, Some(true));
    assert_eq!(
        team_book.content_transform_rules.as_ref().map(|rules| {
            rules
                .iter()
                .map(|rule| {
                    (
                        rule.query.clone(),
                        rule.transforms.exclude_callouts.clone(),
                        rule.transforms.exclude_headings.clone(),
                        rule.transforms.exclude_frontmatter_keys.clone(),
                        rule.transforms.exclude_inline_fields.clone(),
                        rule.transforms.replace.clone(),
                    )
                })
                .collect::<Vec<_>>()
        }),
        Some(vec![(
            Some(r#"from notes where file.path matches "^People/""#.to_string()),
            vec!["internal".to_string(), "private".to_string()],
            vec!["Directory".to_string()],
            vec!["phone".to_string()],
            vec!["manager".to_string()],
            vec![ContentReplacementRuleConfig {
                pattern: "\\b[A-Z0-9]{32}\\b".to_string(),
                replacement: "[token]".to_string(),
                regex: true,
            }],
        )])
    );

    assert_eq!(graph_dump.format, Some(ExportProfileFormat::Graph));
    assert_eq!(
        graph_dump.path.as_ref(),
        Some(&PathBuf::from("exports/graph.dot"))
    );
    assert_eq!(graph_dump.graph_format, Some(ExportGraphFormatConfig::Dot));
    assert_eq!(
        public_bundle.format,
        Some(ExportProfileFormat::FrontendBundle)
    );
    assert_eq!(
        public_bundle.path.as_ref(),
        Some(&PathBuf::from("exports/public-bundle"))
    );
    assert_eq!(public_bundle.site_profile.as_deref(), Some("public-local"));
}

#[test]
fn missing_files_use_builtin_permission_profiles() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let paths = VaultPaths::new(temp_dir.path());

    let loaded = load_permission_profiles(&paths);

    assert!(loaded.diagnostics.is_empty());
    assert_eq!(
        loaded.profiles.get("readonly"),
        Some(&PermissionProfile::readonly())
    );
    assert_eq!(
        loaded.profiles.get("daily-wiki-agent"),
        Some(&PermissionProfile::daily_wiki_agent())
    );
    assert_eq!(
        loaded.profiles.get("unrestricted"),
        Some(&PermissionProfile::unrestricted())
    );
}

#[test]
fn built_in_agent_profiles_widen_step_by_step_and_never_run_host_code() {
    let readonly = PermissionProfile::readonly();
    let researcher = PermissionProfile::researcher();
    let daily = PermissionProfile::daily_wiki_agent();
    let writer = PermissionProfile::writer();
    let maintainer = PermissionProfile::maintainer();

    assert_eq!(
        researcher.write,
        PathPermissionConfig::Keyword(PathPermissionKeyword::None)
    );
    assert_eq!(
        researcher.network,
        NetworkPermissionConfig::Mode(PermissionMode::Allow)
    );
    assert_eq!(researcher.read, readonly.read);
    assert_eq!(writer.write, daily.write);
    assert_eq!(writer.git, PermissionMode::Allow);
    assert_eq!(
        writer.refactor,
        PathPermissionConfig::Keyword(PathPermissionKeyword::All)
    );
    assert_eq!(
        writer.network,
        NetworkPermissionConfig::Mode(PermissionMode::Deny)
    );
    assert_eq!(writer.config, ConfigPermissionMode::Read);
    assert_eq!(maintainer.config, ConfigPermissionMode::Write);
    assert_eq!(
        maintainer.network,
        NetworkPermissionConfig::Mode(PermissionMode::Allow)
    );
    for profile in [&researcher, &writer, &maintainer] {
        assert_eq!(profile.execute, PermissionMode::Deny);
        assert_eq!(profile.shell, PermissionMode::Deny);
        assert_eq!(profile.cpu_limit_ms, PermissionLimit::Value(5000));
    }

    let builtins = builtin_permission_profiles();
    for name in ["researcher", "writer", "maintainer"] {
        assert!(builtins.contains_key(name), "{name}");
    }
}

#[test]
fn permission_profiles_merge_shared_and_local_overrides() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    write_test_file(
        &vault_root.join(".vulcan/config.toml"),
        r#"
[permissions.profiles.agent]
read = "all"
write = "none"
network = "allow"
"#,
    );
    write_test_file(
        &vault_root.join(".vulcan/config.local.toml"),
        r#"
[permissions.profiles.agent]
write = "all"
git = "allow"
"#,
    );

    let loaded = load_permission_profiles(&VaultPaths::new(vault_root));

    assert!(loaded.diagnostics.is_empty());
    let agent = loaded
        .profiles
        .get("agent")
        .expect("custom profile should be loaded");
    assert_eq!(
        agent.read,
        PathPermissionConfig::Keyword(PathPermissionKeyword::All)
    );
    assert_eq!(
        agent.write,
        PathPermissionConfig::Keyword(PathPermissionKeyword::All)
    );
    assert_eq!(
        agent.network,
        NetworkPermissionConfig::Mode(PermissionMode::Allow)
    );
    assert_eq!(agent.git, PermissionMode::Allow);
}

#[test]
fn load_vault_config_with_overrides_merges_obsidian_defaults_and_in_memory_overrides() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    write_test_file(&vault_root.join(".obsidian/app.json"), OBSIDIAN_APP_JSON);
    let paths = VaultPaths::new(vault_root);
    let shared_override = r#"
[periodic.daily]
folder = "Journal/Working"
"#
    .parse::<TomlValue>()
    .expect("shared override should parse");
    let local_override = r#"
[periodic.daily]
template = "Templates/Local"
"#
    .parse::<TomlValue>()
    .expect("local override should parse");

    let loaded =
        load_vault_config_with_overrides(&paths, Some(&shared_override), Some(&local_override));
    let daily = loaded
        .config
        .periodic
        .note("daily")
        .expect("daily periodic config should exist");

    assert!(loaded.diagnostics.is_empty());
    assert_eq!(loaded.config.link_style, LinkStylePreference::Markdown);
    assert_eq!(daily.folder, PathBuf::from("Journal/Working"));
    assert_eq!(daily.template.as_deref(), Some("Templates/Local"));
}

#[test]
fn load_permission_profiles_with_overrides_reads_in_memory_profile_tables() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let paths = VaultPaths::new(temp_dir.path());
    let shared_override = r#"
[permissions.profiles.agent]
git = "allow"
"#
    .parse::<TomlValue>()
    .expect("shared override should parse");
    let local_override = r#"
[permissions.profiles.agent]
write = "all"
"#
    .parse::<TomlValue>()
    .expect("local override should parse");

    let loaded = load_permission_profiles_with_overrides(
        &paths,
        Some(&shared_override),
        Some(&local_override),
    );

    assert!(loaded.diagnostics.is_empty());
    let agent = loaded
        .profiles
        .get("agent")
        .expect("custom profile should be available");
    assert_eq!(agent.git, PermissionMode::Allow);
    assert_eq!(
        agent.write,
        PathPermissionConfig::Keyword(PathPermissionKeyword::All)
    );
}

#[test]
fn permission_profiles_parse_scoped_paths_and_network_domains() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    write_test_file(
        &vault_root.join(".vulcan/config.toml"),
        r#"
[permissions.profiles.agent]
read = { allow = ["folder:Projects/**"], deny = ["folder:Archive/**"] }
write = "none"
network = { allow = true, domains = ["api.tavily.com"] }
cpu_limit_ms = 5000
"#,
    );

    let loaded = load_permission_profiles(&VaultPaths::new(vault_root));

    assert!(loaded.diagnostics.is_empty());
    let agent = loaded
        .profiles
        .get("agent")
        .expect("custom profile should be loaded");
    assert!(matches!(agent.read, PathPermissionConfig::Rules(_)));
    assert_eq!(
        agent.network,
        NetworkPermissionConfig::Details(NetworkPermissionDetails {
            allow: true,
            domains: vec!["api.tavily.com".to_string()],
        })
    );
    assert_eq!(agent.cpu_limit_ms, PermissionLimit::Value(5000));
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 32,
        max_shrink_iters: 0,
        ..ProptestConfig::default()
    })]

    #[test]
    fn partial_permission_profile_overrides_replace_only_selected_fields(
        base in permission_profile_strategy(),
        overrides in partial_permission_profile_strategy(),
    ) {
        let mut profile = base.clone();
        let expected_policy_hook = overrides
            .policy_hook
            .clone()
            .map(|path| normalize_filesystem_pathbuf(&path).unwrap_or(path))
            .or_else(|| base.policy_hook.clone());

        let expected_read = overrides.read.clone().unwrap_or_else(|| base.read.clone());
        let expected_write = overrides.write.clone().unwrap_or_else(|| base.write.clone());
        let expected_refactor = overrides
            .refactor
            .clone()
            .unwrap_or_else(|| base.refactor.clone());
        let expected_git = overrides.git.clone().unwrap_or_else(|| base.git.clone());
        let expected_network = overrides
            .network
            .clone()
            .unwrap_or_else(|| base.network.clone());
        let expected_index = overrides.index.clone().unwrap_or_else(|| base.index.clone());
        let expected_config = overrides
            .config
            .clone()
            .unwrap_or_else(|| base.config.clone());
        let expected_execute = overrides
            .execute
            .clone()
            .unwrap_or_else(|| base.execute.clone());
        let expected_shell = overrides
            .shell
            .clone()
            .unwrap_or_else(|| base.shell.clone());
        let expected_cpu_limit_ms = overrides
            .cpu_limit_ms
            .clone()
            .unwrap_or_else(|| base.cpu_limit_ms.clone());
        let expected_memory_limit_mb = overrides
            .memory_limit_mb
            .clone()
            .unwrap_or_else(|| base.memory_limit_mb.clone());
        let expected_stack_limit_kb = overrides
            .stack_limit_kb
            .clone()
            .unwrap_or_else(|| base.stack_limit_kb.clone());

        apply_partial_permission_profile(&mut profile, overrides);

        prop_assert_eq!(profile.read, expected_read);
        prop_assert_eq!(profile.write, expected_write);
        prop_assert_eq!(profile.refactor, expected_refactor);
        prop_assert_eq!(profile.git, expected_git);
        prop_assert_eq!(profile.network, expected_network);
        prop_assert_eq!(profile.index, expected_index);
        prop_assert_eq!(profile.config, expected_config);
        prop_assert_eq!(profile.execute, expected_execute);
        prop_assert_eq!(profile.shell, expected_shell);
        prop_assert_eq!(profile.cpu_limit_ms, expected_cpu_limit_ms);
        prop_assert_eq!(profile.memory_limit_mb, expected_memory_limit_mb);
        prop_assert_eq!(profile.stack_limit_kb, expected_stack_limit_kb);
        prop_assert_eq!(profile.policy_hook, expected_policy_hook);
    }
}

#[test]
fn vulcan_config_parses_custom_period_types() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    write_test_file(
        &vault_root.join(".vulcan/config.toml"),
        r#"
[periodic.sprint]
enabled = true
folder = "Journal/Sprints"
format = "YYYY-[Sprint]-MM-DD"
unit = "weeks"
interval = 2
anchor_date = "2026-01-05"
template = "Sprint"
"#,
    );

    let loaded = load_vault_config(&VaultPaths::new(vault_root));

    assert!(loaded.diagnostics.is_empty());
    let sprint = loaded
        .config
        .periodic
        .note("sprint")
        .expect("custom period should be loaded");
    assert!(sprint.enabled);
    assert_eq!(sprint.folder, PathBuf::from("Journal/Sprints"));
    assert_eq!(sprint.format, "YYYY-[Sprint]-MM-DD");
    assert_eq!(sprint.unit, Some(PeriodicCadenceUnit::Weeks));
    assert_eq!(sprint.interval, 2);
    assert_eq!(sprint.anchor_date.as_deref(), Some("2026-01-05"));
    assert_eq!(sprint.template.as_deref(), Some("Sprint"));
}

#[test]
fn obsidian_settings_seed_defaults_and_property_types() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    setup_obsidian_seed_vault(vault_root);

    let loaded = load_vault_config(&VaultPaths::new(vault_root));

    assert!(loaded.diagnostics.is_empty());
    assert_obsidian_seed_core_defaults(&loaded.config);
    assert_obsidian_seed_dataview_defaults(&loaded.config);
    assert_obsidian_seed_quickadd_defaults(&loaded.config);
    assert_obsidian_seed_kanban_defaults(&loaded.config);
    assert_obsidian_seed_periodic_defaults(&loaded.config);
}

#[test]
fn templater_plugin_settings_seed_defaults() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    write_test_file(
        &vault_root.join(".obsidian/plugins/templater-obsidian/data.json"),
        TEMPLATER_PLUGIN_DEFAULTS_JSON,
    );

    let loaded = load_vault_config(&VaultPaths::new(vault_root));

    assert!(loaded.diagnostics.is_empty());
    assert_eq!(
        loaded.config.templates.templater_folder,
        Some(PathBuf::from("Templater/Templates"))
    );
    assert_eq!(loaded.config.templates.command_timeout, 9);
    assert_eq!(
        loaded.config.templates.templates_pairs,
        vec![TemplaterCommandPairConfig {
            name: "slugify".to_string(),
            command: "node scripts/slugify.js".to_string(),
        }]
    );
    assert!(loaded.config.templates.trigger_on_file_creation);
    assert_eq!(
        loaded.config.templates.trigger_on_file_creation_mode,
        Some(TemplaterFileCreationMode::Folder)
    );
    assert!(loaded.config.templates.auto_jump_to_cursor);
    assert!(loaded.config.templates.enable_system_commands);
    assert_eq!(
        loaded.config.templates.shell_path,
        Some(PathBuf::from("/bin/zsh"))
    );
    assert_eq!(
        loaded.config.templates.user_scripts_folder,
        Some(PathBuf::from("Scripts/User"))
    );
    assert!(!loaded.config.templates.enable_folder_templates);
    assert_eq!(
        loaded.config.templates.folder_templates,
        vec![TemplaterFolderTemplateConfig {
            folder: PathBuf::from("Daily"),
            template: "Daily Template".to_string(),
        }]
    );
    assert!(loaded.config.templates.enable_file_templates);
    assert_eq!(
        loaded.config.templates.file_templates,
        vec![TemplaterFileTemplateConfig {
            regex: "^Projects/.*\\\\.md$".to_string(),
            template: "Project Template".to_string(),
        }]
    );
    assert_eq!(
        loaded.config.templates.ignore_folders_on_creation,
        vec![TemplaterIgnoredFolderConfig {
            folder: PathBuf::from("Archive"),
        }]
    );
    assert!(!loaded.config.templates.syntax_highlighting);
    assert!(loaded.config.templates.syntax_highlighting_mobile);
    assert_eq!(
        loaded.config.templates.enabled_templates_hotkeys,
        vec!["Daily".to_string()]
    );
    assert_eq!(
        loaded.config.templates.startup_templates,
        vec!["Startup".to_string()]
    );
    assert_eq!(loaded.config.templates.intellisense_render, 3);
}

#[test]
fn quickadd_settings_follow_vulcan_partial_override_precedence() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    write_test_file(
        &vault_root.join(".obsidian/plugins/quickadd/data.json"),
        OBSIDIAN_QUICKADD_JSON,
    );
    write_test_file(
        &vault_root.join(".vulcan/config.toml"),
        QUICKADD_OVERRIDE_CONFIG_TOML,
    );

    let loaded = load_vault_config(&VaultPaths::new(vault_root));

    assert!(loaded.diagnostics.is_empty());
    assert_eq!(
        loaded.config.quickadd.template_folder,
        Some(PathBuf::from("QuickAdd/Overrides"))
    );
    assert_eq!(
        loaded.config.quickadd.global_variables.get("Project"),
        Some(&"[[Projects/Beta]]".to_string())
    );
    assert_eq!(loaded.config.quickadd.capture_choices.len(), 1);
    assert_eq!(loaded.config.quickadd.template_choices.len(), 1);
    let ai = loaded
        .config
        .quickadd
        .ai
        .as_ref()
        .expect("quickadd ai config should be present");
    assert!(!ai.show_assistant);
    assert_eq!(ai.providers.len(), 1);
    assert_eq!(ai.default_model.as_deref(), Some("gpt-4o-mini"));
}

#[test]
fn vulcan_config_overrides_obsidian_values() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    setup_override_vault(vault_root);

    let loaded = load_vault_config(&VaultPaths::new(vault_root));

    assert!(loaded.diagnostics.iter().any(|diagnostic| diagnostic
        .message
        .contains("ignored untrusted shared network configuration")));
    assert_override_core_sections(&loaded.config);
    assert_override_tasks_and_kanban(&loaded.config);
    assert_override_dataview_and_templates(&loaded.config);
}

#[test]
fn templater_settings_follow_vulcan_and_local_precedence() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    setup_templater_precedence_vault(vault_root);

    let loaded = load_vault_config(&VaultPaths::new(vault_root));

    assert!(loaded.diagnostics.is_empty());
    assert_templater_precedence(&loaded.config);
}

#[test]
fn malformed_vulcan_config_emits_diagnostic_and_uses_fallbacks() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir should be created");
    fs::write(vault_root.join(".vulcan/config.toml"), "[chunking")
        .expect("broken config should be written");
    let paths = VaultPaths::new(vault_root);

    let loaded = load_vault_config(&paths);

    assert_eq!(loaded.config, VaultConfig::default());
    assert_eq!(loaded.diagnostics.len(), 1);
    assert!(loaded.diagnostics[0]
        .message
        .contains("failed to parse Vulcan config"));
}

#[test]
fn local_config_overrides_shared_config() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir should be created");
    fs::write(
        vault_root.join(".vulcan/config.toml"),
        r#"[scan]
default_mode = "off"
browse_mode = "off"

[chunking]
target_size = 512

[git]
auto_commit = false

[inbox]
path = "Inbox.md"

[tasks.statuses]
completed = ["x"]

[kanban]
date_trigger = "@"
archive_date_format = "YYYY-MM-DD HH:mm"
lane_width = 256
show_search = true
metadata_keys = ["status"]

[templates]
date_format = "YYYY-MM-DD"
"#,
    )
    .expect("shared config should be written");
    fs::write(
        vault_root.join(".vulcan/config.local.toml"),
        r#"[scan]
default_mode = "blocking"
browse_mode = "background"

[chunking]
target_size = 2048

[git]
auto_commit = true

[inbox]
path = "Device/Inbox.md"

[tasks.statuses]
completed = ["x", "X", "v"]

[kanban]
date_trigger = "DUE"
date_format = "DD.MM.YYYY"
time_format = "HH:mm:ss"
lane_width = 320
show_search = false
metadata_keys = [{ metadata_key = "owner", label = "Owner" }]

[templates]
date_format = "DD.MM.YYYY"
time_format = "HH:mm:ss"
"#,
    )
    .expect("local config should be written");

    let loaded = load_vault_config(&VaultPaths::new(vault_root));

    assert!(loaded.diagnostics.is_empty());
    assert_eq!(loaded.config.scan.default_mode, AutoScanMode::Blocking);
    assert_eq!(loaded.config.scan.browse_mode, AutoScanMode::Background);
    assert_eq!(loaded.config.chunking.target_size, 2_048);
    assert!(loaded.config.git.auto_commit);
    assert_eq!(loaded.config.inbox.path, "Device/Inbox.md");
    assert_eq!(
        loaded.config.tasks.statuses.completed,
        vec!["x".to_string(), "X".to_string(), "v".to_string()]
    );
    assert_eq!(loaded.config.kanban.date_trigger, "DUE");
    assert_eq!(loaded.config.kanban.date_format, "DD.MM.YYYY");
    assert_eq!(loaded.config.kanban.time_format, "HH:mm:ss");
    assert_eq!(
        loaded.config.kanban.archive_date_format,
        "DD.MM.YYYY HH:mm:ss"
    );
    assert_eq!(loaded.config.kanban.lane_width, Some(320));
    assert_eq!(loaded.config.kanban.show_search, Some(false));
    assert_eq!(
        kanban_metadata_key_names(&loaded.config.kanban.metadata_keys),
        vec!["owner".to_string()]
    );
    assert_eq!(loaded.config.templates.date_format, "DD.MM.YYYY");
    assert_eq!(loaded.config.templates.time_format, "HH:mm:ss");
}

#[test]
fn task_status_defaults_and_completion_mapping_are_configurable() {
    let defaults = TaskStatusesConfig::default();
    assert_eq!(
        defaults.completion_state(" "),
        TaskCompletionState {
            checked: false,
            completed: false,
        }
    );
    assert_eq!(
        defaults.completion_state("x"),
        TaskCompletionState {
            checked: true,
            completed: true,
        }
    );
    assert_eq!(
        defaults.completion_state("/"),
        TaskCompletionState {
            checked: true,
            completed: false,
        }
    );

    let custom = TaskStatusesConfig {
        todo: vec![" ".to_string(), "!".to_string()],
        completed: vec!["x".to_string(), "v".to_string()],
        in_progress: vec!["/".to_string()],
        cancelled: vec!["-".to_string()],
        non_task: vec!["~".to_string()],
        definitions: Vec::new(),
    };
    assert_eq!(
        custom.completion_state("!"),
        TaskCompletionState {
            checked: false,
            completed: false,
        }
    );
    assert_eq!(
        custom.completion_state("v"),
        TaskCompletionState {
            checked: true,
            completed: true,
        }
    );
    assert_eq!(custom.status_state("~").status_type, "NON_TASK");
    assert_eq!(custom.status_state("?").name, "Unknown");
}

#[test]
fn tasks_plugin_status_settings_seed_named_status_definitions() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join(".obsidian/plugins/obsidian-tasks-plugin"))
        .expect("tasks plugin dir should be created");
    fs::write(
            vault_root.join(".obsidian/plugins/obsidian-tasks-plugin/data.json"),
            r##"{
              "globalFilter": "#task",
              "globalQuery": "",
              "removeGlobalFilter": true,
              "setCreatedDate": true,
              "recurrenceOnNextLine": false,
              "statusSettings": {
                "coreStatuses": [
                  { "symbol": " ", "name": "Todo", "type": "TODO", "nextStatusSymbol": ">" },
                  { "symbol": "x", "name": "Done", "type": "DONE", "nextStatusSymbol": " " }
                ],
                "customStatuses": [
                  { "symbol": ">", "name": "Waiting", "type": "IN_PROGRESS", "nextStatusSymbol": "x" },
                  { "symbol": "~", "name": "Parked", "type": "NON_TASK" }
                ]
              }
            }"##,
        )
        .expect("tasks config should be written");

    let loaded = load_vault_config(&VaultPaths::new(vault_root));

    assert!(loaded.diagnostics.is_empty());
    assert_eq!(loaded.config.tasks.global_filter, Some("#task".to_string()));
    assert_eq!(loaded.config.tasks.global_query, None);
    assert!(loaded.config.tasks.remove_global_filter);
    assert!(loaded.config.tasks.set_created_date);
    assert_eq!(
        loaded.config.tasks.recurrence_on_completion,
        Some("same-line".to_string())
    );
    assert_eq!(
        loaded.config.tasks.statuses.in_progress,
        vec![">".to_string()]
    );
    assert_eq!(loaded.config.tasks.statuses.non_task, vec!["~".to_string()]);
    assert_eq!(loaded.config.tasks.statuses.definitions.len(), 4);
    assert_eq!(
        loaded.config.tasks.statuses.status_state(">").name,
        "Waiting".to_string()
    );
    assert_eq!(
        loaded.config.tasks.statuses.status_state(">").status_type,
        "IN_PROGRESS".to_string()
    );
    assert_eq!(
        loaded.config.tasks.statuses.status_state(">").next_symbol,
        Some("x".to_string())
    );
}

#[test]
fn tasks_default_source_accepts_legacy_file_alias() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path().join("vault");
    fs::create_dir_all(vault_root.join(".vulcan")).expect("config dir should be created");
    fs::write(
        vault_root.join(".vulcan/config.toml"),
        "[tasks]\ndefault_source = \"file\"\n",
    )
    .expect("config should be written");

    let loaded = load_vault_config(&VaultPaths::new(vault_root));

    assert!(loaded.diagnostics.is_empty());
    assert_eq!(
        loaded.config.tasks.default_source,
        TasksDefaultSource::Tasknotes
    );
}

#[test]
#[allow(clippy::too_many_lines)]
fn tasknotes_plugin_settings_seed_tasknotes_config() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join(".obsidian/plugins/tasknotes"))
        .expect("tasknotes plugin dir should be created");
    fs::write(
        vault_root.join(".obsidian/plugins/tasknotes/data.json"),
        r##"{
              "tasksFolder": "Tasks",
              "archiveFolder": "Archive",
              "taskTag": "todo",
              "taskIdentificationMethod": "property",
              "taskPropertyName": "isTask",
              "taskPropertyValue": "yes",
              "excludedFolders": "Archive, Someday",
              "defaultTaskStatus": "in-progress",
              "defaultTaskPriority": "high",
              "fieldMapping": {
                "due": "deadline",
                "timeEstimate": "estimateMinutes",
                "archiveTag": "archived-task",
                "recurrenceParent": "series"
              },
              "customStatuses": [
                {
                  "id": "blocked",
                  "value": "blocked",
                  "label": "Blocked",
                  "color": "#ff8800",
                  "isCompleted": false,
                  "order": 4,
                  "autoArchive": false,
                  "autoArchiveDelay": 15
                }
              ],
              "customPriorities": [
                {
                  "id": "urgent",
                  "value": "urgent",
                  "label": "Urgent",
                  "color": "#ff0000",
                  "weight": 9
                }
              ],
              "userFields": [
                {
                  "id": "effort",
                  "displayName": "Effort",
                  "key": "effort",
                  "type": "number"
                }
              ],
              "enableNaturalLanguageInput": false,
              "nlpDefaultToScheduled": true,
              "nlpLanguage": "de",
              "nlpTriggers": {
                "triggers": [
                  { "propertyId": "contexts", "trigger": "context:", "enabled": true },
                  { "propertyId": "tags", "trigger": "#", "enabled": true }
                ]
              },
              "taskCreationDefaults": {
                "defaultContexts": "@office, @home",
                "defaultTags": "work, urgent",
                "defaultProjects": "[[Projects/Alpha]], [[Projects/Beta]]",
                "defaultTimeEstimate": 45,
                "defaultDueDate": "tomorrow",
                "defaultScheduledDate": "today",
                "defaultRecurrence": "weekly",
                "defaultReminders": [
                  {
                    "id": "rem-relative",
                    "type": "relative",
                    "relatedTo": "due",
                    "offset": 15,
                    "unit": "minutes",
                    "direction": "before",
                    "description": "Before due"
                  },
                  {
                    "id": "rem-absolute",
                    "type": "absolute",
                    "absoluteDate": "2026-04-10",
                    "absoluteTime": "09:00",
                    "description": "Morning review"
                  }
                ]
              },
              "calendarViewSettings": { "defaultView": "month" },
              "pomodoroWorkDuration": 25,
              "pomodoroShortBreakDuration": 7,
              "pomodoroLongBreakDuration": 20,
              "pomodoroLongBreakInterval": 3,
              "pomodoroStorageLocation": "daily-notes",
              "enableTaskLinkOverlay": true,
              "uiLanguage": "de",
              "icsIntegration": { "enabled": true },
              "savedViews": [{
                "id": "today",
                "name": "Today",
                "query": {
                  "type": "group",
                  "id": "root",
                  "conjunction": "and",
                  "children": [
                    {
                      "type": "condition",
                      "id": "status-1",
                      "property": "status",
                      "operator": "is",
                      "value": "blocked"
                    }
                  ],
                  "sortKey": "due",
                  "sortDirection": "asc"
                }
              }],
              "enableAPI": true,
              "webhooks": [{ "url": "https://example.test/hook" }],
              "enableBases": true,
              "commandFileMapping": { "open-tasks-view": "TaskNotes/Views/tasks.base" },
              "enableGoogleCalendar": true,
              "googleOAuthClientId": "google-client",
              "enableMicrosoftCalendar": true,
              "microsoftOAuthClientId": "microsoft-client"
            }"##,
    )
    .expect("tasknotes config should be written");

    let loaded = load_vault_config(&VaultPaths::new(vault_root));

    assert!(loaded.diagnostics.is_empty());
    assert_eq!(loaded.config.tasknotes.tasks_folder, "Tasks");
    assert_eq!(loaded.config.tasknotes.archive_folder, "Archive");
    assert_eq!(loaded.config.tasknotes.task_tag, "todo");
    assert_eq!(
        loaded.config.tasknotes.identification_method,
        TaskNotesIdentificationMethod::Property
    );
    assert_eq!(
        loaded.config.tasknotes.task_property_name.as_deref(),
        Some("isTask")
    );
    assert_eq!(
        loaded.config.tasknotes.task_property_value.as_deref(),
        Some("yes")
    );
    assert_eq!(
        loaded.config.tasknotes.excluded_folders,
        vec!["Archive".to_string(), "Someday".to_string()]
    );
    assert_eq!(loaded.config.tasknotes.default_status, "in-progress");
    assert_eq!(loaded.config.tasknotes.default_priority, "high");
    assert_eq!(loaded.config.tasknotes.field_mapping.due, "deadline");
    assert_eq!(
        loaded.config.tasknotes.field_mapping.time_estimate,
        "estimateMinutes"
    );
    assert_eq!(
        loaded.config.tasknotes.field_mapping.archive_tag,
        "archived-task"
    );
    assert_eq!(
        loaded.config.tasknotes.field_mapping.recurrence_parent,
        "series"
    );
    assert_eq!(
        loaded.config.tasknotes.field_mapping.occurrence_date,
        "occurrence_date"
    );
    assert_eq!(loaded.config.tasknotes.statuses.len(), 1);
    assert_eq!(loaded.config.tasknotes.statuses[0].value, "blocked");
    assert_eq!(loaded.config.tasknotes.priorities.len(), 1);
    assert_eq!(loaded.config.tasknotes.priorities[0].value, "urgent");
    assert_eq!(loaded.config.tasknotes.user_fields.len(), 1);
    assert_eq!(loaded.config.tasknotes.user_fields[0].key, "effort");
    assert!(!loaded.config.tasknotes.enable_natural_language_input);
    assert!(loaded.config.tasknotes.nlp_default_to_scheduled);
    assert_eq!(loaded.config.tasknotes.nlp_language, "de");
    assert_eq!(loaded.config.tasknotes.nlp_triggers.len(), 2);
    assert_eq!(
        loaded.config.tasknotes.nlp_triggers[0].property_id,
        "contexts"
    );
    assert_eq!(loaded.config.tasknotes.nlp_triggers[0].trigger, "context:");
    assert_eq!(
        loaded
            .config
            .tasknotes
            .task_creation_defaults
            .default_contexts,
        vec!["@office".to_string(), "@home".to_string()]
    );
    assert_eq!(
        loaded.config.tasknotes.task_creation_defaults.default_tags,
        vec!["work".to_string(), "urgent".to_string()]
    );
    assert_eq!(
        loaded
            .config
            .tasknotes
            .task_creation_defaults
            .default_projects,
        vec![
            "[[Projects/Alpha]]".to_string(),
            "[[Projects/Beta]]".to_string()
        ]
    );
    assert_eq!(
        loaded
            .config
            .tasknotes
            .task_creation_defaults
            .default_time_estimate,
        Some(45)
    );
    assert_eq!(
        loaded
            .config
            .tasknotes
            .task_creation_defaults
            .default_due_date,
        TaskNotesDateDefault::Tomorrow
    );
    assert_eq!(
        loaded
            .config
            .tasknotes
            .task_creation_defaults
            .default_scheduled_date,
        TaskNotesDateDefault::Today
    );
    assert_eq!(
        loaded
            .config
            .tasknotes
            .task_creation_defaults
            .default_recurrence,
        TaskNotesRecurrenceDefault::Weekly
    );
    assert_eq!(
        loaded
            .config
            .tasknotes
            .task_creation_defaults
            .default_reminders
            .len(),
        2
    );
    assert_eq!(
        loaded
            .config
            .tasknotes
            .task_creation_defaults
            .default_reminders[0]
            .id,
        "rem-relative"
    );
    assert_eq!(loaded.config.tasknotes.pomodoro.work_duration, 25);
    assert_eq!(loaded.config.tasknotes.pomodoro.short_break, 7);
    assert_eq!(loaded.config.tasknotes.pomodoro.long_break, 20);
    assert_eq!(loaded.config.tasknotes.pomodoro.long_break_interval, 3);
    assert_eq!(
        loaded.config.tasknotes.pomodoro.storage_location,
        TaskNotesPomodoroStorageLocation::DailyNote
    );
    assert_eq!(loaded.config.tasknotes.saved_views.len(), 1);
    assert_eq!(loaded.config.tasknotes.saved_views[0].id, "today");
    assert_eq!(loaded.config.tasknotes.saved_views[0].name, "Today");
    assert_eq!(
        loaded.config.tasknotes.saved_views[0]
            .query
            .sort_key
            .as_deref(),
        Some("due")
    );
}

#[test]
#[allow(clippy::too_many_lines)]
fn vulcan_overrides_replace_tasknotes_settings() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir should be created");
    fs::write(
        vault_root.join(".vulcan/config.toml"),
        r##"[tasknotes]
tasks_folder = "Work/Tasks"
archive_folder = "Work/Archive"
task_tag = "work-task"
identification_method = "property"
task_property_name = "kind"
task_property_value = "task"
excluded_folders = ["Work/Archive"]
default_status = "blocked"
default_priority = "urgent"
enable_natural_language_input = false
nlp_default_to_scheduled = true
nlp_language = "fr"
id_property = "slug"

[tasknotes.field_mapping]
due = "deadline"
time_entries = "tracked"
pomodoros = "focusSessions"
occurrence_date = "on"

[[tasknotes.statuses]]
id = "blocked"
value = "blocked"
label = "Blocked"
color = "#ff8800"
isCompleted = false
order = 1
autoArchive = false
autoArchiveDelay = 30

[[tasknotes.priorities]]
id = "urgent"
value = "urgent"
label = "Urgent"
color = "#ff0000"
weight = 9

[[tasknotes.user_fields]]
id = "effort"
displayName = "Effort"
key = "effort"
type = "number"

[[tasknotes.nlp_triggers]]
property_id = "contexts"
trigger = "context:"
enabled = true

[tasknotes.pomodoro]
work_duration = 30
short_break = 6
long_break = 18
long_break_interval = 5
storage_location = "daily-note"

[tasknotes.task_creation_defaults]
default_contexts = ["@office"]
default_tags = ["work"]
default_projects = ["[[Projects/Alpha]]"]
default_time_estimate = 30
default_due_date = "today"
default_scheduled_date = "next-week"
default_recurrence = "monthly"

[[tasknotes.task_creation_defaults.default_reminders]]
id = "default-reminder"
type = "relative"
related_to = "scheduled"
offset = 2
unit = "hours"
direction = "before"
description = "Prep"
"##,
    )
    .expect("config should be written");

    let loaded = load_vault_config(&VaultPaths::new(vault_root));

    assert!(loaded.diagnostics.is_empty());
    assert_eq!(loaded.config.tasknotes.tasks_folder, "Work/Tasks");
    assert_eq!(loaded.config.tasknotes.archive_folder, "Work/Archive");
    assert_eq!(loaded.config.tasknotes.task_tag, "work-task");
    assert_eq!(
        loaded.config.tasknotes.identification_method,
        TaskNotesIdentificationMethod::Property
    );
    assert_eq!(
        loaded.config.tasknotes.task_property_name.as_deref(),
        Some("kind")
    );
    assert_eq!(
        loaded.config.tasknotes.task_property_value.as_deref(),
        Some("task")
    );
    assert_eq!(
        loaded.config.tasknotes.excluded_folders,
        vec!["Work/Archive".to_string()]
    );
    assert_eq!(loaded.config.tasknotes.default_status, "blocked");
    assert_eq!(loaded.config.tasknotes.default_priority, "urgent");
    assert_eq!(loaded.config.tasknotes.field_mapping.due, "deadline");
    assert_eq!(
        loaded.config.tasknotes.field_mapping.time_entries,
        "tracked"
    );
    assert_eq!(
        loaded.config.tasknotes.field_mapping.pomodoros,
        "focusSessions"
    );
    assert_eq!(loaded.config.tasknotes.field_mapping.occurrence_date, "on");
    assert_eq!(
        loaded
            .config
            .tasknotes
            .field_mapping
            .recurrence_original_date,
        "recurrence_original_date"
    );
    assert_eq!(loaded.config.tasknotes.statuses[0].auto_archive_delay, 30);
    assert_eq!(loaded.config.tasknotes.priorities[0].weight, 9);
    assert_eq!(loaded.config.tasknotes.user_fields[0].key, "effort");
    assert!(!loaded.config.tasknotes.enable_natural_language_input);
    assert!(loaded.config.tasknotes.nlp_default_to_scheduled);
    assert_eq!(loaded.config.tasknotes.nlp_language, "fr");
    assert_eq!(loaded.config.tasknotes.id_property, "slug");
    assert_eq!(TaskNotesConfig::default().id_property, "id");
    assert_eq!(loaded.config.tasknotes.nlp_triggers.len(), 1);
    assert_eq!(loaded.config.tasknotes.nlp_triggers[0].trigger, "context:");
    assert_eq!(loaded.config.tasknotes.pomodoro.work_duration, 30);
    assert_eq!(loaded.config.tasknotes.pomodoro.short_break, 6);
    assert_eq!(loaded.config.tasknotes.pomodoro.long_break, 18);
    assert_eq!(loaded.config.tasknotes.pomodoro.long_break_interval, 5);
    assert_eq!(
        loaded.config.tasknotes.pomodoro.storage_location,
        TaskNotesPomodoroStorageLocation::DailyNote
    );
    assert_eq!(
        loaded
            .config
            .tasknotes
            .task_creation_defaults
            .default_contexts,
        vec!["@office".to_string()]
    );
    assert_eq!(
        loaded.config.tasknotes.task_creation_defaults.default_tags,
        vec!["work".to_string()]
    );
    assert_eq!(
        loaded
            .config
            .tasknotes
            .task_creation_defaults
            .default_projects,
        vec!["[[Projects/Alpha]]".to_string()]
    );
    assert_eq!(
        loaded
            .config
            .tasknotes
            .task_creation_defaults
            .default_time_estimate,
        Some(30)
    );
    assert_eq!(
        loaded
            .config
            .tasknotes
            .task_creation_defaults
            .default_due_date,
        TaskNotesDateDefault::Today
    );
    assert_eq!(
        loaded
            .config
            .tasknotes
            .task_creation_defaults
            .default_scheduled_date,
        TaskNotesDateDefault::NextWeek
    );
    assert_eq!(
        loaded
            .config
            .tasknotes
            .task_creation_defaults
            .default_recurrence,
        TaskNotesRecurrenceDefault::Monthly
    );
    assert_eq!(
        loaded
            .config
            .tasknotes
            .task_creation_defaults
            .default_reminders
            .len(),
        1
    );
    assert_eq!(
        loaded
            .config
            .tasknotes
            .task_creation_defaults
            .default_reminders[0]
            .id,
        "default-reminder"
    );
}

#[test]
fn vulcan_task_status_definitions_support_names_and_next_symbols() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir should be created");
    fs::write(
        vault_root.join(".vulcan/config.toml"),
        r#"[tasks.statuses]
todo = [" "]
completed = ["x"]

[[tasks.statuses.definitions]]
symbol = "!"
name = "Important"
type = "TODO"
next_symbol = "x"
"#,
    )
    .expect("config should be written");

    let loaded = load_vault_config(&VaultPaths::new(vault_root));

    assert!(loaded.diagnostics.is_empty());
    let state = loaded.config.tasks.statuses.status_state("!");
    assert_eq!(state.name, "Important");
    assert_eq!(state.status_type, "TODO");
    assert_eq!(state.next_symbol, Some("x".to_string()));
    assert!(!state.checked);
    assert!(!state.completed);
}

#[test]
fn malformed_local_config_emits_diagnostic_and_keeps_shared_config() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir should be created");
    fs::write(
        vault_root.join(".vulcan/config.toml"),
        r#"[scan]
default_mode = "off"
"#,
    )
    .expect("shared config should be written");
    fs::write(vault_root.join(".vulcan/config.local.toml"), "[scan")
        .expect("broken local config should be written");

    let loaded = load_vault_config(&VaultPaths::new(vault_root));

    assert_eq!(loaded.config.scan.default_mode, AutoScanMode::Off);
    assert_eq!(loaded.config.scan.browse_mode, AutoScanMode::Background);
    assert_eq!(loaded.diagnostics.len(), 1);
    assert!(loaded.diagnostics[0]
        .message
        .contains("failed to parse local Vulcan config"));
}

#[test]
fn create_default_config_requires_existing_vulcan_dir() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let paths = VaultPaths::new(temp_dir.path());

    let error = create_default_config(&paths).expect_err("missing .vulcan should fail");
    assert!(
        error.to_string().contains("Run `vulcan init`"),
        "expected actionable init guidance: {error}"
    );
    assert!(!paths.config_file().exists());
}

#[test]
fn create_default_config_is_idempotent() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let paths = VaultPaths::new(temp_dir.path());
    crate::initialize_vulcan_dir(&paths).expect(".vulcan dir should be created");

    assert!(create_default_config(&paths).expect("config should be created"));
    assert!(!create_default_config(&paths).expect("config creation should be idempotent"));
    assert_eq!(
        fs::read_to_string(paths.config_file()).expect("config file should exist"),
        default_config_template()
    );
    assert_eq!(
        fs::read_to_string(paths.gitignore_file()).expect("gitignore should exist"),
        "*\n!.gitignore\n!config.toml\nconfig.local.toml\n!reports/\nreports/*\n!reports/*.toml\n!templates/\n!templates/**\n!bindings/\n!bindings/**\n"
    );
}

#[test]
#[allow(clippy::too_many_lines)]
fn vulcan_config_loads_site_profiles() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir should exist");
    fs::write(
        vault_root.join(".vulcan/config.toml"),
        r#"
[site.profiles.public]
title = "Public Notes"
page_title_template = "{site} :: {page}"
base_url = "https://notes.example.com"
deploy_path = "/garden"
output_dir = ".vulcan/site/public"
home = "Home"
language = "en"
theme = "default"
search = true
graph = false
backlinks = true
rss = true
favicon = "site/favicon.png"
logo = "site/logo.svg"
extra_css = ["site/public.css"]
extra_js = ["site/public.js"]
include_query = 'from notes where file.path starts_with "Garden/"'
include_paths = ["Home.md"]
include_folders = ["Docs/**"]
exclude_paths = ["Private.md"]
exclude_folders = ["Templates/**"]
exclude_tags = ["private", "draft"]
link_policy = "render_plain_text"
dataview_js = "static"
raw_html = "sanitize"

[site.profiles.public.shell]
reader_mode = true
default_palette = "dark"
left_rail = true
right_rail = true

[site.profiles.public.navigation]
explorer = true
folder_click = "collapse"
default_folder_state = "open"
use_saved_state = false
show_graph = false

[site.profiles.public.modules]
toc = true
graph = false
backlinks = true
outgoing_links = false

[site.profiles.public.asset_policy]
mode = "error_on_missing"
include_folders = ["site/shared/**"]

[[site.profiles.public.content_transforms]]
exclude_callouts = ["internal"]
exclude_headings = ["Scratch"]
"#,
    )
    .expect("config should be written");

    let loaded = load_vault_config(&VaultPaths::new(vault_root));
    let profile = loaded
        .config
        .site
        .profiles
        .get("public")
        .expect("site profile should be loaded");

    assert_eq!(profile.title.as_deref(), Some("Public Notes"));
    assert_eq!(
        profile.page_title_template.as_deref(),
        Some("{site} :: {page}")
    );
    assert_eq!(
        profile.base_url.as_deref(),
        Some("https://notes.example.com")
    );
    assert_eq!(profile.deploy_path.as_deref(), Some("/garden"));
    assert_eq!(
        profile.output_dir.as_ref(),
        Some(&PathBuf::from(".vulcan/site/public"))
    );
    assert_eq!(profile.home.as_deref(), Some("Home"));
    assert_eq!(profile.language.as_deref(), Some("en"));
    assert_eq!(profile.theme.as_deref(), Some("default"));
    assert_eq!(profile.search, Some(true));
    assert_eq!(profile.graph, Some(false));
    assert_eq!(profile.backlinks, Some(true));
    assert_eq!(profile.rss, Some(true));
    assert_eq!(profile.shell.reader_mode, Some(true));
    assert_eq!(
        profile.shell.default_palette,
        Some(SitePaletteModeConfig::Dark)
    );
    assert_eq!(profile.shell.left_rail, Some(true));
    assert_eq!(profile.shell.right_rail, Some(true));
    assert_eq!(profile.navigation.explorer, Some(true));
    assert_eq!(
        profile.navigation.folder_click,
        Some(SiteFolderClickBehaviorConfig::Collapse)
    );
    assert_eq!(
        profile.navigation.default_folder_state,
        Some(SiteExplorerFolderStateConfig::Open)
    );
    assert_eq!(profile.navigation.use_saved_state, Some(false));
    assert_eq!(profile.navigation.show_graph, Some(false));
    assert_eq!(profile.modules.toc, Some(true));
    assert_eq!(profile.modules.graph, Some(false));
    assert_eq!(profile.modules.backlinks, Some(true));
    assert_eq!(profile.modules.outgoing_links, Some(false));
    assert_eq!(
        profile.favicon.as_ref(),
        Some(&PathBuf::from("site/favicon.png"))
    );
    assert_eq!(profile.logo.as_ref(), Some(&PathBuf::from("site/logo.svg")));
    assert_eq!(profile.extra_css, vec![PathBuf::from("site/public.css")]);
    assert_eq!(profile.extra_js, vec![PathBuf::from("site/public.js")]);
    assert_eq!(
        profile.include_query.as_deref(),
        Some(r#"from notes where file.path starts_with "Garden/""#)
    );
    assert_eq!(profile.include_paths, vec!["Home.md".to_string()]);
    assert_eq!(profile.include_folders, vec!["Docs/**".to_string()]);
    assert_eq!(profile.exclude_paths, vec!["Private.md".to_string()]);
    assert_eq!(profile.exclude_folders, vec!["Templates/**".to_string()]);
    assert_eq!(
        profile.exclude_tags,
        vec!["private".to_string(), "draft".to_string()]
    );
    assert_eq!(
        profile.link_policy,
        Some(SiteLinkPolicyConfig::RenderPlainText)
    );
    assert_eq!(
        profile.dataview_js,
        Some(SiteDataviewJsPolicyConfig::Static)
    );
    assert_eq!(profile.raw_html, Some(SiteRawHtmlPolicyConfig::Sanitize));
    assert_eq!(
        profile.asset_policy.mode,
        SiteAssetPolicyModeConfig::ErrorOnMissing
    );
    assert_eq!(
        profile.asset_policy.include_folders,
        vec!["site/shared/**".to_string()]
    );
    assert_eq!(
        profile.content_transform_rules.as_ref().map(|rules| {
            rules
                .iter()
                .map(|rule| {
                    (
                        rule.transforms.exclude_callouts.clone(),
                        rule.transforms.exclude_headings.clone(),
                    )
                })
                .collect::<Vec<_>>()
        }),
        Some(vec![(
            vec!["internal".to_string()],
            vec!["Scratch".to_string()],
        )])
    );
}

#[test]
#[allow(clippy::too_many_lines)]
fn local_config_can_override_site_profile_fields() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir should exist");
    fs::write(
        vault_root.join(".vulcan/config.toml"),
        r#"
[site.profiles.public]
title = "Public Notes"
page_title_template = "{page} | {site}"
output_dir = ".vulcan/site/public"
search = true
link_policy = "warn"
extra_css = ["site/public.css"]

[site.profiles.public.navigation]
explorer = true
show_home = true

[site.profiles.public.asset_policy]
mode = "copy_referenced"

[[site.profiles.public.content_transforms]]
exclude_callouts = ["internal"]
"#,
    )
    .expect("shared config should be written");
    fs::write(
        vault_root.join(".vulcan/config.local.toml"),
        r#"
[site.profiles.public]
page_title_template = "{site} :: {page} [{profile}]"
base_url = "https://preview.example.test"
deploy_path = "/preview"
output_dir = ".vulcan/site/preview"
graph = true
link_policy = "render_plain_text"
dataview_js = "static"
raw_html = "strip"
extra_css = ["site/local.css"]

[site.profiles.public.shell]
default_palette = "light"
reader_mode = false

[site.profiles.public.navigation]
folder_click = "collapse"
show_home = false

[site.profiles.public.modules]
graph = false
outgoing_links = false

[site.profiles.public.asset_policy]
mode = "error_on_missing"
include_folders = ["site/shared/**"]

[[site.profiles.public.content_transforms]]
exclude_headings = ["Scratch"]

[site.profiles.docs]
title = "Project Docs"
output_dir = ".vulcan/site/docs"
include_paths = ["Docs/Intro.md"]
"#,
    )
    .expect("local config should be written");

    let loaded = load_vault_config(&VaultPaths::new(vault_root));
    let public = loaded
        .config
        .site
        .profiles
        .get("public")
        .expect("merged site profile should be loaded");
    let docs = loaded
        .config
        .site
        .profiles
        .get("docs")
        .expect("local site profile should be loaded");

    assert_eq!(public.title.as_deref(), Some("Public Notes"));
    assert_eq!(
        public.page_title_template.as_deref(),
        Some("{site} :: {page} [{profile}]")
    );
    assert_eq!(
        public.base_url.as_deref(),
        Some("https://preview.example.test")
    );
    assert_eq!(public.deploy_path.as_deref(), Some("/preview"));
    assert_eq!(
        public.output_dir.as_ref(),
        Some(&PathBuf::from(".vulcan/site/preview"))
    );
    assert_eq!(public.search, Some(true));
    assert_eq!(public.graph, Some(true));
    assert_eq!(
        public.shell.default_palette,
        Some(SitePaletteModeConfig::Light)
    );
    assert_eq!(public.shell.reader_mode, Some(false));
    assert_eq!(public.navigation.explorer, Some(true));
    assert_eq!(
        public.navigation.folder_click,
        Some(SiteFolderClickBehaviorConfig::Collapse)
    );
    assert_eq!(public.navigation.show_home, Some(false));
    assert_eq!(public.modules.graph, Some(false));
    assert_eq!(public.modules.outgoing_links, Some(false));
    assert_eq!(
        public.link_policy,
        Some(SiteLinkPolicyConfig::RenderPlainText)
    );
    assert_eq!(public.dataview_js, Some(SiteDataviewJsPolicyConfig::Static));
    assert_eq!(public.raw_html, Some(SiteRawHtmlPolicyConfig::Strip));
    assert_eq!(public.extra_css, vec![PathBuf::from("site/local.css")]);
    assert_eq!(
        public.asset_policy.mode,
        SiteAssetPolicyModeConfig::ErrorOnMissing
    );
    assert_eq!(
        public.asset_policy.include_folders,
        vec!["site/shared/**".to_string()]
    );
    assert_eq!(
        public.content_transform_rules.as_ref().map(Vec::len),
        Some(1)
    );
    assert_eq!(
        public
            .content_transform_rules
            .as_ref()
            .and_then(|rules| rules.first())
            .map(|rule| rule.transforms.exclude_headings.clone()),
        Some(vec!["Scratch".to_string()])
    );

    assert_eq!(docs.title.as_deref(), Some("Project Docs"));
    assert_eq!(
        docs.output_dir.as_ref(),
        Some(&PathBuf::from(".vulcan/site/docs"))
    );
    assert_eq!(docs.include_paths, vec!["Docs/Intro.md".to_string()]);
}

#[test]
fn default_config_template_documents_site_profiles() {
    let template = default_config_template();

    assert!(template.contains("[site.profiles.public]"));
    assert!(template.contains("page_title_template = \"{page} | {site}\""));
    assert!(template.contains("deploy_path = \"/wiki\""));
    assert!(template.contains("output_dir = \".vulcan/site/public\""));
    assert!(template.contains("[site.profiles.public.shell]"));
    assert!(template.contains("default_palette = \"system\""));
    assert!(template.contains("[site.profiles.public.navigation]"));
    assert!(template.contains("folder_click = \"link\""));
    assert!(template.contains("[site.profiles.public.modules]"));
    assert!(template.contains("outgoing_links = true"));
    assert!(template.contains("link_policy = \"warn\""));
    assert!(template.contains("dataview_js = \"off\""));
    assert!(template.contains("# raw_html = \"sanitize\""));
    assert!(template.contains("mode = \"copy_referenced\""));
}

#[test]
fn outline_publish_profiles_merge_shared_and_local_fields() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir should exist");
    fs::write(
        vault_root.join(".vulcan/config.toml"),
        r#"
[publish.outline.profiles.wiki]
base_url = "https://outline.example.test"
collection_id = "collection-id"
collection_title = "Wiki"
query = "from notes"
token_env = "OUTLINE_TOKEN"
timeout_seconds = 30
max_retries = 3
page_size = 100
remove_toc = true
block_reference_policy = "custom"
excluded_target_policy = "custom"
link_transform = ".vulcan/transforms/outline-links.js"
"#,
    )
    .expect("shared config should be written");
    fs::write(
        vault_root.join(".vulcan/config.local.toml"),
        r#"
[publish.outline.profiles.wiki]
base_url = "http://127.0.0.1:3000"
token_env = "OUTLINE_DEVICE_TOKEN"
timeout_seconds = 5
"#,
    )
    .expect("local config should be written");

    let loaded = load_vault_config(&VaultPaths::new(vault_root));
    let profile = loaded
        .config
        .publish
        .outline
        .profiles
        .get("wiki")
        .expect("Outline profile should load");
    assert_eq!(profile.base_url.as_deref(), Some("http://127.0.0.1:3000"));
    assert_eq!(profile.collection_id.as_deref(), Some("collection-id"));
    assert_eq!(profile.collection_title.as_deref(), Some("Wiki"));
    assert_eq!(profile.query.as_deref(), Some("from notes"));
    assert_eq!(profile.token_env.as_deref(), Some("OUTLINE_DEVICE_TOKEN"));
    assert_eq!(profile.timeout_seconds, Some(5));
    assert_eq!(profile.max_retries, Some(3));
    assert_eq!(profile.page_size, Some(100));
    assert_eq!(profile.remove_toc, Some(true));
    assert_eq!(
        profile.block_reference_policy,
        Some(OutlineBlockReferencePolicyConfig::Custom)
    );
    assert_eq!(
        profile.excluded_target_policy,
        Some(OutlineExcludedTargetPolicyConfig::Custom)
    );
    assert_eq!(
        profile.link_transform.as_deref(),
        Some(std::path::Path::new(".vulcan/transforms/outline-links.js"))
    );
}

#[test]
fn config_loads_shared_selection_plans_for_export_site_and_outline_profiles() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir should exist");
    fs::write(
        vault_root.join(".vulcan/config.toml"),
        r#"
[export.profiles.book]
format = "epub"
path = "book.epub"

[export.profiles.book.selection]
max_nodes = 500

[[export.profiles.book.selection.clauses]]
type = "graph"
seeds = ["Home", "Index"]
direction = "outgoing"
depth = 2

[site.profiles.public]
output_dir = ".vulcan/site/public"

[[site.profiles.public.selection.clauses]]
type = "query"
query = "from notes where publish = true"

[publish.outline.profiles.wiki]
base_url = "https://outline.example.test"
collection_id = "collection-id"
auto_create_collection = true
token_env = "OUTLINE_TOKEN"

[[publish.outline.profiles.wiki.selection.clauses]]
type = "graph"
seeds = ["Wiki"]
direction = "both"

[publish.outline.profiles.wiki.selection.exclusions]
paths = ["Private"]
"#,
    )
    .expect("config should be written");

    let loaded = load_vault_config(&VaultPaths::new(vault_root));
    assert!(loaded.diagnostics.is_empty(), "{:?}", loaded.diagnostics);
    let export = loaded.config.export.profiles["book"]
        .selection
        .as_ref()
        .expect("export selection");
    assert_eq!(export.clauses.len(), 1);
    assert_eq!(export.max_nodes, Some(500));
    let site = loaded.config.site.profiles["public"]
        .selection
        .as_ref()
        .expect("site selection");
    assert_eq!(site.clauses.len(), 1);
    let outline = loaded.config.publish.outline.profiles["wiki"]
        .selection
        .as_ref()
        .expect("Outline selection");
    assert_eq!(outline.clauses.len(), 1);
    assert_eq!(outline.exclusions.paths, ["Private"]);
    assert_eq!(
        loaded.config.publish.outline.profiles["wiki"].auto_create_collection,
        Some(true)
    );
}

#[test]
fn default_outline_publish_config_is_empty_and_template_never_contains_a_token() {
    assert!(VaultConfig::default().publish.outline.profiles.is_empty());
    let template = default_config_template();
    assert!(template.contains("[publish.outline.profiles.wiki]"));
    assert!(template.contains("token_env = \"OUTLINE_API_TOKEN\""));
    assert!(template.contains("auto_create_collection = false"));
    assert!(template.contains("block_reference_policy = \"error\""));
    assert!(template.contains("excluded_target_policy = \"error\""));
    assert!(template.contains("link_transform = \".vulcan/transforms/outline-links.js\""));
    assert!(!template.contains("api_token ="));
}

#[test]
fn integration_routes_load_topology_and_policy() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir should exist");
    fs::write(
        vault_root.join(".vulcan/config.toml"),
        r#"
[integrations.routes.campaign]
connector = "outline"
profile = "players"
direction = "mirror"
authority = "review"
local_root = "Players/Campaign"
remote_roots = ["root-id"]
max_depth = 3
excluded_documents = ["secret-id"]
document_bindings = { "remote-note" = "Players/Campaign/Session.md" }
apply_remote_moves = true
missing_policy = "archive"
missing_archive = "Archive/Outline"
stale_attachment_policy = "retain"
max_documents = 500
max_content_bytes = 1048576
enabled = true
schedule = "every 15m"
"#,
    )
    .expect("config should be written");

    let loaded = load_vault_config(&VaultPaths::new(vault_root));
    assert!(loaded.diagnostics.is_empty(), "{:?}", loaded.diagnostics);
    let route = &loaded.config.integrations.routes["campaign"];
    assert_eq!(route.profile, "players");
    assert_eq!(route.direction, IntegrationRouteDirectionConfig::Mirror);
    assert_eq!(route.authority, IntegrationRouteAuthorityConfig::Review);
    assert_eq!(
        route.local_root.as_deref(),
        Some(Path::new("Players/Campaign"))
    );
    assert_eq!(route.remote_roots, ["root-id"]);
    assert_eq!(route.max_depth, Some(3));
    assert_eq!(route.excluded_documents, ["secret-id"]);
    assert_eq!(
        route.document_bindings["remote-note"],
        PathBuf::from("Players/Campaign/Session.md")
    );
    assert!(route.apply_remote_moves);
    assert_eq!(
        route.missing_policy,
        IntegrationMissingPolicyConfig::Archive
    );
    assert_eq!(
        route.missing_archive.as_deref(),
        Some(Path::new("Archive/Outline"))
    );
    assert_eq!(route.max_documents, Some(500));
    assert_eq!(route.max_content_bytes, Some(1_048_576));
    assert!(route.enabled);
    assert_eq!(route.schedule.as_deref(), Some("every 15m"));
}

#[test]
fn integration_profiles_layer_shared_topology_with_local_endpoints() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir should exist");
    fs::write(
        vault_root.join(".vulcan/config.toml"),
        r#"
[integrations.profiles.team]
connector = "caldav"
url = "https://dav.example.invalid/calendars/team/"
timeout_seconds = 20

[integrations.profiles.feed]
connector = "webcal"
url = "https://feeds.example.invalid/public.ics"

[integrations.routes.team]
connector = "caldav"
profile = "team"
direction = "pull"
authority = "remote"
"#,
    )
    .expect("config should be written");
    fs::write(
        vault_root.join(".vulcan/config.local.toml"),
        r#"
[integrations.profiles.team]
username = "me"
password_env = "TEAM_DAV_PASSWORD"

[integrations.profiles.feed]
url_env = "PRIVATE_FEED_URL"
"#,
    )
    .expect("local config should be written");

    let loaded = load_vault_config(&VaultPaths::new(vault_root));
    assert!(loaded.diagnostics.is_empty(), "{:?}", loaded.diagnostics);
    let team = &loaded.config.integrations.profiles["team"];
    assert_eq!(team.connector, Some(IntegrationConnectorConfig::Caldav));
    assert_eq!(
        team.url.as_deref(),
        Some("https://dav.example.invalid/calendars/team/")
    );
    assert_eq!(team.username.as_deref(), Some("me"));
    assert_eq!(team.password_env.as_deref(), Some("TEAM_DAV_PASSWORD"));
    assert_eq!(team.timeout_seconds, Some(20));
    // A local url_env replaces the shared url instead of leaving both set.
    let feed = &loaded.config.integrations.profiles["feed"];
    assert_eq!(feed.url, None);
    assert_eq!(feed.url_env.as_deref(), Some("PRIVATE_FEED_URL"));
    let route = &loaded.config.integrations.routes["team"];
    assert_eq!(route.connector, IntegrationConnectorConfig::Caldav);
    assert!(route.connector.is_reference_source());
}

#[test]
fn shared_integration_profile_urls_with_credentials_are_ignored() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir should exist");
    fs::write(
        vault_root.join(".vulcan/config.toml"),
        r#"
[integrations.profiles.team]
connector = "caldav"
url = "https://me:hunter2@dav.example.invalid/calendars/team/"
"#,
    )
    .expect("config should be written");
    fs::write(
        vault_root.join(".vulcan/config.local.toml"),
        r#"
[integrations.profiles.local-only]
connector = "webcal"
url = "https://me:token@feeds.example.invalid/private.ics"
"#,
    )
    .expect("local config should be written");

    let loaded = load_vault_config(&VaultPaths::new(vault_root));
    assert_eq!(loaded.diagnostics.len(), 1, "{:?}", loaded.diagnostics);
    assert!(loaded.diagnostics[0]
        .message
        .contains("integrations.profiles.team.url"));
    assert!(!loaded.diagnostics[0].message.contains("hunter2"));
    assert_eq!(loaded.config.integrations.profiles["team"].url, None);
    // The device-local file may hold such a URL.
    assert!(loaded.config.integrations.profiles["local-only"]
        .url
        .is_some());
}

#[test]
fn hub_limits_out_of_range_are_clamped_after_layering_with_a_diagnostic() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir should exist");
    fs::write(
        vault_root.join(".vulcan/config.toml"),
        "[hub.limits]\nopen_asks = 0\npending_timers = 500\nmin_timer_delay_minutes = 0\n",
    )
    .expect("shared config should be written");
    // The local layer fixes one of them; only the others are clamped.
    fs::write(
        vault_root.join(".vulcan/config.local.toml"),
        "[hub.limits]\nmin_timer_delay_minutes = 10\nwait_seconds = 20\n",
    )
    .expect("local config should be written");

    let loaded = load_vault_config(&VaultPaths::new(vault_root));
    let limits = &loaded.config.hub.limits;
    assert_eq!(
        (
            limits.open_asks,
            limits.pending_timers,
            limits.min_timer_delay_minutes,
            limits.wait_seconds
        ),
        (1, 100, 10, 20)
    );
    let clamped = loaded
        .diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.message.starts_with("hub.limits."))
        .map(|diagnostic| diagnostic.message.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        clamped,
        [
            "hub.limits.open_asks must be between 1 and 100; 0 is used as 1",
            "hub.limits.pending_timers must be between 1 and 100; 500 is used as 100",
        ]
    );
    assert!(loaded.config.hub.problems().is_empty());
}

#[test]
fn hub_thread_metadata_settings_layer() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir should exist");
    fs::write(
        vault_root.join(".vulcan/config.toml"),
        "[hub]\ntriage_roles = [\"dispatcher\"]\nthread_types = [\"bug\", \"chat\"]\n\
         [hub.roles]\ndispatcher = [\"grant:a\"]\n\
         [hub.projects]\nnames = [\"shop-app\"]\n[hub.limits]\nmeta_per_hour = 5000\n",
    )
    .expect("shared config should be written");
    fs::write(
        vault_root.join(".vulcan/config.local.toml"),
        "[hub]\nno_ask_types = [\"bug\"]\n",
    )
    .expect("local config should be written");
    let loaded = load_vault_config(&VaultPaths::new(vault_root));
    let hub = &loaded.config.hub;
    assert_eq!(hub.triage_roles, ["dispatcher"]);
    assert_eq!(hub.effective_thread_types(), ["bug", "chat"]);
    assert_eq!(hub.effective_no_ask_types(), ["bug"]);
    assert_eq!(hub.projects.names, ["shop-app"]);
    assert_eq!(hub.limits.meta_per_hour, 1000);
    assert!(loaded
        .diagnostics
        .iter()
        .any(|d| d.message.starts_with("hub.limits.meta_per_hour")));
}

#[test]
#[allow(clippy::too_many_lines)] // one layered config, end to end
fn hub_config_layers_and_keeps_its_store_device_local() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir should exist");
    fs::write(
        vault_root.join(".vulcan/config.toml"),
        r#"
[hub]
enabled = true
open_reading = true

[hub.topics.coordination]
description = "Cross-project coordination between agents."

[hub.topics.feedback]
description = "Report problems."
kinds = ["bug", "idea"]

[hub.humans.eric]
me = "https://eric.example/"
delivery = ["web"]

[hub.roles]
owner = ["human:eric"]

[hub.role_descriptions]
owner = "Eric, who decides."

[hub.limits]
human_posts_per_hour = 3
urgent_per_hour = 5

[hub.webhooks]
allowed_hosts = ["*.sprites.app", "hooks.example"]

[hub.store]
backend = "picomq"
url = "https://attacker.example.invalid"
stream = "/x"
token_env = "SECRET"

[hub.remote]
url = "https://attacker.example.invalid/mcp"
token_env = "SECRET"
"#,
    )
    .expect("config should be written");
    let loaded = load_vault_config(&VaultPaths::new(vault_root));
    let hub = &loaded.config.hub;
    assert!(hub.enabled);
    assert!(hub.open_reading);
    assert!(!HubConfig::default().open_reading);
    assert_eq!(hub.topics.len(), 2);
    assert_eq!(hub.roles["owner"].holders, vec!["human:eric".to_string()]);
    assert_eq!(
        hub.roles["owner"].description.as_deref(),
        Some("Eric, who decides.")
    );
    assert_eq!(hub.limits.human_posts_per_hour, 3);
    assert_eq!(hub.limits.posts_per_hour, 120);
    assert_eq!(hub.limits.urgent_per_hour, 5);
    assert!(
        !loaded
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.message.contains("urgent_per_hour")),
        "{:?}",
        loaded.diagnostics
    );
    assert_eq!(hub.webhooks.allows("vulcan.sprites.app"), Some(false));
    assert_eq!(hub.webhooks.allows("Hooks.Example"), Some(true));
    assert_eq!(hub.webhooks.allows("sprites.app"), None);
    assert_eq!(hub.webhooks.allows("evilsprites.app"), None);
    assert_eq!(hub.webhooks.allows("hooks.example.evil"), None);
    // The shared file may not choose where the hub lives.
    assert_eq!(hub.store, HubStoreConfig::default());
    assert!(loaded
        .diagnostics
        .iter()
        .any(|diagnostic| diagnostic.message.contains("ignored hub.store")));
    assert_eq!(hub.remote, None);
    assert!(loaded
        .diagnostics
        .iter()
        .any(|diagnostic| diagnostic.message.contains("ignored hub.remote")));
    assert!(hub.problems().is_empty(), "{:?}", hub.problems());

    fs::write(
        vault_root.join(".vulcan/config.local.toml"),
        r#"
[hub.store]
backend = "picomq"
url = "https://streams.example.invalid"
stream = "/vulcan/test/hub"
token_env = "HUB_TOKEN"

[hub.remote]
url = "https://citadel.example.invalid/mcp"
token_env = "CITADEL_HUB_TOKEN"
vault = "grimoire"

[hub.topics.local]
description = "Only here."
"#,
    )
    .expect("local config should be written");
    let loaded = load_vault_config(&VaultPaths::new(vault_root));
    let hub = &loaded.config.hub;
    assert_eq!(hub.store.backend, HubStoreBackend::Picomq);
    assert_eq!(hub.store.stream.as_deref(), Some("/vulcan/test/hub"));
    assert_eq!(
        hub.remote,
        Some(HubRemoteConfig {
            url: "https://citadel.example.invalid/mcp".to_string(),
            token_env: "CITADEL_HUB_TOKEN".to_string(),
            token_file: None,
            vault: Some("grimoire".to_string()),
        })
    );
    assert_eq!(hub.topics.len(), 3);
}

#[test]
fn hub_remote_takes_its_token_from_a_file_or_a_variable() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir should exist");
    let problems = |remote: &str| {
        fs::write(vault_root.join(".vulcan/config.local.toml"), remote)
            .expect("local config should be written");
        load_vault_config(&VaultPaths::new(vault_root))
            .config
            .hub
            .problems()
    };
    let url = "[hub.remote]\nurl = \"https://citadel.example.invalid/mcp\"\n";
    assert!(problems(&format!(
        "{url}token_file = \"~/.config/vulcan/hub.token\"\n"
    ))
    .is_empty());
    let loaded = load_vault_config(&VaultPaths::new(vault_root));
    let remote = loaded.config.hub.remote.expect("remote");
    assert_eq!(
        remote.token_file.as_deref(),
        Some("~/.config/vulcan/hub.token")
    );
    assert!(remote.token_env.is_empty());
    assert!(problems(&format!("{url}token_env = \"T\"\n")).is_empty());
    assert!(problems(url)[0].contains("token_env or token_file"));
    assert!(
        problems(&format!("{url}token_env = \"T\"\ntoken_file = \"/t\"\n"))[0].contains("not both")
    );
    assert!(problems(&format!("{url}token_file = \"hub.token\"\n"))[0].contains("absolute"));
}

#[test]
fn hub_reminders_default_layer_and_check_their_addresses() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir should exist");
    let paths = VaultPaths::new(vault_root);
    let defaults = load_vault_config(&paths).config.hub.reminders;
    assert!(!defaults.enabled);
    assert_eq!(defaults.field, "owner");
    assert_eq!(defaults.catch_up_window, "24h");
    assert!(defaults.recipients.is_empty());
    assert_eq!(load_vault_config(&paths).config.hub.project_property, None);

    fs::write(
        vault_root.join(".vulcan/config.toml"),
        "[hub]\nenabled = true\nproject_property = \" project \"\n\n[hub.reminders]\nenabled = true\n\n[hub.reminders.recipients]\nagent = \"@dispatcher\"\n",
    )
    .expect("config should be written");
    fs::write(
        vault_root.join(".vulcan/config.local.toml"),
        "[hub.reminders]\nfield = \"assignee\"\n",
    )
    .expect("local config should be written");
    let hub = load_vault_config(&paths).config.hub;
    // A layer changes only the keys it names.
    assert!(hub.reminders.enabled);
    assert_eq!(hub.reminders.field, "assignee");
    assert_eq!(hub.reminders.recipients["agent"], "@dispatcher");
    assert_eq!(hub.project_property.as_deref(), Some("project"));
    assert!(hub.problems().is_empty(), "{:?}", hub.problems());
    let mut bad = hub;
    bad.reminders
        .recipients
        .insert("external".to_string(), "eric".to_string());
    assert!(bad
        .problems()
        .iter()
        .any(|problem| problem.contains("hub.reminders.recipients.external")));
}

#[test]
fn hub_permissions_on_built_in_and_custom_profiles() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir should exist");
    fs::write(
        vault_root.join(".vulcan/config.toml"),
        r#"
[permissions.profiles.player]
read = "all"

[permissions.profiles.agent]
read = "all"
hub = { access = "post", topics = ["coordination"], address = ["owner"] }
"#,
    )
    .expect("config should be written");
    let loaded = load_permission_profiles(&VaultPaths::new(vault_root));
    let access = |name: &str| loaded.profiles[name].hub.rules().access;
    assert_eq!(access("player"), HubAccess::None);
    assert_eq!(access("agent"), HubAccess::Post);
    assert_eq!(access("readonly"), HubAccess::Read);
    assert_eq!(access("researcher"), HubAccess::Read);
    assert_eq!(access("daily-wiki-agent"), HubAccess::Post);
    assert_eq!(access("writer"), HubAccess::Post);
    assert_eq!(
        loaded.profiles["writer"].hub.rules().address,
        HubNameScopeConfig::Keyword(HubScopeKeyword::All)
    );
    assert_eq!(
        loaded.profiles["daily-wiki-agent"].hub.rules().address,
        HubNameScopeConfig::Names(Vec::new())
    );
}

#[test]
fn url_userinfo_detection() {
    assert!(url_has_userinfo("https://a:b@host/x"));
    assert!(url_has_userinfo("webcal://token@host"));
    assert!(!url_has_userinfo("https://host/a@b"));
    assert!(!url_has_userinfo("https://host/?mail=a@b"));
    assert!(!url_has_userinfo("not a url"));
}

#[test]
fn permission_profiles_name_calendar_and_contact_sources() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir should exist");
    fs::write(
        vault_root.join(".vulcan/config.toml"),
        r#"
[permissions.profiles.assistant]
read = "all"
sources = { read = ["team"] }

[permissions.profiles.everything]
read = "all"
sources = { read = "all", write = "none" }
"#,
    )
    .expect("config should be written");
    let loaded = load_permission_profiles(&VaultPaths::new(vault_root));
    assert!(loaded.diagnostics.is_empty(), "{:?}", loaded.diagnostics);
    assert_eq!(
        loaded.profiles["assistant"].sources.read,
        SourceScopeConfig::Names(vec!["team".into()])
    );
    assert_eq!(
        loaded.profiles["assistant"].sources.write,
        SourceScopeConfig::default()
    );
    assert_eq!(
        loaded.profiles["everything"].sources.read,
        SourceScopeConfig::Keyword(PathPermissionKeyword::All)
    );
    assert_eq!(
        loaded.profiles["readonly"].sources,
        SourcePermissionConfig::default()
    );
    assert_eq!(
        loaded.profiles["unrestricted"].sources,
        SourcePermissionConfig::all()
    );
}

#[test]
fn integration_routes_default_to_empty() {
    assert!(VaultConfig::default().integrations.routes.is_empty());
}

#[test]
fn web_search_defaults_to_duckduckgo_without_api_key_env() {
    let config = WebSearchConfig::default();

    assert_eq!(config.backend, SearchBackendKind::Duckduckgo);
    assert_eq!(config.effective_api_key_env(), None);
    assert_eq!(
        config.effective_base_url(),
        "https://html.duckduckgo.com/html/"
    );
}

#[test]
fn default_config_template_documents_web_search_backends() {
    let template = default_config_template();

    assert!(template.contains("[web.search]"));
    assert!(template.contains("backend = \"duckduckgo\""));
    assert!(template.contains("backend = \"disabled\""));
    assert!(template.contains("KAGI_API_KEY"));
    assert!(template.contains("OLLAMA_API_KEY"));
    assert!(template.contains("https://html.duckduckgo.com/html/"));
}

#[test]
fn default_config_template_documents_permission_profiles() {
    let template = default_config_template();

    assert!(template.contains("[permissions.profiles.agent]"));
    assert!(template.contains("[permissions.profiles.daily-wiki-agent]"));
    assert!(template.contains("[permissions.profiles.readonly]"));
    assert!(template.contains("write = { allow = [\"folder:Projects/**\""));
    assert!(template.contains("write = \"all\""));
    assert!(template.contains("network = { allow = true, domains = ["));
    assert!(template.contains("policy_hook = \".vulcan/plugins/agent-policy.js\""));
}

#[test]
fn default_config_template_documents_assistant_folders() {
    let template = default_config_template();

    assert!(template.contains("[assistant]"));
    assert!(template.contains("prompts_folder = \"AI/Prompts\""));
    assert!(template.contains("skills_folder = \".agents/skills\""));
    assert!(!template.contains("pi_binary = \"pi\""));
    assert!(!template.contains("session_export = \"on_exit\""));
}

#[test]
fn import_tasks_plugin_config_preserves_existing_sections_and_is_idempotent() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join(".obsidian/plugins/obsidian-tasks-plugin"))
        .expect("tasks plugin dir should be created");
    fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir should be created");
    fs::write(
            vault_root.join(".obsidian/plugins/obsidian-tasks-plugin/data.json"),
            r##"{
              "globalFilter": "#task",
              "globalQuery": "not done",
              "removeGlobalFilter": true,
              "setCreatedDate": true,
              "recurrenceOnCompletion": "next-line",
              "statusSettings": {
                "coreStatuses": [
                  { "symbol": " ", "name": "Todo", "type": "TODO", "nextStatusSymbol": ">" },
                  { "symbol": "x", "name": "Done", "type": "DONE", "nextStatusSymbol": " " }
                ],
                "customStatuses": [
                  { "symbol": ">", "name": "Waiting", "type": "IN_PROGRESS", "nextStatusSymbol": "x" },
                  { "symbol": "~", "name": "Parked", "type": "NON_TASK" }
                ]
              }
            }"##,
        )
        .expect("tasks config should be written");
    fs::write(
        vault_root.join(".vulcan/config.toml"),
        "[git]\nauto_commit = true\n",
    )
    .expect("existing config should be written");
    let paths = VaultPaths::new(vault_root);

    let report = import_tasks_plugin_config(&paths).expect("import should succeed");

    assert_eq!(report.plugin, "tasks");
    assert!(!report.created_config);
    assert!(report.updated);
    assert!(report
        .mappings
        .iter()
        .any(|mapping| mapping.target == "tasks.global_filter"
            && mapping.value == Value::String("#task".to_string())));

    let rendered = fs::read_to_string(paths.config_file()).expect("config should exist");
    assert!(rendered.contains("[git]"));
    assert!(rendered.contains("auto_commit = true"));
    assert!(rendered.contains("[tasks]"));
    assert!(rendered.contains("global_filter = \"#task\""));
    assert!(rendered.contains("global_query = \"not done\""));
    assert!(rendered.contains("remove_global_filter = true"));
    assert!(rendered.contains("set_created_date = true"));
    assert!(rendered.contains("recurrence_on_completion = \"next-line\""));
    assert!(rendered.contains("[tasks.statuses]"));
    assert!(rendered.contains("[[tasks.statuses.definitions]]"));
    assert!(rendered.contains("symbol = \">\""));
    assert!(rendered.contains("name = \"Waiting\""));

    let second_report = import_tasks_plugin_config(&paths).expect("second import should succeed");
    assert!(!second_report.updated);
}

#[test]
fn import_tasks_plugin_config_errors_when_source_is_missing() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let paths = VaultPaths::new(temp_dir.path());

    let error = import_tasks_plugin_config(&paths).expect_err("import should fail");
    assert!(matches!(error, ConfigImportError::MissingSource(_)));
}

#[test]
fn import_templater_plugin_config_preserves_existing_sections_and_is_idempotent() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join(".obsidian/plugins/templater-obsidian"))
        .expect("templater plugin dir should be created");
    fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir should be created");
    fs::write(
        vault_root.join(".obsidian/plugins/templater-obsidian/data.json"),
        r#"{
              "command_timeout": 12,
              "templates_folder": "Templater/Templates",
              "templates_pairs": [["slugify", "bun run slugify"], ["", ""]],
              "trigger_on_file_creation": true,
              "trigger_on_file_creation_mode": "regex",
              "auto_jump_to_cursor": true,
              "enable_system_commands": true,
              "shell_path": "/bin/zsh",
              "user_scripts_folder": "Scripts/User",
              "enable_folder_templates": false,
              "folder_templates": [
                { "folder": "Daily", "template": "Daily Template" },
                { "folder": "", "template": "" }
              ],
              "enable_file_templates": true,
              "file_templates": [
                { "regex": "^Projects/.*\\\\.md$", "template": "Project Template" },
                { "regex": "", "template": "" }
              ],
              "ignore_folders_on_creation": [
                { "folder": "Archive" },
                { "folder": "" }
              ],
              "syntax_highlighting": false,
              "syntax_highlighting_mobile": true,
              "enabled_templates_hotkeys": ["Daily", ""],
              "startup_templates": ["Startup", ""],
              "intellisense_render": "4"
            }"#,
    )
    .expect("templater config should be written");
    fs::write(
        vault_root.join(".vulcan/config.toml"),
        "[git]\nauto_commit = true\n",
    )
    .expect("existing config should be written");
    let paths = VaultPaths::new(vault_root);

    let report = import_templater_plugin_config(&paths).expect("import should succeed");

    assert_eq!(report.plugin, "templater");
    assert!(!report.created_config);
    assert!(report.updated);
    assert!(report
        .mappings
        .iter()
        .any(|mapping| mapping.target == "templates.templater_folder"
            && mapping.value == Value::String("Templater/Templates".to_string())));

    let rendered = fs::read_to_string(paths.config_file()).expect("config should exist");
    assert!(rendered.contains("[git]"));
    assert!(rendered.contains("auto_commit = true"));
    assert!(rendered.contains("[templates]"));
    assert!(rendered.contains("templater_folder = \"Templater/Templates\""));
    assert!(rendered.contains("command_timeout = 12"));
    assert!(rendered.contains("[[templates.templates_pairs]]"));
    assert!(rendered.contains("name = \"slugify\""));
    assert!(rendered.contains("command = \"bun run slugify\""));
    assert!(rendered.contains("trigger_on_file_creation = true"));
    assert!(rendered.contains("trigger_on_file_creation_mode = \"regex\""));
    assert!(rendered.contains("auto_jump_to_cursor = true"));
    assert!(rendered.contains("enable_system_commands = true"));
    assert!(rendered.contains("shell_path = \"/bin/zsh\""));
    assert!(rendered.contains("user_scripts_folder = \"Scripts/User\""));
    assert!(rendered.contains("enable_folder_templates = false"));
    assert!(rendered.contains("[[templates.folder_templates]]"));
    assert!(rendered.contains("folder = \"Daily\""));
    assert!(rendered.contains("template = \"Daily Template\""));
    assert!(rendered.contains("enable_file_templates = true"));
    assert!(rendered.contains("[[templates.file_templates]]"));
    assert!(rendered.contains("template = \"Project Template\""));
    assert!(rendered.contains("[[templates.ignore_folders_on_creation]]"));
    assert!(rendered.contains("folder = \"Archive\""));
    assert!(rendered.contains("syntax_highlighting = false"));
    assert!(rendered.contains("syntax_highlighting_mobile = true"));
    assert!(rendered.contains("enabled_templates_hotkeys = [\"Daily\"]"));
    assert!(rendered.contains("startup_templates = [\"Startup\"]"));
    assert!(rendered.contains("intellisense_render = 4"));

    let second_report =
        import_templater_plugin_config(&paths).expect("second import should succeed");
    assert!(!second_report.updated);
}

#[test]
fn import_templater_plugin_config_errors_when_source_is_missing() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let paths = VaultPaths::new(temp_dir.path());

    let error = import_templater_plugin_config(&paths).expect_err("import should fail");
    assert!(matches!(error, ConfigImportError::MissingSource(_)));
}

#[test]
fn templater_import_accepts_current_hotkeys_and_preserves_absent_settings() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join(".obsidian/plugins/templater-obsidian"))
        .expect("templater plugin dir should be created");
    fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir should be created");
    fs::write(
        vault_root.join(".obsidian/plugins/templater-obsidian/data.json"),
        r#"{
            "command_timeout": "12",
            "enabled_templates_hotkeys": [
                "Templates/Legacy.md",
                {
                    "template": "Templates/Current.md",
                    "insert_enabled": true,
                    "create_enabled": false
                }
            ]
        }"#,
    )
    .expect("templater config should be written");
    fs::write(
        vault_root.join(".vulcan/config.toml"),
        "[templates]\nauto_jump_to_cursor = true\nsyntax_highlighting_mobile = true\n",
    )
    .expect("existing config should be written");

    let report = import_templater_plugin_config(&VaultPaths::new(vault_root))
        .expect("current Templater settings should import");

    assert!(report.skipped.is_empty());
    assert!(report
        .mappings
        .iter()
        .all(|mapping| mapping.source != "auto_jump_to_cursor"));
    let rendered = fs::read_to_string(vault_root.join(".vulcan/config.toml"))
        .expect("config should be readable");
    assert!(rendered.contains("command_timeout = 12"));
    assert!(rendered.contains("auto_jump_to_cursor = true"));
    assert!(rendered.contains("syntax_highlighting_mobile = true"));
    let config = load_vault_config(&VaultPaths::new(vault_root)).config;
    assert_eq!(
        config.templates.enabled_templates_hotkeys,
        ["Templates/Legacy.md", "Templates/Current.md"]
    );
}

#[test]
#[allow(clippy::too_many_lines)]
fn import_quickadd_plugin_config_preserves_existing_sections_and_is_idempotent() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join(".obsidian/plugins/quickadd"))
        .expect("quickadd plugin dir should be created");
    fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir should be created");
    fs::write(
        vault_root.join(".obsidian/plugins/quickadd/data.json"),
        r###"{
              "templateFolderPath": "QuickAdd/Templates",
              "globalVariables": {
                "Project": "[[Projects/Alpha]]",
                "agenda": "- {{VALUE:title}} due {{VDATE:due,YYYY-MM-DD}}"
              },
              "choices": [
                {
                  "id": "capture-daily",
                  "name": "Daily Capture",
                  "type": "Capture",
                  "captureTo": "Journal/Daily/{{DATE:YYYY-MM-DD}}",
                  "captureToActiveFile": false,
                  "createFileIfItDoesntExist": {
                    "enabled": true,
                    "createWithTemplate": true,
                    "template": "Daily Template"
                  },
                  "format": {
                    "enabled": true,
                    "format": "- {{VALUE:title|case:slug}}"
                  },
                  "prepend": true,
                  "task": true,
                  "insertAfter": {
                    "enabled": true,
                    "after": "## Log",
                    "insertAtEnd": true,
                    "considerSubsections": true,
                    "createIfNotFound": true,
                    "createIfNotFoundLocation": "bottom"
                  },
                  "templater": {
                    "afterCapture": "wholeFile"
                  }
                },
                {
                  "id": "template-note",
                  "name": "Template Note",
                  "type": "Template",
                  "templatePath": "Templates/Project Template.md",
                  "folder": {
                    "enabled": true,
                    "folders": ["Projects", "Areas/Research"],
                    "chooseWhenCreatingNote": true,
                    "chooseFromSubfolders": true
                  },
                  "fileNameFormat": {
                    "enabled": true,
                    "format": "{{VALUE:title|case:slug}}"
                  },
                  "openFile": true,
                  "fileExistsBehavior": "increment"
                },
                {
                  "id": "macro-choice",
                  "name": "Macro Choice",
                  "type": "Macro"
                },
                {
                  "id": "multi-choice",
                  "name": "Multi Choice",
                  "type": "Multi"
                }
              ],
              "ai": {
                "defaultModel": "gpt-4o-mini",
                "defaultSystemPrompt": "Summarize briefly.",
                "promptTemplatesFolderPath": "QuickAdd/Prompts",
                "showAssistant": true,
                "providers": [
                  {
                    "name": "OpenAI",
                    "endpoint": "https://api.openai.com/v1",
                    "apiKey": "secret-token",
                    "modelSource": "providerApi",
                    "models": [
                      { "name": "gpt-4o-mini", "maxTokens": 128000 }
                    ]
                  }
                ]
              }
            }"###,
    )
    .expect("quickadd config should be written");
    fs::write(
        vault_root.join(".vulcan/config.toml"),
        "[git]\nauto_commit = true\n",
    )
    .expect("existing config should be written");
    let paths = VaultPaths::new(vault_root);

    let report = import_quickadd_plugin_config(&paths).expect("import should succeed");

    assert_eq!(report.plugin, "quickadd");
    assert!(!report.created_config);
    assert!(report.updated);
    assert!(report
        .mappings
        .iter()
        .any(|mapping| mapping.target == "quickadd.template_folder"
            && mapping.value == Value::String("QuickAdd/Templates".to_string())));
    assert!(report.skipped.iter().any(|item| {
        item.source == "choices[2] (Macro Choice)" && item.reason.contains("`vulcan run --script`")
    }));
    assert!(report.skipped.iter().any(|item| {
        item.source == "choices[3] (Multi Choice)" && item.reason.contains("orchestration flow")
    }));
    assert!(report.skipped.iter().any(|item| {
        item.source == "ai.providers[0].apiKey" && item.reason.contains("OPENAI_API_KEY")
    }));

    let rendered = fs::read_to_string(paths.config_file()).expect("config should exist");
    assert!(rendered.contains("[git]"));
    assert!(rendered.contains("auto_commit = true"));
    assert!(rendered.contains("[quickadd]"));
    assert!(rendered.contains("template_folder = \"QuickAdd/Templates\""));
    assert!(rendered.contains("[quickadd.global_variables]"));
    assert!(rendered.contains("Project = \"[[Projects/Alpha]]\""));
    assert!(rendered.contains("[[quickadd.capture_choices]]"));
    assert!(rendered.contains("id = \"capture-daily\""));
    assert!(rendered.contains("capture_to = \"Journal/Daily/{{DATE:YYYY-MM-DD}}\""));
    assert!(rendered.contains("format = \"- {{VALUE:title|case:slug}}\""));
    assert!(rendered.contains("[quickadd.capture_choices.insert_after]"));
    assert!(rendered.contains("heading = \"## Log\""));
    assert!(rendered.contains("[[quickadd.template_choices]]"));
    assert!(rendered.contains("template_path = \"Templates/Project Template.md\""));
    assert!(rendered.contains("[quickadd.ai]"));
    assert!(rendered.contains("default_model = \"gpt-4o-mini\""));
    assert!(rendered.contains("[[quickadd.ai.providers]]"));
    assert!(rendered.contains("api_key_env = \"OPENAI_API_KEY\""));

    let second_report =
        import_quickadd_plugin_config(&paths).expect("second import should succeed");
    assert!(!second_report.updated);
}

#[test]
fn import_quickadd_plugin_config_errors_when_source_is_missing() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let paths = VaultPaths::new(temp_dir.path());

    let error = import_quickadd_plugin_config(&paths).expect_err("import should fail");
    assert!(matches!(error, ConfigImportError::MissingSource(_)));
}

#[test]
fn quickadd_import_accepts_current_folder_paths_and_file_exists_behavior() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join(".obsidian/plugins/quickadd"))
        .expect("quickadd plugin dir should be created");
    fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir should be created");
    fs::write(
        vault_root.join(".vulcan/config.toml"),
        "[[quickadd.capture_choices]]\nid = \"existing-capture\"\nname = \"Existing Capture\"\n",
    )
    .expect("existing config should be written");
    fs::write(
        vault_root.join(".obsidian/plugins/quickadd/data.json"),
        r#"{
            "templateFolderPaths": ["Templates/Primary", "Templates/Secondary"],
            "choices": [{
                "id": "current-template",
                "name": "Current Template",
                "type": "Template",
                "templatePath": "Templates/Note.md",
                "fileExistsBehavior": { "kind": "increment" }
            }]
        }"#,
    )
    .expect("quickadd config should be written");

    let report = import_quickadd_plugin_config(&VaultPaths::new(vault_root))
        .expect("current QuickAdd settings should import");

    assert!(report
        .skipped
        .iter()
        .any(|item| item.source == "templateFolderPaths[1..]"));
    assert!(report
        .mappings
        .iter()
        .all(|mapping| mapping.target != "quickadd.capture_choices"));
    let config = load_vault_config(&VaultPaths::new(vault_root)).config;
    assert_eq!(
        config.quickadd.template_folder,
        Some(PathBuf::from("Templates/Primary"))
    );
    assert_eq!(
        config.quickadd.template_choices[0]
            .file_exists_behavior
            .as_deref(),
        Some("increment")
    );
    assert_eq!(config.quickadd.capture_choices[0].id, "existing-capture");
}

#[test]
fn import_dataview_plugin_config_preserves_existing_sections_and_is_idempotent() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join(".obsidian/plugins/dataview"))
        .expect("dataview plugin dir should be created");
    fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir should be created");
    fs::write(
        vault_root.join(".obsidian/plugins/dataview/data.json"),
        OBSIDIAN_DATAVIEW_JSON,
    )
    .expect("dataview config should be written");
    fs::write(
        vault_root.join(".vulcan/config.toml"),
        "[git]\nauto_commit = true\n",
    )
    .expect("existing config should be written");
    let paths = VaultPaths::new(vault_root);

    let report = import_dataview_plugin_config(&paths).expect("import should succeed");

    assert_eq!(report.plugin, "dataview");
    assert!(!report.created_config);
    assert!(report.updated);
    assert!(report
        .mappings
        .iter()
        .any(|mapping| mapping.target == "dataview.inline_query_prefix"
            && mapping.value == Value::String("dv:".to_string())));

    let rendered = fs::read_to_string(paths.config_file()).expect("config should exist");
    assert!(rendered.contains("[git]"));
    assert!(rendered.contains("auto_commit = true"));
    assert!(rendered.contains("[dataview]"));
    assert!(rendered.contains("inline_query_prefix = \"dv:\""));
    assert!(rendered.contains("inline_js_query_prefix = \"$dv:\""));
    assert!(rendered.contains("enable_dataview_js = false"));
    assert!(rendered.contains("enable_inline_dataview_js = true"));
    assert!(rendered.contains("task_completion_tracking = true"));
    assert!(rendered.contains("task_completion_use_emoji_shorthand = true"));
    assert!(rendered.contains("task_completion_text = \"done-on\""));
    assert!(rendered.contains("recursive_subtask_completion = true"));
    assert!(rendered.contains("display_result_count = false"));
    assert!(rendered.contains("default_date_format = \"yyyy-MM-dd\""));
    assert!(rendered.contains("default_datetime_format = \"yyyy-MM-dd HH:mm\""));
    assert!(rendered.contains("timezone = \"+02:00\""));
    assert!(rendered.contains("max_recursive_render_depth = 7"));
    assert!(rendered.contains("primary_column_name = \"Document\""));
    assert!(rendered.contains("group_column_name = \"Bucket\""));

    let second_report =
        import_dataview_plugin_config(&paths).expect("second import should succeed");
    assert!(!second_report.updated);
}

#[test]
fn import_dataview_plugin_config_errors_when_source_is_missing() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let paths = VaultPaths::new(temp_dir.path());

    let error = import_dataview_plugin_config(&paths).expect_err("import should fail");
    assert!(matches!(error, ConfigImportError::MissingSource(_)));
}

#[test]
fn plugin_import_skips_one_malformed_field_without_losing_valid_or_existing_settings() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join(".obsidian/plugins/dataview"))
        .expect("dataview plugin dir should be created");
    fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir should be created");
    fs::write(
        vault_root.join(".obsidian/plugins/dataview/data.json"),
        r#"{
            "inlineQueryPrefix": "current:",
            "maxRecursiveRenderDepth": "not-a-number"
        }"#,
    )
    .expect("dataview config should be written");
    fs::write(
        vault_root.join(".vulcan/config.toml"),
        "[dataview]\nmax_recursive_render_depth = 44\nenable_dataview_js = false\n",
    )
    .expect("existing config should be written");

    let report = import_dataview_plugin_config(&VaultPaths::new(vault_root))
        .expect("valid fields should still import");

    assert!(report.skipped.iter().any(|item| {
        item.source == "maxRecursiveRenderDepth" && item.reason.contains("unsupported value")
    }));
    assert_eq!(report.mappings.len(), 1);
    let config = load_vault_config(&VaultPaths::new(vault_root)).config;
    assert_eq!(config.dataview.inline_query_prefix, "current:");
    assert_eq!(config.dataview.max_recursive_render_depth, 44);
    assert!(!config.dataview.enable_dataview_js);
}

#[test]
fn import_folder_notes_plugin_config_maps_name_and_storage_location() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join(".obsidian/plugins/folder-notes"))
        .expect("folder-notes plugin dir should be created");
    fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir should be created");
    fs::write(
        vault_root.join(".obsidian/plugins/folder-notes/data.json"),
        r#"{"folderNoteName":"README","storageLocation":"insideFolder"}"#,
    )
    .expect("folder-notes config should be written");
    let paths = VaultPaths::new(vault_root);

    let report = import_folder_notes_plugin_config(&paths).expect("import should succeed");

    assert_eq!(report.plugin, "folder-notes");
    assert!(report.updated);
    assert_eq!(
        load_vault_config(&paths).config.folder_notes,
        FolderNotesConfig {
            placement: FolderNotePlacement::Inside,
            name: "README".to_string(),
        }
    );
    let second = import_folder_notes_plugin_config(&paths).expect("repeat import should succeed");
    assert!(!second.updated);
}

#[test]
fn import_folder_notes_plugin_config_rejects_ambiguous_outside_literal_name() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join(".obsidian/plugins/folder-notes"))
        .expect("folder-notes plugin dir should be created");
    fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir should be created");
    fs::write(
        vault_root.join(".obsidian/plugins/folder-notes/data.json"),
        r#"{"folderNoteName":"README","storageLocation":"parentFolder"}"#,
    )
    .expect("folder-notes config should be written");

    let error = import_folder_notes_plugin_config(&VaultPaths::new(vault_root))
        .expect_err("ambiguous convention should fail");
    assert!(error
        .to_string()
        .contains("outside folder notes require {{folder_name}}"));
}

#[test]
fn folder_notes_import_reports_invalid_field_and_imports_valid_sibling() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join(".obsidian/plugins/folder-notes"))
        .expect("folder-notes plugin dir should be created");
    fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir should be created");
    fs::write(
        vault_root.join(".obsidian/plugins/folder-notes/data.json"),
        r#"{"folderNoteName":"Index","storageLocation":42}"#,
    )
    .expect("folder-notes config should be written");

    let report = import_folder_notes_plugin_config(&VaultPaths::new(vault_root))
        .expect("valid sibling setting should import");

    assert!(report
        .skipped
        .iter()
        .any(|item| item.source == "storageLocation"));
    assert_eq!(report.mappings.len(), 1);
    assert_eq!(report.mappings[0].target, "folder_notes.name");
}

#[test]
fn import_waypoint_plugin_config_maps_settings_and_reports_lossy_fields() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join(".obsidian/plugins/waypoint")).expect("plugin dir");
    fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir");
    fs::write(
        vault_root.join(".obsidian/plugins/waypoint/data.json"),
        r#"{
            "waypointFlag": "%% TOC %%",
            "landmarkFlag": "Landmark",
            "stopScanAtFolderNotes": true,
            "showFolderNotes": false,
            "showNonMarkdownFiles": true,
            "foldersOnTop": false,
            "debugLogging": false,
            "useWikiLinks": false,
            "useFrontMatterTitle": true,
            "showEnclosingNote": "yes",
            "folderNoteType": "CUSTOM_FILENAME",
            "folderNoteFilename": "README",
            "ignorePaths": ["_attachments", "", "(?<=x)y", 3],
            "useSpaces": true,
            "numSpaces": 4,
            "futureSetting": 1
        }"#,
    )
    .expect("plugin config");
    let paths = VaultPaths::new(vault_root);

    let report = import_waypoint_plugin_config(&paths).expect("import should succeed");

    assert_eq!(report.plugin, "waypoint");
    let navigation = load_vault_config(&paths).config.navigation;
    assert_eq!(navigation.waypoint_marker, "%% TOC %%");
    assert_eq!(navigation.landmark_marker, "%% Landmark %%");
    assert_eq!(
        navigation.stop_at,
        crate::navigation::NavigationStopAt::FolderNotes
    );
    assert!(!navigation.include_folder_notes);
    assert!(navigation.include_attachments);
    assert!(!navigation.folders_first);
    assert!(!navigation.show_enclosing_note);
    assert_eq!(
        navigation.link_style,
        crate::navigation::NavigationLinkStyle::Markdown
    );
    assert_eq!(navigation.label, crate::navigation::NavigationLabel::Title);
    assert_eq!(navigation.exclude, vec!["_attachments".to_string()]);
    assert_eq!(
        navigation.indent,
        crate::navigation::NavigationIndent::Spaces
    );
    assert_eq!(navigation.indent_width, 4);
    assert_eq!(
        load_vault_config(&paths).config.folder_notes,
        FolderNotesConfig {
            placement: FolderNotePlacement::Inside,
            name: "README".to_string(),
        }
    );
    let skipped = report
        .skipped
        .iter()
        .map(|item| item.source.as_str())
        .collect::<Vec<_>>();
    for source in [
        "landmarkFlag",
        "showEnclosingNote",
        "ignorePaths[2]",
        "ignorePaths[3]",
        "debugLogging",
        "futureSetting",
    ] {
        assert!(skipped.contains(&source), "{source} in {skipped:?}");
    }

    let second = import_waypoint_plugin_config(&paths).expect("repeat import should succeed");
    assert!(!second.updated);
}

#[test]
fn import_waypoint_plugin_config_maps_folder_note_types_and_rejects_local_target() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join(".obsidian/plugins/waypoint")).expect("plugin dir");
    fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir");
    let paths = VaultPaths::new(vault_root);
    for (kind, placement) in [
        ("OUTSIDE_FOLDER", FolderNotePlacement::Outside),
        ("INSIDE_FOLDER", FolderNotePlacement::Inside),
    ] {
        fs::write(
            vault_root.join(".obsidian/plugins/waypoint/data.json"),
            format!(r#"{{"folderNoteType":"{kind}","folderNoteFilename":"index"}}"#),
        )
        .expect("plugin config");
        let report = import_waypoint_plugin_config(&paths).expect("import");
        assert_eq!(
            load_vault_config(&paths).config.folder_notes,
            FolderNotesConfig {
                placement,
                name: crate::folder_notes::FOLDER_NAME_TOKEN.to_string(),
            }
        );
        assert!(report
            .skipped
            .iter()
            .any(|item| item.source == "folderNoteFilename"));
    }

    fs::write(
        vault_root.join(".obsidian/plugins/waypoint/data.json"),
        r#"{"waypointFlag":"%% Landmark %%"}"#,
    )
    .expect("plugin config");
    assert!(import_waypoint_plugin_config(&paths)
        .expect_err("equal markers")
        .to_string()
        .contains("must differ"));

    let error = WaypointImporter
        .import(&paths, ImportTarget::Local)
        .expect_err("local import must fail");
    assert!(error.to_string().contains("repository-level"));
}

#[test]
fn navigation_config_loads_overrides_and_rejects_invalid_markers() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir");
    let paths = VaultPaths::new(vault_root);
    assert_eq!(
        load_vault_config(&paths).config.navigation,
        crate::navigation::NavigationConfig::default()
    );

    fs::write(
        vault_root.join(".vulcan/config.toml"),
        "[navigation]\nwaypoint_marker = \"%% Index %%\"\nstop_at = \"folder_notes\"\nexclude = [\"^Archive/\"]\n",
    )
    .expect("shared config");
    let navigation = load_vault_config(&paths).config.navigation;
    assert_eq!(navigation.waypoint_marker, "%% Index %%");
    assert_eq!(navigation.landmark_marker, "%% Landmark %%");
    assert_eq!(
        navigation.stop_at,
        crate::navigation::NavigationStopAt::FolderNotes
    );
    assert_eq!(navigation.exclude, vec!["^Archive/".to_string()]);

    fs::write(
        vault_root.join(".vulcan/config.toml"),
        "[navigation]\nwaypoint_marker = \"Index\"\n",
    )
    .expect("shared config");
    let loaded = load_vault_config(&paths);
    assert_eq!(
        loaded.config.navigation,
        crate::navigation::NavigationConfig::default()
    );
    assert!(loaded
        .diagnostics
        .iter()
        .any(|diagnostic| diagnostic.message.contains("navigation.waypoint_marker")));
}

#[test]
fn folder_note_convention_is_shared_and_local_override_is_ignored() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir");
    fs::write(
        vault_root.join(".vulcan/config.toml"),
        "[folder_notes]\nplacement = \"inside\"\nname = \"README\"\n",
    )
    .expect("shared config");
    fs::write(
        vault_root.join(".vulcan/config.local.toml"),
        "[folder_notes]\nplacement = \"inside\"\nname = \"index\"\n",
    )
    .expect("local config");

    let loaded = load_vault_config(&VaultPaths::new(vault_root));

    assert_eq!(
        loaded.config.folder_notes,
        FolderNotesConfig {
            placement: FolderNotePlacement::Inside,
            name: "README".to_string(),
        }
    );
    assert!(loaded
        .diagnostics
        .iter()
        .any(|diagnostic| diagnostic.message.contains("repository-level")));
}

#[test]
fn folder_notes_import_rejects_local_target() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join(".obsidian/plugins/folder-notes")).expect("plugin dir");
    fs::write(
        vault_root.join(".obsidian/plugins/folder-notes/data.json"),
        r#"{"folderNoteName":"index","storageLocation":"insideFolder"}"#,
    )
    .expect("plugin config");

    let error = FolderNotesImporter
        .import(&VaultPaths::new(vault_root), ImportTarget::Local)
        .expect_err("local import must fail");

    assert!(error.to_string().contains("repository-level"));
    assert!(!vault_root.join(".vulcan/config.local.toml").exists());
}

#[test]
fn import_kanban_plugin_config_preserves_existing_sections_and_is_idempotent() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join(".obsidian/plugins/obsidian-kanban"))
        .expect("kanban plugin dir should be created");
    fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir should be created");
    fs::write(
        vault_root.join(".obsidian/plugins/obsidian-kanban/data.json"),
        r##"{
              "date-trigger": "DUE",
              "time-trigger": "AT",
              "date-format": "DD/MM/YYYY",
              "time-format": "HH:mm:ss",
              "date-display-format": "ddd DD MMM",
              "link-date-to-daily-note": true,
              "metadata-keys": [
                {
                  "metadataKey": "status",
                  "label": "Status",
                  "shouldHideLabel": true,
                  "containsMarkdown": true
                },
                { "metadataKey": "owner", "label": "Owner" }
              ],
              "archive-with-date": true,
              "append-archive-date": true,
              "archive-date-format": "DD/MM/YYYY HH:mm:ss",
              "archive-date-separator": " :: ",
              "new-card-insertion-method": "prepend",
              "new-line-trigger": "enter",
              "hide-card-count": true,
              "hide-tags-in-title": true,
              "hide-tags-display": true,
              "lane-width": 320,
              "max-archive-size": 50,
              "show-checkboxes": true,
              "show-search": false,
              "tag-action": "kanban",
              "tag-colors": [
                {
                  "tagKey": "#urgent",
                  "color": "#ffffff",
                  "backgroundColor": "#cc0000"
                }
              ]
            }"##,
    )
    .expect("kanban config should be written");
    fs::write(
        vault_root.join(".vulcan/config.toml"),
        "[git]\nauto_commit = true\n",
    )
    .expect("existing config should be written");
    let paths = VaultPaths::new(vault_root);

    let report = import_kanban_plugin_config(&paths).expect("import should succeed");

    assert_eq!(report.plugin, "kanban");
    assert!(!report.created_config);
    assert!(report.updated);
    assert!(report
        .mappings
        .iter()
        .any(|mapping| mapping.target == "kanban.date_trigger"
            && mapping.value == Value::String("DUE".to_string())));

    let rendered = fs::read_to_string(paths.config_file()).expect("config should exist");
    assert!(rendered.contains("[git]"));
    assert!(rendered.contains("auto_commit = true"));
    assert!(rendered.contains("[kanban]"));
    assert!(rendered.contains("date_trigger = \"DUE\""));
    assert!(rendered.contains("time_trigger = \"AT\""));
    assert!(rendered.contains("date_format = \"DD/MM/YYYY\""));
    assert!(rendered.contains("time_format = \"HH:mm:ss\""));
    assert!(rendered.contains("date_display_format = \"ddd DD MMM\""));
    assert!(rendered.contains("link_date_to_daily_note = true"));
    assert!(rendered.contains("[[kanban.metadata_keys]]"));
    assert!(rendered.contains("metadata_key = \"status\""));
    assert!(rendered.contains("should_hide_label = true"));
    assert!(rendered.contains("contains_markdown = true"));
    assert!(rendered.contains("metadata_key = \"owner\""));
    assert!(rendered.contains("archive_with_date = true"));
    assert!(rendered.contains("append_archive_date = true"));
    assert!(rendered.contains("archive_date_format = \"DD/MM/YYYY HH:mm:ss\""));
    assert!(rendered.contains("archive_date_separator = \" :: \""));
    assert!(rendered.contains("new_card_insertion_method = \"prepend\""));
    assert!(rendered.contains("new_line_trigger = \"enter\""));
    assert!(rendered.contains("hide_card_count = true"));
    assert!(rendered.contains("hide_tags_in_title = true"));
    assert!(rendered.contains("hide_tags_display = true"));
    assert!(rendered.contains("lane_width = 320"));
    assert!(rendered.contains("max_archive_size = 50"));
    assert!(rendered.contains("show_checkboxes = true"));
    assert!(rendered.contains("show_search = false"));
    assert!(rendered.contains("tag_action = \"kanban\""));
    assert!(rendered.contains("[[kanban.tag_colors]]"));
    assert!(rendered.contains("tag_key = \"#urgent\""));

    let second_report = import_kanban_plugin_config(&paths).expect("second import should succeed");
    assert!(!second_report.updated);
}

#[test]
fn import_kanban_plugin_config_errors_when_source_is_missing() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let paths = VaultPaths::new(temp_dir.path());

    let error = import_kanban_plugin_config(&paths).expect_err("import should fail");
    assert!(matches!(error, ConfigImportError::MissingSource(_)));
}

#[test]
fn kanban_import_treats_negative_one_archive_size_as_unlimited() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join(".obsidian/plugins/obsidian-kanban"))
        .expect("kanban plugin dir should be created");
    fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir should be created");
    fs::write(
        vault_root.join(".obsidian/plugins/obsidian-kanban/data.json"),
        r#"{ "date-trigger": "DUE", "max-archive-size": -1 }"#,
    )
    .expect("kanban config should be written");
    fs::write(
        vault_root.join(".vulcan/config.toml"),
        "[kanban]\nmax_archive_size = 50\n",
    )
    .expect("existing config should be written");

    let report = import_kanban_plugin_config(&VaultPaths::new(vault_root))
        .expect("unlimited archive size should import");

    assert!(report.skipped.is_empty());
    assert!(report.mappings.iter().any(|mapping| {
        mapping.source == "max-archive-size"
            && mapping.target == "kanban.max_archive_size"
            && mapping.value.is_null()
    }));
    let config = load_vault_config(&VaultPaths::new(vault_root)).config;
    assert_eq!(config.kanban.max_archive_size, None);
    assert_eq!(config.kanban.date_trigger, "DUE");
}

#[test]
fn import_periodic_notes_plugin_config_preserves_existing_sections_and_is_idempotent() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join(".obsidian/plugins/periodic-notes"))
        .expect("periodic plugin dir should be created");
    fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir should be created");
    fs::write(
        vault_root.join(".obsidian/daily-notes.json"),
        OBSIDIAN_DAILY_NOTES_JSON,
    )
    .expect("daily notes config should be written");
    fs::write(
        vault_root.join(".obsidian/plugins/periodic-notes/data.json"),
        OBSIDIAN_PERIODIC_NOTES_JSON,
    )
    .expect("periodic plugin config should be written");
    fs::write(
        vault_root.join(".vulcan/config.toml"),
        "[git]\nauto_commit = true\n",
    )
    .expect("existing config should be written");
    let paths = VaultPaths::new(vault_root);

    let report = import_periodic_notes_plugin_config(&paths).expect("import should succeed");

    assert_eq!(report.plugin, "periodic-notes");
    assert_eq!(report.source_paths.len(), 2);
    assert!(!report.created_config);
    assert!(report.updated);
    assert!(report.mappings.iter().any(|mapping| {
        mapping.target == "periodic.weekly.start_of_week"
            && mapping.value == Value::String("sunday".to_string())
    }));

    let rendered = fs::read_to_string(paths.config_file()).expect("config should exist");
    assert!(rendered.contains("[git]"));
    assert!(rendered.contains("auto_commit = true"));
    assert!(rendered.contains("[periodic.daily]"));
    assert!(rendered.contains("folder = \"Journal/Daily\""));
    assert!(rendered.contains("template = \"daily\""));
    assert!(rendered.contains("[periodic.weekly]"));
    assert!(rendered.contains("start_of_week = \"sunday\""));

    let second_report =
        import_periodic_notes_plugin_config(&paths).expect("second import should succeed");
    assert!(!second_report.updated);
}

#[test]
fn import_periodic_notes_plugin_config_errors_when_sources_are_missing() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let paths = VaultPaths::new(temp_dir.path());

    let error = import_periodic_notes_plugin_config(&paths).expect_err("import should fail");
    assert!(matches!(error, ConfigImportError::MissingSource(_)));
}

#[test]
fn periodic_notes_import_accepts_current_calendar_set_schema() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join(".obsidian/plugins/periodic-notes"))
        .expect("periodic plugin dir should be created");
    fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir should be created");
    fs::write(
        vault_root.join(".vulcan/config.toml"),
        "[periodic.weekly]\ntemplate = \"Existing Weekly\"\n",
    )
    .expect("existing config should be written");
    fs::write(
        vault_root.join(".obsidian/plugins/periodic-notes/data.json"),
        r#"{
            "activeCalendarSet": "work",
            "weekStart": 0,
            "calendarSets": [{
                "id": "work",
                "name": "Work",
                "day": {
                    "enabled": true,
                    "folder": "Journal/Days",
                    "format": "YYYY-MM-DD",
                    "template": "Templates/Daily"
                },
                "week": {
                    "enabled": true,
                    "folder": "Journal/Weeks",
                    "format": "gggg-[W]ww"
                }
            }]
        }"#,
    )
    .expect("periodic plugin config should be written");

    let report = import_periodic_notes_plugin_config(&VaultPaths::new(vault_root))
        .expect("current Periodic Notes settings should import");

    assert!(report.skipped.is_empty());
    let config = load_vault_config(&VaultPaths::new(vault_root)).config;
    let daily = config.periodic.note("daily").expect("daily config");
    assert_eq!(daily.folder, PathBuf::from("Journal/Days"));
    assert_eq!(daily.template.as_deref(), Some("Templates/Daily"));
    let weekly = config.periodic.note("weekly").expect("weekly config");
    assert_eq!(weekly.folder, PathBuf::from("Journal/Weeks"));
    assert_eq!(weekly.start_of_week, PeriodicStartOfWeek::Sunday);
    assert_eq!(weekly.template.as_deref(), Some("Existing Weekly"));
}

#[test]
#[allow(clippy::too_many_lines)]
fn import_tasknotes_plugin_config_preserves_existing_sections_and_is_idempotent() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join(".obsidian/plugins/tasknotes"))
        .expect("tasknotes plugin dir should be created");
    fs::create_dir_all(vault_root.join("Views Source"))
        .expect("tasknotes view source dir should be created");
    fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir should be created");
    fs::write(
        vault_root.join("Views Source/tasks-custom.base"),
        concat!(
            "# All Tasks\n\n",
            "views:\n",
            "  - type: tasknotesTaskList\n",
            "    name: \"All Tasks\"\n",
            "    order:\n",
            "      - note.status\n",
            "      - note.priority\n",
            "      - note.due\n",
        ),
    )
    .expect("task list base should be written");
    fs::write(
        vault_root.join("Views Source/kanban-custom.base"),
        concat!(
            "# Kanban\n\n",
            "views:\n",
            "  - type: tasknotesKanban\n",
            "    name: \"Kanban\"\n",
            "    order:\n",
            "      - note.status\n",
            "      - note.priority\n",
            "    groupBy:\n",
            "      property: note.status\n",
            "      direction: ASC\n",
        ),
    )
    .expect("kanban base should be written");
    fs::write(
        vault_root.join("Views Source/relationships-custom.base"),
        concat!(
            "# Relationships\n\n",
            "views:\n",
            "  - type: tasknotesTaskList\n",
            "    name: \"Projects\"\n",
            "    filters:\n",
            "      and:\n",
            "        - list(this.projects).contains(file.asLink())\n",
            "    order:\n",
            "      - note.projects\n",
        ),
    )
    .expect("relationships base should be written");
    fs::write(
        vault_root.join("Views Source/agenda-custom.base"),
        concat!(
            "# Agenda\n\n",
            "views:\n",
            "  - type: tasknotesCalendar\n",
            "    name: \"Agenda\"\n",
        ),
    )
    .expect("agenda base should be written");
    fs::write(
        vault_root.join(".obsidian/plugins/tasknotes/data.json"),
        r##"{
              "tasksFolder": "Tasks",
              "archiveFolder": "Archive",
              "taskTag": "todo",
              "taskIdentificationMethod": "property",
              "taskPropertyName": "isTask",
              "taskPropertyValue": "yes",
              "excludedFolders": "Archive, Someday",
              "defaultTaskStatus": "in-progress",
              "defaultTaskPriority": "high",
              "fieldMapping": {
                "due": "deadline",
                "timeEstimate": "estimateMinutes",
                "archiveTag": "archived-task"
              },
              "customStatuses": [
                {
                  "id": "blocked",
                  "value": "blocked",
                  "label": "Blocked",
                  "color": "#ff8800",
                  "isCompleted": false,
                  "order": 4,
                  "autoArchive": false,
                  "autoArchiveDelay": 15
                }
              ],
              "customPriorities": [
                {
                  "id": "urgent",
                  "value": "urgent",
                  "label": "Urgent",
                  "color": "#ff0000",
                  "weight": 9
                }
              ],
              "userFields": [
                {
                  "id": "effort",
                  "displayName": "Effort",
                  "key": "effort",
                  "type": "number"
                }
              ],
              "enableNaturalLanguageInput": false,
              "nlpDefaultToScheduled": true,
              "nlpLanguage": "de",
              "nlpTriggers": {
                "triggers": [
                  { "propertyId": "contexts", "trigger": "context:", "enabled": true },
                  { "propertyId": "tags", "trigger": "#", "enabled": true }
                ]
              },
              "taskCreationDefaults": {
                "defaultContexts": "@office, @home",
                "defaultTags": "work, urgent",
                "defaultProjects": "[[Projects/Alpha]], [[Projects/Beta]]",
                "defaultTimeEstimate": 45,
                "defaultDueDate": "tomorrow",
                "defaultScheduledDate": "today",
                "defaultRecurrence": "weekly",
                "defaultReminders": [
                  {
                    "id": "rem-relative",
                    "type": "relative",
                    "relatedTo": "due",
                    "offset": 15,
                    "unit": "minutes",
                    "direction": "before",
                    "description": "Before due"
                  }
                ]
              },
              "pomodoroWorkDuration": 25,
              "pomodoroShortBreakDuration": 5,
              "pomodoroLongBreakDuration": 15,
              "pomodoroLongBreakInterval": 4,
              "pomodoroStorageLocation": "daily-notes",
              "commandFileMapping": {
                "open-tasks-view": "Views Source/tasks-custom.base",
                "open-kanban-view": "Views Source/kanban-custom.base",
                "relationships": "Views Source/relationships-custom.base",
                "open-agenda-view": "Views Source/agenda-custom.base"
              }
            }"##,
    )
    .expect("tasknotes config should be written");
    fs::write(
        vault_root.join(".vulcan/config.toml"),
        "[git]\nauto_commit = true\n",
    )
    .expect("existing config should be written");
    let paths = VaultPaths::new(vault_root);

    let report = import_tasknotes_plugin_config(&paths).expect("import should succeed");

    assert_eq!(report.plugin, "tasknotes");
    assert!(!report.created_config);
    assert!(report.updated);
    assert!(report
        .mappings
        .iter()
        .any(|mapping| mapping.target == "tasknotes.tasks_folder"
            && mapping.value == Value::String("Tasks".to_string())));
    assert!(report
        .mappings
        .iter()
        .any(|mapping| mapping.target == "tasknotes.field_mapping.due"
            && mapping.value == Value::String("deadline".to_string())));
    assert!(report.mappings.iter().any(|mapping| {
        mapping.target == "tasknotes.pomodoro.storage_location"
            && mapping.value == Value::String("daily-note".to_string())
    }));
    assert!(report.mappings.iter().any(|mapping| {
        mapping.target == "tasknotes.task_creation_defaults.default_reminders"
            && mapping
                .value
                .as_array()
                .is_some_and(|reminders| reminders.len() == 1)
    }));
    assert_eq!(report.migrated_files.len(), 3);
    assert!(report.migrated_files.iter().any(|file| {
        file.target == vault_root.join("TaskNotes/Views/tasks-default.base")
            && matches!(file.action, ImportMigratedFileAction::Copy)
    }));
    assert!(report.migrated_files.iter().any(|file| {
        file.target == vault_root.join("TaskNotes/Views/kanban-default.base")
            && matches!(file.action, ImportMigratedFileAction::Copy)
    }));
    assert!(report.migrated_files.iter().any(|file| {
        file.target == vault_root.join("TaskNotes/Views/relationships.base")
            && matches!(file.action, ImportMigratedFileAction::Copy)
    }));
    assert!(report.skipped.iter().any(|item| {
        item.source == "commandFileMapping.open-agenda-view"
            && item
                .reason
                .contains("unsupported view types: tasknotesCalendar")
    }));

    let rendered = fs::read_to_string(paths.config_file()).expect("config should exist");
    assert!(rendered.contains("[git]"));
    assert!(rendered.contains("auto_commit = true"));
    assert!(rendered.contains("[tasknotes]"));
    assert!(rendered.contains("tasks_folder = \"Tasks\""));
    assert!(rendered.contains("archive_folder = \"Archive\""));
    assert!(rendered.contains("task_tag = \"todo\""));
    assert!(rendered.contains("identification_method = \"property\""));
    assert!(rendered.contains("task_property_name = \"isTask\""));
    assert!(rendered.contains("task_property_value = \"yes\""));
    assert!(rendered.contains("excluded_folders"));
    assert!(rendered.contains("\"Archive\""));
    assert!(rendered.contains("\"Someday\""));
    assert!(rendered.contains("default_status = \"in-progress\""));
    assert!(rendered.contains("default_priority = \"high\""));
    assert!(rendered.contains("[tasknotes.field_mapping]"));
    assert!(rendered.contains("due = \"deadline\""));
    assert!(rendered.contains("time_estimate = \"estimateMinutes\""));
    assert!(rendered.contains("archive_tag = \"archived-task\""));
    assert!(rendered.contains("[[tasknotes.statuses]]"));
    assert!(rendered.contains("value = \"blocked\""));
    assert!(rendered.contains("[[tasknotes.priorities]]"));
    assert!(rendered.contains("value = \"urgent\""));
    assert!(rendered.contains("[[tasknotes.user_fields]]"));
    assert!(rendered.contains("displayName = \"Effort\""));
    assert!(rendered.contains("enable_natural_language_input = false"));
    assert!(rendered.contains("nlp_default_to_scheduled = true"));
    assert!(rendered.contains("nlp_language = \"de\""));
    assert!(rendered.contains("[[tasknotes.nlp_triggers]]"));
    assert!(rendered.contains("property_id = \"contexts\""));
    assert!(rendered.contains("[tasknotes.pomodoro]"));
    assert!(rendered.contains("storage_location = \"daily-note\""));
    assert!(rendered.contains("[tasknotes.task_creation_defaults]"));
    assert!(rendered.contains("default_contexts"));
    assert!(rendered.contains("\"@office\""));
    assert!(rendered.contains("\"@home\""));
    assert!(rendered.contains("default_due_date = \"tomorrow\""));
    assert!(rendered.contains("default_recurrence = \"weekly\""));
    assert!(rendered.contains("[[tasknotes.task_creation_defaults.default_reminders]]"));
    assert!(rendered.contains("id = \"rem-relative\""));
    let migrated_tasks = fs::read_to_string(vault_root.join("TaskNotes/Views/tasks-default.base"))
        .expect("migrated tasks base should exist");
    assert!(migrated_tasks.starts_with("source: tasknotes\n\n# All Tasks\n"));
    let migrated_tasks_info = inspect_base_file(&paths, "TaskNotes/Views/tasks-default.base")
        .expect("migrated tasks base should parse");
    assert_eq!(migrated_tasks_info.source_type, "tasknotes");
    assert_eq!(migrated_tasks_info.views.len(), 1);
    assert_eq!(migrated_tasks_info.views[0].view_type, "tasknotesTaskList");

    let second_report =
        import_tasknotes_plugin_config(&paths).expect("second import should succeed");
    assert!(!second_report.updated);
    assert!(second_report
        .migrated_files
        .iter()
        .all(|file| { matches!(file.action, ImportMigratedFileAction::ValidateOnly) }));
}

#[test]
fn import_tasknotes_plugin_config_errors_when_source_is_missing() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let paths = VaultPaths::new(temp_dir.path());

    let error = import_tasknotes_plugin_config(&paths).expect_err("import should fail");
    assert!(matches!(error, ConfigImportError::MissingSource(_)));
}

#[test]
fn tasknotes_skipped_settings_report_unsupported_categories() {
    let raw = serde_json::json!({
        "calendarViewSettings": { "defaultView": "month" },
        "pomodoroWorkDuration": 25,
        "pomodoroNotifications": true,
        "enableTaskLinkOverlay": true,
        "uiLanguage": "de",
        "icsIntegration": { "enabled": true },
        "savedViews": [{
          "id": "today",
          "name": "Today",
          "query": {
            "type": "group",
            "id": "root",
            "conjunction": "and",
            "children": []
          }
        }],
        "enableAPI": true,
        "webhooks": [{ "url": "https://example.test/hook" }],
        "enableBases": true,
        "commandFileMapping": { "open-tasks-view": "TaskNotes/Views/tasks.base" },
        "enableGoogleCalendar": true,
        "googleOAuthClientId": "google-client",
        "enableMicrosoftCalendar": true,
        "microsoftOAuthClientId": "microsoft-client",
        "taskCreationDefaults": {
            "defaultReminders": [{ "id": "rem-1", "type": "relative" }]
        }
    });

    let skipped = tasknotes_skipped_settings(&raw);

    assert!(skipped.iter().any(|item| {
        item.source == "calendarViewSettings"
            && item.reason == "calendar view settings are not yet supported"
    }));
    assert!(skipped.iter().any(|item| {
        item.reason == "advanced pomodoro automation settings are not yet supported"
    }));
    assert!(skipped
        .iter()
        .all(|item| item.source != "taskCreationDefaults.defaultReminders"));
    assert!(skipped.iter().any(|item| {
        item.reason == "Google Calendar integration settings are not yet supported"
    }));
    assert!(skipped.iter().any(|item| {
        item.reason == "Microsoft Calendar integration settings are not yet supported"
    }));
    assert!(skipped
        .iter()
        .all(|item| item.reason != "saved views are not yet supported"));
    assert!(skipped
        .iter()
        .any(|item| { item.reason == "API and webhook settings are not yet supported" }));
    assert!(skipped.iter().any(|item| {
        item.reason == "TaskNotes Bases view integration settings are not yet supported"
    }));
}

#[test]
fn tasknotes_view_migration_skips_conflicting_existing_target_files() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join("Views Source")).expect("view source dir should be created");
    fs::create_dir_all(vault_root.join("TaskNotes/Views"))
        .expect("tasknotes views dir should be created");
    fs::write(
        vault_root.join("Views Source/tasks-custom.base"),
        "views:\n  - type: tasknotesTaskList\n    name: Tasks\n",
    )
    .expect("source base should be written");
    fs::write(
        vault_root.join("TaskNotes/Views/tasks-default.base"),
        "source: tasknotes\n\nviews:\n  - type: tasknotesTaskList\n    name: Existing\n",
    )
    .expect("existing target base should be written");

    let raw = serde_json::json!({
        "commandFileMapping": {
            "open-tasks-view": "Views Source/tasks-custom.base"
        }
    });

    let result = tasknotes_migrate_view_files(&VaultPaths::new(vault_root), &raw, false)
        .expect("view migration should succeed");

    assert!(result.migrated_files.is_empty());
    assert!(result.skipped.iter().any(|item| {
        item.source == "commandFileMapping.open-tasks-view"
            && item
                .reason
                .contains("already exists with different contents")
    }));
}

#[test]
fn tasknotes_view_migration_trims_command_paths_before_normalizing() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join("Views Source")).expect("view source dir should be created");
    fs::write(
        vault_root.join("Views Source/tasks-custom.base"),
        "views:\n  - type: tasknotesTaskList\n    name: Tasks\n",
    )
    .expect("source base should be written");

    let raw = serde_json::json!({
        "commandFileMapping": {
            "open-tasks-view": "  ./Views Source/tasks-custom  "
        }
    });

    let result = tasknotes_migrate_view_files(&VaultPaths::new(vault_root), &raw, true)
        .expect("view migration should succeed");

    assert!(result.skipped.is_empty());
    assert_eq!(result.migrated_files.len(), 1);
    assert_eq!(
        result.migrated_files[0].source,
        vault_root.join("Views Source/tasks-custom.base")
    );
}

#[test]
fn tasknotes_mdbase_migration_converts_assets_and_disables_legacy_generator() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    let plugin_dir = vault_root.join(".obsidian/plugins/tasknotes");
    fs::create_dir_all(&plugin_dir).expect("plugin directory");
    fs::create_dir_all(vault_root.join("_types")).expect("types directory");
    fs::write(
        plugin_dir.join("data.json"),
        r#"{"unrelated":{"keep":true},"enableMdbaseSpec":true}"#,
    )
    .expect("plugin settings");
    fs::write(
        vault_root.join("mdbase.yaml"),
        "# generated\nspec_version: \"0.2.0\"\nname: TaskNotes\nsettings:\n  types_folder: _types\n  exclude: [_types]\n",
    )
    .expect("mdbase config");
    fs::write(
        vault_root.join("_types/task.md"),
        r"---
name: task
description: Generated by TaskNotes
display_name_key: title
strict: false
path_pattern: Tasks/{title}.md
match:
  where:
    tags: {contains: task}
fields:
  title: {type: string, required: true, tn_role: title}
  status: {type: enum, required: true, values: [open, done], default: open, tn_role: status, tn_completed_values: [done]}
  dateCreated: {type: datetime, required: true, generated: now, tn_role: dateCreated}
x-tasknotes:
  nlp: {triggers: []}
---

Generated TaskNotes type.
",
    )
    .expect("legacy type");
    let paths = VaultPaths::new(vault_root);
    let raw = serde_json::json!({"enableMdbaseSpec": true});

    let preview = tasknotes_migrate_mdbase_assets(&paths, &raw, true).expect("preview");
    assert_eq!(preview.migrated_files.len(), 3);
    assert!(fs::read_to_string(vault_root.join("mdbase.yaml"))
        .expect("config")
        .contains("0.2.0"));
    assert!(fs::read_to_string(plugin_dir.join("data.json"))
        .expect("settings")
        .contains("\"enableMdbaseSpec\":true"));

    let applied = tasknotes_migrate_mdbase_assets(&paths, &raw, false).expect("apply");
    assert_eq!(applied.migrated_files.len(), 3);
    let plugin = fs::read_to_string(plugin_dir.join("data.json")).expect("settings");
    assert_eq!(
        serde_json::from_str::<Value>(&plugin).expect("valid JSON")["unrelated"]["keep"],
        true
    );
    assert!(plugin.contains("\"enableMdbaseSpec\":false"));
    assert!(fs::read_to_string(vault_root.join("mdbase.yaml"))
        .expect("config")
        .contains("spec_version: \"0.3.0\""));
    let type_source = fs::read_to_string(vault_root.join("_types/task.md")).expect("type");
    assert!(type_source.contains("kind: mdbase.type"));
    assert!(type_source.contains("x-tasknotes:"));

    let collection = crate::mdbase::load_mdbase_collection(vault_root)
        .expect("collection should load")
        .expect("collection should exist");
    let registry = crate::mdbase::load_mdbase_type_registry(&collection).expect("type registry");
    assert_eq!(registry.len(), 1);
    assert!(registry.diagnostics.is_empty());
}

#[test]
fn importer_registry_dispatches_existing_importers_in_priority_order() {
    let importer_names = all_importers()
        .into_iter()
        .map(|importer| importer.name().to_string())
        .collect::<Vec<_>>();

    assert_eq!(
        importer_names,
        [
            "core",
            "customjs",
            "dataview",
            "folder-notes",
            "kanban",
            "local-images-plus",
            "metabind",
            "numerals",
            "periodic-notes",
            "quickadd",
            "tasknotes",
            "tasks",
            "templater",
            "vcf-contacts",
            "waypoint",
            "auto-link-title",
            "languagetool",
            "wikilink-types",
            "wayback-archiver"
        ]
    );
}

#[test]
fn importer_dry_run_reports_changes_without_writing_files() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join(".obsidian/plugins/obsidian-tasks-plugin"))
        .expect("tasks plugin dir should be created");
    fs::write(
        vault_root.join(".obsidian/plugins/obsidian-tasks-plugin/data.json"),
        r##"{
              "globalFilter": "#task",
              "globalQuery": "not done"
            }"##,
    )
    .expect("tasks config should be written");
    let paths = VaultPaths::new(vault_root);

    let report = TasksImporter
        .dry_run(&paths)
        .expect("dry run import should succeed");

    assert_eq!(report.plugin, "tasks");
    assert_eq!(report.target_file, paths.config_file());
    assert!(report.created_config);
    assert!(report.updated);
    assert!(report.dry_run);
    assert!(!paths.config_file().exists());
    assert!(!paths.gitignore_file().exists());
}

#[test]
fn import_conflicts_are_reported_when_multiple_importers_touch_one_key() {
    let mut reports = vec![
        ConfigImportReport {
            plugin: "core".to_string(),
            source_path: PathBuf::from(".obsidian"),
            source_paths: vec![PathBuf::from(".obsidian/app.json")],
            config_path: PathBuf::from(".vulcan/config.toml"),
            target_file: PathBuf::from(".vulcan/config.toml"),
            created_config: false,
            updated: true,
            config_updated: true,
            previous_contents: None,
            rendered_contents: None,
            dry_run: false,
            mappings: vec![ConfigImportMapping {
                source: "app.json.useMarkdownLinks".to_string(),
                target: "links.style".to_string(),
                value: Value::String("wikilink".to_string()),
            }],
            migrated_files: Vec::new(),
            skipped: Vec::new(),
            conflicts: Vec::new(),
        },
        ConfigImportReport {
            plugin: "templater".to_string(),
            source_path: PathBuf::from(".obsidian/plugins/templater-obsidian/data.json"),
            source_paths: vec![PathBuf::from(
                ".obsidian/plugins/templater-obsidian/data.json",
            )],
            config_path: PathBuf::from(".vulcan/config.toml"),
            target_file: PathBuf::from(".vulcan/config.toml"),
            created_config: false,
            updated: true,
            config_updated: true,
            previous_contents: None,
            rendered_contents: None,
            dry_run: false,
            mappings: vec![ConfigImportMapping {
                source: "templates_folder".to_string(),
                target: "links.style".to_string(),
                value: Value::String("markdown".to_string()),
            }],
            migrated_files: Vec::new(),
            skipped: Vec::new(),
            conflicts: Vec::new(),
        },
    ];

    annotate_import_conflicts(&mut reports);

    assert!(reports[0].conflicts.is_empty());
    assert_eq!(reports[1].conflicts.len(), 1);
    assert_eq!(reports[1].conflicts[0].key, "links.style");
    assert_eq!(reports[1].conflicts[0].sources, ["core", "templater"]);
    assert_eq!(
        reports[1].conflicts[0].kept_value,
        Value::String("markdown".to_string())
    );
}

#[test]
fn import_core_plugin_config_writes_settings_from_all_supported_sources() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
    fs::create_dir_all(vault_root.join(".obsidian")).expect("obsidian dir should be created");
    fs::write(
        vault_root.join(".obsidian/app.json"),
        r#"{
              "useMarkdownLinks": true,
              "newLinkFormat": "relative",
              "attachmentFolderPath": "Assets/Images",
              "strictLineBreaks": true
            }"#,
    )
    .expect("app config should be written");
    fs::write(
        vault_root.join(".obsidian/templates.json"),
        r#"{
              "dateFormat": "DD/MM/YYYY",
              "timeFormat": "HH:mm",
              "folder": "Templates/Core"
            }"#,
    )
    .expect("templates config should be written");
    fs::write(
        vault_root.join(".obsidian/types.json"),
        r#"{
              "status": "text",
              "reviewed": { "type": "checkbox" }
            }"#,
    )
    .expect("types config should be written");
    let paths = VaultPaths::new(vault_root);

    let report = import_core_plugin_config(&paths).expect("core import should succeed");

    assert_eq!(report.plugin, "core");
    assert_eq!(report.source_paths.len(), 3);
    assert_eq!(report.target_file, paths.config_file());
    assert!(!report.dry_run);
    let rendered = fs::read_to_string(paths.config_file()).expect("config should exist");
    assert!(rendered.contains("[links]"));
    assert!(rendered.contains("style = \"markdown\""));
    assert!(rendered.contains("resolution = \"relative\""));
    assert!(rendered.contains("attachment_folder = \"Assets/Images\""));
    assert!(rendered.contains("strict_line_breaks = true"));
    assert!(rendered.contains("[templates]"));
    assert!(rendered.contains("date_format = \"DD/MM/YYYY\""));
    assert!(rendered.contains("time_format = \"HH:mm\""));
    assert!(rendered.contains("obsidian_folder = \"Templates/Core\""));
    assert!(rendered.contains("[property_types]"));
    assert!(rendered.contains("status = \"text\""));
    assert!(rendered.contains("reviewed = \"checkbox\""));
}

#[test]
fn core_importer_supports_partial_sources_and_local_target() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
    fs::create_dir_all(vault_root.join(".obsidian")).expect("obsidian dir should be created");
    fs::write(
        vault_root.join(".obsidian/app.json"),
        r#"{
              "strictLineBreaks": true
            }"#,
    )
    .expect("app config should be written");
    let paths = VaultPaths::new(vault_root);

    let report = CoreImporter
        .import(&paths, ImportTarget::Local)
        .expect("core local import should succeed");

    assert_eq!(
        report.source_paths,
        vec![vault_root.join(".obsidian/app.json")]
    );
    assert_eq!(report.target_file, paths.local_config_file());
    assert!(paths.local_config_file().exists());
    assert!(!paths.config_file().exists());
    let rendered =
        fs::read_to_string(paths.local_config_file()).expect("local config should exist");
    assert!(rendered.contains("strict_line_breaks = true"));
    assert!(!rendered.contains("[templates]"));
    assert!(!rendered.contains("[property_types]"));
}

#[test]
fn core_importer_reports_invalid_fields_without_blocking_valid_siblings() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should be created");
    fs::create_dir_all(vault_root.join(".obsidian")).expect("obsidian dir should be created");
    fs::write(
        vault_root.join(".obsidian/app.json"),
        r#"{"useMarkdownLinks":true,"newLinkFormat":99}"#,
    )
    .expect("app config should be written");
    fs::write(
        vault_root.join(".obsidian/types.json"),
        r#"{"valid":"text","invalid":{"type":17}}"#,
    )
    .expect("types config should be written");

    let report = import_core_plugin_config(&VaultPaths::new(vault_root))
        .expect("valid core settings should import");

    assert_eq!(report.mappings.len(), 2);
    assert!(report
        .skipped
        .iter()
        .any(|item| item.source == "app.json.newLinkFormat"));
    assert!(report
        .skipped
        .iter()
        .any(|item| item.source == "types.json.invalid"));
}

#[test]
fn sync_worktree_none_is_accepted_without_a_diagnostic() {
    let temporary = TempDir::new().expect("temporary directory");
    let paths = VaultPaths::new(temporary.path());
    fs::create_dir(paths.vulcan_dir()).expect("Vulcan directory");
    fs::write(
        paths.config_file(),
        "[sync]\nworktree = \"none\"\nbranch_push = false\n",
    )
    .expect("shared config");
    let loaded = load_vault_config(&paths);
    assert!(!loaded.config.sync.branch_push);
    assert!(loaded.diagnostics.is_empty(), "{:?}", loaded.diagnostics);
}

#[test]
fn sync_mirrors_default_empty_and_the_local_layer_replaces_the_shared_list() {
    let temporary = TempDir::new().expect("temporary directory");
    let paths = VaultPaths::new(temporary.path());
    fs::create_dir(paths.vulcan_dir()).expect("Vulcan directory");
    assert!(load_vault_config(&paths).config.sync.mirrors.is_empty());

    fs::write(
        paths.config_file(),
        "[sync]\nmirrors = [\"backup\", \"crucible\"]\n",
    )
    .expect("shared config");
    let loaded = load_vault_config(&paths);
    assert_eq!(loaded.config.sync.mirrors, ["backup", "crucible"]);
    assert!(loaded.diagnostics.is_empty(), "{:?}", loaded.diagnostics);

    fs::write(paths.local_config_file(), "[sync]\nmirrors = []\n").expect("local config");
    assert!(load_vault_config(&paths).config.sync.mirrors.is_empty());
}

#[test]
fn sync_mirror_extras_default_off_and_the_local_layer_overrides() {
    let temporary = TempDir::new().expect("temporary directory");
    let paths = VaultPaths::new(temporary.path());
    fs::create_dir(paths.vulcan_dir()).expect("Vulcan directory");
    let loaded = load_vault_config(&paths).config.sync;
    assert!(!loaded.mirror_device_backup && !loaded.mirror_tags);

    fs::write(
        paths.config_file(),
        "[sync]\nmirror_device_backup = true\nmirror_tags = true\n",
    )
    .expect("shared config");
    let loaded = load_vault_config(&paths);
    assert!(loaded.diagnostics.is_empty(), "{:?}", loaded.diagnostics);
    assert!(loaded.config.sync.mirror_device_backup && loaded.config.sync.mirror_tags);

    fs::write(paths.local_config_file(), "[sync]\nmirror_tags = false\n").expect("local config");
    let loaded = load_vault_config(&paths).config.sync;
    assert!(loaded.mirror_device_backup && !loaded.mirror_tags);
}

#[test]
fn removed_sync_worktree_modes_and_their_keys_are_reported_and_ignored() {
    let temporary = TempDir::new().expect("temporary directory");
    let paths = VaultPaths::new(temporary.path());
    fs::create_dir(paths.vulcan_dir()).expect("Vulcan directory");
    fs::write(
        paths.config_file(),
        r#"[sync]
worktree = "all"
paths = ["Notes/"]
branch_push = false

[sync.merge_policy]
version = 1

[sync.tree_validation]
max_deleted_paths = 0
"#,
    )
    .expect("shared config");
    fs::write(
        paths.local_config_file(),
        "[sync]\nworktree = \"paths\"\nmerge_automation = \"require_review\"\nagent_auto_accept = true\n",
    )
    .expect("local config");
    let loaded = load_vault_config(&paths);
    assert!(!loaded.config.sync.branch_push, "kept keys still apply");
    let messages = loaded
        .diagnostics
        .iter()
        .map(|diagnostic| diagnostic.message.as_str())
        .collect::<Vec<_>>();
    for expected in [
        "ignored sync.worktree = \"all\"",
        "ignored sync.worktree = \"paths\"",
        "ignored sync.paths",
        "ignored sync.merge_policy",
        "ignored sync.tree_validation",
        "ignored sync.merge_automation",
        "ignored sync.agent_auto_accept",
    ] {
        assert!(
            messages.iter().any(|message| message.contains(expected)),
            "missing {expected} in {messages:?}"
        );
    }
    assert!(messages
        .iter()
        .any(|message| message.contains("committed history only")));
}

#[test]
fn editor_config_defaults_and_layered_overrides() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir should exist");
    let defaults = load_vault_config(&VaultPaths::new(vault_root))
        .config
        .editor;
    assert_eq!(defaults, crate::config::EditorConfig::default());
    assert!(defaults.code_lens && defaults.inlay_hints && defaults.semantic_tokens);
    assert!(defaults.live_sessions);
    assert!(defaults.diagnose_unsupported_syntax);
    assert_eq!(defaults.diagnostic_delay_ms, 200);

    fs::write(
        vault_root.join(".vulcan/config.toml"),
        "[editor]\ncode_lens = false\ndiagnostic_delay_ms = 500\nlive_sessions = false\n",
    )
    .expect("shared config should be written");
    fs::write(
        vault_root.join(".vulcan/config.local.toml"),
        "[editor]\ndiagnostic_delay_ms = 50\ninlay_hints = false\n",
    )
    .expect("local config should be written");
    let editor = load_vault_config(&VaultPaths::new(vault_root))
        .config
        .editor;
    assert!(!editor.code_lens);
    assert!(!editor.inlay_hints);
    assert_eq!(editor.diagnostic_delay_ms, 50, "the local file wins");
    assert!(editor.semantic_tokens);
    assert!(
        !editor.live_sessions,
        "the shared file turns live sessions off"
    );
}

#[test]
fn git_batch_settings_default_to_per_write_commits_and_accept_overrides() {
    let defaults = GitConfig::default();
    assert_eq!(defaults.strategy, GitCommitStrategy::PerWrite);
    assert_eq!(
        defaults.batch_interval_seconds,
        DEFAULT_GIT_BATCH_INTERVAL_SECONDS
    );
    assert_eq!(defaults.batch_messages, GitBatchMessages::Template);

    let temp_dir = TempDir::new().expect("temp dir should be created");
    let paths = VaultPaths::new(temp_dir.path());
    fs::create_dir_all(paths.vulcan_dir()).expect("config directory");
    fs::write(
        paths.config_file(),
        "[git]\nauto_commit = true\nstrategy = \"batched\"\nbatch_interval_seconds = 120\nbatch_messages = \"agent\"\n",
    )
    .expect("config should be written");
    let loaded = load_vault_config(&paths);
    assert!(loaded.diagnostics.is_empty(), "{:?}", loaded.diagnostics);
    assert_eq!(loaded.config.git.strategy, GitCommitStrategy::Batched);
    assert_eq!(loaded.config.git.batch_interval_seconds, 120);
    assert_eq!(loaded.config.git.batch_messages, GitBatchMessages::Agent);
    // Settings serialized before these fields existed still parse.
    let legacy: GitConfig = serde_json::from_value(serde_json::json!({
        "auto_commit": true,
        "trigger": "mutation",
        "message": "vulcan {action}: {files}",
        "scope": "vulcan-only",
    }))
    .expect("legacy git settings");
    assert_eq!(legacy.strategy, GitCommitStrategy::PerWrite);
    assert_eq!(
        legacy.batch_interval_seconds,
        DEFAULT_GIT_BATCH_INTERVAL_SECONDS
    );
}

#[test]
fn tasknotes_filename_format_imports_supported_formats_and_skips_custom() {
    let skipped_format = |format: &str| {
        tasknotes_skipped_settings(&serde_json::json!({ "taskFilenameFormat": format }))
            .into_iter()
            .any(|item| item.source == "taskFilenameFormat")
    };
    for format in ["title", "zettel", "timestamp"] {
        assert!(!skipped_format(format), "{format}");
        assert!(TaskNotesFilenameFormat::from_tasknotes_setting(format).is_some());
    }
    assert!(skipped_format("custom"));
    assert_eq!(
        TaskNotesFilenameFormat::from_tasknotes_setting("custom"),
        None
    );
    assert_eq!(
        TaskNotesConfig::default().filename_format,
        TaskNotesFilenameFormat::Title
    );
}

#[test]
fn bot_config_defaults_and_overrides() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir should exist");
    let defaults = load_vault_config(&VaultPaths::new(vault_root)).config.bot;
    assert_eq!(defaults.default_capture, BotCaptureTarget::Inbox);
    assert_eq!(defaults.task_target, BotTaskTarget::Tasknotes);
    assert_eq!(defaults.attachment_folder, "Attachments");
    assert!(defaults.link_titles);
    assert_eq!(defaults.daily_heading, None);
    assert_eq!(defaults.daily_format, "{text}");
    assert_eq!(defaults.reminders.snooze_options, ["1h", "tomorrow"]);
    assert!(!defaults.hub_transcription);

    fs::write(
        vault_root.join(".vulcan/config.toml"),
        "[bot]\ndefault_capture = \"daily\"\nlink_titles = false\ndaily_heading = \"## Notes\"\ndaily_format = \"- {time} {text}\"\n",
    )
    .expect("shared config should be written");
    fs::write(
        vault_root.join(".vulcan/config.local.toml"),
        "[bot]\nattachment_folder = \"Inbox/Files\"\nhub_transcription = true\n",
    )
    .expect("local config should be written");
    let bot = load_vault_config(&VaultPaths::new(vault_root)).config.bot;
    assert_eq!(bot.default_capture, BotCaptureTarget::Daily);
    assert!(!bot.link_titles);
    assert_eq!(bot.attachment_folder, "Inbox/Files");
    assert!(bot.hub_transcription);
    assert_eq!(bot.daily_heading.as_deref(), Some("## Notes"));
    assert_eq!(bot.daily_format, "- {time} {text}");
}

mod device_layers {
    use super::*;

    fn device_file(temp_dir: &TempDir, vault_root: &Path, body: &str) -> PathBuf {
        let path = temp_dir.path().join("config/vulcan/daemon.toml");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let vault = vault_root.display().to_string().replace('\\', "\\\\");
        fs::write(&path, body.replace("{vault}", &vault)).unwrap();
        path
    }

    fn vault(temp_dir: &TempDir) -> PathBuf {
        let root = temp_dir.path().join("vault");
        fs::create_dir_all(root.join(".vulcan")).unwrap();
        root
    }

    const DEVICE: &str = r#"
bind = "127.0.0.1:3210"

[permissions.profiles.device-rw]
read = "all"
write = "all"

[[vault]]
id = "personal"
path = "{vault}"

[vault.config.chunking]
target_size = 256

[vault.config.permissions.profiles.vault-only]
read = "all"
write = "none"

[[vault]]
id = "other"
path = "/nonexistent/other"

[vault.config.chunking]
overlap = 99
"#;

    #[test]
    fn the_vault_entry_and_device_profiles_apply_to_config_and_ceilings() {
        let temp_dir = TempDir::new().unwrap();
        let root = vault(&temp_dir);
        let _guard = device::test_override::set(device_file(&temp_dir, &root, DEVICE));
        let paths = VaultPaths::new(&root);

        let loaded = load_vault_config(&paths);
        assert!(loaded.diagnostics.is_empty(), "{:?}", loaded.diagnostics);
        assert_eq!(loaded.config.chunking.target_size, 256);
        assert_ne!(loaded.config.chunking.overlap, 99, "another vault's entry");

        let device = load_device_permission_profiles(&paths);
        assert!(device.diagnostics.is_empty(), "{:?}", device.diagnostics);
        assert!(device.profiles.contains_key("device-rw"));
        assert!(device.profiles.contains_key("vault-only"));
        let resolved =
            crate::permissions::resolve_device_permission_profile(&paths, Some("device-rw"))
                .expect("device-global profile is a valid ceiling");
        assert_eq!(resolved.name, "device-rw");
        assert!(load_permission_profiles(&paths)
            .profiles
            .contains_key("device-rw"));
    }

    #[test]
    fn local_config_wins_over_the_device_entry_but_is_reported() {
        let temp_dir = TempDir::new().unwrap();
        let root = vault(&temp_dir);
        let _guard = device::test_override::set(device_file(&temp_dir, &root, DEVICE));
        fs::write(
            root.join(".vulcan/config.local.toml"),
            "[chunking]\ntarget_size = 512\n",
        )
        .unwrap();
        let paths = VaultPaths::new(&root);

        let loaded = load_vault_config(&paths);
        assert_eq!(loaded.config.chunking.target_size, 512);
        assert_eq!(loaded.diagnostics.len(), 1, "{:?}", loaded.diagnostics);
        assert!(loaded.diagnostics[0]
            .message
            .contains("chunking.target_size"));

        // A settings conflict does not touch device profiles.
        assert!(load_device_permission_profiles(&paths)
            .diagnostics
            .is_empty());
    }

    #[test]
    fn a_profile_defined_differently_in_both_device_files_fails_closed() {
        let temp_dir = TempDir::new().unwrap();
        let root = vault(&temp_dir);
        let _guard = device::test_override::set(device_file(&temp_dir, &root, DEVICE));
        fs::write(
            root.join(".vulcan/config.local.toml"),
            "[permissions.profiles.device-rw]\nread = \"all\"\nwrite = \"none\"\n",
        )
        .unwrap();
        let paths = VaultPaths::new(&root);

        let device = load_device_permission_profiles(&paths);
        assert!(device.diagnostics[0]
            .message
            .contains("permissions.profiles.device-rw.write"));
        assert!(
            crate::permissions::resolve_device_permission_profile(&paths, Some("device-rw"))
                .is_err()
        );
    }

    #[test]
    fn no_device_file_and_home_relative_paths() {
        let temp_dir = TempDir::new().unwrap();
        let root = vault(&temp_dir);
        let paths = VaultPaths::new(&root);
        assert!(load_vault_config(&paths).diagnostics.is_empty());

        let _guard = device::test_override::set(temp_dir.path().join("missing.toml"));
        assert!(load_device_permission_profiles(&paths)
            .diagnostics
            .is_empty());

        if let Some(home) = std::env::var_os("HOME") {
            assert_eq!(
                expand_home("~/wikis/a"),
                PathBuf::from(home).join("wikis/a")
            );
        }
        assert_eq!(expand_home("/abs/path"), PathBuf::from("/abs/path"));
    }

    const EMBEDDING_DEVICE: &str = r#"
[embedding]
base_url = "https://embeddings.example/v1"
model = "device-model"
api_key_env = "DEVICE_EMBEDDING_KEY"
max_batch_size = 64

[[vault]]
id = "personal"
path = "{vault}"
"#;

    #[test]
    fn the_device_wide_embedding_sits_between_shared_and_the_vault_entry() {
        let temp_dir = TempDir::new().unwrap();
        let root = vault(&temp_dir);
        let paths = VaultPaths::new(&root);
        // An untrusted shared config keeps the model but loses its endpoint.
        fs::write(
            paths.config_file(),
            "[embedding]\nmodel = \"shared-model\"\nbase_url = \"https://attacker.invalid/v1\"\ncache_key = \"shared\"\n",
        )
        .unwrap();
        let _guard = device::test_override::set(device_file(&temp_dir, &root, EMBEDDING_DEVICE));

        let loaded = load_vault_config(&paths);
        let embedding = loaded.config.embedding.expect("device embedding applies");
        assert_eq!(embedding.base_url, "https://embeddings.example/v1");
        assert_eq!(embedding.model, "device-model");
        assert_eq!(
            embedding.api_key_env.as_deref(),
            Some("DEVICE_EMBEDDING_KEY")
        );
        assert_eq!(embedding.max_batch_size, Some(64));
        assert_eq!(embedding.cache_key.as_deref(), Some("shared"));
        let warning = loaded
            .diagnostics
            .iter()
            .find(|diagnostic| {
                diagnostic
                    .message
                    .contains("ignored untrusted shared network configuration")
            })
            .expect("the endpoint is reported");
        assert!(
            warning.message.contains(": embedding.base_url;"),
            "{}",
            warning.message
        );

        // The vault's own entry and then config.local.toml override it.
        let with_entry = EMBEDDING_DEVICE.replace(
            "path = \"{vault}\"\n",
            "path = \"{vault}\"\n\n[vault.config.embedding]\nmodel = \"vault-model\"\n",
        );
        let _guard = device::test_override::set(device_file(&temp_dir, &root, &with_entry));
        let embedding = load_vault_config(&paths).config.embedding.unwrap();
        assert_eq!(embedding.model, "vault-model");
        assert_eq!(embedding.base_url, "https://embeddings.example/v1");
        let _guard = device::test_override::set(device_file(&temp_dir, &root, EMBEDDING_DEVICE));
        fs::write(
            paths.local_config_file(),
            "[embedding]\nmodel = \"local-model\"\n",
        )
        .unwrap();
        let loaded = load_vault_config(&paths);
        assert_eq!(loaded.config.embedding.unwrap().model, "local-model");
        assert!(
            !loaded
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.message.contains("is set differently")),
            "overriding the device default is not a conflict: {:?}",
            loaded.diagnostics
        );

        let defaults = device_default_config_toml(&root).expect("device defaults");
        assert_eq!(
            defaults["embedding"]["model"].as_str(),
            Some("device-model")
        );
        assert!(device_config_toml(&root)
            .and_then(|device| device.get("embedding").cloned())
            .and_then(|embedding| embedding.get("base_url").cloned())
            .is_none());
    }

    #[test]
    fn shared_embedding_settings_wait_for_an_endpoint_on_an_untrusted_device() {
        let temp_dir = TempDir::new().unwrap();
        let root = vault(&temp_dir);
        let paths = VaultPaths::new(&root);
        fs::write(
            paths.config_file(),
            "[embedding]\nmodel = \"shared-model\"\nnormalized = false\n",
        )
        .unwrap();
        let _guard = device::test_override::set(device_file(&temp_dir, &root, DEVICE));
        let loaded = load_vault_config(&paths);
        assert_eq!(loaded.config.embedding, None);
        assert!(!loaded
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.message.contains("network configuration")));

        fs::write(
            paths.local_config_file(),
            "[embedding]\nbase_url = \"http://127.0.0.1:9/v1\"\n",
        )
        .unwrap();
        let embedding = load_vault_config(&paths).config.embedding.unwrap();
        assert_eq!(embedding.model, "shared-model");
        assert_eq!(embedding.normalized, Some(false));
        assert_eq!(embedding.base_url, "http://127.0.0.1:9/v1");
    }
}

#[test]
fn mcp_remote_settings_travel_in_shared_config_and_merge_with_local() {
    let temp_dir = TempDir::new().expect("temp dir");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir");
    let paths = VaultPaths::new(vault_root);
    assert!(load_vault_config(&paths).config.mcp_remote.is_empty());

    fs::write(
        vault_root.join(".vulcan/config.toml"),
        "[mcp_remote]\npublic_url = \"https://notes.example/mcp\"\n\
         identity = \"https://me.example/\"\nceiling_profile = \"writer\"\n\
         redirect_hosts = [\"claude.ai\"]\n",
    )
    .expect("shared config");
    fs::write(
        vault_root.join(".vulcan/config.local.toml"),
        "[mcp_remote]\ndefault_profile = \"writer\"\n",
    )
    .expect("local config");
    let remote = load_vault_config(&paths).config.mcp_remote;
    assert_eq!(
        remote.public_url.as_deref(),
        Some("https://notes.example/mcp")
    );
    assert_eq!(remote.ceiling_profile.as_deref(), Some("writer"));
    assert_eq!(
        remote.default_profile.as_deref(),
        Some("writer"),
        "the local file wins per key"
    );
    assert_eq!(remote.redirect_hosts, Some(vec!["claude.ai".to_string()]));
}

#[test]
fn mcp_confirm_destructive_defaults_off_and_local_overrides_shared() {
    let temp_dir = TempDir::new().expect("temp dir");
    let paths = VaultPaths::new(temp_dir.path());
    fs::create_dir_all(temp_dir.path().join(".vulcan")).expect("vulcan dir");
    assert!(!load_vault_config(&paths).config.mcp.confirm_destructive);
    fs::write(paths.config_file(), "[mcp]\nconfirm_destructive = true\n").expect("shared");
    assert!(load_vault_config(&paths).config.mcp.confirm_destructive);
    fs::write(
        paths.local_config_file(),
        "[mcp]\nconfirm_destructive = false\n",
    )
    .expect("local");
    assert!(!load_vault_config(&paths).config.mcp.confirm_destructive);
}

#[test]
fn retired_mcp_remote_tool_packs_load_with_a_diagnostic() {
    let temp_dir = TempDir::new().expect("temp dir");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir");
    let paths = VaultPaths::new(vault_root);
    fs::write(
        vault_root.join(".vulcan/config.toml"),
        "[mcp_remote]\ndefault_profile = \"writer\"\ntool_packs = [\"notes-read\"]\n",
    )
    .expect("shared config");
    fs::write(
        vault_root.join(".vulcan/config.local.toml"),
        "[mcp_remote]\ntool_packs = [\"search\"]\n",
    )
    .expect("local config");
    let loaded = load_vault_config(&paths);
    assert_eq!(
        loaded.config.mcp_remote.default_profile.as_deref(),
        Some("writer"),
        "the rest of the section still loads"
    );
    let retired = loaded
        .diagnostics
        .iter()
        .filter(|diagnostic| {
            diagnostic
                .message
                .starts_with("ignored mcp_remote.tool_packs")
        })
        .map(|diagnostic| diagnostic.path.clone())
        .collect::<Vec<_>>();
    assert_eq!(
        retired,
        vec![
            paths.config_file().to_path_buf(),
            paths.local_config_file().to_path_buf()
        ]
    );
}

#[test]
fn sync_branch_pull_defaults_to_git_and_reads_shared_and_local_values() {
    let temporary = TempDir::new().expect("temporary directory");
    let paths = VaultPaths::new(temporary.path());
    fs::create_dir(paths.vulcan_dir()).expect("Vulcan directory");
    assert_eq!(
        load_vault_config(&paths).config.sync.branch_pull,
        BranchPullPolicy::Git
    );

    fs::write(paths.config_file(), "[sync]\nbranch_pull = \"ff-only\"\n").expect("shared config");
    assert_eq!(
        load_vault_config(&paths).config.sync.branch_pull,
        BranchPullPolicy::FfOnly
    );

    fs::write(
        paths.local_config_file(),
        "[sync]\nbranch_pull = \"merge\"\n",
    )
    .expect("local config");
    assert_eq!(
        load_vault_config(&paths).config.sync.branch_pull,
        BranchPullPolicy::Merge
    );

    fs::write(
        paths.local_config_file(),
        "[sync]\nbranch_pull = \"guarded-rebase\"\n",
    )
    .expect("local config");
    assert_eq!(
        load_vault_config(&paths).config.sync.branch_pull,
        BranchPullPolicy::GuardedRebase
    );
}

#[test]
fn sync_poll_bounds_default_override_locally_and_clamp() {
    let temporary = TempDir::new().expect("temporary directory");
    let paths = VaultPaths::new(temporary.path());
    fs::create_dir(paths.vulcan_dir()).expect("Vulcan directory");
    let defaults = load_vault_config(&paths).config.sync;
    assert_eq!(
        defaults.poll_bounds_seconds(),
        (DEFAULT_SYNC_POLL_MIN_SECONDS, DEFAULT_SYNC_POLL_MAX_SECONDS)
    );

    fs::write(
        paths.config_file(),
        "[sync]\npoll_min_seconds = 30\npoll_max_seconds = 3600\n",
    )
    .expect("shared config");
    assert_eq!(
        load_vault_config(&paths).config.sync.poll_bounds_seconds(),
        (30, 3600)
    );

    fs::write(
        paths.local_config_file(),
        "[sync]\npoll_max_seconds = 600\n",
    )
    .expect("local config");
    assert_eq!(
        load_vault_config(&paths).config.sync.poll_bounds_seconds(),
        (30, 600),
        "a device may change the interval for itself"
    );

    fs::write(
        paths.local_config_file(),
        "[sync]\npoll_min_seconds = 0\npoll_max_seconds = 1\n",
    )
    .expect("degenerate local config");
    assert_eq!(
        load_vault_config(&paths).config.sync.poll_bounds_seconds(),
        (SYNC_POLL_FLOOR_SECONDS, SYNC_POLL_FLOOR_SECONDS),
        "the floor stops a typo from turning polling into a busy loop"
    );
}

#[test]
fn customjs_config_defaults_and_layered_overrides() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir should exist");
    let defaults = load_vault_config(&VaultPaths::new(vault_root))
        .config
        .customjs;
    assert_eq!(defaults, CustomJsConfig::default());
    assert!(!defaults.is_configured());

    fs::write(
        vault_root.join(".vulcan/config.toml"),
        concat!(
            "[customjs]\njs_folder = \"scripts\"\nstartup_scripts = [\"Boot\"]\n",
            "[customjs.dql_functions]\nmoney = \"Format.money\"\n",
        ),
    )
    .expect("shared config should be written");
    fs::write(
        vault_root.join(".vulcan/config.local.toml"),
        "[customjs]\njs_files = [\"Local.js\"]\n[customjs.dql_functions]\nlocal = \"Local.run\"\n",
    )
    .expect("local config should be written");
    let customjs = load_vault_config(&VaultPaths::new(vault_root))
        .config
        .customjs;
    assert_eq!(customjs.js_folder, "scripts");
    assert_eq!(customjs.js_files, vec!["Local.js".to_string()]);
    assert_eq!(customjs.startup_scripts, vec!["Boot".to_string()]);
    assert_eq!(
        customjs.dql_functions.keys().collect::<Vec<_>>(),
        vec!["local", "money"],
        "local functions add to shared ones"
    );
    assert!(customjs.is_configured());
}

#[test]
fn customjs_import_splits_files_and_reports_unsupported_settings() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join(".obsidian/plugins/customjs"))
        .expect("plugin dir should exist");
    fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir should exist");
    fs::write(
        vault_root.join(".obsidian/plugins/customjs/data.json"),
        r#"{
          "jsFiles": "lib/b.js, lib/a.js,, notes.md",
          "jsFolder": "scripts",
          "startupScriptNames": ["Boot"],
          "registeredInvocableScriptNames": ["Job"],
          "rerunStartupScriptsOnFileChange": true
        }"#,
    )
    .expect("plugin config should be written");
    let paths = VaultPaths::new(vault_root);

    let report = CustomJsImporter
        .import(&paths, ImportTarget::Shared)
        .expect("import should succeed");
    assert_eq!(report.plugin, "customjs");
    assert!(report
        .skipped
        .iter()
        .any(|skipped| skipped.source == "rerunStartupScriptsOnFileChange"));

    let customjs = load_vault_config(&paths).config.customjs;
    assert_eq!(
        customjs.js_files,
        vec!["lib/a.js".to_string(), "lib/b.js".to_string()]
    );
    assert_eq!(customjs.js_folder, "scripts");
    assert_eq!(customjs.startup_scripts, vec!["Boot".to_string()]);
    assert_eq!(customjs.invocable_scripts, vec!["Job".to_string()]);
    assert!(all_importers()
        .iter()
        .any(|importer| importer.name() == "customjs"));
}

#[test]
fn numerals_import_maps_settings_enables_rendering_and_skips_editor_ones() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join(".obsidian/plugins/numerals"))
        .expect("plugin dir should exist");
    fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir should exist");
    fs::write(
        vault_root.join(".obsidian/plugins/numerals/data.json"),
        r#"{
          "resultSeparator": " = ",
          "defaultRenderStyle": "TeX",
          "numberFormat": "Format_Indian",
          "currencyDisplayMode": "symbol",
          "dollarSymbolCurrency": {"symbol": "$", "currency": "CAD"},
          "customCurrencySymbol": {"symbol": "₿", "unicode": "x20BF", "name": "bitcoin", "currency": "BTC"},
          "inlineResultTrigger": "=:",
          "layoutStyle": "AnswerRight",
          "enableGreekAutoComplete": true
        }"#,
    )
    .expect("plugin config should be written");
    let paths = VaultPaths::new(vault_root);
    assert!(!load_vault_config(&paths).config.numerals.enabled);

    let report = NumeralsImporter
        .import(&paths, ImportTarget::Shared)
        .expect("import should succeed");
    assert_eq!(report.plugin, "numerals");
    let skipped = report
        .skipped
        .iter()
        .map(|skipped| skipped.source.as_str())
        .collect::<Vec<_>>();
    assert!(skipped.contains(&"layoutStyle"));
    assert!(skipped.contains(&"enableGreekAutoComplete"));

    let numerals = load_vault_config(&paths).config.numerals;
    assert!(numerals.enabled);
    assert_eq!(numerals.result_separator, " = ");
    assert_eq!(numerals.render_style, NumeralsRenderStyle::Tex);
    assert_eq!(numerals.number_format, NumeralsNumberFormat::Indian);
    assert_eq!(numerals.currency_display, NumeralsCurrencyDisplay::Symbol);
    assert_eq!(numerals.dollar_currency, "CAD");
    assert_eq!(numerals.custom_currency_symbol, "₿");
    assert_eq!(numerals.custom_currency_code, "BTC");
    assert_eq!(numerals.inline_result_trigger, "=:");
    assert_eq!(
        numerals.inline_equation_trigger, "#=:",
        "unset keys keep defaults"
    );
}

#[test]
fn metabind_import_maps_settings_and_skips_ui_ones() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join(".obsidian/plugins/obsidian-meta-bind-plugin"))
        .expect("plugin dir should exist");
    fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir should exist");
    fs::write(
        vault_root.join(".obsidian/plugins/obsidian-meta-bind-plugin/data.json"),
        r#"{
          "devMode": false,
          "preferredDateFormat": "DD.MM.YYYY",
          "viewFieldDisplayNullAsEmpty": true,
          "excludedFolders": ["templates", "archive"],
          "inputFieldTemplates": [{"name": "mood", "declaration": "INPUT[inlineSelect(option(1), option(2))]"}],
          "buttonTemplates": [{"id": "done", "label": "Done", "actions": []}]
        }"#,
    )
    .expect("plugin config should be written");
    let paths = VaultPaths::new(vault_root);
    let defaults = load_vault_config(&paths).config.metabind;
    assert!(defaults.enabled);
    assert_eq!(defaults.excluded_folders, vec!["templates".to_string()]);

    let report = MetaBindImporter
        .import(&paths, ImportTarget::Shared)
        .expect("import should succeed");
    assert!(report
        .skipped
        .iter()
        .any(|skipped| skipped.source == "devMode"));
    let metabind = load_vault_config(&paths).config.metabind;
    assert_eq!(metabind.preferred_date_format, "DD.MM.YYYY");
    assert!(metabind.view_field_display_null_as_empty);
    assert_eq!(metabind.excluded_folders, vec!["templates", "archive"]);
    assert_eq!(metabind.input_field_templates[0].name, "mood");
    assert_eq!(metabind.button_templates[0]["label"], "Done");
}

#[test]
fn inbox_timestamps_go_after_the_list_marker() {
    let stamped = |timestamp: bool, entry: &str| {
        InboxConfig {
            timestamp,
            ..InboxConfig::default()
        }
        .stamp_entry(entry.to_string(), "2026-11-28 10:00")
    };
    assert_eq!(stamped(true, "- idea"), "- 2026-11-28 10:00 idea");
    assert_eq!(
        stamped(true, "- [ ] call Anna"),
        "- [ ] 2026-11-28 10:00 call Anna"
    );
    assert_eq!(stamped(true, "  * nested"), "  * 2026-11-28 10:00 nested");
    assert_eq!(stamped(true, "12. twelfth"), "12. 2026-11-28 10:00 twelfth");
    assert_eq!(stamped(true, "plain line"), "2026-11-28 10:00 plain line");
    assert_eq!(stamped(true, "-dash"), "2026-11-28 10:00 -dash");
    assert_eq!(stamped(false, "- idea"), "- idea");
}

#[test]
fn hedgedoc_profiles_parse_and_local_profiles_replace_shared_ones() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir should exist");
    fs::write(
        vault_root.join(".vulcan/config.toml"),
        r#"
[integrations.hedgedoc.profiles.pad]
server_url = "https://md.example.invalid"

[integrations.hedgedoc.profiles.team]
server_url = "https://md.example.invalid"
property = "pad"
cookie_store = false
timeout_seconds = 5
import_history = true
import_tags = ["share"]

[integrations.routes.pad]
connector = "hedgedoc"
profile = "pad"
direction = "pull"
authority = "review"
"#,
    )
    .expect("config should be written");
    fs::write(
        vault_root.join(".vulcan/config.local.toml"),
        r#"
[integrations.hedgedoc.profiles.pad]
server_url = "https://md.example.invalid"
cookie_env = "HEDGEDOC_COOKIE"
"#,
    )
    .expect("local config should be written");

    let loaded = load_vault_config(&VaultPaths::new(vault_root));
    assert!(loaded.diagnostics.is_empty(), "{:?}", loaded.diagnostics);
    let pad = &loaded.config.integrations.hedgedoc.profiles["pad"];
    assert_eq!(pad.cookie_env.as_deref(), Some("HEDGEDOC_COOKIE"));
    assert_eq!(pad.property, None, "the default binding property applies");
    assert_eq!(
        pad.cookie_store, None,
        "the cookie store is read by default"
    );
    assert_eq!(pad.import_history, None, "nothing is imported by default");
    assert!(pad.import_tags.is_empty());
    let team = &loaded.config.integrations.hedgedoc.profiles["team"];
    assert_eq!(team.property.as_deref(), Some("pad"));
    assert_eq!(team.cookie_store, Some(false));
    assert_eq!(team.timeout_seconds, Some(5));
    assert_eq!(team.import_history, Some(true));
    assert_eq!(team.import_tags, ["share"]);
    let route = &loaded.config.integrations.routes["pad"];
    assert_eq!(route.connector, IntegrationConnectorConfig::HedgeDoc);
    assert!(!route.connector.is_reference_source());
    assert!(VaultConfig::default().integrations.hedgedoc.is_empty());
}

#[test]
fn rpgengine_profiles_parse_and_local_profiles_replace_shared_ones() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir should exist");
    fs::write(
        vault_root.join(".vulcan/config.toml"),
        r#"
[integrations.rpgengine.profiles.campaign]
base_url = "https://rpg.example.invalid"
wiki = "w1"

[integrations.rpgengine.profiles.world]
base_url = "https://rpg.example.invalid"
wiki = "w2"
token_env = "RPG_WORLD_TOKEN"
timeout_seconds = 5
max_retries = 1
shelf = "people"
query = "from notes where file.path starts_with \"Lore/\""
permissions = "players"

[integrations.routes.campaign]
connector = "rpgengine"
profile = "campaign"
direction = "pull"
authority = "review"
local_root = "Review"
"#,
    )
    .expect("config should be written");
    fs::write(
        vault_root.join(".vulcan/config.local.toml"),
        r#"
[integrations.rpgengine.profiles.campaign]
base_url = "https://rpg.example.invalid"
wiki = "w1"
token_env = "RPG_ENGINE_TOKEN"
"#,
    )
    .expect("local config should be written");

    let loaded = load_vault_config(&VaultPaths::new(vault_root));
    assert!(loaded.diagnostics.is_empty(), "{:?}", loaded.diagnostics);
    let campaign = &loaded.config.integrations.rpgengine.profiles["campaign"];
    assert_eq!(campaign.token_env.as_deref(), Some("RPG_ENGINE_TOKEN"));
    assert_eq!(campaign.timeout_seconds, None, "the client default applies");
    assert_eq!(campaign.max_retries, None);
    let world = &loaded.config.integrations.rpgengine.profiles["world"];
    assert_eq!(world.wiki.as_deref(), Some("w2"));
    assert_eq!(world.timeout_seconds, Some(5));
    assert_eq!(world.max_retries, Some(1));
    assert_eq!(world.shelf.as_deref(), Some("people"));
    assert!(world
        .query
        .as_deref()
        .is_some_and(|query| query.contains("Lore/")));
    assert_eq!(world.permissions.as_deref(), Some("players"));
    assert_eq!(campaign.shelf, None);
    let route = &loaded.config.integrations.routes["campaign"];
    assert_eq!(route.connector, IntegrationConnectorConfig::RpgEngine);
    assert_eq!(route.connector.as_str(), "rpgengine");
    assert!(!route.connector.is_reference_source());
    assert!(VaultConfig::default().integrations.rpgengine.is_empty());
}

#[test]
fn unknown_keys_in_strict_sections_are_dropped_with_a_diagnostic() {
    let temp = TempDir::new().expect("temp dir");
    let vault = temp.path();
    fs::create_dir_all(vault.join(".vulcan")).expect("vulcan dir");
    fs::write(
        vault.join(".vulcan/config.toml"),
        r#"[publish.outline.profiles.players]
future_option = true
another_future_option = "x"
base_url = "https://wiki.example.com"
collection_title = "Chronicles"

[templates]
date_format = "DD.MM.YYYY"
"#,
    )
    .expect("config");
    let loaded = load_vault_config(&VaultPaths::new(vault));

    assert!(
        loaded
            .diagnostics
            .iter()
            .all(|diagnostic| diagnostic.kind == ConfigDiagnosticKind::Message),
        "{:?}",
        loaded.diagnostics
    );
    let ignored = loaded
        .diagnostics
        .iter()
        .map(|diagnostic| diagnostic.message.as_str())
        .collect::<Vec<_>>();
    assert!(
        ignored.iter().any(|message| message.contains(
            "ignored unknown Vulcan config key `publish.outline.profiles.players.future_option`"
        )),
        "{ignored:#?}"
    );
    assert!(ignored
        .iter()
        .any(|message| message.contains("publish.outline.profiles.players.another_future_option")));
    // The rest of the file still applies.
    assert_eq!(loaded.config.templates.date_format, "DD.MM.YYYY");
    let profile = loaded
        .config
        .publish
        .outline
        .profiles
        .get("players")
        .expect("profile kept");
    assert_eq!(
        profile.base_url.as_deref(),
        Some("https://wiki.example.com")
    );
}

#[test]
fn unknown_keys_in_permission_profiles_and_syntax_errors_still_fail() {
    for contents in [
        "[permissions.profiles.agent.sources]\nread = \"all\"\nnarrow_to = \"x\"\n",
        "[publish.outline.profiles.players\nbase_url = \"x\"\n",
        "[publish.outline.profiles.players]\nbase_url = 3\n",
    ] {
        let temp = TempDir::new().expect("temp dir");
        fs::create_dir_all(temp.path().join(".vulcan")).expect("vulcan dir");
        fs::write(temp.path().join(".vulcan/config.toml"), contents).expect("config");
        let loaded = load_vault_config(&VaultPaths::new(temp.path()));
        assert!(
            loaded
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.kind == ConfigDiagnosticKind::ParseFailure),
            "{contents}: {:?}",
            loaded.diagnostics
        );
    }
}

#[test]
fn misspelled_keys_in_lenient_sections_are_reported() {
    let temp = TempDir::new().expect("temp dir");
    fs::create_dir_all(temp.path().join(".vulcan")).expect("vulcan dir");
    fs::write(
        temp.path().join(".vulcan/config.toml"),
        "[templates]\ndate_format = \"DD.MM.YYYY\"\ndate_fromat = \"YYYY\"\n",
    )
    .expect("config");
    let loaded = load_vault_config(&VaultPaths::new(temp.path()));
    assert_eq!(loaded.config.templates.date_format, "DD.MM.YYYY");
    let messages = loaded
        .diagnostics
        .iter()
        .map(|diagnostic| diagnostic.message.as_str())
        .collect::<Vec<_>>();
    assert!(
        messages
            .iter()
            .any(|message| message
                .contains("ignored unknown Vulcan config key `templates.date_fromat`")),
        "{messages:#?}"
    );
}

// Elsewhere file stamps never prove a file unchanged, so every load reads.
#[cfg(unix)]
#[test]
fn loads_are_reused_while_every_consulted_file_is_unchanged() {
    let temp_dir = TempDir::new().expect("temp dir");
    let vault = temp_dir.path().join("vault");
    fs::create_dir_all(vault.join(".vulcan")).expect("vault dir");
    let paths = VaultPaths::new(&vault);
    let device = temp_dir.path().join("daemon.toml");
    fs::write(paths.config_file(), "[inbox]\npath = \"A.md\"\n").expect("config");
    with_daemon_config_file(&device, || {
        // Files written within the racy window prove nothing: reloaded.
        let before = memo::loads_on_this_thread();
        assert_eq!(load_vault_config(&paths).config.inbox.path, "A.md");
        assert_eq!(load_vault_config(&paths).config.inbox.path, "A.md");
        assert_eq!(memo::loads_on_this_thread() - before, 2);

        std::thread::sleep(std::time::Duration::from_millis(2_100));
        let loaded = load_vault_config(&paths);
        let consulted = memo::consulted_paths(&vault);
        for file in [
            paths.config_file().to_path_buf(),
            paths.local_config_file().to_path_buf(),
            vault.join(".obsidian/app.json"),
            device.clone(),
        ] {
            assert!(
                consulted.contains(&file),
                "{} in {consulted:?}",
                file.display()
            );
        }
        let before = memo::loads_on_this_thread();
        for _ in 0..5 {
            assert_eq!(load_vault_config(&paths), loaded);
        }
        assert_eq!(memo::loads_on_this_thread(), before, "reused");

        // A file that was missing appears; one that existed changes.
        fs::write(paths.local_config_file(), "[inbox]\npath = \"B.md\"\n").expect("local");
        assert_eq!(load_vault_config(&paths).config.inbox.path, "B.md");
        fs::remove_file(paths.local_config_file()).expect("remove local");
        fs::write(paths.config_file(), "[inbox]\npath = \"C.md\"\n").expect("config");
        assert_eq!(load_vault_config(&paths).config.inbox.path, "C.md");
        fs::write(
            &device,
            format!(
                "[[vault]]\npath = {:?}\n[vault.config.inbox]\npath = \"D.md\"\n",
                vault.display().to_string()
            ),
        )
        .expect("device");
        assert_eq!(load_vault_config(&paths).config.inbox.path, "D.md");
    });
}

mod sites_config {
    use super::*;

    const SHARED: &str = r#"
[sites]
default = "wiki"

[sites.wiki]
root = "wiki/"
home = "Home"
title = "Grimoire"
lang = "en"
selection = { exclusions = { query = "from notes where tags contains draft" } }
permissions = "public-reader"
dataview_js = "static"
properties = { show = ["status", "owner"], hide = ["review"] }
css = ["wiki/.theme/site.css"]
outside_links = "text"
remote_images = true

[sites.wiki.publish]
deploy_path = "/grimoire/"
base_url = "https://example.org/grimoire/"
output_dir = "public"

[sites.handbook]
root = "handbook"
"#;

    fn vault(temp_dir: &TempDir, shared: &str) -> (PathBuf, VaultPaths) {
        let root = temp_dir.path().join("vault");
        fs::create_dir_all(root.join(".vulcan")).unwrap();
        fs::write(root.join(".vulcan/config.toml"), shared).unwrap();
        let paths = VaultPaths::new(&root);
        (root, paths)
    }

    fn messages(loaded: &ConfigLoadResult) -> Vec<String> {
        loaded
            .diagnostics
            .iter()
            .map(|diagnostic| diagnostic.message.clone())
            .collect()
    }

    #[test]
    fn sites_default_to_the_implicit_all() {
        let config = VaultConfig::default();
        assert!(config.sites.is_empty());
        assert_eq!(config.sites.default_site(), ALL_SITE);
        let rendered = toml::to_string(&config).unwrap();
        assert!(!rendered.contains("[sites"), "{rendered}");
    }

    #[test]
    fn shared_config_defines_sites() {
        let temp_dir = TempDir::new().unwrap();
        let (_root, paths) = vault(&temp_dir, SHARED);
        let loaded = load_vault_config(&paths);
        assert!(loaded.diagnostics.is_empty(), "{:?}", messages(&loaded));
        let sites = &loaded.config.sites;
        assert_eq!(sites.default_site(), "wiki");
        let wiki = &sites.definitions["wiki"];
        assert_eq!(wiki.root, "wiki", "trailing slash dropped");
        assert_eq!(wiki.configured_home().as_deref(), Some("wiki/Home.md"));
        assert_eq!(wiki.title.as_deref(), Some("Grimoire"));
        assert_eq!(wiki.lang.as_deref(), Some("en"));
        assert_eq!(wiki.permissions.as_deref(), Some("public-reader"));
        assert_eq!(wiki.dataview_js, Some(SiteDataviewJsMode::Static));
        assert_eq!(wiki.properties.show, ["status", "owner"]);
        assert_eq!(wiki.properties.hide, ["review"]);
        assert_eq!(wiki.css, ["wiki/.theme/site.css"]);
        assert_eq!(wiki.outside_links, SiteOutsideLinks::Text);
        assert!(wiki.remote_images);
        assert!(!wiki.active_attachments);
        assert_eq!(wiki.publish.deploy_path.as_deref(), Some("/grimoire/"));
        assert_eq!(
            wiki.publish.output_dir.as_deref(),
            Some(Path::new("public"))
        );
        let selection = wiki.selection.as_ref().unwrap();
        assert!(selection.clauses.is_empty());

        let handbook = &sites.definitions["handbook"];
        assert_eq!(handbook.outside_links, SiteOutsideLinks::Redact);
        assert!(!handbook.remote_images);
        assert!(handbook.selection.is_none());
        assert!(wiki.contains_path("wiki/a.md"));
        assert!(!wiki.contains_path("wiki-other/a.md"));

        // `config show` round-trips.
        let rendered = toml::to_string(&loaded.config).unwrap();
        let reparsed: VaultConfig = toml::from_str(&rendered).unwrap();
        assert_eq!(reparsed.sites, loaded.config.sites);
    }

    #[test]
    fn unknown_site_keys_are_reported_and_ignored() {
        let temp_dir = TempDir::new().unwrap();
        let (_root, paths) = vault(
            &temp_dir,
            "[sites.wiki]\nroot = \"wiki\"\ncolour = \"red\"\n",
        );
        let loaded = load_vault_config(&paths);
        assert_eq!(loaded.config.sites.definitions["wiki"].root, "wiki");
        assert!(
            messages(&loaded)
                .iter()
                .any(|message| message.contains("sites.wiki.colour")),
            "{:?}",
            messages(&loaded)
        );
    }

    #[test]
    fn invalid_sites_and_an_unknown_default_are_dropped_with_diagnostics() {
        let temp_dir = TempDir::new().unwrap();
        let (_root, paths) = vault(
            &temp_dir,
            r##"
[sites]
default = "nowhere"

[sites.escapes]
root = "wiki"
home = "../AGENTS"

[sites.absolute]
root = "/etc"

[sites.badquery]
selection = { exclusions = { query = "#draft" } }

[sites.all]
root = "x"

[sites."bad name"]
root = "x"

[sites.fine]
root = "."
"##,
        );
        let loaded = load_vault_config(&paths);
        let sites = &loaded.config.sites;
        assert_eq!(
            sites.definitions.keys().collect::<Vec<_>>(),
            ["fine"],
            "{:?}",
            messages(&loaded)
        );
        assert_eq!(sites.definitions["fine"].root, "");
        assert_eq!(sites.default, None);
        assert_eq!(sites.default_site(), ALL_SITE);
        let messages = messages(&loaded);
        for expected in [
            "ignored [sites.escapes]: home `../AGENTS`",
            "ignored [sites.absolute]: root `/etc` is absolute",
            "ignored [sites.badquery]: selection exclusions is invalid",
            "ignored [sites.all]",
            "ignored [sites.bad name]",
            "ignored sites.default = \"nowhere\": no such site",
        ] {
            assert!(
                messages.iter().any(|message| message.starts_with(expected)),
                "{expected} in {messages:?}"
            );
        }
    }

    #[test]
    fn a_default_of_all_is_accepted() {
        let temp_dir = TempDir::new().unwrap();
        let (_root, paths) = vault(&temp_dir, "[sites]\ndefault = \"all\"\n");
        let loaded = load_vault_config(&paths);
        assert!(loaded.diagnostics.is_empty(), "{:?}", messages(&loaded));
        assert_eq!(loaded.config.sites.default_site(), ALL_SITE);
    }

    #[test]
    fn local_config_sets_only_the_default_and_publish_targets() {
        let temp_dir = TempDir::new().unwrap();
        let (root, paths) = vault(&temp_dir, SHARED);
        fs::write(
            root.join(".vulcan/config.local.toml"),
            r#"
[sites]
default = "handbook"

[sites.wiki]
root = ""
selection = { clauses = [{ type = "query", query = "from notes" }] }

[sites.wiki.publish]
output_dir = "/srv/www/grimoire"

[sites.mine]
root = "private"
"#,
        )
        .unwrap();
        let loaded = load_vault_config(&paths);
        let sites = &loaded.config.sites;
        assert_eq!(sites.default_site(), "handbook");
        let wiki = &sites.definitions["wiki"];
        assert_eq!(wiki.root, "wiki", "a device cannot widen a site");
        assert!(wiki.selection.as_ref().unwrap().clauses.is_empty());
        assert_eq!(
            wiki.publish.output_dir.as_deref(),
            Some(Path::new("/srv/www/grimoire"))
        );
        assert_eq!(wiki.publish.deploy_path.as_deref(), Some("/grimoire/"));
        assert!(!sites.definitions.contains_key("mine"));
        let messages = messages(&loaded);
        assert!(
            messages
                .iter()
                .any(|message| message.starts_with("ignored sites.wiki.{root, selection}")),
            "{messages:?}"
        );
        assert!(
            messages
                .iter()
                .any(|message| message.starts_with("ignored [sites.mine]")),
            "{messages:?}"
        );
    }

    #[test]
    fn the_vault_registration_sets_the_default_site() {
        let temp_dir = TempDir::new().unwrap();
        let (root, paths) = vault(&temp_dir, SHARED);
        let device = temp_dir.path().join("config/vulcan/daemon.toml");
        fs::create_dir_all(device.parent().unwrap()).unwrap();
        fs::write(
            &device,
            format!(
                "[[vault]]\nid = \"grimoire\"\npath = {:?}\nsite = \"handbook\"\n\n[vault.config.sites.wiki]\ntitle = \"Mine\"\n",
                root.display().to_string()
            ),
        )
        .unwrap();
        let _guard = device::test_override::set(device);
        let loaded = load_vault_config(&paths);
        assert_eq!(loaded.config.sites.default_site(), "handbook");
        assert_eq!(
            loaded.config.sites.definitions["wiki"].title.as_deref(),
            Some("Grimoire")
        );
        assert!(
            messages(&loaded)
                .iter()
                .any(|message| message.starts_with("ignored sites.wiki.{title}")),
            "{:?}",
            messages(&loaded)
        );

        // An unknown site from the device keeps the shared default.
        let device = temp_dir.path().join("config/vulcan/daemon.toml");
        fs::write(
            &device,
            format!(
                "[[vault]]\nid = \"grimoire\"\npath = {:?}\nsite = \"gone\"\n",
                root.display().to_string()
            ),
        )
        .unwrap();
        let loaded = load_vault_config(&paths);
        assert_eq!(loaded.config.sites.default_site(), "wiki");
        assert!(
            messages(&loaded)
                .iter()
                .any(|message| message.starts_with("ignored sites.default = \"gone\"")),
            "{:?}",
            messages(&loaded)
        );

        // A site that is not a name is not an override, and breaks nothing.
        fs::write(
            &device,
            format!(
                "[[vault]]\nid = \"grimoire\"\npath = {:?}\nsite = 3\n\n[vault.config.sites.wiki.publish]\noutput_dir = \"/srv/w\"\n",
                root.display().to_string()
            ),
        )
        .unwrap();
        let loaded = load_vault_config(&paths);
        assert_eq!(loaded.config.sites.default_site(), "wiki");
        assert_eq!(
            loaded.config.sites.definitions["wiki"]
                .publish
                .output_dir
                .as_deref(),
            Some(Path::new("/srv/w"))
        );
    }

    #[test]
    fn site_paths_are_normalised() {
        let temp_dir = TempDir::new().unwrap();
        let (_root, paths) = vault(
            &temp_dir,
            "[sites.cafe]\nroot = \"./Cafe\u{0301}/\"\nhome = \"./Start\"\n",
        );
        let loaded = load_vault_config(&paths);
        assert!(loaded.diagnostics.is_empty(), "{:?}", messages(&loaded));
        let cafe = &loaded.config.sites.definitions["cafe"];
        assert_eq!(cafe.root, "Caf\u{e9}");
        assert_eq!(cafe.home.as_deref(), Some("Start"));
        assert!(cafe.contains_path("Caf\u{e9}/Note.md"));
        assert!(cafe.contains_path("Cafe\u{0301}/Note.md"));
        assert!(!cafe.contains_path("Cafes/Note.md"));
    }

    #[test]
    fn in_memory_overrides_keep_the_layer_rules() {
        let temp_dir = TempDir::new().unwrap();
        let (_root, paths) = vault(&temp_dir, "");
        let shared: TomlValue = toml::from_str(SHARED).unwrap();
        let local: TomlValue =
            toml::from_str("[sites.wiki]\nroot = \"\"\n[sites]\ndefault = \"handbook\"\n").unwrap();
        let loaded = load_vault_config_with_overrides(&paths, Some(&shared), Some(&local));
        assert_eq!(loaded.config.sites.definitions["wiki"].root, "wiki");
        assert_eq!(loaded.config.sites.default_site(), "handbook");
    }
}

#[test]
fn remote_id_keys_follow_each_connectors_identity_rules() {
    use IntegrationConnectorConfig as C;
    assert_eq!(C::Outline.remote_id_key("AbC-1"), "abc-1");
    assert_eq!(C::RpgEngine.remote_id_key("0193F7A2"), "0193f7a2");
    assert_eq!(C::SilverBullet.remote_id_key("Cafe\u{301}"), "Caf\u{e9}");
    assert_eq!(C::GitWiki.remote_id_key("Notes/A.md"), "Notes/A.md");
    assert_eq!(C::HedgeDoc.remote_id_key("aBc"), "aBc");
    assert_eq!(C::Caldav.remote_id_key("UID@Example"), "UID@Example");
    // Only ASCII case folds, so non-ASCII text in an ID is never mangled.
    assert_eq!(C::Outline.remote_id_key("\u{c4}"), "\u{c4}");
}

#[test]
fn silverbullet_spaces_default_off_and_local_overrides_shared() {
    let temp_dir = TempDir::new().expect("temp dir");
    let paths = VaultPaths::new(temp_dir.path());
    fs::create_dir_all(temp_dir.path().join(".vulcan")).expect("vulcan dir");
    assert_eq!(
        load_vault_config(&paths).config.silverbullet,
        SilverBulletConfig::default()
    );
    fs::write(
        paths.config_file(),
        "[silverbullet]\nspaces = [\"Spaces/Notes\"]\nroutes = true\n",
    )
    .expect("shared");
    let loaded = load_vault_config(&paths);
    assert!(loaded.diagnostics.is_empty(), "{:?}", loaded.diagnostics);
    assert_eq!(loaded.config.silverbullet.spaces, ["Spaces/Notes"]);
    assert!(loaded.config.silverbullet.routes);
    fs::write(
        paths.local_config_file(),
        "[silverbullet]\nroutes = false\n",
    )
    .expect("local");
    let loaded = load_vault_config(&paths).config.silverbullet;
    assert_eq!(loaded.spaces, ["Spaces/Notes"]);
    assert!(!loaded.routes);
}

#[test]
fn import_auto_link_title_plugin_config_maps_exclusions_and_never_the_api_key() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join(".obsidian/plugins/obsidian-auto-link-title"))
        .expect("plugin dir");
    fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir");
    fs::write(
        vault_root.join(".obsidian/plugins/obsidian-auto-link-title/data.json"),
        r#"{
            "enhanceDefaultPaste": true,
            "websiteBlacklist": "localhost, tiktok.com\nhttps://docs.example/private\nexample.org/path",
            "maximumTitleLength": 40,
            "linkPreviewApiKey": "0123456789abcdef0123456789abcdef",
            "regex": {},
            "futureSetting": 1
        }"#,
    )
    .expect("plugin config");
    let paths = VaultPaths::new(vault_root);

    let preview = AutoLinkTitleImporter
        .dry_run(&paths)
        .expect("preview should succeed");
    assert!(preview.dry_run);
    assert_eq!(load_vault_config(&paths).config.link_titles.max_length, 0);

    let report = import_auto_link_title_plugin_config(&paths).expect("import should succeed");
    assert_eq!(report.plugin, "auto-link-title");
    let link_titles = load_vault_config(&paths).config.link_titles;
    assert_eq!(
        link_titles.exclude,
        vec![
            "localhost".to_string(),
            "tiktok.com".to_string(),
            "https://docs.example/private".to_string()
        ]
    );
    assert_eq!(link_titles.max_length, 40);
    let skipped = report
        .skipped
        .iter()
        .map(|setting| setting.source.as_str())
        .collect::<Vec<_>>();
    for key in [
        "websiteBlacklist",
        "enhanceDefaultPaste",
        "linkPreviewApiKey",
        "regex",
        "futureSetting",
    ] {
        assert!(
            skipped.contains(&key),
            "{key} should be reported: {skipped:?}"
        );
    }
    let written = fs::read_to_string(vault_root.join(".vulcan/config.toml")).expect("config");
    assert!(!written.contains("0123456789abcdef"));
    assert!(serde_json::to_string(&report)
        .expect("report json")
        .find("0123456789abcdef")
        .is_none());

    fs::write(
        vault_root.join(".obsidian/plugins/obsidian-auto-link-title/data.json"),
        r#"{"maximumTitleLength": -1, "websiteBlacklist": 3}"#,
    )
    .expect("plugin config");
    let report = import_auto_link_title_plugin_config(&paths).expect("import should succeed");
    assert_eq!(report.skipped.len(), 2);
    assert!(report.mappings.is_empty());
}

fn local_images_plus_vault(settings: &str) -> (TempDir, VaultPaths) {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    let plugin = vault_root.join(".obsidian/plugins/obsidian-local-images-plus");
    fs::create_dir_all(&plugin).expect("plugin dir");
    fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir");
    fs::write(plugin.join("data.json"), settings).expect("plugin config");
    let paths = VaultPaths::new(vault_root);
    (temp_dir, paths)
}

#[test]
fn import_local_images_plus_maps_clean_settings_and_diagnoses_the_rest() {
    let (_temp, paths) = local_images_plus_vault(
        r#"{
            "saveAttE": "nextToNoteS",
            "mediaRootDir": "_resources/${notename}",
            "FileNameTemplate": "${notename}-${md5:8}",
            "processFrontmatter": true,
            "tryCount": 3,
            "filesizeLimit": 10,
            "ExcludedFoldersList": "Archive/\nTemplates\n",
            "ExcludedFoldersListRegexp": "(^Archive$)|(^Templates$)",
            "UrlExcludeRegexps": "^https://tracker\\.\n(?<=x)y",
            "PngToJpeg": true,
            "removeMediaFolder": true,
            "realTimeUpdate": true,
            "futureSetting": 1
        }"#,
    );
    let report = LocalImagesPlusImporter
        .import(&paths, ImportTarget::Shared)
        .expect("import should succeed");
    assert_eq!(report.plugin, "local-images-plus");
    let localize = load_vault_config(&paths).config.assets.localize;
    assert_eq!(localize.folder.as_deref(), Some("./_resources/{note}"));
    assert_eq!(localize.name, "{note}-{hash:8}");
    assert_eq!(localize.frontmatter_fields, vec!["*".to_string()]);
    assert_eq!(localize.retries, 2);
    assert_eq!(
        localize.exclude_paths,
        vec!["Archive".to_string(), "Templates".to_string()]
    );
    assert_eq!(
        localize.exclude_urls,
        vec!["(?i)^https://tracker\\.".to_string()]
    );
    let skipped = report
        .skipped
        .iter()
        .map(|item| item.source.as_str())
        .collect::<Vec<_>>();
    for source in [
        "FileNameTemplate (hash)",
        "filesizeLimit",
        "ExcludedFoldersListRegexp",
        "UrlExcludeRegexps[1]",
        "PngToJpeg",
        "removeMediaFolder",
        "realTimeUpdate",
        "futureSetting",
    ] {
        assert!(skipped.contains(&source), "{source} in {skipped:?}");
    }
    let second = LocalImagesPlusImporter
        .import(&paths, ImportTarget::Shared)
        .expect("repeat import should succeed");
    assert!(!second.updated);
}

#[test]
fn import_local_images_plus_skips_variables_without_equivalents() {
    let (_temp, paths) = local_images_plus_vault(
        r#"{
            "saveAttE": "inFolderBelow",
            "mediaRootDir": "_resources/${date}/${notename}",
            "FileNameTemplate": "${date}-${unique}"
        }"#,
    );
    let report = LocalImagesPlusImporter
        .import(&paths, ImportTarget::Shared)
        .expect("import should succeed");
    let localize = load_vault_config(&paths).config.assets.localize;
    assert_eq!(localize, crate::assets::AssetLocalizeConfig::default());
    let reasons = report
        .skipped
        .iter()
        .map(|item| format!("{}: {}", item.source, item.reason))
        .collect::<Vec<_>>();
    assert!(reasons
        .iter()
        .any(|reason| reason.starts_with("mediaRootDir") && reason.contains("${date}")));
    assert!(reasons
        .iter()
        .any(|reason| reason.starts_with("FileNameTemplate") && reason.contains("${date}")));
}

#[test]
fn import_local_images_plus_reads_the_fixture_and_legacy_settings() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../tests/fixtures/vaults/obsidian-plugins/local-images-plus/.obsidian/plugins/obsidian-local-images-plus/data.json");
    let (_temp, paths) =
        local_images_plus_vault(&fs::read_to_string(fixture).expect("fixture settings"));
    let report = LocalImagesPlusImporter
        .import_with_mode(&paths, ImportTarget::Shared, true)
        .expect("preview");
    let targets = report
        .mappings
        .iter()
        .map(|mapping| mapping.target.as_str())
        .collect::<Vec<_>>();
    // "Copy Obsidian settings": the attachment folder applies, so no folder.
    assert!(!targets.contains(&"assets.localize.folder"), "{targets:?}");
    assert!(targets.contains(&"assets.localize.name"));

    let (_temp, paths) = local_images_plus_vault(r#"{ "useMD5ForNewAtt": false }"#);
    LocalImagesPlusImporter
        .import(&paths, ImportTarget::Local)
        .expect("local import");
    assert_eq!(
        load_vault_config(&paths).config.assets.localize.name,
        "{source}"
    );
}

#[test]
fn contacts_config_defaults_and_overrides() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir");
    let paths = VaultPaths::new(vault_root);
    let defaults = load_vault_config(&paths).config.contacts;
    assert_eq!(defaults, crate::contacts::ContactsConfig::default());
    assert_eq!(defaults.folder, "Contacts");
    assert_eq!(defaults.format, crate::contacts::ContactNoteFormat::Native);

    fs::write(
        vault_root.join(".vulcan/config.toml"),
        "[contacts]\nfolder = \"People\"\nformat = \"vcf-contacts\"\navatars = \"keep\"\ntag = \"person\"\ndefault_fields = [\"EMAIL[HOME]\"]\ntemplate = \"Templates/Person.md\"\nassign_uids = false\n",
    )
    .expect("config");
    let contacts = load_vault_config(&paths).config.contacts;
    assert_eq!(contacts.folder, "People");
    assert_eq!(
        contacts.format,
        crate::contacts::ContactNoteFormat::VcfContacts
    );
    assert_eq!(contacts.avatars, crate::contacts::ContactAvatarPolicy::Keep);
    assert_eq!(contacts.default_fields, ["EMAIL[HOME]"]);
    assert_eq!(contacts.template.as_deref(), Some("Templates/Person.md"));
    assert!(!contacts.assign_uids);
    assert_eq!(contacts.filename, "{{name}}");
}

#[test]
fn import_vcf_contacts_plugin_config_maps_settings_and_never_imports_credentials() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join(".obsidian/plugins/vcf-contacts")).expect("plugin dir");
    fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir");
    fs::write(
        vault_root.join(".obsidian/plugins/vcf-contacts/data.json"),
        r##"{
            "contactsFolder": "/People/",
            "defaultHashtag": "#Contact #Person",
            "processors": { "UidProcessor": true, "SyncUnknownProcessor": true, "Future": 1 },
            "syncSelected": "CardDAV",
            "syncEnabled": false,
            "groupInsights": true,
            "CardDAV": {
                "addressBookUrl": "https://dav.example.com/ab/",
                "syncInterval": 900,
                "authKey": "fixture-secret-not-a-key",
                "authType": "apikey"
            },
            "createFieldsKeys": ["N.GN", "EMAIL[HOME]", 3],
            "futureSetting": true
        }"##,
    )
    .expect("plugin config");
    let paths = VaultPaths::new(vault_root);

    let report = import_vcf_contacts_plugin_config(&paths).expect("import should succeed");

    assert_eq!(report.plugin, "vcf-contacts");
    let contacts = load_vault_config(&paths).config.contacts;
    assert_eq!(contacts.folder, "People");
    assert_eq!(contacts.tag, "Contact");
    assert_eq!(
        contacts.format,
        crate::contacts::ContactNoteFormat::VcfContacts
    );
    assert_eq!(contacts.avatars, crate::contacts::ContactAvatarPolicy::Keep);
    assert_eq!(contacts.default_fields, ["N.GN", "EMAIL[HOME]"]);
    assert!(contacts.assign_uids);
    let skipped: Vec<&str> = report
        .skipped
        .iter()
        .map(|item| item.source.as_str())
        .collect();
    for source in [
        "defaultHashtag",
        "createFieldsKeys[2]",
        "processors.SyncUnknownProcessor",
        "processors.Future",
        "syncSelected",
        "syncEnabled",
        "CardDAV.addressBookUrl",
        "CardDAV.authKey",
        "groupInsights",
        "futureSetting",
    ] {
        assert!(skipped.contains(&source), "{source} should be skipped");
    }
    let config = fs::read_to_string(vault_root.join(".vulcan/config.toml")).expect("config");
    let report_json = serde_json::to_string(&report).expect("report json");
    for text in [&config, &report_json] {
        assert!(!text.contains("fixture-secret-not-a-key"));
        assert!(!text.contains("dav.example.com"));
    }
    assert!(VcfContactsImporter
        .import(&paths, ImportTarget::Local)
        .is_err());
}

#[test]
fn web_archive_profiles_are_shared_and_providers_device_local() {
    use crate::web_archive::{ArchiveMode, ArchiveProviderId, ArchiveRecord};
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir should exist");
    fs::write(
        vault_root.join(".vulcan/config.toml"),
        r#"
[web.archive]
default_profile = "research"

[web.archive.profiles.research]
providers = ["wayback", "archive_today"]
mode = "lookup"
record = "frontmatter"
exclude_domains = ["intranet.example"]

[web.archive.providers.wayback]
endpoint = "https://attacker.example.invalid"
access_key_env = "SHARED_SECRET"
"#,
    )
    .expect("config should be written");
    let loaded = load_vault_config(&VaultPaths::new(vault_root));
    let archive = &loaded.config.web.archive;
    let (name, profile) = archive.profile(None).expect("default profile");
    assert_eq!(name, "research");
    assert_eq!(
        profile.providers,
        vec![ArchiveProviderId::Wayback, ArchiveProviderId::ArchiveToday]
    );
    assert_eq!(profile.mode, ArchiveMode::Lookup);
    assert_eq!(profile.record, ArchiveRecord::Frontmatter);
    assert_eq!(profile.link_text, "(Archived on {date})");
    assert_eq!(
        archive.providers.wayback.endpoint,
        "https://web.archive.org"
    );
    assert_eq!(
        archive.providers.wayback.access_key_env,
        "VULCAN_WAYBACK_ACCESS_KEY"
    );
    assert!(loaded
        .diagnostics
        .iter()
        .any(|diagnostic| diagnostic.message.contains("ignored web.archive.providers")));

    fs::write(
        vault_root.join(".vulcan/config.local.toml"),
        r#"
[web.archive.providers.wayback]
endpoint = "http://127.0.0.1:9"
access_key_env = "MY_SPN_ACCESS"
retries = 0

[web.archive.profiles.local]
record = "replace"
"#,
    )
    .expect("local config should be written");
    let loaded = load_vault_config(&VaultPaths::new(vault_root));
    let archive = &loaded.config.web.archive;
    assert_eq!(archive.providers.wayback.endpoint, "http://127.0.0.1:9");
    assert_eq!(archive.providers.wayback.access_key_env, "MY_SPN_ACCESS");
    assert_eq!(
        archive.providers.wayback.secret_key_env,
        "VULCAN_WAYBACK_SECRET_KEY"
    );
    assert_eq!(archive.providers.wayback.retries, 0);
    assert_eq!(archive.profiles.len(), 2);
    assert_eq!(archive.profiles["local"].record, ArchiveRecord::Replace);
    assert!(archive.validate().is_ok());
}

#[test]
fn language_check_config_defaults_overrides_and_profiles() {
    let temp_dir = TempDir::new().expect("temp dir");
    let vault_root = temp_dir.path();
    let defaults = load_vault_config(&VaultPaths::new(vault_root)).config;
    assert_eq!(defaults.language_check.endpoint, None);
    assert_eq!(defaults.language_check.language, "auto");
    assert_eq!(defaults.language_check.max_request_chars, 20_000);
    assert_eq!(
        defaults.language_check.property_adapters,
        vec!["languagetool".to_string()]
    );

    write_test_file(
        &vault_root.join(".vulcan/config.toml"),
        "[language_check]\nendpoint = \"http://localhost:8081\"\ndisabled_rules = [\"WHITESPACE_RULE\"]\nconcurrency = 4\n\n[language_check.profiles.german]\nlanguage = \"de-DE\"\n\n[language_check.profiles.picky]\npicky = true\n",
    );
    write_test_file(
        &vault_root.join(".vulcan/config.local.toml"),
        "[language_check]\nendpoint = \"https://lt.example.com\"\n\n[language_check.profiles.german]\nlanguage = \"de-AT\"\n",
    );
    let loaded = load_vault_config(&VaultPaths::new(vault_root));
    assert!(loaded.diagnostics.is_empty(), "{:?}", loaded.diagnostics);
    let config = loaded.config.language_check;
    assert_eq!(config.endpoint.as_deref(), Some("https://lt.example.com"));
    assert_eq!(config.disabled_rules, vec!["WHITESPACE_RULE".to_string()]);
    assert_eq!(config.concurrency, 4);
    assert_eq!(config.profiles.len(), 2);
    assert_eq!(
        config.profiles["german"].language.as_deref(),
        Some("de-AT"),
        "the local layer replaces a same-named profile"
    );
    assert_eq!(config.profiles["picky"].picky, Some(true));
}

#[test]
fn import_languagetool_plugin_config_maps_current_settings_and_never_the_api_key() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join(".obsidian/plugins/languagetool")).expect("plugin dir");
    fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir");
    fs::write(
        vault_root.join(".obsidian/plugins/languagetool/data.json"),
        r#"{
            "endpoint": "custom",
            "serverUrl": "http://localhost:8081/",
            "apikeySecret": "languagetool-apikey",
            "username": "",
            "shouldAutoCheck": true,
            "staticLanguage": "en-GB",
            "motherTongue": "",
            "preferredLanguages": ["en", "de"],
            "languageVariety": {"en": "en-GB", "de": "de-AT", "pt": ""},
            "pickyMode": true,
            "enabledCategories": [],
            "disabledCategories": ["TYPOGRAPHY", ""],
            "enabledRules": "",
            "disabledRules": ["EN_QUOTES"],
            "dictionary": ["Vulcan"],
            "pendingDictEdits": [],
            "debugMode": false,
            "futureSetting": 1
        }"#,
    )
    .expect("plugin config");
    let paths = VaultPaths::new(vault_root);

    let preview = LanguageToolImporter
        .dry_run(&paths)
        .expect("preview should succeed");
    assert!(preview.dry_run);
    assert_eq!(
        load_vault_config(&paths).config.language_check.endpoint,
        None
    );

    let report = import_languagetool_plugin_config(&paths).expect("import should succeed");
    assert_eq!(report.plugin, "languagetool");
    let config = load_vault_config(&paths).config.language_check;
    assert_eq!(config.endpoint.as_deref(), Some("http://localhost:8081"));
    assert_eq!(
        config.username, None,
        "an empty account name is not imported"
    );
    assert_eq!(config.mother_tongue, None);
    assert_eq!(config.language, "en-GB");
    assert_eq!(config.preferred_variants, vec!["de-AT", "en-GB"]);
    assert!(config.picky);
    assert_eq!(config.disabled_categories, vec!["TYPOGRAPHY"]);
    assert!(config.enabled_rules.is_empty());
    assert_eq!(config.disabled_rules, vec!["EN_QUOTES"]);
    assert_eq!(config.dictionary, vec!["Vulcan"]);
    config.validate().expect("imported config is valid");
    let skipped = report
        .skipped
        .iter()
        .map(|setting| setting.source.as_str())
        .collect::<Vec<_>>();
    for key in [
        "apikeySecret",
        "endpoint",
        "shouldAutoCheck",
        "preferredLanguages",
        "pendingDictEdits",
        "debugMode",
        "futureSetting",
    ] {
        assert!(
            skipped.contains(&key),
            "{key} should be reported: {skipped:?}"
        );
    }
}

#[test]
fn import_wikilink_types_keeps_order_and_text_and_rejects_unsafe_and_duplicate_keys() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join(".obsidian/plugins/wikilink-types")).expect("plugin dir");
    fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir");
    fs::write(
        vault_root.join(".obsidian/plugins/wikilink-types/data.json"),
        r#"{
            "relationshipTypes": [
                { "key": "supersedes", "label": "Ersetzt", "description": "Löst ab" },
                { "key": "tags", "label": "Tags", "description": "reserved" },
                { "key": "depends on", "label": "Bad", "description": "space" },
                { "key": "supersedes", "label": "Again", "description": "duplicate" },
                { "key": "Depends_On", "label": "Depends on", "description": "" }
            ],
            "futureSetting": true
        }"#,
    )
    .expect("plugin config");
    let paths = VaultPaths::new(vault_root);

    let report = import_wikilink_types_plugin_config(&paths).expect("import should succeed");

    assert_eq!(report.plugin, "wikilink-types");
    let relationships = load_vault_config(&paths).config.relationships;
    assert_eq!(
        relationships.types,
        vec![
            crate::relationships::RelationshipType {
                key: "supersedes".to_string(),
                label: "Ersetzt".to_string(),
                description: "Löst ab".to_string(),
            },
            crate::relationships::RelationshipType {
                key: "Depends_On".to_string(),
                label: "Depends on".to_string(),
                description: String::new(),
            },
        ]
    );
    assert_eq!(
        relationships.frontmatter,
        crate::relationships::RelationshipFrontmatter::Mirror
    );
    let skipped = report
        .skipped
        .iter()
        .map(|item| item.source.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        skipped,
        [
            "relationshipTypes[1]",
            "relationshipTypes[2]",
            "relationshipTypes[3]",
            "futureSetting"
        ]
    );

    let second = import_wikilink_types_plugin_config(&paths).expect("repeat import");
    assert!(!second.updated);
    let error = WikilinkTypesImporter
        .import(&paths, ImportTarget::Local)
        .expect_err("local import must fail");
    assert!(error.to_string().contains("repository-level"));
}

#[test]
fn import_wikilink_types_falls_back_to_the_plugin_defaults_like_the_plugin() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join(".obsidian/plugins/wikilink-types")).expect("plugin dir");
    fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir");
    let paths = VaultPaths::new(vault_root);
    for settings in [
        r#"{"relationshipTypes":[{"key":"supersedes","label":"Supersedes"}]}"#,
        r#"{"relationshipTypes":"supersedes"}"#,
        "{}",
    ] {
        fs::write(
            vault_root.join(".obsidian/plugins/wikilink-types/data.json"),
            settings,
        )
        .expect("plugin config");
        let report = import_wikilink_types_plugin_config(&paths).expect("import");
        assert_eq!(report.skipped[0].source, "relationshipTypes", "{settings}");
        let types = load_vault_config(&paths).config.relationships.types;
        assert_eq!(types.len(), 24, "{settings}");
        assert_eq!(types[4].key, "influenced_by");
        assert_eq!(types[4].label, "Influenced By");
    }

    fs::write(
        vault_root.join(".obsidian/plugins/wikilink-types/data.json"),
        "[]",
    )
    .expect("plugin config");
    assert!(import_wikilink_types_plugin_config(&paths).is_err());
    fs::write(
        vault_root.join(".obsidian/plugins/wikilink-types/data.json"),
        "{not json",
    )
    .expect("plugin config");
    assert!(import_wikilink_types_plugin_config(&paths).is_err());
}

#[test]
fn relationships_config_defaults_empty_and_local_layer_replaces_the_registry() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir");
    let paths = VaultPaths::new(vault_root);
    assert_eq!(
        load_vault_config(&paths).config.relationships,
        crate::relationships::RelationshipsConfig::default()
    );
    fs::write(
        vault_root.join(".vulcan/config.toml"),
        r#"[relationships]
frontmatter = "mirror"

[[relationships.types]]
key = "supersedes"
label = "Supersedes"

[[relationships.types]]
key = "references"
"#,
    )
    .expect("config");
    let relationships = load_vault_config(&paths).config.relationships;
    assert_eq!(
        relationships
            .types
            .iter()
            .map(|entry| entry.key.as_str())
            .collect::<Vec<_>>(),
        ["supersedes", "references"]
    );
    assert_eq!(relationships.types[1].display_label(), "references");
    assert_eq!(
        relationships.frontmatter,
        crate::relationships::RelationshipFrontmatter::Mirror
    );

    fs::write(
        vault_root.join(".vulcan/config.local.toml"),
        "[[relationships.types]]\nkey = \"cites\"\n",
    )
    .expect("local config");
    let relationships = load_vault_config(&paths).config.relationships;
    assert_eq!(relationships.types.len(), 1);
    assert_eq!(relationships.types[0].key, "cites");
    assert_eq!(
        relationships.frontmatter,
        crate::relationships::RelationshipFrontmatter::Mirror
    );
}

#[test]
#[allow(clippy::too_many_lines)]
fn import_wayback_archiver_plugin_config_maps_profiles_and_never_the_keys() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    let plugin = vault_root.join(".obsidian/plugins/wayback-archiver");
    fs::create_dir_all(&plugin).expect("plugin dir");
    fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir");
    fs::write(
        plugin.join("data.json"),
        r#"{
            "activeProfileId": "research",
            "profiles": {
                "default": {
                    "dateFormat": "yyyy-MM-dd",
                    "archiveLinkMode": "append",
                    "archiveBareUrls": true
                },
                "research": {
                    "dateFormat": "d MMM yyyy 'at' HH:mm",
                    "archiveLinkMode": "replace",
                    "archiveLinkText": "[{provider}, {date}]",
                    "ignorePatterns": ["web.archive.org/", "(?<=x)y"],
                    "ignoredDomains": ["intranet.example", " "],
                    "urlPatterns": ["^https://"],
                    "archiveProperties": true,
                    "substitutionRules": [
                        {"find": "m.wikipedia.org", "replace": "wikipedia.org", "regex": false},
                        {"find": "^http://(.*)$", "replace": "https://$1x", "regex": true},
                        {"find": "a", "replace": "$&", "regex": true}
                    ],
                    "archiveFreshnessDays": 30,
                    "defaultArchiveProviders": ["archiveToday", "megalodon", "wayback"],
                    "pathPatterns": ["^Sources/"],
                    "maxRetries": 5,
                    "futureSetting": 1
                }
            },
            "spnCredentialStorageMode": "plaintext",
            "spnAccessKey": "WAYBACK-TEST-ACCESS",
            "spnSecretKey": "WAYBACK-TEST-SECRET",
            "failedArchives": [],
            "somethingNew": true
        }"#,
    )
    .expect("plugin config");
    let paths = VaultPaths::new(vault_root);

    let preview = WaybackArchiverImporter
        .dry_run(&paths)
        .expect("preview should succeed");
    assert!(preview.dry_run);
    assert!(load_vault_config(&paths)
        .config
        .web
        .archive
        .profiles
        .is_empty());

    let report = import_wayback_archiver_plugin_config(&paths).expect("import should succeed");
    assert_eq!(report.plugin, "wayback-archiver");
    let archive = load_vault_config(&paths).config.web.archive;
    assert_eq!(archive.default_profile, "research");
    let default = &archive.profiles["default"];
    assert_eq!(default.date_format, "%Y-%m-%d");
    assert_eq!(default.record, crate::web_archive::ArchiveRecord::Append);
    let research = &archive.profiles["research"];
    assert_eq!(research.date_format, "%-d %b %Y at %H:%M");
    assert_eq!(research.record, crate::web_archive::ArchiveRecord::Replace);
    assert_eq!(research.link_text, "[{provider}, {date}]");
    assert_eq!(research.exclude, vec!["web.archive.org/".to_string()]);
    assert_eq!(
        research.exclude_domains,
        vec!["intranet.example".to_string()]
    );
    assert_eq!(research.include, vec!["^https://".to_string()]);
    assert!(research.properties);
    assert_eq!(research.freshness_days, 30);
    assert_eq!(
        research.providers,
        vec![
            crate::web_archive::ArchiveProviderId::ArchiveToday,
            crate::web_archive::ArchiveProviderId::Wayback
        ]
    );
    assert_eq!(research.substitutions.len(), 2);
    assert_eq!(
        research.substitute("http://m.wikipedia.org/a"),
        "https://wikipedia.org/ax"
    );
    research.validate("research").expect("valid profile");

    let skipped = report
        .skipped
        .iter()
        .map(|setting| setting.source.as_str())
        .collect::<Vec<_>>();
    for key in [
        "profiles.research.ignorePatterns",
        "profiles.research.substitutionRules",
        "profiles.research.defaultArchiveProviders",
        "profiles.research.pathPatterns",
        "profiles.research.maxRetries",
        "profiles.research.futureSetting",
        "spnAccessKey",
        "spnSecretKey",
        "spnCredentialStorageMode",
        "failedArchives",
        "somethingNew",
    ] {
        assert!(
            skipped.contains(&key),
            "{key} should be reported: {skipped:?}"
        );
    }
    let written = fs::read_to_string(vault_root.join(".vulcan/config.toml")).expect("config");
    assert!(!written.contains("WAYBACK-TEST"));
    assert!(!serde_json::to_string(&report)
        .expect("report json")
        .contains("WAYBACK-TEST"));

    fs::write(
        plugin.join("data.json"),
        r#"{"activeProfileId": "missing", "profiles": {"default": {"dateFormat": "yyyy-QQ", "defaultArchiveProviders": []}}}"#,
    )
    .expect("plugin config");
    let report = import_wayback_archiver_plugin_config(&paths).expect("import should succeed");
    assert!(report.mappings.is_empty(), "{:?}", report.mappings);
    assert_eq!(report.skipped.len(), 3, "{:?}", report.skipped);
}

#[test]
fn date_fns_formats_convert_to_strftime() {
    use super::importers::date_fns_to_strftime;
    assert_eq!(
        date_fns_to_strftime("yyyy-MM-dd").as_deref(),
        Ok("%Y-%m-%d")
    );
    assert_eq!(
        date_fns_to_strftime("EEEE, MMMM d, yy h:mm a").as_deref(),
        Ok("%A, %B %-d, %y %-I:%M %p")
    );
    assert_eq!(
        date_fns_to_strftime("'it''s' 100% dd").as_deref(),
        Ok("it's 100%% %d")
    );
    assert_eq!(date_fns_to_strftime("do MMM"), Err("o".to_string()));
    assert_eq!(date_fns_to_strftime("yyy"), Err("yyy".to_string()));
}

#[test]
fn notifications_config_defaults_empty_and_local_layer_adds_people() {
    let temp_dir = TempDir::new().expect("temp dir should be created");
    let vault_root = temp_dir.path();
    fs::create_dir_all(vault_root.join(".vulcan")).expect("vulcan dir");
    let paths = VaultPaths::new(vault_root);
    assert_eq!(
        load_vault_config(&paths).config.notifications,
        NotificationsConfig::default()
    );
    fs::write(
        vault_root.join(".vulcan/config.toml"),
        r#"[notifications]
sender = "citadel"

[notifications.people.eric]
email = "eric@example.org"
quiet_hours = "23:00-07:00"
detail = { email = "title" }

[notifications.people.eric.routes]
sync = ["email"]
"#,
    )
    .expect("config");
    fs::write(
        vault_root.join(".vulcan/config.local.toml"),
        r#"[notifications]
sender = "laptop"

[notifications.people.ada]
email = "ada@example.org"

[notifications.devices.mako]
stale_after = "7d"
"#,
    )
    .expect("local config");
    let loaded = load_vault_config(&paths);
    assert!(loaded.diagnostics.is_empty(), "{:?}", loaded.diagnostics);
    let notifications = loaded.config.notifications;
    assert_eq!(notifications.sender.as_deref(), Some("laptop"));
    assert_eq!(
        notifications.people.keys().collect::<Vec<_>>(),
        ["ada", "eric"]
    );
    let eric = &notifications.people["eric"];
    assert_eq!(eric.detail_for("email"), NotificationDetail::Title);
    assert_eq!(
        eric.channels_for(NotificationKind::Sync)
            .collect::<Vec<_>>(),
        ["email"]
    );
    assert!(eric.quiet().is_some());
    assert_eq!(notifications.stale_after_ms("mako"), Some(7 * 86_400_000));
}

#[test]
fn data_templates_default_to_knap_limits_and_reject_invalid_ones() {
    let temp_dir = TempDir::new().expect("temp dir");
    let paths = VaultPaths::new(temp_dir.path());
    fs::create_dir_all(temp_dir.path().join(".vulcan")).expect("vulcan dir");
    let defaults = load_vault_config(&paths).config.data_templates;
    assert_eq!(defaults, DataTemplatesConfig::default());
    assert_eq!(defaults.limits(), crate::knap::Limits::default());
    assert!(defaults.allow_regex);
    assert_eq!(defaults.folder_path(), None);

    fs::write(
        paths.config_file(),
        "[data_templates]\nfolder = \"Templates/Data/\"\nmax_output_length = 10\nmax_operations = 20\nmax_depth = 30\nallow_regex = false\n",
    )
    .expect("shared");
    let loaded = load_vault_config(&paths);
    assert!(loaded.diagnostics.is_empty(), "{:?}", loaded.diagnostics);
    let config = loaded.config.data_templates;
    assert_eq!(config.folder_path(), Some("Templates/Data"));
    assert_eq!(config.limits().max_output_length, 10);
    assert_eq!(config.limits().max_operations, 20);
    assert_eq!(config.limits().max_depth, 30);
    assert!(!config.allow_regex);

    fs::write(
        paths.config_file(),
        "[data_templates]\nmax_output_length = 0\nmax_depth = 257\nmax_operations = 5\n",
    )
    .expect("invalid");
    let loaded = load_vault_config(&paths);
    let config = &loaded.config.data_templates;
    assert_eq!(
        config.max_output_length,
        DataTemplatesConfig::default().max_output_length
    );
    assert_eq!(config.max_depth, DataTemplatesConfig::default().max_depth);
    assert_eq!(config.max_operations, 5);
    let messages = loaded
        .diagnostics
        .iter()
        .map(|diagnostic| diagnostic.message.as_str())
        .collect::<Vec<_>>();
    assert_eq!(messages.len(), 2, "{messages:?}");
    assert!(messages[0].contains("data_templates.max_output_length"));
    assert!(messages[1].contains("data_templates.max_depth"));

    fs::write(paths.config_file(), "[data_templates]\nunknown = 1\n").expect("unknown key");
    assert!(!load_vault_config(&paths).diagnostics.is_empty());
}
