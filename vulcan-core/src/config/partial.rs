#![allow(clippy::wildcard_imports)]

use super::*;

#[derive(Debug, Deserialize, Default)]
pub(super) struct PartialVulcanConfig {
    pub(super) scan: Option<PartialScanConfig>,
    pub(super) chunking: Option<PartialChunkingConfig>,
    pub(super) links: Option<PartialLinksConfig>,
    pub(super) folder_notes: Option<PartialFolderNotesConfig>,
    pub(super) navigation: Option<PartialNavigationConfig>,
    pub(super) link_titles: Option<PartialLinkTitlesConfig>,
    pub(super) language_check: Option<PartialLanguageCheckConfig>,
    pub(super) assets: Option<PartialAssetsConfig>,
    pub(super) contacts: Option<PartialContactsConfig>,
    pub(super) relationships: Option<PartialRelationshipsConfig>,
    pub(super) embedding: Option<PartialEmbeddingProviderConfig>,
    pub(super) extraction: Option<PartialAttachmentExtractionConfig>,
    pub(super) git: Option<PartialGitConfig>,
    pub(super) sync: Option<PartialSyncConfig>,
    pub(super) inbox: Option<PartialInboxConfig>,
    pub(super) editor: Option<PartialEditorConfig>,
    pub(super) tasks: Option<PartialTasksConfig>,
    pub(super) tasknotes: Option<PartialTaskNotesConfig>,
    pub(super) kanban: Option<PartialKanbanConfig>,
    pub(super) dataview: Option<PartialDataviewConfig>,
    pub(super) customjs: Option<PartialCustomJsConfig>,
    pub(super) numerals: Option<PartialNumeralsConfig>,
    pub(super) metabind: Option<PartialMetaBindConfig>,
    pub(super) js_runtime: Option<PartialJsRuntimeConfig>,
    pub(super) templates: Option<PartialTemplatesConfig>,
    pub(super) quickadd: Option<PartialQuickAddConfig>,
    pub(super) assistant: Option<PartialAssistantConfig>,
    pub(super) web: Option<PartialWebConfig>,
    pub(super) periodic: Option<PartialPeriodicConfig>,
    pub(super) export: Option<PartialExportConfig>,
    pub(super) publish: Option<PartialPublishConfig>,
    pub(super) integrations: Option<PartialIntegrationsConfig>,
    pub(super) site: Option<PartialSiteConfig>,
    pub(super) sites: Option<super::sites::PartialSitesConfig>,
    pub(super) permissions: Option<PartialPermissionsConfig>,
    pub(super) plugins: Option<BTreeMap<String, PartialPluginRegistration>>,
    pub(super) aliases: Option<BTreeMap<String, String>>,
    pub(super) bot: Option<PartialBotConfig>,
    pub(super) mcp_remote: Option<PartialMcpRemoteConfig>,
    pub(super) mcp: Option<PartialMcpConfig>,
    pub(super) hub: Option<PartialHubConfig>,
    pub(super) notifications: Option<PartialNotificationsConfig>,
    pub(super) silverbullet: Option<PartialSilverBulletConfig>,
    pub(super) data_templates: Option<PartialDataTemplatesConfig>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub(super) struct PartialDataTemplatesConfig {
    pub(super) folder: Option<String>,
    pub(super) max_output_length: Option<usize>,
    pub(super) max_operations: Option<usize>,
    pub(super) max_depth: Option<u32>,
    pub(super) allow_regex: Option<bool>,
}

impl PartialDataTemplatesConfig {
    pub(super) fn apply_to(self, config: &mut super::DataTemplatesConfig) {
        if let Some(folder) = self.folder {
            config.folder = Some(folder).filter(|folder| !folder.trim_matches('/').is_empty());
        }
        if let Some(value) = self.max_output_length {
            config.max_output_length = value;
        }
        if let Some(value) = self.max_operations {
            config.max_operations = value;
        }
        if let Some(value) = self.max_depth {
            config.max_depth = value;
        }
        if let Some(value) = self.allow_regex {
            config.allow_regex = value;
        }
    }
}

#[derive(Debug, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub(super) struct PartialAssetsConfig {
    pub(super) localize: Option<PartialAssetLocalizeConfig>,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub(super) struct PartialAssetLocalizeConfig {
    pub(super) folder: Option<String>,
    pub(super) name: Option<String>,
    pub(super) frontmatter_fields: Option<Vec<String>>,
    pub(super) data_images: Option<bool>,
    pub(super) https_only: Option<bool>,
    pub(super) allowed_domains: Option<Vec<String>>,
    pub(super) exclude_urls: Option<Vec<String>>,
    pub(super) exclude_paths: Option<Vec<String>>,
    pub(super) max_bytes: Option<u64>,
    pub(super) max_redirects: Option<u32>,
    pub(super) timeout_seconds: Option<u64>,
    pub(super) retries: Option<u32>,
    pub(super) concurrency: Option<usize>,
    pub(super) allow_private_addresses: Option<bool>,
    pub(super) credentials: Option<BTreeMap<String, crate::assets::AssetCredentialProfile>>,
}

impl PartialAssetLocalizeConfig {
    pub(super) fn apply_to(self, config: &mut crate::assets::AssetLocalizeConfig) {
        macro_rules! set {
            ($($field:ident),*) => {$(
                if let Some(value) = self.$field {
                    config.$field = value;
                }
            )*};
        }
        if let Some(folder) = self.folder {
            config.folder = Some(folder);
        }
        if let Some(credentials) = self.credentials {
            config.credentials.extend(credentials);
        }
        set!(
            name,
            frontmatter_fields,
            data_images,
            https_only,
            allowed_domains,
            exclude_urls,
            exclude_paths,
            max_bytes,
            max_redirects,
            timeout_seconds,
            retries,
            concurrency,
            allow_private_addresses
        );
    }
}

#[derive(Debug, Deserialize, Default)]
pub(super) struct PartialSilverBulletConfig {
    pub(super) spaces: Option<Vec<String>>,
    pub(super) routes: Option<bool>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub(super) struct PartialHubConfig {
    pub(super) enabled: Option<bool>,
    pub(super) kinds: Option<BTreeMap<String, String>>,
    pub(super) topics: Option<BTreeMap<String, HubTopicConfig>>,
    pub(super) humans: Option<BTreeMap<String, HubHumanConfig>>,
    pub(super) roles: Option<BTreeMap<String, HubRoleConfig>>,
    pub(super) role_descriptions: Option<BTreeMap<String, String>>,
    pub(super) open_reading: Option<bool>,
    pub(super) limits: Option<PartialHubLimitsConfig>,
    pub(super) store: Option<PartialHubStoreConfig>,
    pub(super) remote: Option<HubRemoteConfig>,
    pub(super) webhooks: Option<HubWebhooksConfig>,
    pub(super) reminders: Option<PartialHubRemindersConfig>,
    pub(super) project_property: Option<String>,
    pub(super) triage_roles: Option<Vec<String>>,
    pub(super) thread_types: Option<Vec<String>>,
    pub(super) no_ask_types: Option<Vec<String>>,
    pub(super) projects: Option<HubProjectsConfig>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub(super) struct PartialHubRemindersConfig {
    pub(super) enabled: Option<bool>,
    pub(super) field: Option<String>,
    pub(super) recipients: Option<BTreeMap<String, String>>,
    pub(super) catch_up_window: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub(super) struct PartialHubLimitsConfig {
    pub(super) posts_per_hour: Option<u32>,
    pub(super) human_posts_per_hour: Option<u32>,
    pub(super) agent_only_streak: Option<u32>,
    pub(super) urgent_per_hour: Option<u32>,
    pub(super) open_asks: Option<u32>,
    pub(super) pending_timers: Option<u32>,
    pub(super) min_timer_delay_minutes: Option<u32>,
    pub(super) meta_per_hour: Option<u32>,
    pub(super) wait_seconds: Option<u32>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub(super) struct PartialHubStoreConfig {
    pub(super) backend: Option<HubStoreBackend>,
    pub(super) url: Option<String>,
    pub(super) stream: Option<String>,
    pub(super) token_env: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
pub(super) struct PartialMcpConfig {
    pub(super) confirm_destructive: Option<bool>,
}

#[derive(Debug, Deserialize, Default)]
pub(super) struct PartialMcpRemoteConfig {
    pub(super) public_url: Option<String>,
    pub(super) identity: Option<String>,
    pub(super) ceiling_profile: Option<String>,
    pub(super) default_profile: Option<String>,
    pub(super) redirect_hosts: Option<Vec<String>>,
    /// Removed with tool packs; dropped with a diagnostic.
    pub(super) tool_packs: Option<toml::Value>,
}

#[derive(Debug, Deserialize, Default)]
pub(super) struct PartialBotConfig {
    pub(super) default_capture: Option<BotCaptureTarget>,
    pub(super) task_target: Option<BotTaskTarget>,
    pub(super) attachment_folder: Option<String>,
    pub(super) link_titles: Option<bool>,
    pub(super) hub_transcription: Option<bool>,
    pub(super) daily_heading: Option<String>,
    pub(super) daily_format: Option<String>,
    pub(super) reminders: Option<PartialBotRemindersConfig>,
}

#[derive(Debug, Deserialize, Default)]
pub(super) struct PartialBotRemindersConfig {
    pub(super) catch_up_window: Option<String>,
    pub(super) snooze_options: Option<Vec<String>>,
    pub(super) privacy: Option<BotReminderPrivacy>,
    pub(super) privacy_overrides: Option<Vec<BotReminderPrivacyOverride>>,
}

#[derive(Debug, Deserialize, Default)]
pub(super) struct PartialFolderNotesConfig {
    pub(super) placement: Option<FolderNotePlacement>,
    pub(super) name: Option<String>,
}

#[derive(Debug, Deserialize, Default, Clone)]
pub(super) struct PartialLinkTitlesConfig {
    pub(super) exclude: Option<Vec<String>>,
    pub(super) max_length: Option<usize>,
    pub(super) bare_urls: Option<bool>,
    pub(super) autolinks: Option<bool>,
    pub(super) concurrency: Option<usize>,
    pub(super) timeout_seconds: Option<u64>,
    pub(super) retries: Option<usize>,
}

impl PartialLinkTitlesConfig {
    /// The defaults with this layer applied, for validation.
    pub(super) fn candidate(&self) -> crate::link_titles::LinkTitlesConfig {
        let mut config = crate::link_titles::LinkTitlesConfig::default();
        self.clone().apply_to(&mut config);
        config
    }

    pub(super) fn apply_to(self, config: &mut crate::link_titles::LinkTitlesConfig) {
        macro_rules! set {
            ($($field:ident),*) => {$(
                if let Some(value) = self.$field {
                    config.$field = value;
                }
            )*};
        }
        set!(
            exclude,
            max_length,
            bare_urls,
            autolinks,
            concurrency,
            timeout_seconds,
            retries
        );
    }
}

#[derive(Debug, Deserialize, Default, Clone)]
pub(super) struct PartialLanguageCheckConfig {
    pub(super) endpoint: Option<String>,
    pub(super) username: Option<String>,
    pub(super) api_key_env: Option<String>,
    pub(super) language: Option<String>,
    pub(super) mother_tongue: Option<String>,
    pub(super) preferred_variants: Option<Vec<String>>,
    pub(super) picky: Option<bool>,
    pub(super) enabled_rules: Option<Vec<String>>,
    pub(super) disabled_rules: Option<Vec<String>>,
    pub(super) enabled_categories: Option<Vec<String>>,
    pub(super) disabled_categories: Option<Vec<String>>,
    pub(super) dictionary: Option<Vec<String>>,
    pub(super) dictionary_files: Option<Vec<String>>,
    pub(super) ignore_paths: Option<Vec<String>>,
    pub(super) ignore_patterns: Option<Vec<String>>,
    pub(super) ignore_syntax: Option<Vec<String>>,
    pub(super) language_property: Option<String>,
    pub(super) property_adapters: Option<Vec<String>>,
    pub(super) max_request_chars: Option<usize>,
    pub(super) max_note_bytes: Option<usize>,
    pub(super) max_requests: Option<usize>,
    pub(super) concurrency: Option<usize>,
    pub(super) timeout_seconds: Option<u64>,
    pub(super) retries: Option<usize>,
    pub(super) max_replacements: Option<usize>,
    pub(super) profiles:
        Option<std::collections::BTreeMap<String, crate::language_check::LanguageCheckProfile>>,
}

impl PartialLanguageCheckConfig {
    /// The defaults with this layer applied, for validation.
    pub(super) fn candidate(&self) -> crate::language_check::LanguageCheckConfig {
        let mut config = crate::language_check::LanguageCheckConfig::default();
        self.clone().apply_to(&mut config);
        config
    }

    /// Profiles from this layer replace same-named ones and add the rest.
    pub(super) fn apply_to(self, config: &mut crate::language_check::LanguageCheckConfig) {
        macro_rules! set {
            ($($field:ident),*) => {$(
                if let Some(value) = self.$field {
                    config.$field = value;
                }
            )*};
        }
        macro_rules! set_option {
            ($($field:ident),*) => {$(
                if let Some(value) = self.$field {
                    config.$field = Some(value);
                }
            )*};
        }
        set_option!(endpoint, username, api_key_env, mother_tongue);
        set!(
            language,
            preferred_variants,
            picky,
            enabled_rules,
            disabled_rules,
            enabled_categories,
            disabled_categories,
            dictionary,
            dictionary_files,
            ignore_paths,
            ignore_patterns,
            ignore_syntax,
            language_property,
            property_adapters,
            max_request_chars,
            max_note_bytes,
            max_requests,
            concurrency,
            timeout_seconds,
            retries,
            max_replacements
        );
        if let Some(profiles) = self.profiles {
            config.profiles.extend(profiles);
        }
    }
}

#[derive(Debug, Deserialize, Default)]
pub(super) struct PartialNavigationConfig {
    pub(super) waypoint_marker: Option<String>,
    pub(super) landmark_marker: Option<String>,
    pub(super) stop_at: Option<NavigationStopAt>,
    pub(super) include_folder_notes: Option<bool>,
    pub(super) include_attachments: Option<bool>,
    pub(super) folders_first: Option<bool>,
    pub(super) show_enclosing_note: Option<bool>,
    pub(super) link_style: Option<NavigationLinkStyle>,
    pub(super) label: Option<NavigationLabel>,
    pub(super) exclude: Option<Vec<String>>,
    pub(super) indent: Option<NavigationIndent>,
    pub(super) indent_width: Option<usize>,
    pub(super) on_change: Option<NavigationOnChange>,
    pub(super) export: Option<NavigationExportPolicy>,
}

impl PartialNavigationConfig {
    /// The defaults with this layer applied, for validation.
    pub(super) fn candidate(&self) -> NavigationConfig {
        let mut config = NavigationConfig::default();
        Self {
            waypoint_marker: self.waypoint_marker.clone(),
            landmark_marker: self.landmark_marker.clone(),
            stop_at: self.stop_at,
            include_folder_notes: self.include_folder_notes,
            include_attachments: self.include_attachments,
            folders_first: self.folders_first,
            show_enclosing_note: self.show_enclosing_note,
            link_style: self.link_style,
            label: self.label,
            exclude: self.exclude.clone(),
            indent: self.indent,
            indent_width: self.indent_width,
            on_change: self.on_change,
            export: self.export,
        }
        .apply_to(&mut config);
        config
    }

    pub(super) fn apply_to(self, config: &mut NavigationConfig) {
        macro_rules! set {
            ($($field:ident),*) => {$(
                if let Some(value) = self.$field {
                    config.$field = value;
                }
            )*};
        }
        set!(
            waypoint_marker,
            landmark_marker,
            stop_at,
            include_folder_notes,
            include_attachments,
            folders_first,
            show_enclosing_note,
            link_style,
            label,
            exclude,
            indent,
            indent_width,
            on_change,
            export
        );
    }
}

#[derive(Debug, Clone, Deserialize, Default)]
pub(super) struct PartialContactsConfig {
    pub(super) folder: Option<String>,
    pub(super) format: Option<ContactNoteFormat>,
    pub(super) filename: Option<String>,
    pub(super) template: Option<String>,
    pub(super) avatar_folder: Option<String>,
    pub(super) avatars: Option<ContactAvatarPolicy>,
    pub(super) tag: Option<String>,
    pub(super) default_fields: Option<Vec<String>>,
    pub(super) notes_heading: Option<String>,
    pub(super) assign_uids: Option<bool>,
}

impl PartialContactsConfig {
    /// The defaults with this layer applied, for validation.
    pub(super) fn candidate(&self) -> ContactsConfig {
        let mut config = ContactsConfig::default();
        self.clone().apply_to(&mut config);
        config
    }

    pub(super) fn apply_to(self, config: &mut ContactsConfig) {
        macro_rules! set {
            ($($field:ident),*) => {$(
                if let Some(value) = self.$field {
                    config.$field = value;
                }
            )*};
        }
        set!(
            folder,
            format,
            filename,
            avatar_folder,
            avatars,
            tag,
            default_fields,
            notes_heading,
            assign_uids
        );
        if let Some(template) = self.template {
            config.template = (!template.trim().is_empty()).then_some(template);
        }
    }
}

#[derive(Debug, Deserialize, Default)]
pub(super) struct PartialNotificationsConfig {
    pub(super) sender: Option<String>,
    /// Merged by name: a local layer adds or replaces whole people.
    pub(super) people: Option<BTreeMap<String, NotificationPersonConfig>>,
    /// Merged by name, as people are.
    pub(super) devices: Option<BTreeMap<String, super::NotificationDeviceConfig>>,
}

#[derive(Debug, Deserialize, Default)]
pub(super) struct PartialRelationshipsConfig {
    pub(super) types: Option<Vec<RelationshipType>>,
    pub(super) frontmatter: Option<RelationshipFrontmatter>,
}

impl PartialRelationshipsConfig {
    /// A layer's `types` replaces the whole registry, so a local file can
    /// redefine it without merging entries.
    pub(super) fn apply_to(self, config: &mut RelationshipsConfig) {
        if let Some(types) = self.types {
            config.types = types;
        }
        if let Some(frontmatter) = self.frontmatter {
            config.frontmatter = frontmatter;
        }
    }
}

#[derive(Debug, Deserialize, Default)]
pub(super) struct PartialScanConfig {
    pub(super) default_mode: Option<AutoScanMode>,
    pub(super) browse_mode: Option<AutoScanMode>,
}

#[derive(Debug, Deserialize, Default)]
pub(super) struct PartialChunkingConfig {
    pub(super) strategy: Option<ChunkingStrategy>,
    pub(super) target_size: Option<usize>,
    pub(super) overlap: Option<usize>,
}

#[derive(Debug, Deserialize, Default)]
pub(super) struct PartialLinksConfig {
    pub(super) resolution: Option<LinkResolutionMode>,
    pub(super) style: Option<LinkStylePreference>,
    pub(super) attachment_folder: Option<PathBuf>,
}

#[derive(Debug, Deserialize, Default)]
pub(super) struct PartialEmbeddingProviderConfig {
    pub(super) provider: Option<String>,
    pub(super) base_url: Option<String>,
    pub(super) model: Option<String>,
    pub(super) api_key_env: Option<String>,
    pub(super) normalized: Option<bool>,
    pub(super) max_batch_size: Option<usize>,
    pub(super) max_input_tokens: Option<usize>,
    pub(super) max_concurrency: Option<usize>,
    pub(super) cache_key: Option<String>,
}

impl PartialEmbeddingProviderConfig {
    pub(super) fn is_empty(&self) -> bool {
        self.provider.is_none()
            && self.base_url.is_none()
            && self.model.is_none()
            && self.api_key_env.is_none()
            && self.normalized.is_none()
            && self.max_batch_size.is_none()
            && self.max_input_tokens.is_none()
            && self.max_concurrency.is_none()
            && self.cache_key.is_none()
    }
}

#[derive(Debug, Deserialize, Default)]
pub(super) struct PartialAttachmentExtractionConfig {
    pub(super) command: Option<String>,
    pub(super) args: Option<Vec<String>>,
    pub(super) extensions: Option<Vec<String>>,
    pub(super) max_output_bytes: Option<usize>,
    pub(super) timeout_seconds: Option<u64>,
    pub(super) cache_key: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
pub(super) struct PartialExportConfig {
    pub(super) profiles: Option<BTreeMap<String, ExportProfileConfig>>,
}

#[derive(Debug, Deserialize, Default)]
pub(super) struct PartialPublishConfig {
    pub(super) outline: Option<PartialOutlinePublishConfig>,
}

#[derive(Debug, Deserialize, Default)]
pub(super) struct PartialOutlinePublishConfig {
    pub(super) profiles: Option<BTreeMap<String, OutlinePublishProfileConfig>>,
}

#[derive(Debug, Deserialize, Default)]
pub(super) struct PartialIntegrationsConfig {
    pub(super) profiles: Option<BTreeMap<String, IntegrationProfileConfig>>,
    pub(super) routes: Option<BTreeMap<String, IntegrationRouteConfig>>,
    pub(super) silverbullet: Option<PartialSilverBulletIntegrationConfig>,
    pub(super) gitwiki: Option<PartialGitWikiIntegrationConfig>,
    pub(super) hedgedoc: Option<PartialHedgeDocIntegrationConfig>,
    pub(super) rpgengine: Option<PartialRpgEngineIntegrationConfig>,
}

#[derive(Debug, Deserialize, Default)]
pub(super) struct PartialRpgEngineIntegrationConfig {
    pub(super) profiles: Option<BTreeMap<String, RpgEngineProfileConfig>>,
}

#[derive(Debug, Deserialize, Default)]
pub(super) struct PartialHedgeDocIntegrationConfig {
    pub(super) profiles: Option<BTreeMap<String, HedgeDocProfileConfig>>,
}

#[derive(Debug, Deserialize, Default)]
pub(super) struct PartialGitWikiIntegrationConfig {
    pub(super) profiles: Option<BTreeMap<String, GitWikiProfileConfig>>,
}

#[derive(Debug, Deserialize, Default)]
pub(super) struct PartialSilverBulletIntegrationConfig {
    pub(super) profiles: Option<BTreeMap<String, SilverBulletProfileConfig>>,
}

#[derive(Debug, Deserialize, Default)]
pub(super) struct PartialSiteConfig {
    pub(super) profiles: Option<BTreeMap<String, SiteProfileConfig>>,
}

#[derive(Debug, Deserialize, Default)]
pub(super) struct PartialGitConfig {
    pub(super) auto_commit: Option<bool>,
    pub(super) trigger: Option<GitTrigger>,
    pub(super) message: Option<String>,
    pub(super) scope: Option<GitScope>,
    pub(super) exclude: Option<Vec<String>>,
    pub(super) strategy: Option<GitCommitStrategy>,
    pub(super) batch_interval_seconds: Option<u64>,
    pub(super) batch_messages: Option<GitBatchMessages>,
    pub(super) branch: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
pub(super) struct PartialSyncConfig {
    // Retired keys, read in any shape only to report them.
    pub(super) merge_policy: Option<toml::Value>,
    pub(super) merge_automation: Option<toml::Value>,
    pub(super) agent_auto_accept: Option<toml::Value>,
    pub(super) tree_validation: Option<toml::Value>,
    pub(super) worktree: Option<toml::Value>,
    pub(super) paths: Option<toml::Value>,
    pub(super) branch_push: Option<bool>,
    pub(super) branch_pull: Option<BranchPullPolicy>,
    pub(super) publish_device_backup: Option<bool>,
    pub(super) poll_min_seconds: Option<u64>,
    pub(super) poll_max_seconds: Option<u64>,
    pub(super) mirrors: Option<Vec<String>>,
    pub(super) mirror_device_backup: Option<bool>,
    pub(super) mirror_tags: Option<bool>,
}

#[derive(Debug, Deserialize, Default)]
pub(super) struct PartialCustomJsConfig {
    pub(super) js_files: Option<Vec<String>>,
    pub(super) js_folder: Option<String>,
    pub(super) startup_scripts: Option<Vec<String>>,
    pub(super) invocable_scripts: Option<Vec<String>>,
    pub(super) dql_functions: Option<BTreeMap<String, String>>,
}

#[derive(Debug, Deserialize, Default)]
pub(super) struct PartialMetaBindConfig {
    pub(super) enabled: Option<bool>,
    pub(super) preferred_date_format: Option<String>,
    pub(super) enable_js: Option<bool>,
    pub(super) view_field_display_null_as_empty: Option<bool>,
    pub(super) ignore_code_block_restrictions: Option<bool>,
    pub(super) excluded_folders: Option<Vec<String>>,
    pub(super) input_field_templates: Option<Vec<super::MetaBindInputTemplate>>,
    pub(super) button_templates: Option<Vec<serde_json::Value>>,
}

#[derive(Debug, Deserialize, Default)]
pub(super) struct PartialNumeralsConfig {
    pub(super) enabled: Option<bool>,
    pub(super) render_style: Option<super::NumeralsRenderStyle>,
    pub(super) result_separator: Option<String>,
    pub(super) number_format: Option<super::NumeralsNumberFormat>,
    pub(super) currency_precision: Option<super::NumeralsCurrencyPrecision>,
    pub(super) currency_display: Option<super::NumeralsCurrencyDisplay>,
    pub(super) dollar_currency: Option<String>,
    pub(super) yen_currency: Option<String>,
    pub(super) custom_currency_symbol: Option<String>,
    pub(super) custom_currency_code: Option<String>,
    pub(super) custom_currency_decimal_places: Option<u8>,
    pub(super) force_all_frontmatter: Option<bool>,
    pub(super) hide_non_emitters: Option<bool>,
    pub(super) hide_emitter_markup: Option<bool>,
    pub(super) inline: Option<bool>,
    pub(super) inline_result_trigger: Option<String>,
    pub(super) inline_equation_trigger: Option<String>,
    pub(super) inline_tex_result_trigger: Option<String>,
    pub(super) inline_tex_equation_trigger: Option<String>,
    pub(super) inline_equation_separator: Option<String>,
    pub(super) cross_note_references: Option<bool>,
}

#[derive(Debug, Deserialize, Default)]
pub(super) struct PartialEditorConfig {
    pub(super) diagnose_unsupported_syntax: Option<bool>,
    pub(super) diagnostic_delay_ms: Option<u64>,
    pub(super) code_lens: Option<bool>,
    pub(super) inlay_hints: Option<bool>,
    pub(super) semantic_tokens: Option<bool>,
    pub(super) live_sessions: Option<bool>,
}

#[derive(Debug, Deserialize, Default)]
pub(super) struct PartialInboxConfig {
    pub(super) path: Option<String>,
    pub(super) format: Option<String>,
    pub(super) timestamp: Option<bool>,
    pub(super) heading: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
pub(super) struct PartialPluginRegistration {
    pub(super) enabled: Option<bool>,
    pub(super) path: Option<PathBuf>,
    pub(super) events: Option<Vec<PluginEvent>>,
    pub(super) sandbox: Option<JsRuntimeSandbox>,
    pub(super) permission_profile: Option<String>,
    pub(super) description: Option<String>,
    pub(super) source_change_baseline: Option<bool>,
}

#[derive(Debug, Deserialize, Default)]
pub(super) struct PartialTemplatesConfig {
    pub(super) date_format: Option<String>,
    pub(super) time_format: Option<String>,
    pub(super) obsidian_folder: Option<PathBuf>,
    pub(super) templater_folder: Option<PathBuf>,
    pub(super) command_timeout: Option<usize>,
    pub(super) templates_pairs: Option<Vec<TemplaterCommandPairConfig>>,
    pub(super) trigger_on_file_creation: Option<bool>,
    pub(super) trigger_on_file_creation_mode: Option<TemplaterFileCreationMode>,
    pub(super) auto_jump_to_cursor: Option<bool>,
    pub(super) enable_system_commands: Option<bool>,
    pub(super) shell_path: Option<PathBuf>,
    pub(super) user_scripts_folder: Option<PathBuf>,
    pub(super) web_allowlist: Option<Vec<String>>,
    pub(super) enable_folder_templates: Option<bool>,
    pub(super) folder_templates: Option<Vec<TemplaterFolderTemplateConfig>>,
    pub(super) enable_file_templates: Option<bool>,
    pub(super) file_templates: Option<Vec<TemplaterFileTemplateConfig>>,
    pub(super) ignore_folders_on_creation: Option<Vec<TemplaterIgnoredFolderConfig>>,
    pub(super) syntax_highlighting: Option<bool>,
    pub(super) syntax_highlighting_mobile: Option<bool>,
    pub(super) enabled_templates_hotkeys: Option<Vec<String>>,
    pub(super) startup_templates: Option<Vec<String>>,
    pub(super) intellisense_render: Option<usize>,
}

#[derive(Debug, Deserialize, Default)]
pub(super) struct PartialPermissionsConfig {
    pub(super) profiles: Option<BTreeMap<String, PartialPermissionProfile>>,
}

#[derive(Debug, Deserialize, Default)]
pub(super) struct PartialPermissionProfile {
    pub(super) read: Option<PathPermissionConfig>,
    pub(super) write: Option<PathPermissionConfig>,
    pub(super) refactor: Option<PathPermissionConfig>,
    pub(super) git: Option<PermissionMode>,
    pub(super) network: Option<NetworkPermissionConfig>,
    pub(super) index: Option<PermissionMode>,
    pub(super) destructive: Option<PermissionMode>,
    pub(super) config: Option<ConfigPermissionMode>,
    pub(super) execute: Option<PermissionMode>,
    pub(super) shell: Option<PermissionMode>,
    pub(super) browser_cookies: Option<PermissionMode>,
    pub(super) cpu_limit_ms: Option<PermissionLimit>,
    pub(super) memory_limit_mb: Option<PermissionLimit>,
    pub(super) stack_limit_kb: Option<PermissionLimit>,
    pub(super) policy_hook: Option<PathBuf>,
    pub(super) sources: Option<SourcePermissionConfig>,
    pub(super) publication: Option<super::PublicationRulesConfig>,
    pub(super) hub: Option<HubPermissionConfig>,
    pub(super) admin_tools: Option<bool>,
    pub(super) agent: Option<bool>,
}

#[derive(Debug, Deserialize, Default)]
pub(super) struct PartialQuickAddConfig {
    pub(super) template_folder: Option<PathBuf>,
    pub(super) global_variables: Option<BTreeMap<String, String>>,
    pub(super) capture_choices: Option<Vec<QuickAddCaptureChoiceConfig>>,
    pub(super) template_choices: Option<Vec<QuickAddTemplateChoiceConfig>>,
    pub(super) ai: Option<PartialQuickAddAiConfig>,
}

#[derive(Debug, Deserialize, Default)]
pub(super) struct PartialQuickAddAiConfig {
    pub(super) default_model: Option<String>,
    pub(super) default_system_prompt: Option<String>,
    pub(super) prompt_templates_folder: Option<PathBuf>,
    pub(super) show_assistant: Option<bool>,
    pub(super) providers: Option<Vec<QuickAddAiProviderConfig>>,
}

#[derive(Debug, Deserialize, Default)]
#[allow(clippy::struct_field_names)]
pub(super) struct PartialAssistantConfig {
    pub(super) prompts_folder: Option<PathBuf>,
    pub(super) skills_folder: Option<PathBuf>,
}

#[derive(Debug, Deserialize, Default)]
pub(super) struct PartialWebConfig {
    pub(super) user_agent: Option<String>,
    pub(super) search: Option<PartialWebSearchConfig>,
    pub(super) collab_max_note_bytes: Option<usize>,
    pub(super) collab_max_documents: Option<usize>,
    pub(super) collab_max_connections: Option<usize>,
    pub(super) collab_park_hours: Option<u64>,
    pub(super) collab_quota_mib: Option<u64>,
    pub(super) archive: Option<PartialWebArchiveConfig>,
}

#[derive(Debug, Deserialize, Default)]
pub(super) struct PartialWebArchiveConfig {
    pub(super) default_profile: Option<String>,
    pub(super) profiles: Option<BTreeMap<String, crate::web_archive::ArchiveProfile>>,
    pub(super) providers: Option<PartialArchiveProvidersConfig>,
}

#[derive(Debug, Deserialize, Default)]
pub(super) struct PartialArchiveProvidersConfig {
    pub(super) wayback: Option<PartialWaybackProviderConfig>,
    pub(super) archive_today: Option<PartialArchiveTodayProviderConfig>,
}

#[derive(Debug, Deserialize, Default)]
pub(super) struct PartialWaybackProviderConfig {
    pub(super) endpoint: Option<String>,
    pub(super) access_key_env: Option<String>,
    pub(super) secret_key_env: Option<String>,
    pub(super) timeout_seconds: Option<u64>,
    pub(super) retries: Option<u32>,
    pub(super) poll_interval_seconds: Option<u64>,
    pub(super) max_wait_seconds: Option<u64>,
}

#[derive(Debug, Deserialize, Default)]
pub(super) struct PartialArchiveTodayProviderConfig {
    pub(super) endpoint: Option<String>,
    pub(super) timeout_seconds: Option<u64>,
    pub(super) retries: Option<u32>,
}

impl PartialArchiveProvidersConfig {
    pub(super) fn apply_to(self, config: &mut crate::web_archive::ArchiveProvidersConfig) {
        macro_rules! set {
            ($source:expr, $target:expr, $($field:ident),*) => {$(
                if let Some(value) = $source.$field {
                    $target.$field = value;
                }
            )*};
        }
        if let Some(wayback) = self.wayback {
            set!(
                wayback,
                config.wayback,
                endpoint,
                access_key_env,
                secret_key_env,
                timeout_seconds,
                retries,
                poll_interval_seconds,
                max_wait_seconds
            );
        }
        if let Some(archive_today) = self.archive_today {
            set!(
                archive_today,
                config.archive_today,
                endpoint,
                timeout_seconds,
                retries
            );
        }
    }
}

#[derive(Debug, Deserialize, Default)]
pub(super) struct PartialWebSearchConfig {
    pub(super) backend: Option<SearchBackendKind>,
    pub(super) api_key_env: Option<String>,
    pub(super) base_url: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
pub(super) struct PartialPeriodicConfig {
    #[serde(flatten)]
    pub(super) notes: BTreeMap<String, PartialPeriodicNoteConfig>,
}

#[derive(Debug, Deserialize, Default)]
pub(super) struct PartialPeriodicNoteConfig {
    pub(super) enabled: Option<bool>,
    pub(super) folder: Option<PathBuf>,
    pub(super) format: Option<String>,
    pub(super) unit: Option<PeriodicCadenceUnit>,
    pub(super) interval: Option<usize>,
    pub(super) anchor_date: Option<String>,
    pub(super) template: Option<String>,
    pub(super) start_of_week: Option<PeriodicStartOfWeek>,
    pub(super) schedule_heading: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
pub(super) struct PartialTasksConfig {
    pub(super) default_source: Option<TasksDefaultSource>,
    pub(super) statuses: Option<PartialTaskStatusesConfig>,
    pub(super) global_filter: Option<String>,
    pub(super) global_query: Option<String>,
    pub(super) remove_global_filter: Option<bool>,
    pub(super) set_created_date: Option<bool>,
    pub(super) recurrence_on_completion: Option<String>,
    pub(super) reminders: Option<PartialTaskRemindersConfig>,
}

#[derive(Debug, Deserialize, Default)]
pub(super) struct PartialTaskRemindersConfig {
    pub(super) inline: Option<bool>,
    pub(super) due_dates: Option<TaskDueDateReminders>,
    pub(super) default_time: Option<String>,
    pub(super) timezone: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
pub(super) struct PartialTaskNotesConfig {
    pub(super) tasks_folder: Option<String>,
    pub(super) archive_folder: Option<String>,
    pub(super) task_tag: Option<String>,
    pub(super) identification_method: Option<TaskNotesIdentificationMethod>,
    pub(super) filename_format: Option<TaskNotesFilenameFormat>,
    pub(super) task_property_name: Option<String>,
    pub(super) task_property_value: Option<String>,
    pub(super) excluded_folders: Option<Vec<String>>,
    pub(super) default_status: Option<String>,
    pub(super) default_priority: Option<String>,
    pub(super) field_mapping: Option<PartialTaskNotesFieldMapping>,
    pub(super) statuses: Option<Vec<TaskNotesStatusConfig>>,
    pub(super) priorities: Option<Vec<TaskNotesPriorityConfig>>,
    pub(super) user_fields: Option<Vec<TaskNotesUserFieldConfig>>,
    pub(super) enable_natural_language_input: Option<bool>,
    pub(super) nlp_default_to_scheduled: Option<bool>,
    pub(super) nlp_language: Option<String>,
    pub(super) nlp_triggers: Option<Vec<TaskNotesNlpTriggerConfig>>,
    pub(super) pomodoro: Option<TaskNotesPomodoroConfig>,
    pub(super) task_creation_defaults: Option<TaskNotesTaskCreationDefaults>,
    pub(super) saved_views: Option<Vec<TaskNotesSavedViewConfig>>,
    pub(super) id_property: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
pub(super) struct PartialTaskNotesFieldMapping {
    pub(super) title: Option<String>,
    pub(super) status: Option<String>,
    pub(super) priority: Option<String>,
    pub(super) due: Option<String>,
    pub(super) scheduled: Option<String>,
    pub(super) contexts: Option<String>,
    pub(super) projects: Option<String>,
    pub(super) time_estimate: Option<String>,
    pub(super) completed_date: Option<String>,
    pub(super) date_created: Option<String>,
    pub(super) date_modified: Option<String>,
    pub(super) recurrence: Option<String>,
    pub(super) recurrence_anchor: Option<String>,
    pub(super) archive_tag: Option<String>,
    pub(super) time_entries: Option<String>,
    pub(super) complete_instances: Option<String>,
    pub(super) skipped_instances: Option<String>,
    pub(super) recurrence_parent: Option<String>,
    pub(super) occurrence_date: Option<String>,
    pub(super) recurrence_original_date: Option<String>,
    pub(super) blocked_by: Option<String>,
    pub(super) pomodoros: Option<String>,
    pub(super) reminders: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
pub(super) struct PartialKanbanConfig {
    pub(super) date_trigger: Option<String>,
    pub(super) time_trigger: Option<String>,
    pub(super) date_format: Option<String>,
    pub(super) time_format: Option<String>,
    pub(super) date_display_format: Option<String>,
    pub(super) date_time_display_format: Option<String>,
    pub(super) link_date_to_daily_note: Option<bool>,
    pub(super) metadata_keys: Option<Vec<KanbanMetadataKeyConfig>>,
    pub(super) archive_with_date: Option<bool>,
    pub(super) append_archive_date: Option<bool>,
    pub(super) archive_date_format: Option<String>,
    pub(super) archive_date_separator: Option<String>,
    pub(super) new_card_insertion_method: Option<String>,
    pub(super) new_line_trigger: Option<String>,
    pub(super) new_note_folder: Option<String>,
    pub(super) new_note_template: Option<String>,
    pub(super) hide_card_count: Option<bool>,
    pub(super) hide_tags_in_title: Option<bool>,
    pub(super) hide_tags_display: Option<bool>,
    pub(super) inline_metadata_position: Option<String>,
    pub(super) lane_width: Option<usize>,
    pub(super) full_list_lane_width: Option<bool>,
    pub(super) list_collapse: Option<Vec<bool>>,
    pub(super) max_archive_size: Option<usize>,
    pub(super) show_checkboxes: Option<bool>,
    pub(super) move_dates: Option<bool>,
    pub(super) move_tags: Option<bool>,
    pub(super) move_task_metadata: Option<bool>,
    pub(super) show_add_list: Option<bool>,
    pub(super) show_archive_all: Option<bool>,
    pub(super) show_board_settings: Option<bool>,
    pub(super) show_relative_date: Option<bool>,
    pub(super) show_search: Option<bool>,
    pub(super) show_set_view: Option<bool>,
    pub(super) show_view_as_markdown: Option<bool>,
    pub(super) date_picker_week_start: Option<usize>,
    pub(super) table_sizing: Option<BTreeMap<String, usize>>,
    pub(super) tag_action: Option<String>,
    pub(super) tag_colors: Option<Vec<KanbanTagColorConfig>>,
    pub(super) tag_sort: Option<Vec<KanbanTagSortConfig>>,
    pub(super) date_colors: Option<Vec<KanbanDateColorConfig>>,
}

#[derive(Debug, Deserialize, Default)]
pub(super) struct PartialTaskStatusesConfig {
    pub(super) todo: Option<Vec<String>>,
    pub(super) completed: Option<Vec<String>>,
    pub(super) in_progress: Option<Vec<String>>,
    pub(super) cancelled: Option<Vec<String>>,
    pub(super) non_task: Option<Vec<String>>,
    pub(super) definitions: Option<Vec<TaskStatusDefinition>>,
}

#[derive(Debug, Deserialize, Default)]
pub(super) struct PartialDataviewConfig {
    pub(super) inline_query_prefix: Option<String>,
    pub(super) inline_js_query_prefix: Option<String>,
    pub(super) enable_dataview_js: Option<bool>,
    pub(super) enable_inline_dataview_js: Option<bool>,
    pub(super) task_completion_tracking: Option<bool>,
    pub(super) task_completion_use_emoji_shorthand: Option<bool>,
    pub(super) task_completion_text: Option<String>,
    pub(super) recursive_subtask_completion: Option<bool>,
    pub(super) display_result_count: Option<bool>,
    pub(super) render_dataview_js: Option<crate::DataviewJsRenderPolicy>,
    pub(super) default_date_format: Option<String>,
    pub(super) default_datetime_format: Option<String>,
    pub(super) timezone: Option<String>,
    pub(super) max_recursive_render_depth: Option<usize>,
    pub(super) primary_column_name: Option<String>,
    pub(super) group_column_name: Option<String>,
    pub(super) js_timeout_seconds: Option<usize>,
    pub(super) js_memory_limit_bytes: Option<usize>,
    pub(super) js_max_stack_size_bytes: Option<usize>,
}

#[derive(Debug, Deserialize, Default)]
pub(super) struct PartialJsRuntimeConfig {
    pub(super) memory_limit_mb: Option<usize>,
    pub(super) stack_limit_kb: Option<usize>,
    pub(super) default_timeout_seconds: Option<usize>,
    pub(super) default_sandbox: Option<JsRuntimeSandbox>,
    pub(super) scripts_folder: Option<PathBuf>,
}
