use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::sync::Arc;
use std::time::Duration;

use crate::assistant::{AssistantTool, AssistantToolSummary};
use crate::config::JsRuntimeSandbox;
use crate::dql::DqlQueryResult;
use crate::ResolvedPermissionProfile;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DataviewJsError {
    Disabled,
    Message(String),
}

impl std::fmt::Display for DataviewJsError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Disabled => {
                formatter.write_str("DataviewJS is turned off by `dataview.enable_dataview_js`")
            }
            Self::Message(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for DataviewJsError {}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DataviewJsResult {
    pub outputs: Vec<DataviewJsOutput>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DataviewJsToolDescriptor {
    #[serde(flatten)]
    pub summary: AssistantToolSummary,
    pub callable: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DataviewJsToolDefinition {
    #[serde(flatten)]
    pub tool: AssistantTool,
    pub callable: bool,
}

pub trait DataviewJsToolRegistry: Send + Sync {
    fn list(&self) -> Result<Vec<DataviewJsToolDescriptor>, String>;
    fn get(&self, name: &str) -> Result<DataviewJsToolDefinition, String>;
    fn call(&self, name: &str, input: &Value, options: Option<&Value>) -> Result<Value, String>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataviewJsMutationChange {
    pub path: String,
    pub before: Option<String>,
    pub after: Option<String>,
}

/// Application-layer commit boundary for script mutations.
///
/// Returning `true` means the committer persisted the complete change set.
/// Returning `false` asks the core runtime to preserve its ordinary Markdown
/// behavior after restoring the staged originals.
pub trait DataviewJsMutationCommitter: Send + Sync {
    fn commit(&self, changes: &[DataviewJsMutationChange]) -> Result<bool, String>;

    /// Move a note and rewrite the links to it, for hosts whose moves must
    /// go through their own write boundary. `None` uses the runtime's plain
    /// move.
    fn move_note(
        &self,
        _source: &str,
        _destination: &str,
    ) -> Option<Result<crate::MoveSummary, String>> {
        None
    }
}

/// Calendar and contact sources for scripts (`vault.calendar`,
/// `vault.contacts`, `dv.calendar()`, `dv.contacts()`).
///
/// The replicas and their queries live in the application layer, so it
/// registers one host per process with [`register_dataview_js_pim_host`];
/// a runtime without one tells scripts the sources are unavailable.
pub trait DataviewJsPimHost: Send + Sync {
    /// Answer `method` (such as `calendar.agenda`) for the session's vault,
    /// read through `permissions` (`None` reads unrestricted).
    fn call(
        &self,
        paths: &crate::VaultPaths,
        permissions: Option<&crate::ProfilePermissionGuard>,
        method: &str,
        args: &Value,
    ) -> Result<Value, String>;
}

static PIM_HOST: std::sync::OnceLock<Arc<dyn DataviewJsPimHost>> = std::sync::OnceLock::new();

/// Registers the process's calendar and contact host; later calls are
/// ignored.
pub fn register_dataview_js_pim_host(host: Arc<dyn DataviewJsPimHost>) {
    let _ = PIM_HOST.set(host);
}

fn dataview_js_pim_host() -> Option<&'static Arc<dyn DataviewJsPimHost>> {
    PIM_HOST.get()
}

/// Reports how a move made ready by [`DataviewJsCoeditHost::before_move`]
/// went: `true` when the note moved.
pub type DataviewJsMoveFinish = Box<dyn FnOnce(bool) + Send>;

/// Ends a hold made by [`DataviewJsCoeditHost::hold`].
pub type DataviewJsHoldRelease = Box<dyn FnOnce() + Send>;

/// Co-edited notes for script moves and deletes (web co-editing design
/// §9.4): the application layer asks the process co-editing a note to
/// flush before the runtime moves or deletes it, and to follow a move.
///
/// The co-editing service lives in the application layer, so it registers
/// one host per process with [`register_dataview_js_coedit_host`]; a
/// runtime without one moves and deletes files as before.
pub trait DataviewJsCoeditHost: Send + Sync {
    /// Before moving `from` to `to`; call the returned finish afterwards.
    fn before_move(
        &self,
        paths: &crate::VaultPaths,
        from: &str,
        to: &str,
    ) -> Result<DataviewJsMoveFinish, String>;

    /// Before deleting `path`: editors close and their text is kept.
    fn before_delete(&self, paths: &crate::VaultPaths, path: &str) -> Result<(), String>;

    /// How many editors have `path` open.
    fn live_editors(&self, paths: &crate::VaultPaths, path: &str) -> usize;

    /// Before a transaction first changes `path` (design §18): a document
    /// co-editing it flushes, then neither flushes nor looks at the file
    /// until the returned release runs, so it never takes up the
    /// transaction's uncommitted states. `None` when nobody co-edits it.
    fn hold(
        &self,
        _paths: &crate::VaultPaths,
        _path: &str,
    ) -> Result<Option<DataviewJsHoldRelease>, String> {
        Ok(None)
    }
}

static COEDIT_HOST: std::sync::OnceLock<Arc<dyn DataviewJsCoeditHost>> = std::sync::OnceLock::new();

/// Registers the process's co-editing host; later calls are ignored.
pub fn register_dataview_js_coedit_host(host: Arc<dyn DataviewJsCoeditHost>) {
    let _ = COEDIT_HOST.set(host);
}

fn dataview_js_coedit_host() -> Option<&'static Arc<dyn DataviewJsCoeditHost>> {
    COEDIT_HOST.get()
}

#[derive(Clone, Default)]
pub struct DataviewJsEvalOptions {
    pub timeout: Option<Duration>,
    pub sandbox: Option<JsRuntimeSandbox>,
    pub permission_profile: Option<String>,
    pub resolved_permissions: Option<ResolvedPermissionProfile>,
    pub deterministic_static: bool,
    /// Deny filesystem writes, refactors, and host or shell execution even
    /// when the sandbox tier and profile allow them. Renders that only show
    /// a note set this so viewing never changes the vault.
    pub read_only: bool,
    pub disable_policy_hooks: bool,
    pub tool_registry: Option<Arc<dyn DataviewJsToolRegistry>>,
    pub mutation_committer: Option<Arc<dyn DataviewJsMutationCommitter>>,
    /// Exact argument vectors `host.exec()` may run from any sandbox tier
    /// without the `execute` permission: the host commands a device granted
    /// to the skill command being run (`vulcan tool grant`).
    pub granted_host_commands: Vec<Vec<String>>,
    /// A page universe to share with the other sessions given the same
    /// handle, such as the notes of one site build or export. Sessions of a
    /// different vault or permission scope load their own.
    pub universe: Option<DataviewJsUniverse>,
}

impl std::fmt::Debug for DataviewJsEvalOptions {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("DataviewJsEvalOptions")
            .field("timeout", &self.timeout)
            .field("sandbox", &self.sandbox)
            .field("permission_profile", &self.permission_profile)
            .field("resolved_permissions", &self.resolved_permissions)
            .field("deterministic_static", &self.deterministic_static)
            .field("read_only", &self.read_only)
            .field("disable_policy_hooks", &self.disable_policy_hooks)
            .field("granted_host_commands", &self.granted_host_commands)
            .field("universe", &self.universe)
            .field(
                "tool_registry",
                &self.tool_registry.as_ref().map(|_| "<registered>"),
            )
            .field(
                "mutation_committer",
                &self.mutation_committer.as_ref().map(|_| "<registered>"),
            )
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DataviewJsOutput {
    Query {
        result: DqlQueryResult,
    },
    Table {
        headers: Vec<String>,
        rows: Vec<Vec<Value>>,
    },
    List {
        items: Vec<Value>,
    },
    TaskList {
        tasks: Vec<Value>,
        group_by_file: bool,
    },
    Paragraph {
        text: String,
    },
    Header {
        level: usize,
        text: String,
    },
    Element {
        element: String,
        text: String,
        attrs: Map<String, Value>,
    },
    Span {
        text: String,
    },
    /// An element whose content is a value rather than text, as Dataview's
    /// `dv.el()` (and so `paragraph`, `header`, and `span`) renders a
    /// null, date, duration, link, list, or object: as a table cell shows
    /// it, lists and objects expanded. `text` is the value as plain text.
    ValueElement {
        element: String,
        value: Value,
        text: String,
        attrs: Map<String, Value>,
    },
    /// A node a script attached to `dv.container`, as HTML and as text.
    Html {
        html: String,
        text: String,
    },
}

mod runtime {
    use std::collections::{HashMap, HashSet, VecDeque};
    use std::fs;
    use std::io::Read;
    use std::path::{Component, Path, PathBuf};
    use std::process::{Command as ProcessCommand, Stdio};
    use std::sync::{Arc, Mutex};
    use std::thread;
    use std::time::{Duration, Instant};

    use csv::ReaderBuilder;
    use regex::Regex;
    use rquickjs::context::EvalOptions;
    use rquickjs::function::Func;
    use rquickjs::{
        CatchResultExt, CaughtError, Context, Ctx, Exception, Runtime, Value as JsValue,
    };
    use serde::de::DeserializeOwned;
    use serde::{Deserialize, Serialize};

    use super::{
        dataview_js_coedit_host, dataview_js_pim_host, DataviewJsError, DataviewJsEvalOptions,
        DataviewJsMutationChange, DataviewJsMutationCommitter, DataviewJsOutput, DataviewJsResult,
        DataviewJsToolDescriptor, DataviewJsToolRegistry,
    };
    use crate::config::{
        load_vault_config, JsRuntimeConfig, JsRuntimeSandbox, VaultConfig, WebConfig,
    };
    use crate::dql::{evaluate_dql, DqlQueryResult};
    use crate::expression::eval::{compare_values, value_to_display};
    use crate::expression::functions::{
        format_duration, format_luxon_date, link_meta_value, parse_date_like_string,
        parse_duration_string,
    };
    use crate::file_metadata::FileMetadataResolver;
    use crate::graph::{
        query_graph_components_with_filter, query_graph_dead_ends_with_filter,
        query_graph_hubs_with_filter, query_graph_path_with_filter,
    };
    use crate::paths::secure_read_to_string;
    use crate::periodic::{
        list_daily_note_events, list_events_between, load_events_for_periodic_note,
        resolve_periodic_note, today_local_string,
    };
    use crate::permissions::{resolve_permission_profile, PermissionGuard, ProfilePermissionGuard};
    use crate::properties::NoteRecord;
    use crate::refactor::{
        plan_merge_tags, plan_rename_alias, plan_rename_block_ref, plan_rename_heading,
        plan_rename_property, set_note_property,
    };
    use crate::resolve_note_reference;
    use crate::search::{search_vault_with_filter, SearchQuery};
    #[cfg(feature = "web")]
    use crate::web::{
        fetch_web, prepare_search_backend, search_web, WebFetchReport, WebSearchReport,
    };
    // Without the `web` feature the bridge still exists, so scripts get a
    // clear error instead of a missing function.
    #[cfg(not(feature = "web"))]
    type WebSearchReport = serde_json::Value;
    #[cfg(not(feature = "web"))]
    type WebFetchReport = serde_json::Value;
    use crate::VaultPaths;
    use crate::{
        move_note, parse_document, query_backlinks_with_filter, query_links_with_filter,
        render_note_html, scan_vault, ScanMode,
    };
    use serde_json::{Map, Value};
    use std::cmp::Ordering;

    struct JsEvalState {
        paths: VaultPaths,
        current_file: Option<String>,
        note_index: Arc<Mutex<JsNoteIndex>>,
        /// Universes replaced by reloads after mutations, kept so lazy page
        /// fields keep reading the snapshot their page came from.
        retired_note_indexes: Arc<Mutex<Vec<JsNoteIndex>>>,
        /// The page sets (generation, set) this session added, emptied when
        /// it ends so a shared universe does not keep them.
        own_page_sets: Mutex<Vec<(usize, usize)>>,
        periodic_config: crate::PeriodicConfig,
        inbox_config: crate::InboxConfig,
        #[cfg_attr(not(feature = "web"), allow(dead_code))]
        web_config: WebConfig,
        data_templates_config: crate::config::DataTemplatesConfig,
        shell_path: Option<PathBuf>,
        sandbox: JsRuntimeSandbox,
        permissions: Option<ProfilePermissionGuard>,
        deterministic_static: bool,
        read_only: bool,
        link_resolution: crate::config::LinkResolutionMode,
        spaces: SpaceContext,
        runtime_timeout: Option<Duration>,
        transaction: Mutex<Option<JsTransactionState>>,
        tool_registry: Option<Arc<dyn DataviewJsToolRegistry>>,
        mutation_committer: Option<Arc<dyn DataviewJsMutationCommitter>>,
        granted_host_commands: Vec<Vec<String>>,
    }

    impl Drop for JsEvalState {
        fn drop(&mut self) {
            let sets = std::mem::take(
                self.own_page_sets
                    .get_mut()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
            );
            if sets.is_empty() {
                return;
            }
            let release = |index: &mut JsNoteIndex| {
                for (generation, set) in &sets {
                    if *generation == index.generation {
                        if let Some(selection) = index.page_sets.get_mut(*set) {
                            *selection = Vec::new();
                            index.live_page_sets = index.live_page_sets.saturating_sub(1);
                        }
                    }
                }
                // With no session holding a set, none is referenced any
                // more, so a long-lived universe does not grow per request.
                if index.live_page_sets == 0 {
                    index.page_sets.clear();
                }
            };
            if let Ok(mut current) = self.note_index.lock() {
                release(&mut current);
            }
            if let Ok(mut retired) = self.retired_note_indexes.lock() {
                retired.iter_mut().for_each(release);
            }
        }
    }

    /// A page universe several sessions share: the notes of one site build
    /// or export, which would otherwise each load the vault's index and
    /// hydrate the notes they read again. Only sessions of the vault and
    /// permission scope that first used it share it; others load their own.
    /// Rendering never writes, so the universe stays current for the whole
    /// operation; a script that does write reloads it for every session.
    #[derive(Clone, Default)]
    pub struct DataviewJsUniverse(Arc<Mutex<Option<SharedUniverse>>>);

    struct SharedUniverse {
        scope: UniverseScope,
        note_index: Arc<Mutex<JsNoteIndex>>,
        retired: Arc<Mutex<Vec<JsNoteIndex>>>,
    }

    /// What decides which notes a session may read.
    #[derive(PartialEq, Eq)]
    struct UniverseScope {
        vault_root: PathBuf,
        permission_profile: Option<String>,
        policy_hooks: bool,
    }

    type UniverseHandles = (Arc<Mutex<JsNoteIndex>>, Arc<Mutex<Vec<JsNoteIndex>>>);

    impl DataviewJsUniverse {
        #[must_use]
        pub fn new() -> Self {
            Self::default()
        }

        /// Whether a session has loaded this universe's notes yet.
        #[must_use]
        pub fn is_loaded(&self) -> bool {
            self.0.lock().is_ok_and(|shared| shared.is_some())
        }

        /// Whether `other` is a handle to this same universe.
        #[must_use]
        pub fn same(&self, other: &Self) -> bool {
            Arc::ptr_eq(&self.0, &other.0)
        }

        /// The page sets the loaded universe holds, released or not.
        #[cfg(test)]
        fn page_set_count(&self) -> usize {
            self.0
                .lock()
                .ok()
                .and_then(|shared| {
                    shared.as_ref().and_then(|shared| {
                        shared
                            .note_index
                            .lock()
                            .ok()
                            .map(|index| index.page_sets.len())
                    })
                })
                .unwrap_or(0)
        }

        /// The universe for a session of `scope`, loaded with `load` when
        /// this handle has none yet or holds another scope's.
        fn share(
            &self,
            scope: UniverseScope,
            load: impl FnOnce() -> Result<HashMap<String, NoteRecord>, DataviewJsError>,
        ) -> Result<UniverseHandles, DataviewJsError> {
            let mut shared = self.0.lock().map_err(|_| {
                DataviewJsError::Message("DataviewJS universe lock poisoned".to_string())
            })?;
            if let Some(shared) = shared.as_ref().filter(|shared| shared.scope == scope) {
                return Ok((Arc::clone(&shared.note_index), Arc::clone(&shared.retired)));
            }
            let handles = own_universe(load()?);
            if shared.is_none() {
                *shared = Some(SharedUniverse {
                    scope,
                    note_index: Arc::clone(&handles.0),
                    retired: Arc::clone(&handles.1),
                });
            }
            Ok(handles)
        }
    }

    impl std::fmt::Debug for DataviewJsUniverse {
        fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter
                .debug_struct("DataviewJsUniverse")
                .field("loaded", &self.is_loaded())
                .finish()
        }
    }

    fn own_universe(notes: HashMap<String, NoteRecord>) -> UniverseHandles {
        (
            Arc::new(Mutex::new(JsNoteIndex::new(notes, 0))),
            Arc::new(Mutex::new(Vec::new())),
        )
    }

    /// The runtime's page universe (QRY.3): every readable note with stored
    /// fields and aliases, hydrated on demand where a page object or helper
    /// needs its file object (tags, links, inlinks, tasks, lists).
    struct JsNoteIndex {
        notes: HashMap<String, NoteRecord>,
        by_path: HashMap<String, String>,
        hydrated: HashSet<String>,
        complete: bool,
        /// Distinguishes this universe from those it replaced.
        generation: usize,
        /// Page selections returned with lazy file fields; the first lazy
        /// read in a selection hydrates all of it.
        page_sets: Vec<Vec<String>>,
        /// How many of `page_sets` a live session still holds.
        live_page_sets: usize,
        /// Link resolution over this universe, built on first use.
        resolver: Option<crate::resolver::ResolverIndex>,
        /// SilverBullet resolution for pages in space folders, built on
        /// first use (`Some(None)` without space folders).
        space: std::cell::OnceCell<Option<crate::silverbullet::SpaceLinks>>,
        /// The identities expressions resolve links over when the vault has
        /// space folders, built on first use (`Some(None)` without them).
        space_identities: std::cell::OnceCell<Option<crate::note_lookup::IdentityIndex>>,
    }

    /// What SilverBullet resolution in a runtime needs: the space folders
    /// and the cache holding their anchors.
    pub(super) struct SpaceContext {
        pub(super) scopes: crate::silverbullet::SpaceScopes,
        pub(super) paths: VaultPaths,
    }

    impl SpaceContext {
        fn build(
            &self,
            notes: &HashMap<String, NoteRecord>,
        ) -> Option<crate::silverbullet::SpaceLinks> {
            if self.scopes.is_empty() {
                return None;
            }
            let documents = notes
                .values()
                .map(|note| crate::resolver::ResolverDocument {
                    id: note.document_path.clone(),
                    path: note.document_path.clone(),
                    filename: note.file_name.clone(),
                    aliases: Vec::new(),
                })
                .collect::<Vec<_>>();
            let anchors = crate::CacheDatabase::open(&self.paths)
                .ok()
                .and_then(|database| {
                    crate::silverbullet::load_space_anchors(database.connection()).ok()
                })
                .unwrap_or_default();
            crate::silverbullet::space_links(self.scopes.clone(), &documents, &anchors)
        }
    }

    /// What a runtime call reads from the page universe.
    enum IndexNeed {
        /// Stored fields only.
        Nothing,
        /// The file objects of these paths.
        Paths(Vec<String>),
        /// Every note's file object.
        All,
    }

    impl JsNoteIndex {
        fn new(notes: HashMap<String, NoteRecord>, generation: usize) -> Self {
            let by_path = notes
                .iter()
                .map(|(key, note)| (note.document_path.clone(), key.clone()))
                .collect();
            Self {
                notes,
                by_path,
                hydrated: HashSet::new(),
                complete: false,
                generation,
                page_sets: Vec::new(),
                live_page_sets: 0,
                resolver: None,
                space: std::cell::OnceCell::new(),
                space_identities: std::cell::OnceCell::new(),
            }
        }

        /// The universe as a lookup whose links written in space folders
        /// resolve as SilverBullet resolves them; `None` without space
        /// folders, where the note map resolves every link correctly.
        fn space_aware_lookup(
            &self,
            spaces: &SpaceContext,
        ) -> Option<crate::note_lookup::SpaceAwareLookup<'_>> {
            let index = self
                .space_identities
                .get_or_init(|| {
                    spaces.build(&self.notes).map(|links| {
                        crate::note_lookup::IdentityIndex::from_notes(&self.notes)
                            .with_space_links(Some(links))
                    })
                })
                .as_ref()?;
            crate::note_lookup::SpaceAwareLookup::over(&self.notes, index)
        }

        fn note(&self, path: &str) -> Option<&NoteRecord> {
            self.by_path.get(path).and_then(|key| self.notes.get(key))
        }

        /// The path of the note a link `target` written in `origin` names,
        /// by the link index's rule, or SilverBullet's for an origin in a
        /// space folder; an ambiguous Obsidian target, which the index leaves
        /// unresolved, names none.
        fn resolve_link_path(
            &mut self,
            target: &str,
            origin: Option<&str>,
            mode: crate::config::LinkResolutionMode,
            spaces: &SpaceContext,
        ) -> Option<String> {
            if let Some(origin) = origin.filter(|origin| spaces.scopes.scope_of(origin).is_some()) {
                let notes = &self.notes;
                let space = self.space.get_or_init(|| spaces.build(notes));
                if let Some(space) = space {
                    let raw_text = format!("[[{target}]]");
                    if let Some(resolution) = space.resolve(&crate::silverbullet::SpaceLinkInput {
                        source_path: origin,
                        link_kind: crate::parser::LinkKind::Wikilink,
                        raw_text: &raw_text,
                        target: Some(target),
                        heading: None,
                        block: None,
                    }) {
                        return resolution.resolved_vault_path().map(ToString::to_string);
                    }
                }
            }
            let notes = &self.notes;
            let resolver = self.resolver.get_or_insert_with(|| {
                let documents = notes
                    .values()
                    .map(|note| crate::resolver::ResolverDocument {
                        id: note.document_path.clone(),
                        path: note.document_path.clone(),
                        filename: note.file_name.clone(),
                        aliases: note.aliases.clone(),
                    })
                    .collect::<Vec<_>>();
                crate::resolver::ResolverIndex::build(&documents)
            });
            let origin = origin.unwrap_or_default();
            let result = resolver.resolve(
                &crate::resolver::ResolverLink {
                    source_document_id: origin.to_string(),
                    source_path: origin.to_string(),
                    target_path_candidate: Some(target.to_string()),
                    link_kind: crate::parser::LinkKind::Wikilink,
                },
                mode,
            );
            result.resolved_target_id
        }

        fn hydrate(&mut self, state: &JsEvalState, need: IndexNeed) -> Result<(), DataviewJsError> {
            let wanted = match need {
                IndexNeed::Nothing => return Ok(()),
                IndexNeed::All if self.complete => return Ok(()),
                IndexNeed::All => {
                    self.complete = true;
                    self.by_path.keys().cloned().collect::<Vec<_>>()
                }
                IndexNeed::Paths(paths) => paths,
            };
            let missing = wanted
                .into_iter()
                .filter(|path| self.by_path.contains_key(path) && !self.hydrated.contains(path))
                .collect::<HashSet<_>>();
            if missing.is_empty() {
                return Ok(());
            }
            let scope = state.permissions.as_ref().map_or(
                crate::properties::NoteIndexReadScope::Filter(None),
                |guard| crate::properties::NoteIndexReadScope::Guard(guard),
            );
            crate::properties::hydrate_note_index_entries(
                &state.paths,
                scope,
                &mut self.notes,
                &missing,
            )
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;
            crate::work_counters::record_hydrated(missing.len());
            self.hydrated.extend(missing);
            Ok(())
        }
    }

    #[derive(Debug, Default)]
    struct JsTransactionState {
        originals: HashMap<String, Option<String>>,
        /// The co-edited notes held until the transaction ends.
        holds: HashMap<String, JsHold>,
    }

    /// A co-edited note held for a transaction; released when dropped.
    struct JsHold(Option<super::DataviewJsHoldRelease>);

    impl JsHold {
        fn release(mut self) {
            if let Some(release) = self.0.take() {
                release();
            }
        }
    }

    impl Drop for JsHold {
        fn drop(&mut self) {
            if let Some(release) = self.0.take() {
                release();
            }
        }
    }

    impl std::fmt::Debug for JsHold {
        fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("JsHold")
        }
    }

    const DEFAULT_HOST_TIMEOUT: Duration = Duration::from_secs(30);
    const DEFAULT_HOST_MAX_OUTPUT_BYTES: usize = 64 * 1024;
    const MAX_HOST_MAX_OUTPUT_BYTES: usize = 1024 * 1024;

    #[derive(Debug, Clone, Serialize)]
    struct QueryResponse {
        successful: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        value: Option<DqlQueryResult>,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    }

    #[derive(Debug, Clone, Deserialize, Default)]
    #[serde(default, deny_unknown_fields)]
    struct HostCommandOptions {
        cwd: Option<String>,
        env: Option<Map<String, Value>>,
        timeout_ms: Option<u64>,
        max_output_bytes: Option<usize>,
    }

    #[derive(Debug, Clone, Serialize)]
    #[serde(tag = "kind", rename_all = "snake_case")]
    enum HostInvocation {
        Exec { argv: Vec<String> },
        Shell { command: String, shell: String },
    }

    #[allow(clippy::struct_excessive_bools)]
    #[derive(Debug, Clone, Serialize)]
    struct HostProcessReport {
        invocation: HostInvocation,
        cwd: String,
        success: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        exit_code: Option<i32>,
        stdout: String,
        stderr: String,
        truncated_stdout: bool,
        truncated_stderr: bool,
        timed_out: bool,
        duration_ms: u128,
    }

    #[derive(Debug)]
    struct CapturedProcessOutput {
        text: String,
        truncated: bool,
    }

    pub struct DataviewJsSession {
        runtime: Runtime,
        context: Context,
        outputs: Arc<Mutex<Vec<DataviewJsOutput>>>,
        timeout: Option<Duration>,
    }

    const DATAVIEW_JS_PRELUDE: &str = r##"
const __vulcanDeterministicStatic = Boolean(globalThis.__vulcan_deterministic_static);

// Promises rejected with no handler yet; the host rethrows the first one
// once pending jobs have run.
const __vulcanUnhandledRejections = new Map();

function __vulcanTrackRejection(promise, reason, handled) {
  if (handled) {
    __vulcanUnhandledRejections.delete(promise);
  } else {
    __vulcanUnhandledRejections.set(promise, reason);
  }
}

// The completion value of an evaluation that ended in a promise.
let __vulcanResult;

function __vulcanAwaitResult(promise, wrapped) {
  __vulcanResult = { pending: true };
  promise.then(
    (value) => {
      __vulcanResult = { value: wrapped ? value?.value : value };
    },
    (error) => {
      __vulcanResult = { error };
    }
  );
}

function __vulcanTakeResult() {
  const result = __vulcanResult;
  __vulcanResult = undefined;
  if (!result || result.pending) {
    return undefined;
  }
  if ("error" in result) {
    throw result.error;
  }
  return result.value;
}

function __vulcanThrowUnhandledRejection() {
  for (const reason of __vulcanUnhandledRejections.values()) {
    __vulcanUnhandledRejections.clear();
    throw reason;
  }
}

function __vulcanStaticTimeError(operation) {
  throw new Error(`DataviewJS static mode does not allow wall-clock time via ${operation}; pass an explicit date or timestamp instead.`);
}

const __vulcanOriginalDate = Date;
if (__vulcanDeterministicStatic) {
  globalThis.Date = new Proxy(__vulcanOriginalDate, {
    apply(target, thisArg, args) {
      if ((args?.length ?? 0) === 0) {
        __vulcanStaticTimeError("Date()");
      }
      return Reflect.apply(target, thisArg, args);
    },
    construct(target, args, newTarget) {
      if ((args?.length ?? 0) === 0) {
        __vulcanStaticTimeError("new Date()");
      }
      return Reflect.construct(target, args, newTarget);
    },
    get(target, prop, receiver) {
      if (prop === "now") {
        return () => __vulcanStaticTimeError("Date.now()");
      }
      const value = Reflect.get(target, prop, receiver);
      return typeof value === "function" ? value.bind(target) : value;
    }
  });
  // A published page must come out the same on every build.
  Math.random = () => {
    throw new Error("DataviewJS static mode does not allow randomness via Math.random(); derive values from the notes instead.");
  };
} else if (globalThis.__vulcan_recording) {
  // A host that may reuse the render needs to know whether the script read
  // the time or randomness (see vulcan-core's render_inputs). Each is
  // reported once; Luxon and moment read the time through Date.
  let timeRead = false;
  const readTime = () => {
    if (!timeRead) {
      timeRead = true;
      __vulcan_record_time();
    }
  };
  globalThis.Date = new Proxy(__vulcanOriginalDate, {
    apply(target, thisArg, args) {
      if ((args?.length ?? 0) === 0) {
        readTime();
      }
      return Reflect.apply(target, thisArg, args);
    },
    construct(target, args, newTarget) {
      if ((args?.length ?? 0) === 0) {
        readTime();
      }
      return Reflect.construct(target, args, newTarget);
    },
    get(target, prop, receiver) {
      if (prop === "now") {
        return () => {
          readTime();
          return target.now();
        };
      }
      const value = Reflect.get(target, prop, receiver);
      return typeof value === "function" ? value.bind(target) : value;
    }
  });
  const random = Math.random;
  let randomRead = false;
  Math.random = () => {
    if (!randomRead) {
      randomRead = true;
      __vulcan_record_random();
    }
    return random();
  };
}

// A small DOM for scripts that build their output from elements, as
// Obsidian scripts do with `document.createElement`, `dv.container`, and
// Obsidian's `createEl` helpers. Nodes serialize to HTML; there is no
// layout, styling, or events (listeners are accepted and never fire).
const __vulcanVoidElements = new Set([
  "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "source", "track", "wbr",
]);
const __vulcanRawTextElements = new Set(["script", "style"]);

function __vulcanEscapeHtml(text, attribute = false) {
  const escaped = String(text).replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;");
  return attribute ? escaped.replace(/"/g, "&quot;") : escaped;
}

class VulcanNode {
  constructor() {
    this.parentNode = null;
    this.childNodes = [];
  }

  get parentElement() {
    return this.parentNode instanceof VulcanElement ? this.parentNode : null;
  }

  get firstChild() {
    return this.childNodes[0] ?? null;
  }

  get lastChild() {
    return this.childNodes[this.childNodes.length - 1] ?? null;
  }

  get nextSibling() {
    const siblings = this.parentNode?.childNodes ?? [];
    return siblings[siblings.indexOf(this) + 1] ?? null;
  }

  get previousSibling() {
    const siblings = this.parentNode?.childNodes ?? [];
    const index = siblings.indexOf(this);
    return index > 0 ? siblings[index - 1] : null;
  }

  get textContent() {
    return this.childNodes.map((child) => child.textContent).join("");
  }

  set textContent(value) {
    this.replaceChildren(...(value == null || value === "" ? [] : [String(value)]));
  }

  static __adopt(node) {
    const child = node instanceof VulcanNode ? node : new VulcanText(node);
    if (child instanceof VulcanFragment) {
      return child.childNodes.splice(0);
    }
    child.parentNode?.removeChild(child);
    return [child];
  }

  insertBefore(node, reference) {
    const children = VulcanNode.__adopt(node);
    const index = reference == null ? this.childNodes.length : this.childNodes.indexOf(reference);
    this.childNodes.splice(index < 0 ? this.childNodes.length : index, 0, ...children);
    for (const child of children) {
      child.parentNode = this;
      this.__attached(child);
    }
    return node;
  }

  appendChild(node) {
    return this.insertBefore(node, null);
  }

  append(...nodes) {
    for (const node of nodes) {
      this.appendChild(node);
    }
  }

  prepend(...nodes) {
    const first = this.firstChild;
    for (const node of nodes) {
      this.insertBefore(node, first);
    }
  }

  removeChild(node) {
    const index = this.childNodes.indexOf(node);
    if (index >= 0) {
      this.childNodes.splice(index, 1);
      node.parentNode = null;
    }
    return node;
  }

  replaceChild(node, old) {
    this.insertBefore(node, old);
    return this.removeChild(old);
  }

  replaceChildren(...nodes) {
    for (const child of this.childNodes.splice(0)) {
      child.parentNode = null;
    }
    this.append(...nodes);
  }

  remove() {
    this.parentNode?.removeChild(this);
  }

  hasChildNodes() {
    return this.childNodes.length > 0;
  }

  contains(node) {
    for (let current = node; current; current = current.parentNode) {
      if (current === this) {
        return true;
      }
    }
    return false;
  }

  cloneNode(deep = false) {
    const clone = this.__shallowClone();
    if (deep) {
      for (const child of this.childNodes) {
        clone.appendChild(child.cloneNode(true));
      }
    }
    return clone;
  }

  addEventListener() {}

  removeEventListener() {}

  dispatchEvent() {
    return true;
  }

  __attached() {}

  get outerHTML() {
    return this.innerHTML;
  }

  get innerHTML() {
    return this.childNodes.map((child) => child.outerHTML).join("");
  }
}

class VulcanText extends VulcanNode {
  constructor(text) {
    super();
    this.data = String(text);
    this.nodeType = 3;
    this.nodeName = "#text";
  }

  get textContent() {
    return this.data;
  }

  set textContent(value) {
    this.data = String(value ?? "");
  }

  get nodeValue() {
    return this.data;
  }

  get outerHTML() {
    return __vulcanRawTextElements.has(this.parentNode?.tagName?.toLowerCase())
      ? this.data
      : __vulcanEscapeHtml(this.data);
  }

  __shallowClone() {
    return new VulcanText(this.data);
  }
}

// Markup assigned to `innerHTML`, kept as written rather than parsed.
class VulcanRawHtml extends VulcanNode {
  constructor(html) {
    super();
    this.html = String(html);
  }

  get textContent() {
    return this.html.replace(/<[^>]*>/g, "");
  }

  get outerHTML() {
    return this.html;
  }

  __shallowClone() {
    return new VulcanRawHtml(this.html);
  }
}

class VulcanFragment extends VulcanNode {
  constructor() {
    super();
    this.nodeType = 11;
    this.nodeName = "#document-fragment";
  }

  __shallowClone() {
    return new VulcanFragment();
  }
}

class VulcanClassList {
  constructor(element) {
    this.__element = element;
  }

  get __names() {
    return (this.__element.getAttribute("class") ?? "").split(/\s+/).filter(Boolean);
  }

  __set(names) {
    if (names.length === 0) {
      this.__element.removeAttribute("class");
    } else {
      this.__element.setAttribute("class", names.join(" "));
    }
  }

  get length() {
    return this.__names.length;
  }

  item(index) {
    return this.__names[index] ?? null;
  }

  contains(name) {
    return this.__names.includes(String(name));
  }

  add(...names) {
    const current = this.__names;
    this.__set(current.concat(names.map(String).filter((name) => !current.includes(name))));
  }

  remove(...names) {
    this.__set(this.__names.filter((name) => !names.map(String).includes(name)));
  }

  toggle(name, force) {
    const present = this.contains(name);
    const wanted = force === undefined ? !present : !!force;
    if (wanted && !present) this.add(name);
    if (!wanted && present) this.remove(name);
    return wanted;
  }

  toString() {
    return this.__names.join(" ");
  }

  [Symbol.iterator]() {
    return this.__names[Symbol.iterator]();
  }
}

function __vulcanCssName(property) {
  return property.startsWith("--") ? property : property.replace(/[A-Z]/g, (letter) => `-${letter.toLowerCase()}`);
}

// An element's `style`: properties set by name (`style.color`,
// `style.setProperty("--x", ...)`) or as `cssText`, kept in order.
function __vulcanStyle(element) {
  const declarations = () => {
    const entries = new Map();
    for (const part of (element.getAttribute("style") ?? "").split(";")) {
      const colon = part.indexOf(":");
      if (colon > 0) {
        entries.set(part.slice(0, colon).trim(), part.slice(colon + 1).trim());
      }
    }
    return entries;
  };
  const write = (entries) => {
    const text = Array.from(entries, ([name, value]) => `${name}: ${value};`).join(" ");
    if (text) element.setAttribute("style", text);
    else element.removeAttribute("style");
  };
  const methods = {
    setProperty(name, value) {
      const entries = declarations();
      if (value == null || value === "") entries.delete(__vulcanCssName(name));
      else entries.set(__vulcanCssName(name), String(value));
      write(entries);
    },
    getPropertyValue(name) {
      return declarations().get(__vulcanCssName(name)) ?? "";
    },
    removeProperty(name) {
      const entries = declarations();
      const old = entries.get(__vulcanCssName(name)) ?? "";
      entries.delete(__vulcanCssName(name));
      write(entries);
      return old;
    },
  };
  return new Proxy(methods, {
    get(target, property) {
      if (property in target) return target[property];
      if (property === "cssText") return element.getAttribute("style") ?? "";
      if (typeof property !== "string") return undefined;
      return target.getPropertyValue(property);
    },
    set(target, property, value) {
      if (property === "cssText") {
        write(new Map());
        if (value) element.setAttribute("style", String(value));
      } else {
        target.setProperty(property, value);
      }
      return true;
    },
  });
}

class VulcanElement extends VulcanNode {
  constructor(tagName) {
    super();
    this.tagName = String(tagName).toUpperCase();
    this.nodeName = this.tagName;
    this.nodeType = 1;
    this.__attributes = new Map();
    this.classList = new VulcanClassList(this);
    this.style = __vulcanStyle(this);
    const element = this;
    this.dataset = new Proxy({}, {
      get(_, key) {
        return typeof key === "string" ? element.getAttribute(`data-${__vulcanCssName(key)}`) ?? undefined : undefined;
      },
      set(_, key, value) {
        element.setAttribute(`data-${__vulcanCssName(String(key))}`, value);
        return true;
      },
    });
  }

  get localName() {
    return this.tagName.toLowerCase();
  }

  get children() {
    return this.childNodes.filter((child) => child instanceof VulcanElement);
  }

  get firstElementChild() {
    return this.children[0] ?? null;
  }

  get lastElementChild() {
    const children = this.children;
    return children[children.length - 1] ?? null;
  }

  get childElementCount() {
    return this.children.length;
  }

  setAttribute(name, value) {
    this.__attributes.set(String(name), String(value));
  }

  getAttribute(name) {
    return this.__attributes.has(String(name)) ? this.__attributes.get(String(name)) : null;
  }

  hasAttribute(name) {
    return this.__attributes.has(String(name));
  }

  removeAttribute(name) {
    this.__attributes.delete(String(name));
  }

  toggleAttribute(name, force) {
    const wanted = force === undefined ? !this.hasAttribute(name) : !!force;
    if (wanted) this.setAttribute(name, "");
    else this.removeAttribute(name);
    return wanted;
  }

  getAttributeNames() {
    return Array.from(this.__attributes.keys());
  }

  get attributes() {
    return Array.from(this.__attributes, ([name, value]) => ({ name, value }));
  }

  get className() {
    return this.getAttribute("class") ?? "";
  }

  set className(value) {
    this.setAttribute("class", value);
  }

  get id() {
    return this.getAttribute("id") ?? "";
  }

  set id(value) {
    this.setAttribute("id", value);
  }

  get innerText() {
    return this.textContent;
  }

  set innerText(value) {
    this.textContent = value;
  }

  get innerHTML() {
    return super.innerHTML;
  }

  set innerHTML(value) {
    this.replaceChildren(...(value ? [new VulcanRawHtml(value)] : []));
  }

  get outerHTML() {
    const name = this.localName;
    const attributes = Array.from(this.__attributes, ([key, value]) =>
      value === "" ? ` ${key}` : ` ${key}="${__vulcanEscapeHtml(value, true)}"`
    ).join("");
    if (__vulcanVoidElements.has(name)) {
      return `<${name}${attributes}>`;
    }
    return `<${name}${attributes}>${this.innerHTML}</${name}>`;
  }

  insertAdjacentHTML(position, html) {
    this.__insertAdjacent(position, new VulcanRawHtml(html));
  }

  insertAdjacentText(position, text) {
    this.__insertAdjacent(position, new VulcanText(text));
  }

  insertAdjacentElement(position, element) {
    this.__insertAdjacent(position, element);
    return element;
  }

  __insertAdjacent(position, node) {
    switch (String(position).toLowerCase()) {
      case "beforebegin":
        this.parentNode?.insertBefore(node, this);
        break;
      case "afterbegin":
        this.insertBefore(node, this.firstChild);
        break;
      case "beforeend":
        this.appendChild(node);
        break;
      case "afterend":
        this.parentNode?.insertBefore(node, this.nextSibling);
        break;
    }
  }

  // Simple selectors only: a tag, `#id`, `.class`, or a combination
  // (`div.card`); descendant and attribute selectors find nothing.
  querySelectorAll(selector) {
    const matches = [];
    const visit = (node) => {
      for (const child of node.children ?? []) {
        if (child.matches(selector)) matches.push(child);
        visit(child);
      }
    };
    visit(this);
    return matches;
  }

  querySelector(selector) {
    return this.querySelectorAll(selector)[0] ?? null;
  }

  getElementsByTagName(name) {
    return this.querySelectorAll(String(name));
  }

  getElementsByClassName(name) {
    return this.querySelectorAll(`.${name}`);
  }

  matches(selector) {
    return String(selector).split(",").some((part) => {
      const match = /^\s*([A-Za-z][\w-]*|\*)?((?:[#.][\w-]+)*)\s*$/.exec(part);
      if (!match) return false;
      const [, tag, rest] = match;
      if (tag && tag !== "*" && tag.toLowerCase() !== this.localName) return false;
      for (const [, kind, name] of rest.matchAll(/([#.])([\w-]+)/g)) {
        if (kind === "#" ? this.id !== name : !this.classList.contains(name)) return false;
      }
      return true;
    });
  }

  closest(selector) {
    for (let current = this; current instanceof VulcanElement; current = current.parentNode) {
      if (current.matches(selector)) return current;
    }
    return null;
  }

  __shallowClone() {
    const clone = new VulcanElement(this.localName);
    for (const [name, value] of this.__attributes) {
      clone.setAttribute(name, value);
    }
    return clone;
  }

  // Obsidian's element helpers.
  createEl(tag, options = {}, callback) {
    const element = __vulcanCreateEl(tag, options);
    this.appendChild(element);
    if (typeof callback === "function") callback(element);
    return element;
  }

  createDiv(options = {}, callback) {
    return this.createEl("div", options, callback);
  }

  createSpan(options = {}, callback) {
    return this.createEl("span", options, callback);
  }

  empty() {
    this.replaceChildren();
  }

  setText(text) {
    this.textContent = text;
  }

  addClass(...names) {
    this.classList.add(...names.flat());
  }

  addClasses(names) {
    this.classList.add(...names);
  }

  removeClass(...names) {
    this.classList.remove(...names.flat());
  }

  removeClasses(names) {
    this.classList.remove(...names);
  }

  toggleClass(names, force) {
    for (const name of [names].flat()) this.classList.toggle(name, force);
  }

  hasClass(name) {
    return this.classList.contains(name);
  }

  setAttr(name, value) {
    if (value == null || value === false) this.removeAttribute(name);
    else this.setAttribute(name, value === true ? "" : value);
  }

  setAttrs(attributes) {
    for (const [name, value] of Object.entries(attributes ?? {})) this.setAttr(name, value);
  }

  getAttr(name) {
    return this.getAttribute(name);
  }

  getText() {
    return this.textContent;
  }

  show() {
    this.style.removeProperty("display");
  }

  hide() {
    this.style.display = "none";
  }

  toggle(show) {
    if (show) this.show();
    else this.hide();
  }

  isShown() {
    return this.style.display !== "none";
  }

  setCssStyles(styles) {
    for (const [name, value] of Object.entries(styles ?? {})) this.style[name] = value;
  }

  setCssProps(props) {
    for (const [name, value] of Object.entries(props ?? {})) this.style.setProperty(name, value);
  }

  appendText(text) {
    this.appendChild(new VulcanText(text));
  }
}

// Obsidian's `createEl(tag, { cls, text, attr, title, href, value, type,
// placeholder, prepend, parent })`.
function __vulcanCreateEl(tag, options = {}) {
  const element = new VulcanElement(tag);
  const settings = typeof options === "string" ? { cls: options } : options ?? {};
  if (settings.cls) element.addClass(...[settings.cls].flat().flatMap((name) => String(name).split(/\s+/)).filter(Boolean));
  if (settings.text != null) {
    if (settings.text instanceof VulcanNode) element.appendChild(settings.text);
    else element.textContent = settings.text;
  }
  for (const key of ["title", "href", "value", "type", "placeholder"]) {
    if (settings[key] != null) element.setAttribute(key, settings[key]);
  }
  element.setAttrs(settings.attr);
  if (settings.parent instanceof VulcanNode) {
    if (settings.prepend) settings.parent.prepend(element);
    else settings.parent.appendChild(element);
  }
  return element;
}

// The element a DataviewJS block renders into. Each node attached to it
// leaves an `html` output at its place among the other outputs; the
// outputs take the nodes' final HTML when the script finishes, so content
// added after attaching still shows.
class VulcanContainer extends VulcanElement {
  constructor() {
    super("div");
    // What each output made from a child shows: `{ index, node, text }`,
    // `text` set for an element dv.paragraph() and its kin rendered.
    this.__tracked = [];
    this.__adopting = false;
  }

  __attached(child) {
    if (this.__adopting) {
      return;
    }
    const index = __vulcan_emit(JSON.stringify({ kind: "html", html: "", text: "" }));
    this.__tracked.push({ index, node: child });
  }

  // Keep an element that already has its output (dv.paragraph() and its
  // kin), so the script can reach it through the container.
  __adopt(node, index, text) {
    this.__adopting = true;
    try {
      this.appendChild(node);
    } finally {
      this.__adopting = false;
    }
    this.__tracked.push({ index, node, text, attributes: JSON.stringify(node.attributes) });
  }
}

// Dataview's dv.el(), which dv.paragraph(), dv.span(), and dv.header()
// build on: an element with Obsidian's createEl options (`cls`, `attr`,
// `title`, `href`, ...), returned. Rendered into dv.container, it leaves
// an output (`plain`, the output without attributes, when it has none),
// and later changes to its text or children show; with another
// `container`, it is that element's child instead.
// Dataview's el(), behind paragraph(), header(), and span(), renders its
// content as a value (renderValue, lists expanded): a string, number, or
// boolean as Markdown text, undefined as nothing, and anything else (null,
// a date, a duration, a link, a list, an object) as a table cell shows it.
function __vulcanRenderedElement(tag, plain, content, options) {
  const { container, text: _text, parent: _parent, ...settings } =
    options && typeof options === "object" ? options : {};
  const isText = content === undefined || ["string", "number", "boolean"].includes(typeof content);
  const text = content === undefined ? "" : isText ? String(content) : __vulcanValueToString(content);
  const element = __vulcanCreateEl(String(tag), settings);
  element.textContent = text;
  const root = globalThis.dv?.container;
  if (container instanceof VulcanNode && container !== root) {
    container.appendChild(element);
    return element;
  }
  const attrs = Object.fromEntries(element.attributes.map(({ name, value }) => [name, value]));
  const output = !isText
    ? { kind: "value_element", element: String(tag), value: __vulcanRenderedValue(content), text, attrs }
    : plain && Object.keys(attrs).length === 0
      ? { ...plain, text }
      : { kind: "element", element: String(tag), text, attrs };
  const index = __vulcan_emit(JSON.stringify(output));
  root?.__adopt?.(element, index, text);
  return element;
}

const __vulcanDocument = {
  createElement: (tag) => new VulcanElement(tag),
  createElementNS: (_namespace, tag) => new VulcanElement(tag),
  createTextNode: (text) => new VulcanText(text),
  createDocumentFragment: () => new VulcanFragment(),
  createComment: () => new VulcanFragment(),
  getElementById: () => null,
  querySelector: () => null,
  querySelectorAll: () => [],
};
__vulcanDocument.body = new VulcanElement("body");
__vulcanDocument.head = new VulcanElement("head");
__vulcanDocument.documentElement = new VulcanElement("html");

// What the outputs made from `dv.container`'s children should now show,
// as `{ index, html?, text?, removed? }` by output index; the container
// starts over. An attached node shows its final HTML, an element that
// dv.paragraph() and its kin rendered its new text, and a node taken off
// the container again nothing.
// A node's text as a reader sees it, like a browser's innerText: styles
// and scripts show nothing, where textContent holds their source.
function __vulcanVisibleText(node) {
  if (node instanceof VulcanElement) {
    return ["STYLE", "SCRIPT", "TEMPLATE"].includes(node.tagName)
      ? ""
      : node.childNodes.map(__vulcanVisibleText).join("");
  }
  if (node instanceof VulcanRawHtml) {
    return node.html
      .replace(/<(style|script|template)\b[^>]*>[\s\S]*?<\/\1\s*>/gi, "")
      .replace(/<[^>]*>/g, "");
  }
  if (node instanceof VulcanFragment) {
    return node.childNodes.map(__vulcanVisibleText).join("");
  }
  return node.textContent;
}

function __vulcanTakeContainerNodes() {
  const container = globalThis.dv?.container;
  if (!(container instanceof VulcanContainer)) {
    return "[]";
  }
  const updates = [];
  for (const { index, node, text, attributes } of container.__tracked.splice(0)) {
    const attached = node.parentNode === container;
    if (text === undefined) {
      updates.push(attached ? { index, html: node.outerHTML, text: __vulcanVisibleText(node) } : { index, html: "", text: "" });
    } else if (!attached) {
      updates.push({ index, removed: true });
    } else if (
      node.childNodes.some((child) => child instanceof VulcanElement) ||
      JSON.stringify(node.attributes) !== attributes
    ) {
      // Elements were rendered into it (`container` option, appendChild),
      // or its attributes changed (addClass, setAttr).
      updates.push({ index, html: node.outerHTML, text: __vulcanVisibleText(node) });
    } else if (node.textContent !== text) {
      updates.push({ index, text: node.textContent });
    }
  }
  for (const child of container.childNodes.splice(0)) {
    child.parentNode = null;
  }
  return JSON.stringify(updates);
}

class DataArray {
  constructor(values = []) {
    this.values = Array.from(values ?? []);
    return new Proxy(this, {
      get(target, prop, receiver) {
        if (prop in target) {
          const value = Reflect.get(target, prop, receiver);
          return typeof value === "function" ? value.bind(target) : value;
        }
        if (prop === Symbol.iterator) {
          return target.values[Symbol.iterator].bind(target.values);
        }
        if (typeof prop === "string" && /^-?\d+$/.test(prop)) {
          return target.values[Number(prop)];
        }
        if (typeof prop === "string") {
          return new DataArray(target.values.flatMap((value) => __vulcanSwizzle(value, prop)));
        }
        return undefined;
      }
    });
  }

  get length() {
    return this.values.length;
  }

  // Methods follow Dataview's DataArray: callbacks get (value, index,
  // values), sorting and grouping use the default value comparator unless
  // one is passed.
  array() {
    return Array.from(this.values);
  }

  where(predicate) {
    return new DataArray(this.values.filter(predicate));
  }

  filter(predicate) {
    return this.where(predicate);
  }

  map(mapper) {
    return new DataArray(this.values.map(mapper));
  }

  flatMap(mapper) {
    return new DataArray(
      this.values.flatMap((value, index, values) => __vulcanAsArray(mapper(value, index, values)))
    );
  }

  mutate(mutator) {
    this.values.forEach(mutator);
    return this;
  }

  sort(key, direction = "asc", comparator = undefined) {
    const { prepare, compare } = __vulcanKeyComparison(comparator);
    const descending = String(direction).toLowerCase().startsWith("desc");
    const keyed = this.values.map((value, index, values) => ({
      value,
      key: prepare(__vulcanResolveKey(value, key, index, values)),
    }));
    keyed.sort((left, right) =>
      descending ? -compare(left.key, right.key) : compare(left.key, right.key)
    );
    return new DataArray(keyed.map((entry) => entry.value));
  }

  sortInPlace(key, direction = "asc", comparator = undefined) {
    this.values = this.sort(key, direction, comparator).values;
    return this;
  }

  sortBy(key, direction = "asc", comparator = undefined) {
    return this.sort(key, direction, comparator);
  }

  groupBy(key, comparator = undefined) {
    const { prepare, compare } = __vulcanKeyComparison(comparator);
    const keyed = this.values.map((value, index, values) => {
      const resolved = __vulcanResolveKey(value, key, index, values);
      return { value, key: resolved, compared: prepare(resolved) };
    });
    keyed.sort((left, right) => compare(left.compared, right.compared));
    const groups = [];
    for (const entry of keyed) {
      const last = groups[groups.length - 1];
      if (last && compare(last.compared, entry.compared) === 0) {
        last.rows.push(entry.value);
      } else {
        groups.push({ key: entry.key, compared: entry.compared, rows: [entry.value] });
      }
    }
    return new DataArray(groups.map((group) => ({ key: group.key, rows: new DataArray(group.rows) })));
  }

  groupIn(key, comparator = undefined) {
    const isGrouping = this.values.length > 0
      && this.values.every((value) => value && typeof value === "object" && "key" in value && "rows" in value);
    if (!isGrouping) {
      return this.groupBy(key, comparator);
    }
    return this.map((group) => ({
      key: group.key,
      rows: new DataArray(__vulcanAsArray(group.rows)).groupIn(key, comparator),
    }));
  }

  unique() {
    return this.distinct();
  }

  // As Dataview: sorted by key, the first value of each run of equal keys.
  distinct(key = undefined, comparator = undefined) {
    if (this.values.length === 0) {
      return this;
    }
    const { prepare, compare } = __vulcanKeyComparison(comparator);
    const keyed = this.values
      .map((value, index, values) => ({ key: prepare(__vulcanResolveKey(value, key, index, values)), value, index }))
      .sort((left, right) => compare(left.key, right.key) || left.index - right.index);
    const kept = [keyed[0]];
    for (let index = 1; index < keyed.length; index++) {
      if (compare(keyed[index - 1].key, keyed[index].key) !== 0) {
        kept.push(keyed[index]);
      }
    }
    return new DataArray(kept.map((entry) => entry.value));
  }

  limit(count) {
    return new DataArray(this.values.slice(0, count));
  }

  slice(start, end) {
    return new DataArray(this.values.slice(start, end));
  }

  concat(other) {
    return new DataArray(this.values.concat(__vulcanAsArray(other)));
  }

  indexOf(element, fromIndex = 0) {
    return this.findIndex((value) => __vulcanDefaultComparator(value, element) === 0, fromIndex);
  }

  find(predicate) {
    const index = this.findIndex(predicate);
    return index === -1 ? undefined : this.values[index];
  }

  findIndex(predicate, fromIndex = 0) {
    for (let index = fromIndex ?? 0; index < this.values.length; index++) {
      if (predicate(this.values[index], index, this.values)) {
        return index;
      }
    }
    return -1;
  }

  includes(element) {
    return this.indexOf(element) !== -1;
  }

  join(separator = ", ") {
    return this.values.map(__vulcanRenderScalar).join(separator ?? ", ");
  }

  every(predicate) {
    return this.values.every(predicate);
  }

  some(predicate) {
    return this.values.some(predicate);
  }

  none(predicate) {
    return this.values.every((value, index, values) => !predicate(value, index, values));
  }

  first() {
    return this.values.length > 0 ? this.values[0] : undefined;
  }

  last() {
    return this.values.length > 0 ? this.values[this.values.length - 1] : undefined;
  }

  to(key) {
    return new DataArray(this.values.flatMap((value) => __vulcanSwizzle(value, key)));
  }

  into(key) {
    return new DataArray(
      this.values.map((value) => (value == null ? undefined : value[key])).filter((value) => value != null)
    );
  }

  // Dataview takes a field name; a function is also accepted.
  expand(key) {
    const expanded = [];
    const queue = Array.from(this.values);
    while (queue.length > 0) {
      const next = queue.pop();
      if (next == null) {
        continue;
      }
      const children = typeof key === "function" ? key(next) : next[key];
      if (children == null) {
        continue;
      }
      for (const child of __vulcanAsArray(children)) {
        queue.push(child);
      }
      expanded.push(next);
    }
    return new DataArray(expanded);
  }

  forEach(callback) {
    this.values.forEach(callback);
  }

  sum() {
    return this.values.reduce((total, value) => total + value, 0);
  }

  avg() {
    return this.sum() / this.values.length;
  }

  min() {
    return Math.min(...this.values);
  }

  max() {
    return Math.max(...this.values);
  }

  toString() {
    return "[" + this.values.join(", ") + "]";
  }

  toJSON() {
    return this.values;
  }
}

function __vulcanAsArray(value) {
  if (value instanceof DataArray) {
    return value.values;
  }
  if (Array.isArray(value)) {
    return value;
  }
  return value == null ? [] : [value];
}

function __vulcanSwizzle(value, property) {
  if (value == null) {
    return [];
  }
  const candidate = value[property];
  if (candidate === undefined) {
    return [];
  }
  return __vulcanAsArray(candidate);
}

function __vulcanResolveKey(value, key, index = undefined, values = undefined) {
  if (key == null) {
    return value;
  }
  if (typeof key === "function") {
    return key(value, index, values);
  }
  return value == null ? undefined : value[key];
}

function __vulcanNormalizeComparable(value) {
  // Dataview compares links by where they point, not how they display.
  if (value instanceof Link) {
    return `${value.embed ? "!" : ""}[[${value.obsidianLink()}]]`;
  }
  if (value instanceof Date) {
    return value.toISOString();
  }
  if (value instanceof VulcanDateTime) {
    // The instant, so dates in different zones order by when they are.
    return value.isValid ? new Date(value.toMillis()).toISOString() : "";
  }
  if (value && typeof value === "object" && value.__vulcanDuration === true) {
    return value.millis;
  }
  if (value instanceof DataArray) {
    return value.array().map(__vulcanNormalizeComparable);
  }
  if (Array.isArray(value)) {
    return value.map(__vulcanNormalizeComparable);
  }
  if (value && typeof value === "object") {
    const normalized = {};
    for (const [key, child] of Object.entries(value)) {
      normalized[key] = __vulcanNormalizeComparable(child);
    }
    return normalized;
  }
  return value;
}

// A value for a rendered table cell or list item: dates and durations as
// Dataview shows them (the vault's date or date-time format, or the
// duration's text), at any depth of a list; everything else plain.
function __vulcanRenderedValue(value) {
  if (value instanceof VulcanDateTime || value instanceof VulcanDuration) {
    return __vulcanValueToString(value);
  }
  if (value instanceof DataArray || Array.isArray(value)) {
    return __vulcanAsArray(value).map(__vulcanRenderedValue);
  }
  return __vulcanPlain(value);
}

function __vulcanPlain(value) {
  if (typeof value === "function") {
    return "[function " + (value.name || "anonymous") + "]";
  }
  if (value instanceof Link || value instanceof __VulcanListPairWidget) {
    return value.markdown();
  }
  if (value instanceof VulcanNode) {
    return value.outerHTML;
  }
  if (value instanceof DataArray) {
    return value.array().map(__vulcanPlain);
  }
  if (value instanceof VulcanDateTime) {
    // The wall clock, which is how Vulcan's evaluator and outputs keep
    // dates.
    return value.isValid ? value._date.toISOString() : null;
  }
  if (value instanceof Date) {
    return value.toISOString();
  }
  if (value && typeof value === "object" && value.__vulcanDuration === true) {
    return { millis: value.millis, text: value.text };
  }
  if (Array.isArray(value)) {
    return value.map(__vulcanPlain);
  }
  if (value && typeof value === "object") {
    const normalized = {};
    for (const [key, child] of Object.entries(value)) {
      normalized[key] = __vulcanPlain(child);
    }
    return normalized;
  }
  return value;
}

// Dataview's deepCopy: Links, dates, and durations stay what they are.
function __vulcanClone(value) {
  if (value instanceof Link) {
    return new Link({ ...value });
  }
  if (value instanceof DataArray) {
    return new DataArray(value.values.map(__vulcanClone));
  }
  if (Array.isArray(value)) {
    return value.map(__vulcanClone);
  }
  if (value && typeof value === "object" && Object.getPrototypeOf(value) === Object.prototype) {
    const copy = {};
    for (const [key, item] of Object.entries(value)) {
      copy[key] = __vulcanClone(item);
    }
    return copy;
  }
  return value;
}

function __vulcanSerialize(value) {
  return JSON.stringify(__vulcanPlain(value));
}

function __vulcanSerializeComparable(value) {
  const normalized = __vulcanNormalizeComparable(value);
  return JSON.stringify(normalized === undefined ? null : normalized);
}

// Dataview's default ordering of values (Values.compareValue).
// How sort, groupBy, and distinct compare keys: the default comparator
// serializes each key once, not on every comparison.
function __vulcanKeyComparison(comparator) {
  return comparator == null
    ? { prepare: __vulcanSerializeComparable, compare: (left, right) => __vulcan_compare(left, right) }
    : { prepare: (key) => key, compare: comparator };
}

function __vulcanDefaultComparator(left, right) {
  return __vulcan_compare(__vulcanSerializeComparable(left), __vulcanSerializeComparable(right));
}

function __vulcanCompareForSort(left, right, dir) {
  const ordering = __vulcan_compare(
    __vulcanSerializeComparable(left),
    __vulcanSerializeComparable(right)
  );
  return String(dir).toLowerCase().startsWith("desc") ? -ordering : ordering;
}

function __vulcanRenderScalar(value) {
  if (typeof value === "string") {
    return value;
  }
  if (value instanceof Link) {
    return value.markdown();
  }
  return JSON.stringify(__vulcanPlain(value));
}

function __vulcanMarkdownEscape(value) {
  return String(value).replace(/\|/g, "\\|");
}

function __vulcanWrapLike(template, values) {
  return template instanceof DataArray ? new DataArray(values) : values;
}

function __vulcanToNumber(value) {
  if (typeof value === "number" && Number.isFinite(value)) {
    return value;
  }
  if (typeof value === "string" && value.trim() !== "") {
    const parsed = Number(value);
    return Number.isFinite(parsed) ? parsed : null;
  }
  return null;
}

function __vulcanTruthy(value) {
  if (value instanceof DataArray) {
    return value.values.length > 0;
  }
  if (Array.isArray(value)) {
    return value.length > 0;
  }
  return !!value;
}

// A date's wall clock as milliseconds read as UTC, which is how Vulcan's
// evaluator and formatter take dates; a JS Date reads on the local clock.
function __vulcanDateMillis(value) {
  if (value instanceof VulcanDateTime) {
    return value.isValid ? value._date.getTime() : null;
  }
  if (value instanceof Date) {
    return VulcanDateTime.fromJSDate(value)._date.getTime();
  }
  if (typeof value === "number" && Number.isFinite(value)) {
    return value;
  }
  if (typeof value === "string") {
    const millis = __vulcan_date_millis(value);
    return millis == null ? null : millis;
  }
  return null;
}

// A date as an instant, for differences between dates.
function __vulcanInstantMillis(value) {
  if (value instanceof VulcanDateTime) {
    return value.toMillis();
  }
  if (value instanceof Date) {
    return value.getTime();
  }
  if (typeof value === "string") {
    const parsed = __vulcanParseDataviewDate(value.trim());
    if (parsed !== null) return parsed.toMillis();
  }
  const wall = __vulcanDateMillis(value);
  return wall == null ? null : new VulcanDateTime(new Date(wall)).toMillis();
}

const __vulcanLazyFileFields = ["etags", "inlinks", "lists", "outlinks", "properties", "tags", "tasks"];

// The pages a source selects, without their lazy file fields, and the page
// set those load from.
function __vulcanLazyPages(source) {
  return JSON.parse(__vulcan_lazy_pages_json(source));
}

function __vulcanRevivePage(page) {
  return __vulcanReviveSelectedPage(page, null);
}

// `lazy`, for a page from `dv.pages()`, names the page set its lazy file
// fields load from.
function __vulcanReviveSelectedPage(page, lazy) {
  if (!page || typeof page !== "object" || Array.isArray(page)) {
    return page;
  }
  if (lazy !== null) {
    return __vulcanReviveLazyPage(page, lazy);
  }
  const origin = page.file?.path ?? null;
  const revived = {};
  for (const key in page) {
    const value = page[key];
    revived[key] = key === "file" ? __vulcanReviveFileMetadata(value, lazy) : __vulcanReviveFieldValue(value, origin);
  }
  // Dataview's finalizeInlineFields: each field is also reachable by its
  // canonical name unless a field already has that name; fields sharing a
  // canonical name pool their values.
  let canonical = null;
  for (const key in revived) {
    if (key === "file") {
      continue;
    }
    const name = __vulcanCanonicalName(key);
    if (name === "" || name in revived) {
      continue;
    }
    canonical ??= new Map();
    const values = canonical.get(name);
    if (values === undefined) {
      canonical.set(name, [revived[key]]);
    } else {
      values.push(revived[key]);
    }
  }
  if (canonical !== null) {
    for (const [name, values] of canonical) {
      revived[name] = values.length === 1 ? values[0] : values;
    }
  }
  return revived;
}

// A lazy page's fields, like its lazy file fields, revive on first read:
// scripts often read one field of many pages. Each field and each canonical
// alias (see __vulcanReviveSelectedPage) is an enumerable accessor that
// settles into plain data. They revive through one memo, so an alias holds
// the very value of the field it names, as on an eager page.
const __vulcanLazyFieldState = Symbol("vulcan lazy fields");
const __vulcanLazyFieldDescriptors = new Map();

function __vulcanLazyFieldDescriptor(key) {
  let descriptor = __vulcanLazyFieldDescriptors.get(key);
  if (descriptor === undefined) {
    descriptor = {
      enumerable: true,
      configurable: true,
      get() {
        return __vulcanSettleFileField(this, key, __vulcanLazyFieldValue(this[__vulcanLazyFieldState], key));
      },
      set(value) {
        __vulcanSettleFileField(this, key, value);
      },
    };
    if (__vulcanLazyFieldDescriptors.size < 10000) __vulcanLazyFieldDescriptors.set(key, descriptor);
  }
  return descriptor;
}

function __vulcanLazyFieldValue(state, key) {
  const sources = state.aliases?.get(key);
  if (sources !== undefined) {
    const values = sources.map((source) => __vulcanLazyFieldValue(state, source));
    return values.length === 1 ? values[0] : values;
  }
  if (!state.revived.has(key)) {
    state.revived.set(key, __vulcanReviveFieldValue(state.raw[key], state.origin));
    // Revived once, so the raw value need not stay alive.
    state.raw[key] = undefined;
  }
  return state.revived.get(key);
}

// A lazy page's `file` object is built on first read: a filter on a page's
// own fields never reads it, and building its two dozen fields is most of
// what a page costs.
const __vulcanLazyPageFileDescriptor = {
  enumerable: true,
  configurable: true,
  get() {
    const state = this[__vulcanLazyFieldState];
    const file = __vulcanReviveFileMetadata(state.file, state.lazy);
    state.file = undefined;
    return __vulcanSettleFileField(this, "file", file);
  },
  set(value) {
    this[__vulcanLazyFieldState].file = undefined;
    __vulcanSettleFileField(this, "file", value);
  },
};

function __vulcanReviveLazyPage(page, lazy) {
  const revived = {};
  const state = {
    raw: page,
    origin: page.file?.path ?? null,
    revived: new Map(),
    aliases: null,
    file: undefined,
    lazy,
  };
  Object.defineProperty(revived, __vulcanLazyFieldState, { value: state });
  for (const key in page) {
    if (key === "file") {
      state.file = page.file;
      page.file = undefined;
      Object.defineProperty(revived, "file", __vulcanLazyPageFileDescriptor);
    } else {
      Object.defineProperty(revived, key, __vulcanLazyFieldDescriptor(key));
    }
  }
  // The canonical names, pooled as __vulcanReviveSelectedPage pools them.
  for (const key in page) {
    if (key === "file") {
      continue;
    }
    const name = __vulcanCanonicalName(key);
    if (name === "" || name in revived) {
      continue;
    }
    state.aliases ??= new Map();
    const sources = state.aliases.get(name);
    if (sources === undefined) {
      state.aliases.set(name, [key]);
    } else {
      sources.push(key);
    }
  }
  if (state.aliases !== null) {
    for (const name of state.aliases.keys()) {
      Object.defineProperty(revived, name, __vulcanLazyFieldDescriptor(name));
    }
  }
  return revived;
}

// Pages share their field names, so each is canonicalized once.
const __vulcanCanonicalNames = new Map();

function __vulcanCanonicalName(key) {
  let name = __vulcanCanonicalNames.get(key);
  if (name === undefined) {
    name = __vulcanCanonicalizeVarName(key);
    if (__vulcanCanonicalNames.size < 10000) __vulcanCanonicalNames.set(key, name);
  }
  return name;
}

// A page's `file` object as Dataview hands it out: links as Links, every
// array as a DataArray, and times as DateTimes; fields that are already
// getters stay lazy. With `lazy`, see __vulcanReviveLazyFileMetadata.
function __vulcanReviveFileMetadata(file, lazy = null) {
  if (!file || typeof file !== "object" || Array.isArray(file)) {
    return file;
  }
  if (lazy !== null) {
    return __vulcanReviveLazyFileMetadata(file, lazy);
  }
  const path = file.path;
  const revived = {};
  for (const key of Object.keys(file)) {
    const descriptor = Object.getOwnPropertyDescriptor(file, key);
    if (descriptor !== undefined && !("value" in descriptor)) {
      Object.defineProperty(revived, key, descriptor);
      continue;
    }
    // Dataview hands out every `file` array (tasks, lists, links, tags) as
    // a DataArray; lazy fields wrap theirs when they load.
    const value = __vulcanReviveFileField(key, file[key], path);
    revived[key] = Array.isArray(value) ? new DataArray(value) : value;
  }
  // A page's tasks are its task list items themselves, as in Dataview.
  const lists = Object.getOwnPropertyDescriptor(revived, "lists");
  const tasks = Object.getOwnPropertyDescriptor(revived, "tasks");
  if (lists?.value instanceof DataArray && tasks?.value instanceof DataArray) {
    const byLine = __vulcanListItemsByLine(lists.value.values);
    revived.tasks = new DataArray(tasks.value.values.map((task) => byLine.get(task?.line) ?? task));
  }
  // `mtime` and `ctime` are instants, read on the local clock as Dataview
  // does, and `mday`/`cday` their local days; `day` is a written date.
  for (const [key, day] of [["mtime", "mday"], ["ctime", "cday"]]) {
    if (typeof revived[key] === "number") {
      revived[key] = VulcanDateTime.fromMillis(revived[key]);
      if (day in revived) {
        revived[day] = revived[key].startOf("day");
      }
    }
  }
  for (const key of ["day", "mday", "cday", "mtime", "ctime"]) {
    if (typeof revived[key] === "string") {
      revived[key] = __vulcanFileDateFromString(revived[key]);
    }
  }
  return revived;
}

// A written `file` date as a DateTime, or the text when it is none.
function __vulcanFileDateFromString(text) {
  const parsed = __vulcanParseDataviewDate(text.trim());
  if (parsed !== null) {
    return parsed;
  }
  const millis = __vulcan_date_millis(text);
  return millis != null ? new VulcanDateTime(new Date(millis)) : text;
}

// The `file` dates of a lazy page, as __vulcanReviveFileMetadata turns them
// into DateTimes, from the raw `file` object.
const __vulcanLazyFileDates = new Set(["day", "mday", "cday", "mtime", "ctime"]);

function __vulcanReviveFileDate(raw, key) {
  const instant = key === "mday" ? "mtime" : key === "cday" ? "ctime" : key;
  const millis = raw[instant];
  if (typeof millis === "number") {
    const time = VulcanDateTime.fromMillis(millis);
    return instant === key ? time : time.startOf("day");
  }
  const value = raw[key];
  return typeof value === "string" ? __vulcanFileDateFromString(value) : value;
}

// A lazy page's `file` object. The page arrives with a null placeholder for
// each field in __vulcanLazyFileFields, in key order; those fields load from
// the page set on first read, and the dates revive on first read, each into
// plain enumerable, assignable data. Accessors are shared between pages, so
// a page costs one state object rather than closures per field.
function __vulcanReviveLazyFileMetadata(file, lazy) {
  const path = file.path;
  const revived = {};
  Object.defineProperty(revived, __vulcanLazyFileState, {
    value: { path, generation: lazy.generation, set: lazy.set, items: undefined, raw: file },
  });
  for (const key in file) {
    const descriptor = __vulcanLazyFileDescriptors[key];
    if (descriptor !== undefined) {
      Object.defineProperty(revived, key, descriptor);
    } else {
      const value = __vulcanReviveFileField(key, file[key], path);
      revived[key] = Array.isArray(value) ? new DataArray(value) : value;
    }
  }
  return revived;
}

// A lazy page's list items, read once for both `lists` and `tasks`: items
// arrive with children as indexes and are revived on first use, so reading
// only `tasks` revives only the tasks and what they contain, and both fields
// share the same objects, as Dataview's do.
function __vulcanPageListItems(lazy) {
  if (lazy.items !== undefined) {
    return lazy.items;
  }
  const { path, generation, set } = lazy;
  const loaded = JSON.parse(__vulcan_page_file_field_json(generation, set, path, "lists")) ?? {};
  const raw = __vulcanAsArray(loaded.items);
  const fields = __vulcanAsArray(loaded.keys).filter((key) => !__vulcanListItemStructuralKeys.has(key));
  const revived = new Uint8Array(raw.length);
  const memo = new Map();
  const at = (index) => {
    const item = raw[index];
    if (revived[index] === 1) {
      return item;
    }
    revived[index] = 1;
    if (item && typeof item === "object") {
      __vulcanReviveIndexedListItem(item, path, fields);
    }
    const children = item?.children;
    if (Array.isArray(children)) {
      for (let i = 0; i < children.length; i++) {
        if (typeof children[i] === "number") {
          children[i] = at(children[i]);
        }
      }
    }
    return item;
  };
  const reviving = (pick) => {
    const previous = __vulcanLinkMemo;
    __vulcanLinkMemo = memo;
    try {
      return pick();
    } finally {
      __vulcanLinkMemo = previous;
    }
  };
  lazy.items = {
    all: () => reviving(() => raw.map((_, index) => at(index))),
    tasks: () =>
      reviving(() => raw.flatMap((item, index) => (item?.task === true ? [at(index)] : []))),
  };
  return lazy.items;
}

// A lazy `file` object's page and page set, under a symbol its lazy fields'
// shared accessors read, so a page costs no closures per field.
const __vulcanLazyFileState = Symbol("vulcan lazy file");

function __vulcanSettleFileField(object, key, value) {
  Object.defineProperty(object, key, {
    value,
    writable: true,
    enumerable: true,
    configurable: true,
  });
  return value;
}

function __vulcanLoadLazyFileField(object, key) {
  const lazy = object[__vulcanLazyFileState];
  if (__vulcanLazyFileDates.has(key)) {
    return __vulcanSettleFileField(object, key, __vulcanReviveFileDate(lazy.raw, key));
  }
  if (key === "lists" || key === "tasks") {
    const items = __vulcanPageListItems(lazy);
    return __vulcanSettleFileField(object, key, new DataArray(key === "lists" ? items.all() : items.tasks()));
  }
  const value = __vulcanReviveFileField(
    key,
    JSON.parse(__vulcan_page_file_field_json(lazy.generation, lazy.set, lazy.path, key)),
    lazy.path
  );
  return __vulcanSettleFileField(object, key, Array.isArray(value) ? new DataArray(value) : value);
}

// Without a prototype, so a key such as `constructor` finds nothing.
const __vulcanLazyFileDescriptors = Object.assign(Object.create(null), Object.fromEntries(
  [...__vulcanLazyFileFields, ...__vulcanLazyFileDates].map((key) => [
    key,
    {
      enumerable: true,
      configurable: true,
      get() {
        return __vulcanLoadLazyFileField(this, key);
      },
      set(value) {
        __vulcanSettleFileField(this, key, value);
      },
    },
  ])
));

const __vulcanVarNamePart =
  /(\p{Extended_Pictographic}(?:\uFE0F|\p{Emoji_Modifier})?(?:\u200D\p{Extended_Pictographic}(?:\uFE0F|\p{Emoji_Modifier})?)*)|([0-9\p{L}_-]+)|(\s+)|[\s\S]/gu;

// Dataview's canonicalizeVarName: words lowercased, emoji kept, whitespace
// runs as `-`, and everything else dropped.
function __vulcanCanonicalizeVarName(name) {
  return String(name).replace(__vulcanVarNamePart, (_, emoji, word, space) => {
    if (emoji !== undefined) {
      return emoji;
    }
    if (word !== undefined) {
      return word.toLocaleLowerCase();
    }
    return space !== undefined ? "-" : "";
  });
}

function __vulcanDurationMillis(value) {
  if (value instanceof VulcanDuration) {
    return value.toMillis();
  }
  if (value && typeof value === "object" && value.__vulcanDuration === true) {
    return typeof value.millis === "number" ? value.millis : null;
  }
  if (value && typeof value === "object" && typeof value.millis === "number") {
    return value.millis;
  }
  if (typeof value === "number" && Number.isFinite(value)) {
    return value;
  }
  if (typeof value === "string") {
    const millis = __vulcan_duration_millis(value);
    return millis == null ? null : millis;
  }
  return null;
}

function __vulcanVectorizeUnary(value, mapper) {
  if (value instanceof DataArray) {
    return new DataArray(value.values.map((item) => __vulcanVectorizeUnary(item, mapper)));
  }
  if (Array.isArray(value)) {
    return value.map((item) => __vulcanVectorizeUnary(item, mapper));
  }
  return mapper(value);
}

function __vulcanVectorizeBinary(left, right, mapper, options = {}) {
  const { leftVector = true, rightVector = true } = options;
  if (leftVector && left instanceof DataArray) {
    return new DataArray(
      left.values.map((item) =>
        __vulcanVectorizeBinary(item, right, mapper, options)
      )
    );
  }
  if (leftVector && Array.isArray(left)) {
    return left.map((item) => __vulcanVectorizeBinary(item, right, mapper, options));
  }
  if (rightVector && right instanceof DataArray) {
    return new DataArray(
      right.values.map((item) =>
        __vulcanVectorizeBinary(left, item, mapper, options)
      )
    );
  }
  if (rightVector && Array.isArray(right)) {
    return right.map((item) => __vulcanVectorizeBinary(left, item, mapper, options));
  }
  return mapper(left, right);
}

function __vulcanVectorizeTernary(first, second, third, mapper, options = {}) {
  const {
    firstVector = true,
    secondVector = true,
    thirdVector = true,
  } = options;
  if (firstVector && first instanceof DataArray) {
    return new DataArray(
      first.values.map((item) =>
        __vulcanVectorizeTernary(item, second, third, mapper, options)
      )
    );
  }
  if (firstVector && Array.isArray(first)) {
    return first.map((item) =>
      __vulcanVectorizeTernary(item, second, third, mapper, options)
    );
  }
  if (secondVector && second instanceof DataArray) {
    return new DataArray(
      second.values.map((item) =>
        __vulcanVectorizeTernary(first, item, third, mapper, options)
      )
    );
  }
  if (secondVector && Array.isArray(second)) {
    return second.map((item) =>
      __vulcanVectorizeTernary(first, item, third, mapper, options)
    );
  }
  if (thirdVector && third instanceof DataArray) {
    return new DataArray(
      third.values.map((item) =>
        __vulcanVectorizeTernary(first, second, item, mapper, options)
      )
    );
  }
  if (thirdVector && Array.isArray(third)) {
    return third.map((item) =>
      __vulcanVectorizeTernary(first, second, item, mapper, options)
    );
  }
  return mapper(first, second, third);
}

function __vulcanEscapeRegExp(value) {
  return String(value).replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

function __vulcanRegex(value) {
  if (value instanceof RegExp) {
    return value;
  }
  if (typeof value !== "string") {
    return null;
  }
  const literal = value.match(/^\/(.*)\/([a-z]*)$/i);
  if (literal) {
    try {
      return new RegExp(literal[1], literal[2]);
    } catch {
      return null;
    }
  }
  try {
    return new RegExp(value);
  } catch {
    return null;
  }
}

function __vulcanTypeName(value) {
  if (value instanceof DataArray) {
    return "array";
  }
  if (value instanceof VulcanDuration) {
    return "duration";
  }
  if (value instanceof VulcanDateTime || value instanceof Date) {
    return "date";
  }
  if (value instanceof Link) {
    return "link";
  }
  if (typeof value === "string" && /^!?\[\[[^\]]+\]\]$/.test(value.trim())) {
    return "link";
  }
  if (value === null || value === undefined) {
    return "null";
  }
  if (Array.isArray(value)) {
    return "array";
  }
  if (typeof value === "boolean") {
    return "boolean";
  }
  if (typeof value === "number") {
    return "number";
  }
  if (typeof value === "string") {
    return "string";
  }
  if (typeof value === "object") {
    return "object";
  }
  return typeof value;
}

function __vulcanMeta(value) {
  if (value instanceof Link) {
    return {
      display: value.display ?? null,
      embed: value.embed,
      path: value.path,
      subpath: value.subpath ?? null,
      type: value.type,
    };
  }
  return JSON.parse(__vulcan_link_meta_json(__vulcanSerialize(value)));
}

function __vulcanContains(haystack, needle, { insensitive = false, exact = false } = {}) {
  if (haystack instanceof DataArray) {
    return haystack.values.some((item) =>
      __vulcanContains(item, needle, { insensitive, exact })
    );
  }
  if (Array.isArray(haystack)) {
    return haystack.some((item) =>
      exact
        ? dv.equal(item, needle)
        : __vulcanContains(item, needle, { insensitive, exact })
    );
  }
  // As Dataview: a plain object contains its keys; other objects (links,
  // dates) compare for equality.
  if (haystack && typeof haystack === "object" && Object.getPrototypeOf(haystack) === Object.prototype) {
    return typeof needle === "string" ? needle in haystack : dv.equal(haystack, needle);
  }
  if (typeof haystack === "string") {
    const left = insensitive ? haystack.toLowerCase() : haystack;
    const rightText = __vulcanRenderScalar(needle);
    const right = insensitive ? rightText.toLowerCase() : rightText;
    return left.includes(right);
  }
  return dv.equal(haystack, needle);
}

function __vulcanExtreme(values, pickMax) {
  const items = values.flatMap(__vulcanAsArray);
  if (items.length === 0) {
    return null;
  }
  return items.reduce((best, item) => {
    if (best === null) {
      return item;
    }
    return (pickMax ? dv.compare(item, best) > 0 : dv.compare(item, best) < 0)
      ? item
      : best;
  }, null);
}

// Dataview's binary arithmetic (binaryop.ts): numbers, string joining,
// dates and durations, list and object merging. A pairing Dataview has no
// rule for gives null rather than an error.
function __vulcanReduceOperator(left, right, operand) {
  const isDate = (value) => value instanceof VulcanDateTime;
  const isDuration = (value) => value instanceof VulcanDuration;
  const isNumber = (value) => typeof value === "number";
  if (operand === "&") return __vulcanTruthy(left) && __vulcanTruthy(right);
  if (operand === "|") return __vulcanTruthy(left) || __vulcanTruthy(right);
  if (isNumber(left) && isNumber(right)) {
    switch (operand) {
      case "+": return left + right;
      case "-": return left - right;
      case "*": return left * right;
      case "/": return left / right;
      case "%": return left % right;
    }
  }
  if (operand === "+" && (typeof left === "string" || typeof right === "string")) {
    return __vulcanValueToString(left) + __vulcanValueToString(right);
  }
  if (operand === "*" && typeof left === "string" && isNumber(right)) return right < 0 ? "" : left.repeat(right);
  if (operand === "*" && isNumber(left) && typeof right === "string") return left < 0 ? "" : right.repeat(left);
  if (isDate(left) && isDate(right) && operand === "-") {
    return left.diff(right, ["years", "months", "days", "hours", "minutes", "seconds", "milliseconds"]).normalize();
  }
  if (isDate(left) && isDuration(right) && (operand === "+" || operand === "-")) {
    return operand === "+" ? left.plus(right) : left.minus(right);
  }
  if (isDuration(left) && isDate(right) && operand === "+") return right.plus(left);
  if (isDuration(left) && isDuration(right) && (operand === "+" || operand === "-")) {
    return (operand === "+" ? left.plus(right) : left.minus(right)).normalize();
  }
  if (isDuration(left) && isNumber(right) && (operand === "*" || operand === "/")) {
    return left.mapUnits((amount) => (operand === "*" ? amount * right : amount / right)).normalize();
  }
  if (isNumber(left) && isDuration(right) && operand === "*") {
    return right.mapUnits((amount) => amount * left).normalize();
  }
  if (operand === "+" && __vulcanIsListLike(left) && __vulcanIsListLike(right)) {
    return [...__vulcanAsArray(left), ...__vulcanAsArray(right)];
  }
  if (operand === "+" && __vulcanIsPlainObject(left) && __vulcanIsPlainObject(right)) {
    return Object.assign({}, left, right);
  }
  return null;
}

// Dataview's normalizeMarkdown: wikilinks as their text, then Markdown
// removed as the remove-markdown package does with its defaults.
function __vulcanNormalizeMarkdown(text) {
  return String(text)
    .replace(/\[\[([^\|]*?)\]\]/g, "$1")
    .replace(/\[\[.*?\|(.*?)\]\]/, "$1")
    .replace(/^(-\s*?|\*\s*?|_\s*?){3,}\s*/gm, "")
    .replace(/^([\s\t]*)([\*\-\+]|\d+\.)\s+/gm, "$1")
    .replace(/\n={2,}/g, "\n")
    .replace(/~{3}.*\n/g, "")
    .replace(/~~/g, "")
    .replace(/`{3}.*\n/g, "")
    .replace(/<[^>]*>/g, "")
    .replace(/^[=\-]{2,}\s*$/g, "")
    .replace(/\[\^.+?\](\: .*?$)?/g, "")
    .replace(/\s{0,2}\[.*?\]: .*?$/g, "")
    .replace(/\!\[(.*?)\][\[\(].*?[\]\)]/g, "$1")
    .replace(/\[([^\]]*?)\][\[\(].*?[\]\)]/g, "$1")
    .replace(/^\s{0,3}>\s?/gm, "")
    .replace(/^\s{1,2}\[(.*?)\]: (\S+)( ".*?")?\s*$/g, "")
    .replace(/^(\n)?\s{0,}#{1,6}\s+| {0,}(\n)?\s{0,}#{0,} #{0,}(\n)?\s{0,}$/gm, "$1$2$3")
    .replace(/([\*]+)(\S)(.*?\S)??\1/g, "$2$3")
    .replace(/(^|\W)([_]+)(\S)(.*?\S)??\2($|\W)/g, "$1$3$4$5")
    .replace(/(`{3,})(.*?)\1/gm, "$2")
    .replace(/`(.+?)`/g, "$1")
    .replace(/~(.*?)~/g, "$1");
}

function __vulcanIsListLike(value) {
  return value instanceof DataArray || Array.isArray(value);
}

function __vulcanIsPlainObject(value) {
  return value != null && typeof value === "object" && Object.getPrototypeOf(value) === Object.prototype;
}

// Luxon's DateTime over a wall-clock time kept in UTC.
// Luxon's DateTime over a wall-clock time and a zone, as Dataview keeps
// dates: `_date` holds the wall clock in its UTC fields, and `_zone` names
// the zone (`Europe/Berlin`, `UTC`, `UTC+5`), local unless the text gave
// one. Calendar fields read the wall clock; millis, comparisons, and
// `toISO()` account for the zone's offset.
const __vulcanLocalZone = __vulcanDataviewSettingsLocalZone();

function __vulcanDataviewSettingsLocalZone() {
  try {
    const zone = JSON.parse(globalThis.__vulcan_dataview_settings_json ?? "{}").localZone;
    return typeof zone === "string" && zone ? zone : "UTC";
  } catch (_) {
    return "UTC";
  }
}

// Zone offsets in minutes, by zone, clock (instant or wall), and day:
// fixed-offset zones are worked out here, and a named zone asks the zone
// database for each day it sees. A day whose start, middle, and end agree
// keeps one offset; a day with a transition asks again for every time.
const __vulcanZoneNames = new Map();
const __vulcanFixedOffsets = new Map();
const __vulcanOffsetCache = new Map();
const __vulcanTransitionDay = Symbol("transition day");

function __vulcanFixedOffset(name) {
  let offset = __vulcanFixedOffsets.get(name);
  if (offset === undefined) {
    const fixed = name === "UTC" ? null : /^UTC([+-])(\d{1,2})(?::(\d{2}))?$/.exec(name);
    offset =
      name === "UTC"
        ? 0
        : fixed
          ? (fixed[1] === "-" ? -1 : 1) * (Number(fixed[2]) * 60 + Number(fixed[3] ?? 0))
          : null;
    __vulcanFixedOffsets.set(name, offset);
  }
  return offset;
}

function __vulcanZoneOffset(zone, millis, wall) {
  const fixed = __vulcanFixedOffset(zone);
  if (fixed !== null) return fixed;
  const day = Math.floor(millis / 86400000);
  const key = `${zone}|${wall ? "w" : "i"}|${day}`;
  let offset = __vulcanOffsetCache.get(key);
  if (offset === undefined) {
    if (__vulcanOffsetCache.size >= 10000) __vulcanOffsetCache.clear();
    const start = day * 86400000;
    const first = __vulcan_zone_offset(zone, start, wall);
    offset =
      first === __vulcan_zone_offset(zone, start + 43200000, wall) &&
      first === __vulcan_zone_offset(zone, start + 86399999, wall)
        ? first
        : __vulcanTransitionDay;
    __vulcanOffsetCache.set(key, offset);
  }
  return offset === __vulcanTransitionDay ? __vulcan_zone_offset(zone, millis, wall) : offset;
}

// A zone as Luxon names it, or null when Luxon would not know it.
function __vulcanZoneName(zone) {
  if (zone == null || zone === "local" || zone === "system" || zone === "default") {
    return __vulcanLocalZone;
  }
  const text = typeof zone === "string" ? zone : zone?.name;
  if (typeof text !== "string") {
    return null;
  }
  let name = __vulcanZoneNames.get(text);
  if (name === undefined) {
    name = __vulcanUncachedZoneName(text);
    __vulcanZoneNames.set(text, name);
  }
  return name;
}

function __vulcanUncachedZoneName(text) {
  if (__vulcan_zone_offset(text, 0, false) == null) {
    return null;
  }
  if (/^(utc|z|gmt)$/i.test(text.trim())) {
    return "UTC";
  }
  const fixed = /^(?:utc|gmt)?([+-])(\d{1,2})(?::?(\d{2}))?$/i.exec(text.trim());
  if (fixed) {
    const minutes = Number(fixed[3] ?? 0);
    const hours = Number(fixed[2]);
    if (hours === 0 && minutes === 0) return "UTC";
    return `UTC${fixed[1]}${hours}${minutes ? `:${String(minutes).padStart(2, "0")}` : ""}`;
  }
  return text.trim();
}

const __vulcanCalendarUnits = ["years", "quarters", "months", "weeks", "days"];
const __vulcanMonthNames = ["January", "February", "March", "April", "May", "June", "July",
  "August", "September", "October", "November", "December"];
const __vulcanWeekdayNames = ["Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday", "Sunday"];

// Luxon's diff() for calendar units (highOrderDiffs), `earlier` <= `later`.
function __vulcanLuxonDiff(earlier, later, units) {
  const dayStart = (date) => Date.UTC(date.year, date.month - 1, date.day);
  const dayDiff = (a, b) => Math.floor((dayStart(b) - dayStart(a)) / 86400000);
  const differs = [
    ["years", (a, b) => b.year - a.year],
    ["quarters", (a, b) => b.quarter - a.quarter + (b.year - a.year) * 4],
    ["months", (a, b) => b.month - a.month + (b.year - a.year) * 12],
    ["weeks", (a, b) => { const days = dayDiff(a, b); return (days - (days % 7)) / 7; }],
    ["days", dayDiff],
  ];
  const results = {};
  let cursor = earlier;
  let lowestOrder;
  let highWater;
  for (const [unit, differ] of differs) {
    if (!units.includes(unit)) continue;
    lowestOrder = unit;
    results[unit] = differ(cursor, later);
    highWater = earlier.plus(results);
    if (highWater > later) {
      results[unit]--;
      cursor = earlier.plus(results);
      if (cursor > later) {
        highWater = cursor;
        results[unit]--;
        cursor = earlier.plus(results);
      }
    } else {
      cursor = highWater;
    }
  }
  const remaining = later.toMillis() - cursor.toMillis();
  const lowerUnits = units.filter((unit) => ["hours", "minutes", "seconds", "milliseconds"].includes(unit));
  if (lowerUnits.length === 0) {
    if (highWater < later) highWater = cursor.plus({ [lowestOrder]: 1 });
    if (highWater.toMillis() !== cursor.toMillis()) {
      results[lowestOrder] = (results[lowestOrder] || 0) + remaining / (highWater.toMillis() - cursor.toMillis());
    }
  }
  const duration = VulcanDuration.fromObject(results);
  return lowerUnits.length > 0
    ? VulcanDuration.fromMillis(remaining).shiftTo(...lowerUnits).plus(duration)
    : duration;
}

// Luxon's diffRelative with its English wording (as Intl.RelativeTimeFormat
// writes en): "in 3 days", "3 days ago", and with `numeric: "auto"`
// "today", "tomorrow", "last month".
function __vulcanDiffRelative(start, end, options) {
  const round = options.round === undefined ? true : options.round;
  const short = options.style === "short" || options.style === "narrow";
  const format = (count, unit) => {
    const digits = round || options.calendary ? 0 : 2;
    const factor = 10 ** digits;
    count = Math.trunc(count * factor) / factor;
    const singular = unit.replace(/s$/, "");
    if (options.numeric === "auto" && ["year", "quarter", "month", "week", "day"].includes(singular)) {
      const isDay = singular === "day";
      if (count === 1) return isDay ? "tomorrow" : `next ${singular}`;
      if (count === -1) return isDay ? "yesterday" : `last ${singular}`;
      if (count === 0) return isDay ? "today" : `this ${singular}`;
    }
    const past = Object.is(count, -0) || count < 0;
    const amount = Math.abs(count);
    const shortNames = { year: "yr.", quarter: "qtr.", month: "mo.", week: "wk.", hour: "hr.",
      minute: "min.", second: "sec." };
    const name =
      short && singular !== "day" ? shortNames[singular] : amount === 1 ? singular : `${singular}s`;
    return past ? `${amount} ${name} ago` : `in ${amount} ${name}`;
  };
  const differ = (unit) => {
    if (options.calendary) {
      return end.hasSame(start, unit) ? 0 : end.startOf(unit).diff(start.startOf(unit), unit).get(unit);
    }
    return end.diff(start, unit).get(unit);
  };
  if (options.unit) return format(differ(options.unit), options.unit);
  for (const unit of options.units) {
    const count = differ(unit);
    if (Math.abs(count) >= 1) return format(count, unit);
  }
  return format(start > end ? -0 : 0, options.units[options.units.length - 1]);
}

// A DateTime written with Intl.DateTimeFormat options, as en-US writes
// them: "1/5/2026", "Jan 5, 2026", "Monday, January 5, 2026 at 2:30 PM".
function __vulcanIntlFormat(date, options) {
  const o = options ?? {};
  const hasDate = o.year || o.month || o.day || o.weekday || o.era;
  const hasTime = o.hour || o.minute || o.second;
  if (!hasDate && !hasTime) return __vulcanIntlFormat(date, VulcanDateTime.DATE_SHORT);
  const pad = (value) => String(value).padStart(2, "0");
  const weekday = __vulcanWeekdayNames[date.weekday - 1];
  const weekdayText = o.weekday === "long" ? weekday : o.weekday === "narrow" ? weekday[0] : weekday.slice(0, 3);
  const year = o.year === "2-digit" ? pad(date.year % 100) : String(date.year);
  const day = o.day === "2-digit" ? pad(date.day) : String(date.day);
  let dateText = "";
  if (hasDate) {
    if (["long", "short", "narrow"].includes(o.month)) {
      const month = __vulcanMonthNames[date.month - 1];
      dateText = o.month === "long" ? month : o.month === "short" ? month.slice(0, 3) : month[0];
      if (o.day) dateText += ` ${day}`;
      if (o.year) dateText += o.day ? `, ${year}` : ` ${year}`;
    } else {
      const pieces = [];
      if (o.month) pieces.push(o.month === "2-digit" ? pad(date.month) : String(date.month));
      if (o.day) pieces.push(day);
      if (o.year) pieces.push(year);
      dateText = pieces.join("/");
    }
    if (o.weekday) dateText = dateText ? `${weekdayText}, ${dateText}` : weekdayText;
  }
  let timeText = "";
  if (hasTime) {
    const twelve = !(o.hour12 === false || o.hourCycle === "h23" || o.hourCycle === "h24");
    const pieces = [];
    if (o.hour) {
      const hour = twelve ? date.hour % 12 || 12 : date.hour;
      pieces.push(o.hour === "2-digit" || !twelve ? pad(hour) : String(hour));
    }
    if (o.minute) pieces.push(o.hour ? pad(date.minute) : String(date.minute));
    if (o.second) pieces.push(o.hour || o.minute ? pad(date.second) : String(date.second));
    timeText = pieces.join(":");
    if (twelve && o.hour) timeText += date.hour < 12 ? " AM" : " PM";
    if (o.timeZoneName) {
      const offset = date.offset;
      const gmt = offset === 0 ? "" : `${offset < 0 ? "-" : "+"}${Math.floor(Math.abs(offset) / 60)}${Math.abs(offset) % 60 ? `:${pad(Math.abs(offset) % 60)}` : ""}`;
      timeText += date._zone === "UTC"
        ? o.timeZoneName === "long" ? " Coordinated Universal Time" : " UTC"
        : ` GMT${gmt}`;
    }
  }
  if (dateText && timeText) return o.month === "long" ? `${dateText} at ${timeText}` : `${dateText}, ${timeText}`;
  return dateText || timeText;
}

// Luxon's fromFormat tokens, as regular expression pieces and setters.
function __vulcanFormatTokens(format) {
  const tokens = [];
  for (let index = 0; index < format.length; ) {
    const ch = format[index];
    if (ch === "'") {
      const end = format.indexOf("'", index + 1);
      const literal = end === -1 ? format.slice(index + 1) : format.slice(index + 1, end);
      tokens.push({ literal: literal === "" && end === index + 1 ? "'" : literal });
      index = end === -1 ? format.length : end + 1;
      continue;
    }
    let count = 1;
    while (format[index + count] === ch) count++;
    tokens.push(/[a-zA-Z]/.test(ch) ? { ch, count } : { literal: ch.repeat(count) });
    index += count;
  }
  return tokens;
}

function __vulcanFromFormat(text, format, options) {
  const names = (list, length) => list.map((name) => (length ? name.slice(0, length) : name)).join("|");
  const number = (width) => (width === 1 ? "\\d{1,2}" : `\\d{${width}}`);
  const pieces = [];
  const setters = [];
  const field = (regex, set) => {
    pieces.push(`(${regex})`);
    setters.push(set);
  };
  for (const token of __vulcanFormatTokens(format)) {
    if (token.literal !== undefined) {
      pieces.push(__vulcanEscapeRegExp(token.literal));
      continue;
    }
    const { ch, count } = token;
    const twoDigitYear = (value) => {
      const year = Number(value);
      return year > 60 ? 1900 + year : 2000 + year;
    };
    if (ch === "y") {
      if (count === 2) field("\\d{2}", (f, v) => (f.year = twoDigitYear(v)));
      else field(count === 1 ? "\\d{1,6}" : `\\d{${count}}`, (f, v) => (f.year = Number(v)));
    } else if (ch === "M" || ch === "L") {
      if (count <= 2) field(number(count), (f, v) => (f.month = Number(v)));
      else {
        const length = count === 3 ? 3 : 0;
        field(names(__vulcanMonthNames, length), (f, v) => {
          f.month = __vulcanMonthNames.findIndex((name) => (length ? name.slice(0, 3) : name).toLowerCase() === v.toLowerCase()) + 1;
        });
      }
    } else if (ch === "d" && count <= 2) field(number(count), (f, v) => (f.day = Number(v)));
    else if (ch === "o") field(count === 1 ? "\\d{1,3}" : "\\d{3}", (f, v) => (f.ordinal = Number(v)));
    else if ((ch === "E" || ch === "c") && count >= 3) {
      field(names(__vulcanWeekdayNames, count === 3 ? 3 : 0), () => {});
    } else if ((ch === "E" || ch === "c") && count === 1) field("\\d", () => {});
    else if (ch === "H" && count <= 2) field(number(count), (f, v) => (f.hour = Number(v)));
    else if (ch === "h" && count <= 2) field(number(count), (f, v) => (f.hour12 = Number(v)));
    else if (ch === "m" && count <= 2) field(number(count), (f, v) => (f.minute = Number(v)));
    else if (ch === "s" && count <= 2) field(number(count), (f, v) => (f.second = Number(v)));
    else if (ch === "S" && (count === 1 || count === 3)) {
      field(count === 1 ? "\\d{1,3}" : "\\d{3}", (f, v) => (f.millisecond = Number(v.padEnd(3, "0").slice(0, 3))));
    } else if (ch === "a" && count === 1) field("AM|PM", (f, v) => (f.meridiem = v.toUpperCase()));
    else if (ch === "q" && count <= 2) field(number(count), (f, v) => (f.quarter = Number(v)));
    else if (ch === "Z" && count <= 3) {
      const regex = count === 1 ? "[+-]\\d{1,2}(?::\\d{2})?" : count === 2 ? "[+-]\\d{2}:\\d{2}" : "[+-]\\d{4}";
      field(regex, (f, v) => {
        const match = /^([+-])(\d{1,2}):?(\d{2})?$/.exec(v);
        f.offset = (match[1] === "-" ? -1 : 1) * (Number(match[2]) * 60 + Number(match[3] ?? 0));
      });
    } else if (ch === "z") field("[A-Za-z_]+(?:\\/[A-Za-z_+-]+)*", (f, v) => (f.zone = v));
    else if (ch === "x" && count === 1) field("-?\\d+", (f, v) => (f.epoch = Number(v)));
    else if (ch === "X" && count === 1) field("-?\\d+", (f, v) => (f.epoch = Number(v) * 1000));
    else pieces.push(__vulcanEscapeRegExp(ch.repeat(count)));
  }
  const match = new RegExp(`^${pieces.join("")}$`, "i").exec(text);
  if (!match) {
    return VulcanDateTime.invalid("unparsable", `the input "${text}" can't be parsed as format ${format}`);
  }
  const f = {};
  setters.forEach((set, index) => set(f, match[index + 1]));
  if (f.epoch !== undefined) return VulcanDateTime.fromMillis(f.epoch, options);
  if (f.hour12 !== undefined) f.hour = (f.hour12 % 12) + (f.meridiem === "PM" ? 12 : 0);
  else if (f.meridiem !== undefined && f.hour !== undefined && f.hour < 12 && f.meridiem === "PM") f.hour += 12;
  const year = f.year ?? VulcanDateTime.now().year;
  let month = f.month ?? (f.quarter !== undefined ? (f.quarter - 1) * 3 + 1 : 1);
  let day = f.day ?? 1;
  if (f.ordinal !== undefined) {
    const fromOrdinal = new Date(Date.UTC(year, 0, f.ordinal));
    month = fromOrdinal.getUTCMonth() + 1;
    day = fromOrdinal.getUTCDate();
  }
  const values = { year, month, day, hour: f.hour ?? 0, minute: f.minute ?? 0, second: f.second ?? 0,
    millisecond: f.millisecond ?? 0 };
  const check = new Date(Date.UTC(values.year, values.month - 1, values.day, values.hour, values.minute, values.second));
  if (values.month < 1 || values.month > 12 || values.hour > 23 || values.minute > 59 || values.second > 59 ||
      check.getUTCDate() !== values.day || check.getUTCMonth() !== values.month - 1) {
    return VulcanDateTime.invalid("unit out of range", `the input "${text}" has a value out of range`);
  }
  if (f.offset !== undefined || f.zone !== undefined) {
    const zone = f.zone ?? (f.offset === 0 ? "UTC" : `UTC${f.offset < 0 ? "-" : "+"}${Math.floor(Math.abs(f.offset) / 60)}${Math.abs(f.offset) % 60 ? `:${String(Math.abs(f.offset) % 60).padStart(2, "0")}` : ""}`);
    const parsed = VulcanDateTime.fromObject(values, { zone });
    return options.setZone ? parsed : parsed.setZone(options.zone ?? __vulcanLocalZone);
  }
  return VulcanDateTime.fromObject(values, { zone: options.zone });
}

// Luxon's Interval: the time from `start` up to (not including) `end`.
class VulcanInterval {
  constructor(start, end, invalidReason = null) {
    this.s = start;
    this.e = end;
    this.invalidReason = invalidReason;
    this.isLuxonInterval = true;
  }

  static fromDateTimes(start, end) {
    const from = __vulcanAsDateTime(start);
    const to = __vulcanAsDateTime(end);
    if (!from?.isValid || !to?.isValid) return VulcanInterval.invalid("missing or invalid start or end");
    if (to < from) return VulcanInterval.invalid("end before start");
    return new VulcanInterval(from, to);
  }

  static after(start, duration) {
    const from = __vulcanAsDateTime(start);
    return VulcanInterval.fromDateTimes(from, from.plus(duration));
  }

  static before(end, duration) {
    const to = __vulcanAsDateTime(end);
    return VulcanInterval.fromDateTimes(to.minus(duration), to);
  }

  static fromISO(text, options = {}) {
    const [start, end] = String(text).split("/", 2);
    return VulcanInterval.fromDateTimes(VulcanDateTime.fromISO(start, options), VulcanDateTime.fromISO(end, options));
  }

  static invalid(reason) {
    return new VulcanInterval(null, null, String(reason));
  }

  static isInterval(value) {
    return value instanceof VulcanInterval;
  }

  get start() { return this.isValid ? this.s : null; }
  get end() { return this.isValid ? this.e : null; }
  get isValid() { return this.invalidReason === null; }

  length(unit = "milliseconds") {
    return this.isValid ? this.toDuration(unit).get(unit) : NaN;
  }

  count(unit = "milliseconds") {
    if (!this.isValid) return NaN;
    const start = this.s.startOf(unit);
    const end = this.e.startOf(unit);
    return Math.floor(end.diff(start, unit).get(unit)) + (end.toMillis() !== this.e.toMillis() ? 1 : 0);
  }

  toDuration(unit = "milliseconds") {
    return this.isValid ? this.e.diff(this.s, unit) : VulcanDuration.fromMillis(NaN);
  }

  isEmpty() { return this.s.toMillis() === this.e.toMillis(); }
  isAfter(date) { return this.isValid && this.s > __vulcanAsDateTime(date); }
  isBefore(date) { return this.isValid && this.e <= __vulcanAsDateTime(date); }
  contains(date) {
    const at = __vulcanAsDateTime(date);
    return this.isValid && this.s <= at && this.e > at;
  }
  hasSame(unit) { return this.isValid && (this.isEmpty() || this.e.minus(1).hasSame(this.s, unit)); }
  overlaps(other) { return this.e > other.s && this.s < other.e; }
  engulfs(other) { return this.s <= other.s && this.e >= other.e; }
  abutsStart(other) { return this.e.toMillis() === other.s.toMillis(); }
  abutsEnd(other) { return other.e.toMillis() === this.s.toMillis(); }
  equals(other) { return other instanceof VulcanInterval && this.s.equals(other.s) && this.e.equals(other.e); }
  set({ start, end } = {}) { return VulcanInterval.fromDateTimes(start ?? this.s, end ?? this.e); }
  mapEndpoints(map) { return VulcanInterval.fromDateTimes(map(this.s), map(this.e)); }

  intersection(other) {
    const start = this.s > other.s ? this.s : other.s;
    const end = this.e < other.e ? this.e : other.e;
    return start >= end ? null : VulcanInterval.fromDateTimes(start, end);
  }

  union(other) {
    return VulcanInterval.fromDateTimes(this.s < other.s ? this.s : other.s, this.e > other.e ? this.e : other.e);
  }

  splitBy(duration) {
    const step = __vulcanToDuration(duration);
    if (!this.isValid || step.toMillis() === 0) return [];
    const parts = [];
    let start = this.s;
    for (let index = 1; start < this.e; index++) {
      const next = this.s.plus(step.mapUnits((amount) => amount * index));
      const end = next < this.e ? next : this.e;
      parts.push(VulcanInterval.fromDateTimes(start, end));
      start = end;
    }
    return parts;
  }

  divideEqually(count) {
    if (!this.isValid) return [];
    return this.splitBy(VulcanDuration.fromMillis(this.toDuration().toMillis() / count)).slice(0, count);
  }

  toISO() { return this.isValid ? `${this.s.toISO()}/${this.e.toISO()}` : "Invalid Interval"; }
  toISODate() { return this.isValid ? `${this.s.toISODate()}/${this.e.toISODate()}` : "Invalid Interval"; }
  toString() { return this.isValid ? `[${this.s.toISO()} – ${this.e.toISO()})` : "Invalid Interval"; }
  toFormat(format, { separator = " – " } = {}) {
    return this.isValid ? `${this.s.toFormat(format)}${separator}${this.e.toFormat(format)}` : "Invalid Interval";
  }
}

function __vulcanAsDateTime(value) {
  if (value instanceof VulcanDateTime) return value;
  if (value instanceof Date) return VulcanDateTime.fromJSDate(value);
  if (typeof value === "number") return VulcanDateTime.fromMillis(value);
  if (value && typeof value === "object") return VulcanDateTime.fromObject(value);
  return null;
}

class VulcanDateTime {
  // `offset`, when given, is the zone's offset at this instant, which an
  // instant knows even where the clock is set back and its wall-clock time
  // comes twice.
  constructor(date, zone = __vulcanLocalZone, offset = undefined) {
    this._date = new Date(date.getTime());
    this._zone = zone;
    this.__offsetFor = offset === undefined ? undefined : this._date.getTime();
    this.__offset = offset;
  }

  // The same zone at another wall-clock time.
  __at(date) {
    return new VulcanDateTime(date, this._zone);
  }

  // An instant, read on the wall clock of `zone`.
  static __fromEpoch(millis, zone = __vulcanLocalZone) {
    const name = __vulcanZoneName(zone);
    if (name === null || !Number.isFinite(Number(millis))) {
      return new VulcanDateTime(new Date(NaN), name ?? String(zone));
    }
    const offset = __vulcanZoneOffset(name, Number(millis), false) ?? 0;
    return new VulcanDateTime(new Date(Number(millis) + offset * 60000), name, offset);
  }

  static now() {
    if (__vulcanDeterministicStatic) {
      __vulcanStaticTimeError("VulcanDateTime.now()");
    }
    return VulcanDateTime.__fromEpoch(new Date().getTime());
  }

  static local(...parts) {
    if (parts.length === 0) {
      return VulcanDateTime.now();
    }
    const [year, month = 1, day = 1, hour = 0, minute = 0, second = 0, millisecond = 0] = parts;
    return VulcanDateTime.fromObject({ year, month, day, hour, minute, second, millisecond });
  }

  static utc(...parts) {
    if (parts.length === 0) {
      return VulcanDateTime.now().toUTC();
    }
    return VulcanDateTime.local(...parts).setZone("UTC", { keepLocalTime: true });
  }

  // Luxon's fromISO: a time with an offset is the same instant in the
  // local zone (or `options.zone`), unless `setZone` keeps the offset.
  static fromISO(value, options = {}) {
    const parsed = __vulcanParseDataviewDate(String(value).trim(), true);
    if (parsed !== null) {
      const { date, zoned } = parsed;
      if (options.setZone && zoned) return date;
      if (zoned) return date.setZone(options.zone ?? __vulcanLocalZone);
      return options.zone ? date.setZone(options.zone, { keepLocalTime: true }) : date;
    }
    const millis = __vulcan_date_millis(String(value));
    return millis == null
      ? VulcanDateTime.invalid("unparsable", `the input "${value}" can't be parsed as ISO 8601`)
      : new VulcanDateTime(new Date(millis));
  }

  // Luxon's invalid DateTime: `isValid` false, with the reason.
  static invalid(reason, explanation = null) {
    const date = new VulcanDateTime(new Date(NaN));
    date.invalidReason = String(reason);
    date.invalidExplanation = explanation;
    return date;
  }

  // Luxon's fromFormat with its tokens, in English; the whole text must
  // match. Fields the format leaves out default as in Luxon: the current
  // year, else the start of the unit.
  static fromFormat(text, format, options = {}) {
    return __vulcanFromFormat(String(text), String(format), options ?? {});
  }

  static fromSQL(text, options = {}) {
    const match = /^(\d{4})-(\d{2})-(\d{2})(?:[ T](\d{2}):(\d{2})(?::(\d{2})(?:\.(\d{1,3}))?)?)?\s*(Z|[+-]\d{2}(?::?\d{2})?)?$/i.exec(String(text).trim());
    if (!match) {
      return VulcanDateTime.invalid("unparsable", `the input "${text}" can't be parsed as SQL`);
    }
    const [, year, month, day, hour = "00", minute = "00", second = "00", millis = "0", offset] = match;
    const iso = `${year}-${month}-${day}T${hour}:${minute}:${second}.${millis.padEnd(3, "0")}${offset ? (offset.toUpperCase() === "Z" ? "Z" : offset.length === 3 ? `${offset}:00` : offset.replace(/^([+-]\d{2})(\d{2})$/, "$1:$2")) : ""}`;
    return VulcanDateTime.fromISO(iso, options);
  }

  static fromMillis(value, options = {}) {
    return VulcanDateTime.__fromEpoch(Number(value), options.zone);
  }

  static fromSeconds(value, options = {}) {
    return VulcanDateTime.fromMillis(Number(value) * 1000, options);
  }

  static fromJSDate(value, options = {}) {
    return VulcanDateTime.__fromEpoch(value instanceof Date ? value.getTime() : Number(value), options.zone);
  }

  static fromObject(value = {}, options = {}) {
    const date = new Date(
      Date.UTC(
        Number(value.year ?? 1970),
        Number((value.month ?? 1) - 1),
        Number(value.day ?? 1),
        Number(value.hour ?? 0),
        Number(value.minute ?? 0),
        Number(value.second ?? 0),
        Number(value.millisecond ?? value.milliseconds ?? 0)
      )
    );
    const zone = __vulcanZoneName(options.zone);
    return new VulcanDateTime(zone === null ? new Date(NaN) : date, zone ?? String(options.zone));
  }

  static isDateTime(value) {
    return value instanceof VulcanDateTime;
  }

  static max(...dates) {
    return dates.reduce((best, date) => (best === undefined || date > best ? date : best), undefined);
  }

  static min(...dates) {
    return dates.reduce((best, date) => (best === undefined || date < best ? date : best), undefined);
  }

  get isValid() {
    return !Number.isNaN(this._date.getTime()) && __vulcanZoneName(this._zone) !== null;
  }

  // Luxon's offset text: `Z` for UTC, else `+01:00`.
  __offsetText() {
    const offset = this.offset;
    if (offset === 0 && this._zone === "UTC") {
      return "Z";
    }
    const sign = offset < 0 ? "-" : "+";
    const minutes = Math.abs(offset);
    return `${sign}${String(Math.floor(minutes / 60)).padStart(2, "0")}:${String(minutes % 60).padStart(2, "0")}`;
  }

  toISO() {
    if (!this.isValid) return null;
    return `${this._date.toISOString().slice(0, 23)}${this.__offsetText()}`;
  }

  toISODate() {
    return this.isValid ? this.toFormat("yyyy-MM-dd") : null;
  }

  toISOTime() {
    if (!this.isValid) return null;
    return `${this._date.toISOString().slice(11, 23)}${this.__offsetText()}`;
  }

  toString() {
    return this.isValid ? this.toISO() : "Invalid DateTime";
  }

  toJSON() {
    return this.toISO();
  }

  valueOf() {
    return this.toMillis();
  }

  // The instant, which is the wall clock less the zone's offset.
  toMillis() {
    return this._date.getTime() - this.offset * 60000;
  }

  toSeconds() {
    return this.toMillis() / 1000;
  }

  toJSDate() {
    return new Date(this.toMillis());
  }

  toObject() {
    return {
      year: this.year,
      month: this.month,
      day: this.day,
      hour: this.hour,
      minute: this.minute,
      second: this.second,
      millisecond: this.millisecond,
    };
  }

  toFormat(format) {
    if (!this.isValid) return "Invalid DateTime";
    // Zone tokens first: `ZZZZ`/`ZZZ`/`ZZ`/`Z` offsets and `z` the zone name.
    const text = String(format).replace(/'[^']*'|Z{1,4}|z+/g, (token) => {
      if (token.startsWith("'")) return token;
      if (token.startsWith("z")) return `'${this._zone}'`;
      const offset = this.offset;
      const sign = offset < 0 ? "-" : "+";
      const hours = Math.floor(Math.abs(offset) / 60);
      const minutes = Math.abs(offset) % 60;
      const padded = `${String(hours).padStart(2, "0")}`;
      if (token === "Z") return `'${sign}${hours}${minutes ? `:${String(minutes).padStart(2, "0")}` : ""}'`;
      if (token === "ZZ") return `'${sign}${padded}:${String(minutes).padStart(2, "0")}'`;
      if (token === "ZZZ") return `'${sign}${padded}${String(minutes).padStart(2, "0")}'`;
      return `'${this._zone}'`;
    });
    return __vulcan_format_date(this._date.getTime(), text);
  }

  // Luxon's toLocaleString: Intl options (or a preset such as
  // DateTime.DATE_FULL) as en-US writes them; the short date by default.
  toLocaleString(options = undefined) {
    if (!this.isValid) return "Invalid DateTime";
    return __vulcanIntlFormat(this, options ?? VulcanDateTime.DATE_SHORT);
  }

  toLocaleParts(options = undefined) {
    return [{ type: "literal", value: this.toLocaleString(options) }];
  }

  // Vulcan writes English only; a locale is kept but changes nothing.
  get locale() {
    return this._locale ?? "en-US";
  }

  get outputCalendar() {
    return "gregory";
  }

  get numberingSystem() {
    return "latn";
  }

  setLocale(locale) {
    const copy = new VulcanDateTime(this._date, this._zone, this.__offset);
    copy._locale = String(locale);
    return copy;
  }

  reconfigure(options = {}) {
    return options.locale ? this.setLocale(options.locale) : this;
  }

  // Luxon's toRelative: the largest unit with at least one whole step,
  // against `base` (now by default), as "in 3 days" or "3 days ago".
  toRelative(options = {}) {
    if (!this.isValid) return null;
    const base = options.base ?? VulcanDateTime.now().setZone(this._zone);
    const padding = options.padding ? (this < base ? -options.padding : options.padding) : 0;
    let units = ["years", "months", "days", "hours", "minutes", "seconds"];
    let unit = options.unit;
    if (Array.isArray(options.unit)) {
      units = options.unit;
      unit = undefined;
    }
    return __vulcanDiffRelative(base, this.plus(padding), { ...options, numeric: "always", units, unit });
  }

  // Luxon's toRelativeCalendar: "today", "tomorrow", "last month", ...
  toRelativeCalendar(options = {}) {
    if (!this.isValid) return null;
    const base = options.base ?? VulcanDateTime.now().setZone(this._zone);
    return __vulcanDiffRelative(base.startOf("day"), this, {
      ...options,
      numeric: "auto",
      units: ["years", "months", "days"],
      calendary: true,
    });
  }

  toLocal() {
    return this.setZone(__vulcanLocalZone);
  }

  toUTC(_offset = 0, options = {}) {
    return this.setZone("UTC", options);
  }

  // The same instant on another zone's clock, or with `keepLocalTime` the
  // same clock in another zone; an unknown zone gives an invalid date.
  setZone(zone, options = {}) {
    const name = __vulcanZoneName(zone);
    if (name === null) {
      return new VulcanDateTime(new Date(NaN), String(zone));
    }
    if (options.keepLocalTime || options.keepCalendarTime) {
      return new VulcanDateTime(this._date, name);
    }
    return VulcanDateTime.__fromEpoch(this.toMillis(), name);
  }

  // Calendar units move the calendar (a month later is the same day of the
  // next month, clamped); the rest add their length.
  plus(value) {
    const duration = __vulcanToDuration(value);
    const date = new Date(this._date.getTime());
    const months = duration.years * 12 + duration.quarters * 3 + duration.months;
    if (months !== 0) {
      const day = date.getUTCDate();
      date.setUTCDate(1);
      date.setUTCMonth(date.getUTCMonth() + months);
      const lastDay = new Date(Date.UTC(date.getUTCFullYear(), date.getUTCMonth() + 1, 0)).getUTCDate();
      date.setUTCDate(Math.min(day, lastDay));
    }
    date.setUTCDate(date.getUTCDate() + duration.weeks * 7 + duration.days);
    const time =
      duration.hours * 3600000 + duration.minutes * 60000 + duration.seconds * 1000 + duration.milliseconds;
    const calendar = this.__at(date);
    return time === 0 ? calendar : VulcanDateTime.__fromEpoch(calendar.toMillis() + time, this._zone);
  }

  minus(value) {
    return this.plus(__vulcanToDuration(value).negate());
  }

  // Luxon's diff: calendar units (years to days) count whole calendar
  // steps, with the rest as a fraction of the next step or in the time
  // units asked for.
  diff(other, unit = "milliseconds") {
    const units = (Array.isArray(unit) ? unit : [unit]).map(__vulcanDurationUnit);
    if (!units.some((name) => __vulcanCalendarUnits.includes(name)) || !(other instanceof VulcanDateTime)) {
      return VulcanDuration.fromMillis(this.toMillis() - __vulcanInstantMillis(other)).shiftTo(...units);
    }
    const otherIsLater = other.toMillis() > this.toMillis();
    const diffed = otherIsLater ? __vulcanLuxonDiff(this, other, units) : __vulcanLuxonDiff(other, this, units);
    return otherIsLater ? diffed.negate() : diffed;
  }

  diffNow(unit = "milliseconds") {
    return this.diff(VulcanDateTime.now(), unit);
  }

  equals(other) {
    return other instanceof VulcanDateTime && this.toMillis() === other.toMillis() && this._zone === other._zone;
  }

  hasSame(other, unit) {
    return this.startOf(unit).toMillis() === other.startOf(unit).toMillis();
  }

  startOf(unit) {
    const date = new Date(this._date.getTime());
    const normalized = String(unit).toLowerCase().replace(/s$/, "");
    if (normalized === "year") {
      date.setUTCMonth(0, 1);
      date.setUTCHours(0, 0, 0, 0);
    } else if (normalized === "quarter") {
      date.setUTCMonth(Math.floor(date.getUTCMonth() / 3) * 3, 1);
      date.setUTCHours(0, 0, 0, 0);
    } else if (normalized === "month") {
      date.setUTCDate(1);
      date.setUTCHours(0, 0, 0, 0);
    } else if (normalized === "week") {
      const weekday = (date.getUTCDay() + 6) % 7;
      date.setUTCDate(date.getUTCDate() - weekday);
      date.setUTCHours(0, 0, 0, 0);
    } else if (normalized === "day") {
      date.setUTCHours(0, 0, 0, 0);
    } else if (normalized === "hour") {
      date.setUTCMinutes(0, 0, 0);
    } else if (normalized === "minute") {
      date.setUTCSeconds(0, 0);
    } else if (normalized === "second") {
      date.setUTCMilliseconds(0);
    }
    return this.__at(date);
  }

  endOf(unit) {
    const normalized = String(unit).toLowerCase().replace(/s$/, "");
    const step = { year: { years: 1 }, quarter: { months: 3 }, month: { months: 1 }, week: { weeks: 1 },
      day: { days: 1 }, hour: { hours: 1 }, minute: { minutes: 1 }, second: { seconds: 1 } }[normalized];
    if (step === undefined) {
      return this;
    }
    return this.startOf(unit).plus(step).minus({ milliseconds: 1 });
  }

  set(value = {}) {
    const date = new Date(this._date.getTime());
    if (value.year != null) date.setUTCFullYear(Number(value.year));
    if (value.month != null) date.setUTCMonth(Number(value.month) - 1);
    if (value.day != null) date.setUTCDate(Number(value.day));
    if (value.hour != null) date.setUTCHours(Number(value.hour));
    if (value.minute != null) date.setUTCMinutes(Number(value.minute));
    if (value.second != null) date.setUTCSeconds(Number(value.second));
    if (value.millisecond != null || value.milliseconds != null) {
      date.setUTCMilliseconds(Number(value.millisecond ?? value.milliseconds));
    }
    return this.__at(date);
  }

  get(unit) {
    return this[unit];
  }

  get year() {
    return this._date.getUTCFullYear();
  }

  get quarter() {
    return Math.floor(this._date.getUTCMonth() / 3) + 1;
  }

  get month() {
    return this._date.getUTCMonth() + 1;
  }

  get day() {
    return this._date.getUTCDate();
  }

  get hour() {
    return this._date.getUTCHours();
  }

  get minute() {
    return this._date.getUTCMinutes();
  }

  get second() {
    return this._date.getUTCSeconds();
  }

  get millisecond() {
    return this._date.getUTCMilliseconds();
  }

  get weekday() {
    return ((this._date.getUTCDay() + 6) % 7) + 1;
  }

  get weekNumber() {
    return Number(this.toFormat("W"));
  }

  get weekYear() {
    return Number(this.toFormat("kkkk"));
  }

  get ordinal() {
    return Number(this.toFormat("o"));
  }

  get daysInMonth() {
    return new Date(Date.UTC(this.year, this.month, 0)).getUTCDate();
  }

  get daysInYear() {
    return new Date(Date.UTC(this.year, 1, 29)).getUTCMonth() === 1 ? 366 : 365;
  }

  get monthLong() {
    return this.toFormat("MMMM");
  }

  get monthShort() {
    return this.toFormat("MMM");
  }

  get weekdayLong() {
    return this.toFormat("EEEE");
  }

  get weekdayShort() {
    return this.toFormat("EEE");
  }

  get zoneName() {
    return this._zone;
  }

  get zone() {
    const name = this._zone;
    return {
      name,
      type: name === "UTC" || name.startsWith("UTC") ? "fixed" : name === __vulcanLocalZone ? "system" : "iana",
      isUniversal: name === "UTC" || name.startsWith("UTC"),
      isValid: __vulcanZoneName(name) !== null,
      equals: (other) => other?.name === name,
    };
  }

  // Minutes east of UTC at this wall-clock time.
  get offset() {
    if (this.__offset === undefined || this.__offsetFor !== this._date.getTime()) {
      this.__offsetFor = this._date.getTime();
      this.__offset = __vulcanZoneOffset(this._zone, this._date.getTime(), true) ?? 0;
    }
    return this.__offset;
  }

  get isOffsetFixed() {
    return this._zone === "UTC" || this._zone.startsWith("UTC");
  }

  get isInDST() {
    if (this.isOffsetFixed) return false;
    const january = this.set({ month: 1, day: 1 }).offset;
    const july = this.set({ month: 7, day: 1 }).offset;
    return this.offset > Math.min(january, july);
  }

  get offsetNameShort() {
    return this._zone;
  }

  get offsetNameLong() {
    return this._zone;
  }
}

// Dataview's date grammar, the whole string: YYYY-MM, then optionally -DD,
// THH, :mm, :ss, .SSS in turn, and a zone only after the seconds.
const __vulcanDatePattern =
  /^(\d{4})-(\d{2})(?:-(\d{2})(?:T(\d{2})(?::(\d{2})(?::(\d{2})(?:\.(\d{3}))?([+-]\d{1,2}(?::\d{2})?|Z|\[[0-9A-Za-z+,\-./]+\])?)?)?)?)?$/;

// With `withZone`, returns `{ date, zoned }`, telling whether the text named
// a zone; Dataview keeps the written clock in that zone.
function __vulcanParseDataviewDate(text, withZone = false) {
  const match = typeof text === "string" ? __vulcanDatePattern.exec(text) : null;
  if (!match) {
    return null;
  }
  const part = (index, fallback) => (match[index] === undefined ? fallback : Number(match[index]));
  const year = Number(match[1]);
  const month = Number(match[2]);
  const day = part(3, 1);
  const hour = part(4, 0);
  const minute = part(5, 0);
  const second = part(6, 0);
  const millisecond = part(7, 0);
  const date = new Date(Date.UTC(year, month - 1, day, hour, minute, second, millisecond));
  // Luxon refuses out-of-range parts rather than rolling them over.
  if (
    date.getUTCFullYear() !== year ||
    date.getUTCMonth() !== month - 1 ||
    date.getUTCDate() !== day ||
    hour > 23 ||
    minute > 59 ||
    second > 59
  ) {
    return null;
  }
  const written = match[8];
  const zone = written === undefined ? __vulcanLocalZone : __vulcanZoneName(written.replace(/^\[|\]$/g, ""));
  const parsed = new VulcanDateTime(date, zone ?? String(written));
  return withZone ? { date: parsed, zoned: written !== undefined } : parsed;
}

// Luxon's units, largest first, and its casual conversion matrix (a month
// is 30 days, a year 365).
const __vulcanDurationUnits = [
  "years", "quarters", "months", "weeks", "days", "hours", "minutes", "seconds", "milliseconds",
];
const __vulcanDurationMillisPer = {
  years: 365 * 86400000,
  quarters: 91 * 86400000,
  months: 30 * 86400000,
  weeks: 7 * 86400000,
  days: 86400000,
  hours: 3600000,
  minutes: 60000,
  seconds: 1000,
  milliseconds: 1,
};
const __vulcanDurationMatrix = {
  years: { quarters: 4, months: 12, weeks: 52 },
  quarters: { months: 3, weeks: 13 },
  months: { weeks: 4 },
};

function __vulcanDurationFactor(larger, smaller) {
  return (
    __vulcanDurationMatrix[larger]?.[smaller] ??
    __vulcanDurationMillisPer[larger] / __vulcanDurationMillisPer[smaller]
  );
}

const __vulcanDurationUnitNames = new Map(
  __vulcanDurationUnits.flatMap((plural) => [[plural, plural], [plural.slice(0, -1), plural]])
);

function __vulcanDurationUnit(unit) {
  const plural = __vulcanDurationUnitNames.get(String(unit));
  if (plural === undefined) {
    throw new Error(`Invalid unit ${unit}`);
  }
  return plural;
}

// Luxon's presets: Intl.DateTimeFormat options.
Object.assign(VulcanDateTime, (() => {
  const n = "numeric";
  const s = "short";
  const l = "long";
  const d2 = "2-digit";
  return {
    DATE_SHORT: { year: n, month: n, day: n },
    DATE_MED: { year: n, month: s, day: n },
    DATE_MED_WITH_WEEKDAY: { year: n, month: s, day: n, weekday: s },
    DATE_FULL: { year: n, month: l, day: n },
    DATE_HUGE: { year: n, month: l, day: n, weekday: l },
    TIME_SIMPLE: { hour: n, minute: d2 },
    TIME_WITH_SECONDS: { hour: n, minute: d2, second: d2 },
    TIME_WITH_SHORT_OFFSET: { hour: n, minute: d2, second: d2, timeZoneName: s },
    TIME_WITH_LONG_OFFSET: { hour: n, minute: d2, second: d2, timeZoneName: l },
    TIME_24_SIMPLE: { hour: n, minute: d2, hourCycle: "h23" },
    TIME_24_WITH_SECONDS: { hour: n, minute: d2, second: d2, hourCycle: "h23" },
    TIME_24_WITH_SHORT_OFFSET: { hour: n, minute: d2, second: d2, hourCycle: "h23", timeZoneName: s },
    TIME_24_WITH_LONG_OFFSET: { hour: n, minute: d2, second: d2, hourCycle: "h23", timeZoneName: l },
    DATETIME_SHORT: { year: n, month: n, day: n, hour: n, minute: d2 },
    DATETIME_SHORT_WITH_SECONDS: { year: n, month: n, day: n, hour: n, minute: d2, second: d2 },
    DATETIME_MED: { year: n, month: s, day: n, hour: n, minute: d2 },
    DATETIME_MED_WITH_SECONDS: { year: n, month: s, day: n, hour: n, minute: d2, second: d2 },
    DATETIME_MED_WITH_WEEKDAY: { year: n, month: s, day: n, weekday: s, hour: n, minute: d2 },
    DATETIME_FULL: { year: n, month: l, day: n, hour: n, minute: d2, timeZoneName: s },
    DATETIME_FULL_WITH_SECONDS: { year: n, month: l, day: n, hour: n, minute: d2, second: d2, timeZoneName: s },
    DATETIME_HUGE: { year: n, month: l, day: n, weekday: l, hour: n, minute: d2, timeZoneName: l },
    DATETIME_HUGE_WITH_SECONDS: { year: n, month: l, day: n, weekday: l, hour: n, minute: d2, second: d2, timeZoneName: l },
  };
})());

// Luxon's Duration: an amount per unit, as given.
class VulcanDuration {
  constructor(values = {}) {
    this.values = values;
    this.isLuxonDuration = true;
  }

  static fromObject(object = {}) {
    const values = {};
    for (const [unit, amount] of Object.entries(object ?? {})) {
      if (amount != null) {
        values[__vulcanDurationUnit(unit)] = Number(amount);
      }
    }
    return new VulcanDuration(values);
  }

  static fromMillis(value) {
    return new VulcanDuration({ milliseconds: Number(value) || 0 });
  }

  static fromISO(text) {
    const match =
      /^(-)?P(?:(-?\d+(?:[.,]\d+)?)Y)?(?:(-?\d+(?:[.,]\d+)?)M)?(?:(-?\d+(?:[.,]\d+)?)W)?(?:(-?\d+(?:[.,]\d+)?)D)?(?:T(?:(-?\d+(?:[.,]\d+)?)H)?(?:(-?\d+(?:[.,]\d+)?)M)?(?:(-?\d+(?:[.,]\d+)?)S)?)?$/.exec(
        String(text)
      );
    if (!match || match.slice(2).every((part) => part === undefined)) {
      return null;
    }
    const sign = match[1] ? -1 : 1;
    const values = {};
    ["years", "months", "weeks", "days", "hours", "minutes", "seconds"].forEach((unit, offset) => {
      const part = match[offset + 2];
      if (part !== undefined) {
        values[unit] = sign * Number(part.replace(",", "."));
      }
    });
    if (values.seconds !== undefined && !Number.isInteger(values.seconds)) {
      const whole = Math.trunc(values.seconds);
      values.milliseconds = Math.round((values.seconds - whole) * 1000);
      values.seconds = whole;
    }
    return new VulcanDuration(values);
  }

  static isDuration(value) {
    return value instanceof VulcanDuration;
  }

  get(unit) {
    return this.values[__vulcanDurationUnit(unit)] ?? 0;
  }

  get years() { return this.values.years ?? 0; }
  get quarters() { return this.values.quarters ?? 0; }
  get months() { return this.values.months ?? 0; }
  get weeks() { return this.values.weeks ?? 0; }
  get days() { return this.values.days ?? 0; }
  get hours() { return this.values.hours ?? 0; }
  get minutes() { return this.values.minutes ?? 0; }
  get seconds() { return this.values.seconds ?? 0; }
  get milliseconds() { return this.values.milliseconds ?? 0; }
  get isValid() { return true; }

  toObject() {
    return { ...this.values };
  }

  toMillis() {
    return this.as("milliseconds");
  }

  valueOf() {
    return this.toMillis();
  }

  as(unit) {
    const target = __vulcanDurationUnit(unit);
    return Object.entries(this.values).reduce(
      (total, [name, amount]) =>
        total + (amount * __vulcanDurationMillisPer[name]) / __vulcanDurationMillisPer[target],
      0
    );
  }

  // Luxon's shiftTo: re-express the amount in `units`; larger units roll
  // down, and leftovers become a fraction of the smallest unit asked for.
  shiftTo(...requested) {
    const units = requested.map(__vulcanDurationUnit);
    if (units.length === 0) {
      return this;
    }
    const built = {};
    const accumulated = {};
    let lastUnit;
    for (const unit of __vulcanDurationUnits) {
      if (units.includes(unit)) {
        lastUnit = unit;
        let own = 0;
        for (const [larger, amount] of Object.entries(accumulated)) {
          own += __vulcanDurationFactor(larger, unit) * amount;
          accumulated[larger] = 0;
        }
        own += this.values[unit] ?? 0;
        const whole = Math.trunc(own);
        built[unit] = whole;
        accumulated[unit] = (own * 1000 - whole * 1000) / 1000;
      } else if (this.values[unit] !== undefined) {
        accumulated[unit] = this.values[unit];
      }
    }
    for (const [unit, amount] of Object.entries(accumulated)) {
      if (amount !== 0) {
        built[lastUnit] +=
          unit === lastUnit ? amount : amount / __vulcanDurationFactor(lastUnit, unit);
      }
    }
    return new VulcanDuration(built).normalize();
  }

  shiftToAll() {
    return this.shiftTo(
      "years", "months", "weeks", "days", "hours", "minutes", "seconds", "milliseconds"
    );
  }

  // Carry whole overflow of each unit into the next larger unit present.
  normalize() {
    const values = { ...this.values };
    const present = __vulcanDurationUnits.filter((unit) => values[unit] !== undefined);
    for (let index = present.length - 1; index > 0; index -= 1) {
      const smaller = present[index];
      const larger = present[index - 1];
      const factor = __vulcanDurationFactor(larger, smaller);
      const carry = Math.trunc(values[smaller] / factor);
      if (carry !== 0) {
        values[larger] += carry;
        values[smaller] -= carry * factor;
      }
    }
    return new VulcanDuration(values);
  }

  plus(other) {
    const added = __vulcanToDuration(other);
    const values = { ...this.values };
    for (const [unit, amount] of Object.entries(added.values)) {
      values[unit] = (values[unit] ?? 0) + amount;
    }
    return new VulcanDuration(values);
  }

  minus(other) {
    return this.plus(__vulcanToDuration(other).negate());
  }

  negate() {
    const values = {};
    for (const [unit, amount] of Object.entries(this.values)) {
      values[unit] = amount === 0 ? 0 : -amount;
    }
    return new VulcanDuration(values);
  }

  mapUnits(mapper) {
    const values = {};
    for (const [unit, amount] of Object.entries(this.values)) {
      values[unit] = mapper(amount, unit.slice(0, -1));
    }
    return new VulcanDuration(values);
  }

  set(values) {
    return new VulcanDuration({ ...this.values, ...VulcanDuration.fromObject(values).values });
  }

  equals(other) {
    return other instanceof VulcanDuration && this.toMillis() === other.toMillis();
  }

  // Luxon's toFormat: the duration shifted to the units the format names.
  toFormat(format) {
    const tokenUnits = {
      S: "milliseconds", s: "seconds", m: "minutes", h: "hours", d: "days",
      w: "weeks", M: "months", y: "years",
    };
    const tokens = [];
    const chars = [...String(format)];
    for (let index = 0; index < chars.length; ) {
      if (chars[index] === "'") {
        let literal = "";
        index += 1;
        while (index < chars.length && chars[index] !== "'") {
          literal += chars[index];
          index += 1;
        }
        index += 1;
        tokens.push({ literal: true, text: literal });
        continue;
      }
      let count = 1;
      while (chars[index + count] === chars[index]) {
        count += 1;
      }
      tokens.push({ literal: false, text: chars[index].repeat(count) });
      index += count;
    }
    const units = tokens
      .filter((token) => !token.literal && tokenUnits[token.text[0]])
      .map((token) => tokenUnits[token.text[0]]);
    const shifted = this.shiftTo(...units);
    return tokens
      .map((token) => {
        const unit = token.literal ? undefined : tokenUnits[token.text[0]];
        if (!unit) {
          return token.text;
        }
        const amount = Math.trunc(shifted.get(unit));
        const digits = String(Math.abs(amount)).padStart(token.text.length, "0");
        return amount < 0 ? `-${digits}` : digits;
      })
      .join("");
  }

  toISO() {
    const values = this.values;
    let date = "";
    let time = "";
    if (values.years) date += `${values.years}Y`;
    if (values.months || values.quarters) date += `${(values.months ?? 0) + (values.quarters ?? 0) * 3}M`;
    if (values.weeks) date += `${values.weeks}W`;
    if (values.days) date += `${values.days}D`;
    if (values.hours) time += `${values.hours}H`;
    if (values.minutes) time += `${values.minutes}M`;
    if (values.seconds || values.milliseconds) {
      time += `${Math.round(((values.seconds ?? 0) + (values.milliseconds ?? 0) / 1000) * 1000) / 1000}S`;
    }
    if (date === "" && time === "") {
      return "PT0S";
    }
    return `P${date}${time === "" ? "" : `T${time}`}`;
  }

  toJSON() {
    return this.toISO();
  }

  toString() {
    return this.toISO();
  }

  // Luxon's toHuman, in English: each unit with its amount.
  toHuman() {
    return Object.entries(this.values)
      .map(([unit, amount]) => `${amount} ${Math.abs(amount) === 1 ? unit.slice(0, -1) : unit}`)
      .join(", ");
  }

  // Vulcan's interchange shape for the Rust evaluator.
  get __vulcanDuration() {
    return true;
  }

  get millis() {
    return this.toMillis();
  }

  get text() {
    return __vulcanMinimalDuration(this);
  }
}

// Dataview's renderMinimalDuration: the normalized nonzero units, in words.
function __vulcanMinimalDuration(duration) {
  const values = Object.fromEntries(
    Object.entries(duration.shiftToAll().values).filter(([, amount]) => amount !== 0)
  );
  return new VulcanDuration(values).toHuman();
}

function __vulcanToDuration(value) {
  if (value instanceof VulcanDuration) {
    return value;
  }
  if (typeof value === "number") {
    return VulcanDuration.fromMillis(value);
  }
  if (value && typeof value === "object") {
    if (value.__vulcanDuration === true && typeof value.millis === "number") {
      return VulcanDuration.fromMillis(value.millis);
    }
    return VulcanDuration.fromObject(value);
  }
  if (typeof value === "string") {
    const text = value.trim();
    const parsed = __vulcanParseDuration(text) ?? VulcanDuration.fromISO(text);
    if (parsed !== null) {
      return parsed;
    }
    const millis = __vulcan_duration_millis(text);
    return millis == null ? new VulcanDuration() : VulcanDuration.fromMillis(millis);
  }
  return new VulcanDuration();
}

const __vulcanDurationTypes = {
  year: "years", years: "years", yr: "years", yrs: "years",
  month: "months", months: "months", mo: "months", mos: "months",
  week: "weeks", weeks: "weeks", wk: "weeks", wks: "weeks", w: "weeks",
  day: "days", days: "days", d: "days",
  hour: "hours", hours: "hours", hr: "hours", hrs: "hours", h: "hours",
  minute: "minutes", minutes: "minutes", min: "minutes", mins: "minutes", m: "minutes",
  second: "seconds", seconds: "seconds", sec: "seconds", secs: "seconds", s: "seconds",
};
const __vulcanDurationTypePattern = Object.keys(__vulcanDurationTypes)
  .sort((left, right) => right.length - left.length)
  .join("|");
const __vulcanDurationPart = new RegExp(
  `(-?[0-9]+(?:\\.[0-9]+)?)\\s*(${__vulcanDurationTypePattern})`,
  "y"
);

// Dataview's duration grammar: `<number> <unit>` parts separated by commas
// or spaces, the whole string, summed unit by unit.
function __vulcanParseDuration(text) {
  if (typeof text !== "string") {
    return null;
  }
  const values = {};
  let index = 0;
  let parts = 0;
  while (index < text.length || parts === 0) {
    if (parts > 0) {
      const separator = /\s*,\s*|\s*/y;
      separator.lastIndex = index;
      separator.exec(text);
      index = separator.lastIndex;
    }
    __vulcanDurationPart.lastIndex = index;
    const match = __vulcanDurationPart.exec(text);
    if (!match) {
      return null;
    }
    const unit = __vulcanDurationTypes[match[2]];
    values[unit] = (values[unit] ?? 0) + Number(match[1]);
    index = __vulcanDurationPart.lastIndex;
    parts += 1;
  }
  return new VulcanDuration(values);
}

// Dataview's frontmatter typing (parseFrontmatter): a whole string that is a
// date, a duration, or a wikilink becomes one; dates in objects and arrays
// too. Links stay as written.
function __vulcanParseFrontmatter(value) {
  if (value == null) {
    return null;
  }
  if (typeof value === "string") {
    // Dates and durations start with a digit or a minus sign and links with
    // `[` or `!`, so most strings (names, categories, prose) stop here.
    const first = value.charCodeAt(0);
    if (!((first >= 48 && first <= 57) || first === 45 || first === 91 || first === 33)) {
      return value;
    }
    return (
      __vulcanParseDataviewDate(value) ??
      __vulcanParseDuration(value) ??
      __vulcanParseWikilink(value) ??
      value
    );
  }
  if (value instanceof Date) {
    return VulcanDateTime.fromJSDate(value);
  }
  if (Array.isArray(value)) {
    return value.map(__vulcanParseFrontmatter);
  }
  if (typeof value === "object" && Object.getPrototypeOf(value) === Object.prototype) {
    const parsed = {};
    for (const [key, item] of Object.entries(value)) {
      parsed[key] = __vulcanParseFrontmatter(item);
    }
    return parsed;
  }
  return value;
}

const __vulcanInlineDatePart =
  /\d{4}-\d{2}(?:-\d{2}(?:T\d{2}(?::\d{2}(?::\d{2}(?:\.\d{3})?(?:[+-]\d{1,2}(?::\d{2})?|Z|\[[0-9A-Za-z+,\-./]+\])?)?)?)?)?/y;
const __vulcanInlineDurationPart = new RegExp(
  `-?[0-9]+(?:\\.[0-9]+)?\\s*(?:${__vulcanDurationTypePattern})(?:(?:\\s*,\\s*|\\s*)-?[0-9]+(?:\\.[0-9]+)?\\s*(?:${__vulcanDurationTypePattern}))*`,
  "y"
);
const __vulcanInlineStringPart = /"((?:\\.|[^"\\])*)"/y;
const __vulcanInlineTagPart =
  /#[^\u2000-\u206F\u2E00-\u2E7F'!"#$%&()*+,.:;<=>?@^`{|}~\[\]\\\s]*/y;
const __vulcanInlineLinkPart = /!?\[\[[^\[\]]*?\]\]/uy;
const __vulcanInlineBoolPart = /true|false|True|False/y;
const __vulcanInlineNumberPart = /-?[0-9]+(?:\.[0-9]+)?/y;
const __vulcanInlineNullPart = /null/y;

function __vulcanStickyMatch(pattern, text, index) {
  pattern.lastIndex = index;
  const match = pattern.exec(text);
  return match === null ? null : { match, end: pattern.lastIndex };
}

// One of Dataview's inline atoms at `index`: the first kind that matches
// wins, as in its grammar, and a date that is not a real date falls through.
function __vulcanInlineAtom(text, index) {
  const date = __vulcanStickyMatch(__vulcanInlineDatePart, text, index);
  if (date !== null) {
    const value = __vulcanParseDataviewDate(date.match[0]);
    if (value !== null) {
      return { value, end: date.end };
    }
  }
  const duration = __vulcanStickyMatch(__vulcanInlineDurationPart, text, index);
  if (duration !== null) {
    return { value: __vulcanParseDuration(duration.match[0]).shiftToAll().normalize(), end: duration.end };
  }
  const string = __vulcanStickyMatch(__vulcanInlineStringPart, text, index);
  if (string !== null) {
    const value = string.match[1].replace(/\\(.)/g, (_, escaped) =>
      escaped === '"' || escaped === "\\" ? escaped : `\\${escaped}`
    );
    return { value, end: string.end };
  }
  const tag = __vulcanStickyMatch(__vulcanInlineTagPart, text, index);
  if (tag !== null) {
    return { value: tag.match[0], end: tag.end };
  }
  const link = __vulcanStickyMatch(__vulcanInlineLinkPart, text, index);
  if (link !== null) {
    return { value: __vulcanParseWikilink(link.match[0]), end: link.end };
  }
  const bool = __vulcanStickyMatch(__vulcanInlineBoolPart, text, index);
  if (bool !== null) {
    return { value: bool.match[0].toLowerCase() === "true", end: bool.end };
  }
  const number = __vulcanStickyMatch(__vulcanInlineNumberPart, text, index);
  if (number !== null) {
    return { value: Number.parseFloat(number.match[0]), end: number.end };
  }
  const rawNull = __vulcanStickyMatch(__vulcanInlineNullPart, text, index);
  return rawNull === null ? null : { value: rawNull.match[0], end: rawNull.end };
}

// Dataview's inline value grammar (dv.parse): one atom, or atoms separated
// by commas as an array, covering the whole text; anything else stays text.
function __vulcanParseInlineValue(text) {
  if (typeof text !== "string") {
    return text;
  }
  const first = __vulcanInlineAtom(text, 0);
  if (first === null) {
    return text;
  }
  const values = [first.value];
  let index = first.end;
  const separator = /\s*,\s*/y;
  while (index < text.length) {
    const comma = __vulcanStickyMatch(separator, text, index);
    const next = comma === null ? null : __vulcanInlineAtom(text, comma.end);
    if (next === null) {
      return text;
    }
    values.push(next.value);
    index = next.end;
  }
  return values.length === 1 ? values[0] : values;
}

// Dataview's Link: a file, header, or block reference.
class Link {
  constructor(fields) {
    Object.assign(this, fields);
  }

  static file(path, embed = false, display = undefined) {
    return new Link({ path, embed, display, subpath: undefined, type: "file" });
  }

  static infer(linkpath, embed = false, display = undefined) {
    if (linkpath.includes("#^")) {
      const [path, blockId] = linkpath.split("#^");
      return Link.block(path, blockId, embed, display);
    }
    if (linkpath.includes("#")) {
      const [path, header] = linkpath.split("#");
      return Link.header(path, header, embed, display);
    }
    return Link.file(linkpath, embed, display);
  }

  static header(path, header, embed = false, display = undefined) {
    return new Link({
      path,
      embed,
      display,
      subpath: __vulcanNormalizeHeaderForLink(header),
      type: "header",
    });
  }

  static block(path, blockId, embed = false, display = undefined) {
    return new Link({ path, embed, display, subpath: blockId, type: "block" });
  }

  static fromObject(object) {
    return new Link(object);
  }

  equals(other) {
    return (
      other != null &&
      this.path == other.path &&
      this.type == other.type &&
      this.subpath == other.subpath
    );
  }

  toString() {
    return this.markdown();
  }

  toJSON() {
    return this.markdown();
  }

  toObject() {
    return {
      path: this.path,
      type: this.type,
      subpath: this.subpath,
      display: this.display,
      embed: this.embed,
    };
  }

  withPath(path) {
    return new Link({ ...this, path });
  }

  withDisplay(display) {
    return new Link({ ...this, display });
  }

  withHeader(header) {
    return Link.header(this.path, header, this.embed, this.display);
  }

  toFile() {
    return Link.file(this.path, this.embed, this.display);
  }

  toEmbed() {
    return this.embed ? this : new Link({ ...this, embed: true });
  }

  fromEmbed() {
    return this.embed ? new Link({ ...this, embed: false }) : this;
  }

  markdown() {
    let result = `${this.embed ? "!" : ""}[[${this.obsidianLink()}`;
    if (this.display) {
      result += `|${this.display}`;
    } else {
      result += `|${__vulcanFileTitle(this.path)}`;
      if (this.type == "header" || this.type == "block") {
        result += ` > ${this.subpath}`;
      }
    }
    return `${result}]]`;
  }

  obsidianLink() {
    const escaped = this.path.replaceAll("|", "\\|");
    if (this.type == "header") {
      return `${escaped}#${this.subpath?.replaceAll("|", "\\|")}`;
    }
    if (this.type == "block") {
      return `${escaped}#^${this.subpath?.replaceAll("|", "\\|")}`;
    }
    return escaped;
  }

  fileName() {
    return __vulcanFileTitle(this.path).replace(".md", "");
  }
}

function __vulcanFileTitle(path) {
  let title = String(path);
  if (title.includes("/")) {
    title = title.substring(title.lastIndexOf("/") + 1);
  }
  return title.endsWith(".md") ? title.substring(0, title.length - 3) : title;
}

// Dataview's header canonicalization: letters, digits, `_`, `-`, and emoji
// stay; anything else becomes a space, and runs of spaces collapse.
function __vulcanNormalizeHeaderForLink(header) {
  const text = String(header);
  // Most headers are plain ASCII words, already canonical or needing no
  // Unicode classes.
  if (/^[A-Za-z0-9_\-]+(?: [A-Za-z0-9_\-]+)*$/.test(text)) {
    return text;
  }
  if (/^[A-Za-z0-9_\- ]*$/.test(text)) {
    return text.split(/ +/).join(" ").trim();
  }
  return text
    .replace(/[^\p{L}\p{N}_\-\p{Extended_Pictographic}‍️]/gu, " ")
    .split(/\s+/)
    .join(" ")
    .trim();
}

const __vulcanWikilinkPattern = /^(!?)\[\[([^\[\]]*?)\]\]$/u;

// The Link a whole-string `[[wikilink]]` names, unresolved; null otherwise.
function __vulcanParseWikilink(text) {
  // As __vulcanWikilinkPattern matches, without a regular expression:
  // these are parsed for every list item.
  if (typeof text !== "string" || !text.endsWith("]]")) {
    return null;
  }
  const embed = text.startsWith("![[");
  if (!embed && !text.startsWith("[[")) {
    return null;
  }
  let inner = text.slice(embed ? 3 : 2, -2);
  if (inner.includes("[") || inner.includes("]")) {
    return null;
  }
  let display;
  let pipe = -1;
  while ((pipe = inner.indexOf("|", pipe + 1)) >= 0) {
    if (pipe > 0 && inner[pipe - 1] == "\\") {
      continue;
    }
    display = inner.substring(pipe + 1);
    inner = inner.substring(0, pipe);
    break;
  }
  const link = Link.infer(inner.includes("\\|") ? inner.replace(/\\\|/g, "|") : inner, false, display);
  link.embed = embed;
  return link;
}

// The path a link `target` written in `origin` names; the target itself when
// no note matches, and `origin` for a link within the same note.
function __vulcanResolveLinkPath(target, origin) {
  if (!target) {
    return origin ?? target;
  }
  // A note's own path names it: list items' links and sections do, and need
  // no trip to the resolver.
  if (target === origin || (origin && `${target}.md` === origin)) {
    return origin;
  }
  return __vulcan_resolve_link_path(String(target), origin ?? null) ?? target;
}

// A whole-string `[[wikilink]]` written in `origin` as a resolved Link.
// While one note's list items are revived, the links they share (each
// item's note, the sections it sits under) are parsed once, and every item
// after the first gets its own copy.
let __vulcanLinkMemo = null;

function __vulcanResolvedLink(text, origin) {
  const memo = __vulcanLinkMemo;
  const known = memo === null ? undefined : memo.get(text);
  if (known !== undefined) {
    return known === null ? null : new Link(known);
  }
  const link = __vulcanParseWikilink(text);
  const resolved = link === null ? null : link.withPath(__vulcanResolveLinkPath(link.path, origin));
  memo?.set(text, resolved);
  return resolved;
}

// Field values as Dataview types them: whole-string dates, durations, and
// wikilinks, at any depth, become DateTimes, Durations, and resolved Links.
function __vulcanReviveFieldValue(value, origin) {
  if (typeof value === "string") {
    const parsed = __vulcanParseFrontmatter(value);
    return parsed instanceof Link
      ? parsed.withPath(__vulcanResolveLinkPath(parsed.path, origin))
      : parsed;
  }
  if (Array.isArray(value)) {
    return value.map((item) => __vulcanReviveFieldValue(item, origin));
  }
  if (value && typeof value === "object" && Object.getPrototypeOf(value) === Object.prototype) {
    const revived = {};
    for (const [key, item] of Object.entries(value)) {
      revived[key] = __vulcanReviveFieldValue(item, origin);
    }
    return revived;
  }
  return value;
}

// A link Obsidian found in a note, with the text it shows as its display.
function __vulcanOutlink(text, origin) {
  const link = __vulcanResolvedLink(text, origin);
  if (link === null || link.display !== undefined) {
    return link ?? text;
  }
  const inner = __vulcanWikilinkPattern.exec(text)[2];
  return link.withDisplay(inner);
}

const __vulcanListItemPlainKeys = new Set([
  "text", "visual", "symbol", "path", "status", "statusName", "statusType", "statusNext",
  "taskSource", "blockId", "tags", "line", "lineCount", "parent", "list", "position",
  // Built in for every item, so never an item's own field.
  "annotated", "task",
]);

function __vulcanReviveListItem(item, origin) {
  if (!item || typeof item !== "object") {
    return item;
  }
  // Items come fresh from JSON.parse, so they are revived where they are
  // rather than copied. As in Dataview, an item without a block ID links to
  // its section with the section's own Link object.
  let sectionText = null;
  let sectionLink = null;
  for (const key in item) {
    const value = item[key];
    if (key === "link" || key === "section" || key === "header") {
      if (typeof value === "string") {
        if (value !== sectionText) {
          sectionText = value;
          sectionLink = __vulcanResolvedLink(value, origin) ?? value;
        }
        item[key] = sectionLink;
      }
    } else if (key === "outlinks") {
      item[key] = __vulcanAsArray(value).map((link) => __vulcanOutlink(link, origin));
    } else if (key === "children" || key === "subtasks") {
      item[key] = __vulcanAsArray(value).map((child) => __vulcanReviveListItem(child, origin));
    } else if (!__vulcanListItemPlainKeys.has(key)) {
      item[key] = __vulcanReviveFieldValue(value, origin);
    }
  }
  // Dataview's deprecated aliases, kept for older scripts.
  if ("children" in item && !("subtasks" in item)) {
    item.subtasks = item.children;
  }
  if ("task" in item && !("real" in item)) {
    item.real = item.task;
  }
  if ("section" in item && !("header" in item)) {
    item.header = item.section;
  }
  return item;
}

// Keys __vulcanReviveIndexedListItem handles by name, or keeps as they are.
const __vulcanListItemStructuralKeys = new Set([
  ...__vulcanListItemPlainKeys, "link", "section", "header", "outlinks", "children", "subtasks",
]);

// A lazy page's list item, revived in place to the same result as
// __vulcanReviveListItem. `fields` names the other keys the page's items
// carry (their inline fields and task dates), so the keys every item has
// are read by name rather than enumerated; children stay indexes for the
// caller to link.
function __vulcanReviveIndexedListItem(item, origin, fields) {
  const section = item.section;
  let sectionLink = section;
  if (typeof section === "string") {
    sectionLink = __vulcanResolvedLink(section, origin) ?? section;
    item.section = sectionLink;
  }
  const link = item.link;
  if (typeof link === "string") {
    item.link = link === section ? sectionLink : __vulcanResolvedLink(link, origin) ?? link;
  }
  if ("outlinks" in item) {
    item.outlinks = __vulcanAsArray(item.outlinks).map((text) => __vulcanOutlink(text, origin));
  }
  for (const key of fields) {
    if (key in item) {
      item[key] = __vulcanReviveFieldValue(item[key], origin);
    }
  }
  // Dataview's deprecated aliases, unless an inline field took the name,
  // which __vulcanReviveListItem revives as it would the key it aliases.
  if ("subtasks" in item) {
    item.subtasks = __vulcanAsArray(item.subtasks);
  } else if ("children" in item) {
    item.subtasks = item.children;
  }
  if ("task" in item && !("real" in item)) {
    item.real = item.task;
  }
  const header = item.header;
  if (typeof header === "string") {
    item.header = header === section ? sectionLink : __vulcanResolvedLink(header, origin) ?? header;
  } else if (header === undefined && "section" in item) {
    item.header = item.section;
  }
  return item;
}

// A note's list items by line; lines are unique within a note.
function __vulcanListItemsByLine(items) {
  const byLine = new Map();
  for (const item of items) {
    if (item && typeof item === "object") {
      byLine.set(item.line, item);
    }
  }
  return byLine;
}

// Gives each item's `children` the note's items themselves, as Dataview
// shares them: a child named by its index in `items`, or written out as a
// copy, becomes the item on its line.
function __vulcanLinkListChildren(items) {
  let byLine = null;
  for (const item of items) {
    const children = item?.children;
    if (!Array.isArray(children)) {
      continue;
    }
    for (let i = 0; i < children.length; i++) {
      const child = children[i];
      if (typeof child === "number") {
        children[i] = items[child];
      } else if (child && typeof child === "object") {
        byLine ??= __vulcanListItemsByLine(items);
        children[i] = byLine.get(child.line) ?? child;
      }
    }
  }
}

// A `file` field as Dataview types it.
function __vulcanReviveFileField(key, value, path) {
  switch (key) {
    case "link":
      return typeof value === "string" ? Link.file(path) : value;
    case "outlinks":
      return __vulcanAsArray(value).map((link) => __vulcanOutlink(link, path));
    case "inlinks":
      return __vulcanAsArray(value).map((link) => {
        const resolved = __vulcanResolvedLink(link, path);
        return resolved === null ? link : Link.file(resolved.path);
      });
    case "lists":
    case "tasks":
      __vulcanLinkMemo = new Map();
      try {
        const items = __vulcanAsArray(value).map((item) => __vulcanReviveListItem(item, path));
        __vulcanLinkListChildren(items);
        return items;
      } finally {
        __vulcanLinkMemo = null;
      }
    default:
      return value;
  }
}

function __vulcanQuerySync(dql, file) {
  return JSON.parse(__vulcan_query_json(dql, file));
}

function __vulcanTryQuerySync(dql, file) {
  const result = __vulcanQuerySync(dql, file);
  if (!result.successful) {
    throw new Error(result.error ?? "Dataview query failed");
  }
  return result.value;
}

const __vulcanDataviewSettings = {
  renderNullAs: "\\-",
  defaultDateFormat: "MMMM dd, yyyy",
  defaultDateTimeFormat: "h:mm a - MMMM dd, yyyy",
  ...JSON.parse(globalThis.__vulcan_dataview_settings_json ?? "{}"),
};

// Dataview's Values.toString: how a value reads in rendered Markdown.
function __vulcanValueToString(value, recursive = false) {
  if (value == null) {
    return __vulcanDataviewSettings.renderNullAs;
  }
  if (value instanceof __VulcanListPairWidget || value instanceof Link) {
    return value.markdown();
  }
  if (typeof value === "string") {
    return value;
  }
  if (typeof value === "number" || typeof value === "boolean") {
    return String(value);
  }
  if (typeof value === "function") {
    return "<function>";
  }
  if (value instanceof VulcanDateTime) {
    const dateOnly = value.hour === 0 && value.minute === 0 && value.second === 0;
    return value.toFormat(
      dateOnly
        ? __vulcanDataviewSettings.defaultDateFormat
        : __vulcanDataviewSettings.defaultDateTimeFormat
    );
  }
  if (value instanceof VulcanDuration) {
    return __vulcanMinimalDuration(value);
  }
  if (value.__vulcanDuration === true) {
    return String(value);
  }
  if (value instanceof DataArray || Array.isArray(value)) {
    const inner = __vulcanAsArray(value)
      .map((item) => __vulcanValueToString(item, true))
      .join(", ");
    return recursive ? `[${inner}]` : inner;
  }
  if (typeof value === "object") {
    const entries = Object.entries(value).map(
      ([key, item]) => `${key}: ${__vulcanValueToString(item, true)}`
    );
    return `{ ${entries.join(", ")} }`;
  }
  return String(value);
}

// Dataview's markdownTable: padded columns, with arrays and objects as HTML lists.
function __vulcanMarkdownTable(headers, rows) {
  if (rows.length > 0 && headers.length !== rows[0].length) {
    throw new Error(
      `The number of headers (${headers.length}) must match the number of columns (${rows[0].length})`
    );
  }
  const escape = (text) => String(text).split(/(?!\\)\|/i).join("\\|");
  const literal = (value) => {
    if (value instanceof DataArray || Array.isArray(value)) {
      return `<ul>${__vulcanAsArray(value).map((item) => `<li>${escape(literal(item))}</li>`).join("")}</ul>`;
    }
    if (
      value &&
      typeof value === "object" &&
      !(value instanceof VulcanDateTime) &&
      !(value instanceof VulcanDuration) &&
      !(value instanceof __VulcanListPairWidget) &&
      !(value instanceof Link) &&
      value.__vulcanDuration !== true
    ) {
      const inner = Object.entries(value)
        .map(([key, item]) => `<li><b>${escape(key)}</b>: ${escape(literal(item))}</li>`)
        .join("");
      return `<ul>${inner}</ul>`;
    }
    return __vulcanValueToString(value);
  };
  const pad = (text, padding, length) =>
    text.length >= length ? text : text + padding.repeat(length - text.length);
  const widths = headers.map((header) => escape(header).length);
  const cells = rows.map((row) =>
    row.map((value, column) => {
      const text = escape(literal(value));
      widths[column] = Math.max(widths[column] ?? 0, text.length);
      return text;
    })
  );
  let table = `| ${headers.map((header, column) => pad(escape(header), " ", widths[column])).join(" | ")} |\n`;
  table += `| ${widths.map((width) => pad("", "-", width)).join(" | ")} |\n`;
  for (const row of cells) {
    table += `| ${row.map((text, column) => pad(text, " ", widths[column])).join(" | ")} |\n`;
  }
  return table;
}

// Dataview's markdownList: nested arrays and objects indent by four spaces.
function __vulcanMarkdownList(input, depth) {
  if (input instanceof DataArray || Array.isArray(input)) {
    let result = depth === 0 ? "" : "\n";
    for (const value of __vulcanAsArray(input)) {
      result += `${"    ".repeat(depth)}- ${__vulcanMarkdownList(value, depth)}\n`;
    }
    return result;
  }
  if (
    input &&
    typeof input === "object" &&
    !(input instanceof VulcanDateTime) &&
    !(input instanceof VulcanDuration) &&
    !(input instanceof __VulcanListPairWidget) &&
    !(input instanceof Link) &&
    input.__vulcanDuration !== true
  ) {
    let result = depth === 0 ? "" : "\n";
    for (const [key, value] of Object.entries(input)) {
      result += `${"    ".repeat(depth)}- ${key}: ${__vulcanMarkdownList(value, depth)}\n`;
    }
    return result;
  }
  return __vulcanValueToString(input);
}

// Dataview's markdownTaskList: groups become headings, and items listed under
// a parent that is also present render only beneath it.
function __vulcanMarkdownTaskList(items, depth) {
  if (items.length > 0 && items.every((item) => item && "key" in item && "rows" in item)) {
    let result = "";
    for (const group of items) {
      result += `${"#".repeat(depth + 1)} ${__vulcanValueToString(group.key)}\n\n`;
      result += __vulcanMarkdownTaskList(__vulcanAsArray(group.rows), depth + 1);
    }
    return result;
  }
  const lineKey = (item, line) => `${item.path ?? ""}:${line}`;
  const present = new Set(items.map((item) => lineKey(item, item.line)));
  let result = "";
  for (const item of items) {
    if (item.parent != null && present.has(lineKey(item, item.parent))) {
      continue;
    }
    const text = String(item.visual ?? item.text ?? "").split("\n").join(" ");
    result += `${"    ".repeat(depth)}- ${item.task ? `[${item.status ?? " "}] ` : ""}${text}\n`;
    const children = __vulcanAsArray(item.children).filter(
      (child) => child && typeof child === "object"
    );
    result += __vulcanMarkdownTaskList(children, depth + 1);
  }
  return result;
}

// Dataview's list-pair widget: a LIST row's id and its value.
class __VulcanListPairWidget {
  constructor(key, value) {
    this.$widget = "dataview:list-pair";
    this.key = key;
    this.value = value;
  }

  markdown() {
    return `${__vulcanValueToString(this.key)}: ${__vulcanValueToString(this.value)}`;
  }

  toString() {
    return this.markdown();
  }
}

// Dataview's QueryResult for a Vulcan DQL result: LIST values are ids,
// list pairs, or bare values; TABLE values are rows in header order; TASK
// values are the tasks as `file.tasks` shapes them. Values are typed as
// page fields are, with links resolved from `origin`.
function __vulcanDataviewQueryResult(raw, origin) {
  const columns = raw?.columns ?? [];
  const rows = raw?.rows ?? [];
  const revive = (value) => __vulcanReviveFieldValue(value, origin);
  const idMeaning =
    raw?.group_column != null ? { type: "group", name: raw.group_column, on: { type: "path" } } : { type: "path" };
  switch (raw?.query_type) {
    case "list":
      return {
        type: "list",
        values: rows.map((row) =>
          columns.length >= 2
            ? new __VulcanListPairWidget(revive(row[columns[0]]), revive(row[columns[1]]))
            : revive(row[columns[0]])
        ),
        primaryMeaning: idMeaning,
      };
    case "table":
      return {
        type: "table",
        headers: [...columns],
        values: rows.map((row) => columns.map((column) => revive(row[column]))),
        idMeaning,
      };
    case "task": {
      const pages = new Map();
      const tasksOf = (path) => {
        if (!pages.has(path)) {
          pages.set(path, __vulcanAsArray(dv.page(path)?.file?.tasks ?? []));
        }
        return pages.get(path);
      };
      return {
        type: "task",
        values: rows.map(
          (row) =>
            (row.path ? tasksOf(row.path).find((task) => task.line === row.line - 1) : undefined) ??
            __vulcanReviveListItem(row, row.path ?? origin)
        ),
      };
    }
    default:
      return raw;
  }
}

// Dataview's queryMarkdown: the result through its Markdown helpers.
function __vulcanQueryResultMarkdown(result) {
  switch (result.type) {
    case "list":
      return __vulcanMarkdownList(result.values, 0);
    case "table":
      return __vulcanMarkdownTable(result.headers, result.values);
    case "task":
      return __vulcanMarkdownTaskList(result.values, 0);
    default:
      throw new Error(`Cannot render ${result.type} queries to markdown.`);
  }
}

function buildDvFunctions(dv) {
  return {
    date: dv.date,
    dur: dv.duration,
    duration: dv.duration,
    number(value) {
      return __vulcanVectorizeUnary(value, (item) => {
        if (item == null) {
          return null;
        }
        return __vulcanToNumber(item);
      });
    },
    // As Dataview: Values.toString of the whole value, lists included.
    string(value) {
      return __vulcanValueToString(value);
    },
    // Dataview's link(): a Link to the note `path` resolves to.
    link(path, display) {
      return __vulcanVectorizeUnary(path, (item) => {
        if (item == null) {
          return null;
        }
        const link =
          item instanceof Link
            ? item
            : Link.file(__vulcanResolveLinkPath(String(item), dv.currentFilePath || null));
        return display == null ? link : link.withDisplay(String(display));
      });
    },
    embed(value, shouldEmbed = true) {
      if (value instanceof Link) {
        return shouldEmbed ? value.toEmbed() : value.fromEmbed();
      }
      if (typeof value !== "string") {
        return null;
      }
      const trimmed = value.trim();
      if (!/^!?\[\[[^\]]+\]\]$/.test(trimmed)) {
        return null;
      }
      return shouldEmbed
        ? trimmed.startsWith("!") ? trimmed : `!${trimmed}`
        : trimmed.startsWith("!") ? trimmed.slice(1) : trimmed;
    },
    elink(url, display) {
      if (url == null) {
        return null;
      }
      const target = String(url);
      return `[${display == null ? target : String(display)}](${target})`;
    },
    typeof(value) {
      return __vulcanVectorizeUnary(value, __vulcanTypeName);
    },
    object(...args) {
      const output = {};
      for (let index = 0; index < args.length; index += 2) {
        output[String(args[index])] = index + 1 < args.length ? args[index + 1] : null;
      }
      return output;
    },
    list(...args) {
      return args.length === 1 && (args[0] instanceof DataArray || Array.isArray(args[0]))
        ? __vulcanAsArray(args[0])
        : args;
    },
    round(value, digits = 0) {
      return __vulcanVectorizeBinary(
        value,
        digits,
        (item, precision) => {
          const number = __vulcanToNumber(item);
          const decimals = __vulcanToNumber(precision) ?? 0;
          if (number == null) {
            return null;
          }
          const factor = 10 ** decimals;
          return Math.round(number * factor) / factor;
        },
        { rightVector: false }
      );
    },
    trunc(value) {
      return __vulcanVectorizeUnary(value, (item) => {
        const number = __vulcanToNumber(item);
        return number == null ? null : Math.trunc(number);
      });
    },
    floor(value) {
      return __vulcanVectorizeUnary(value, (item) => {
        const number = __vulcanToNumber(item);
        return number == null ? null : Math.floor(number);
      });
    },
    ceil(value) {
      return __vulcanVectorizeUnary(value, (item) => {
        const number = __vulcanToNumber(item);
        return number == null ? null : Math.ceil(number);
      });
    },
    min(...values) {
      return __vulcanExtreme(values, false);
    },
    max(...values) {
      return __vulcanExtreme(values, true);
    },
    // As Dataview: the values added with `+`, so durations sum to a
    // duration and strings join; null when there are none. Null values are
    // skipped, where Dataview stops with an error.
    sum(values) {
      if (!__vulcanIsListLike(values)) {
        return values;
      }
      const items = __vulcanAsArray(values).filter((item) => item != null);
      return items.length === 0 ? null : items.reduce((total, item) => __vulcanReduceOperator(total, item, "+"));
    },
    product(values) {
      return __vulcanAsArray(values).reduce((total, item) => {
        const number = __vulcanToNumber(item);
        return number == null ? total : total * number;
      }, 1);
    },
    average(values) {
      const numbers = __vulcanAsArray(values)
        .map(__vulcanToNumber)
        .filter((item) => item != null);
      if (numbers.length === 0) {
        return null;
      }
      return numbers.reduce((total, item) => total + item, 0) / numbers.length;
    },
    reduce(values, reducer) {
      const items = __vulcanAsArray(values);
      if (items.length === 0) {
        return null;
      }
      return items.slice(1).reduce((accumulator, item) => {
        if (typeof reducer === "function") {
          return reducer(accumulator, item);
        }
        return __vulcanReduceOperator(accumulator, item, String(reducer));
      }, items[0]);
    },
    minby(values, callback) {
      return __vulcanAsArray(values).reduce((best, item) => {
        if (best === null) {
          return item;
        }
        return dv.compare(callback(item), callback(best)) < 0 ? item : best;
      }, null);
    },
    maxby(values, callback) {
      return __vulcanAsArray(values).reduce((best, item) => {
        if (best === null) {
          return item;
        }
        return dv.compare(callback(item), callback(best)) > 0 ? item : best;
      }, null);
    },
    length(value) {
      if (value instanceof DataArray) {
        return value.length;
      }
      if (Array.isArray(value)) {
        return value.length;
      }
      if (typeof value === "string") {
        return value.length;
      }
      if (value && typeof value === "object") {
        return Object.keys(value).length;
      }
      return value == null ? 0 : null;
    },
    sort(value) {
      const items = [...__vulcanAsArray(value)];
      items.sort((left, right) => __vulcanCompareForSort(left, right, "asc"));
      return __vulcanWrapLike(value, items);
    },
    reverse(value) {
      return __vulcanWrapLike(value, [...__vulcanAsArray(value)].reverse());
    },
    unique(value) {
      if (value == null) {
        return null;
      }
      // As Dataview: DataArray.distinct(), sorted.
      return dv.array(__vulcanAsArray(value)).distinct().array();
    },
    flat(value, depth = 1) {
      return __vulcanWrapLike(value, __vulcanAsArray(value).flat(Number(depth ?? 1)));
    },
    slice(value, start, end) {
      return __vulcanWrapLike(value, __vulcanAsArray(value).slice(start, end));
    },
    nonnull(value) {
      return __vulcanWrapLike(
        value,
        __vulcanAsArray(value).filter((item) => item != null)
      );
    },
    firstvalue(value) {
      return __vulcanAsArray(value).find((item) => item != null) ?? null;
    },
    contains(haystack, needle) {
      return __vulcanVectorizeBinary(
        haystack,
        needle,
        (left, right) => __vulcanContains(left, right),
        { rightVector: false }
      );
    },
    icontains(haystack, needle) {
      return __vulcanVectorizeBinary(
        haystack,
        needle,
        (left, right) => __vulcanContains(left, right, { insensitive: true }),
        { rightVector: false }
      );
    },
    econtains(haystack, needle) {
      return __vulcanVectorizeBinary(
        haystack,
        needle,
        (left, right) => __vulcanContains(left, right, { exact: true }),
        { rightVector: false }
      );
    },
    containsword(value, needle) {
      return __vulcanVectorizeBinary(
        value,
        needle,
        (text, word) => {
          if (typeof text !== "string" || word == null) {
            return null;
          }
          const regex = new RegExp(`\\b${__vulcanEscapeRegExp(word)}\\b`, "i");
          return regex.test(text);
        },
        { rightVector: false }
      );
    },
    all(values, predicate) {
      const items = __vulcanAsArray(values);
      return predicate
        ? items.every((item, index) => __vulcanTruthy(predicate(item, index)))
        : items.every(__vulcanTruthy);
    },
    any(values, predicate) {
      const items = __vulcanAsArray(values);
      return predicate
        ? items.some((item, index) => __vulcanTruthy(predicate(item, index)))
        : items.some(__vulcanTruthy);
    },
    none(values, predicate) {
      return !this.any(values, predicate);
    },
    filter(values, predicate) {
      return __vulcanWrapLike(
        values,
        __vulcanAsArray(values).filter((item, index) => predicate(item, index))
      );
    },
    map(values, predicate) {
      return __vulcanWrapLike(
        values,
        __vulcanAsArray(values).map((item, index) => predicate(item, index))
      );
    },
    // As Dataview: each value through Values.toString; a single value is
    // itself as text.
    join(values, separator) {
      const between = separator == null ? ", " : String(separator);
      if (!__vulcanIsListLike(values)) {
        return __vulcanValueToString(values);
      }
      return __vulcanAsArray(values).map((item) => __vulcanValueToString(item)).join(between);
    },
    lower(value) {
      return __vulcanVectorizeUnary(value, (item) =>
        typeof item === "string" ? item.toLowerCase() : item == null ? null : null
      );
    },
    upper(value) {
      return __vulcanVectorizeUnary(value, (item) =>
        typeof item === "string" ? item.toUpperCase() : item == null ? null : null
      );
    },
    startswith(value, prefix) {
      return __vulcanVectorizeBinary(
        value,
        prefix,
        (text, needle) =>
          typeof text === "string" && typeof needle === "string"
            ? text.startsWith(needle)
            : text == null || needle == null ? null : null,
        { rightVector: false }
      );
    },
    endswith(value, suffix) {
      return __vulcanVectorizeBinary(
        value,
        suffix,
        (text, needle) =>
          typeof text === "string" && typeof needle === "string"
            ? text.endsWith(needle)
            : text == null || needle == null ? null : null,
        { rightVector: false }
      );
    },
    substring(value, start, end) {
      return __vulcanVectorizeTernary(
        value,
        start,
        end,
        (text, startIndex, endIndex) => {
          if (typeof text !== "string") {
            return text == null ? null : null;
          }
          return text.substring(
            Number(startIndex ?? 0),
            endIndex == null ? undefined : Number(endIndex)
          );
        },
        { secondVector: false, thirdVector: false }
      );
    },
    split(value, delimiter, limit) {
      return __vulcanVectorizeTernary(
        value,
        delimiter,
        limit,
        (text, needle, maxParts) => {
          if (typeof text !== "string" || needle == null) {
            return text == null ? null : null;
          }
          // As Dataview: the delimiter is a regular expression, and
          // unmatched capture groups become empty strings.
          const parts = text.split(
            new RegExp(String(needle)),
            maxParts == null ? undefined : Number(maxParts)
          );
          return parts.map((part) => part || "");
        },
        { secondVector: false, thirdVector: false }
      );
    },
    replace(value, pattern, replacement) {
      return __vulcanVectorizeTernary(
        value,
        pattern,
        replacement,
        (text, needle, output) => {
          if (typeof text !== "string" || needle == null || output == null) {
            return text == null ? null : null;
          }
          return text.replaceAll(String(needle), String(output));
        },
        { secondVector: false, thirdVector: false }
      );
    },
    regextest(pattern, value) {
      return __vulcanVectorizeBinary(
        pattern,
        value,
        (regexSource, text) => {
          // As Dataview: false when either side is null.
          if (regexSource == null || text == null) {
            return false;
          }
          if (typeof text !== "string") {
            return null;
          }
          const regex = __vulcanRegex(regexSource);
          return regex == null ? null : regex.test(text);
        },
        { leftVector: false }
      );
    },
    regexmatch(pattern, value) {
      return __vulcanVectorizeBinary(
        pattern,
        value,
        (regexSource, text) => {
          // As Dataview: whether the whole text matches (a pattern with
          // neither `^` nor `$` is anchored at both ends), false for null.
          if (regexSource == null || text == null) {
            return false;
          }
          if (typeof text !== "string" || typeof regexSource !== "string") {
            return null;
          }
          const anchored =
            !regexSource.startsWith("^") && !regexSource.endsWith("$")
              ? `^${regexSource}$`
              : regexSource;
          const regex = __vulcanRegex(anchored);
          return regex == null ? null : regex.test(text);
        },
        { leftVector: false }
      );
    },
    regexreplace(value, pattern, replacement) {
      return __vulcanVectorizeTernary(
        value,
        pattern,
        replacement,
        (text, regexSource, output) => {
          if (typeof text !== "string" || output == null) {
            return text == null ? null : null;
          }
          // As Dataview: every match, and an invalid pattern is an error.
          let regex;
          try {
            regex = new RegExp(regexSource, "g");
          } catch {
            throw new Error(`Invalid regexp '${regexSource}' in regexreplace`);
          }
          return text.replace(regex, String(output));
        },
        { secondVector: false, thirdVector: false }
      );
    },
    truncate(value, length, suffix = "...") {
      return __vulcanVectorizeTernary(
        value,
        length,
        suffix,
        (text, maxLength, textSuffix) => {
          if (typeof text !== "string") {
            return text == null ? null : null;
          }
          const targetLength = Number(maxLength);
          if (!Number.isFinite(targetLength) || targetLength < 0) {
            return null;
          }
          return text.length <= targetLength
            ? text
            : `${text.slice(0, targetLength)}${textSuffix == null ? "" : String(textSuffix)}`;
        },
        { secondVector: false, thirdVector: false }
      );
    },
    padleft(value, length, padding = " ") {
      return __vulcanVectorizeTernary(
        value,
        length,
        padding,
        (text, targetLength, fill) => {
          if (typeof text !== "string") {
            return text == null ? null : null;
          }
          return text.padStart(Number(targetLength), String(fill ?? " "));
        },
        { secondVector: false, thirdVector: false }
      );
    },
    padright(value, length, padding = " ") {
      return __vulcanVectorizeTernary(
        value,
        length,
        padding,
        (text, targetLength, fill) => {
          if (typeof text !== "string") {
            return text == null ? null : null;
          }
          return text.padEnd(Number(targetLength), String(fill ?? " "));
        },
        { secondVector: false, thirdVector: false }
      );
    },
    extract(value, ...keys) {
      const extractKeys = (item) => {
        if (!item || typeof item !== "object" || Array.isArray(item)) {
          return null;
        }
        const output = {};
        for (const key of keys) {
          const normalized = String(key);
          if (Object.prototype.hasOwnProperty.call(item, normalized)) {
            output[normalized] = item[normalized];
          }
        }
        return output;
      };
      return __vulcanVectorizeUnary(value, extractKeys);
    },
    dateformat(value, format) {
      return __vulcanVectorizeBinary(
        value,
        format,
        (item, textFormat) => {
          const millis = __vulcanDateMillis(item);
          return millis == null || textFormat == null
            ? null
            : __vulcan_format_date(millis, String(textFormat));
        },
        { rightVector: false }
      );
    },
    durationformat(value, format) {
      return __vulcanVectorizeBinary(
        value,
        format,
        (item, textFormat) => {
          if (item instanceof VulcanDuration && textFormat != null) {
            return item.toFormat(String(textFormat));
          }
          const millis = __vulcanDurationMillis(item);
          return millis == null || textFormat == null
            ? null
            : __vulcan_format_duration(millis, String(textFormat));
        },
        { rightVector: false }
      );
    },
    striptime(value) {
      return __vulcanVectorizeUnary(value, (item) => {
        if (item instanceof VulcanDateTime) {
          return item.startOf("day");
        }
        const millis = __vulcanDateMillis(item);
        return millis == null ? null : new VulcanDateTime(new Date(millis)).startOf("day");
      });
    },
    // The same instant on the local clock.
    localtime(value) {
      return __vulcanVectorizeUnary(value, (item) =>
        item instanceof VulcanDateTime ? item.toLocal() : item
      );
    },
    default(value, fallback) {
      return __vulcanVectorizeBinary(
        value,
        fallback,
        (item, replacement) => item == null ? replacement : item,
        { rightVector: false }
      );
    },
    ldefault(value, fallback) {
      return value == null ? fallback : value;
    },
    choice(condition, left, right) {
      return __vulcanVectorizeTernary(
        condition,
        left,
        right,
        (predicate, leftValue, rightValue) =>
          __vulcanTruthy(predicate) ? leftValue : rightValue,
        { secondVector: false, thirdVector: false }
      );
    },
    // As Dataview: text without Markdown. Nothing for null, a list joined
    // with commas, a link as its display text or name.
    display(value) {
      const display = (item) => {
        if (item == null) {
          return "";
        }
        if (__vulcanIsListLike(item)) {
          return __vulcanAsArray(item).map(display).join(", ");
        }
        if (typeof item === "string") {
          return __vulcanNormalizeMarkdown(item);
        }
        if (item instanceof Link) {
          return item.display
            ? display(item.display)
            : __vulcanValueToString(item).replace(/\[\[.*\|(.*)\]\]/, "$1");
        }
        return __vulcanValueToString(item);
      };
      return display(value);
    },
    hash(seed, text, variant) {
      // Dataview's cyrb53, with a numeric second argument as the variant.
      if (typeof text === "number" && variant === undefined) {
        variant = text;
        text = "";
      }
      const input = `${seed ?? ""}${text ?? ""}`;
      const salt = typeof variant === "number" ? variant : 0;
      let h1 = 0xdeadbeef ^ salt;
      let h2 = 0x41c6ce57 ^ salt;
      for (let i = 0; i < input.length; i++) {
        const ch = input.charCodeAt(i);
        h1 = Math.imul(h1 ^ ch, 2654435761);
        h2 = Math.imul(h2 ^ ch, 1597334677);
      }
      h1 = Math.imul(h1 ^ (h1 >>> 16), 2246822507);
      h1 ^= Math.imul(h2 ^ (h2 >>> 13), 3266489909);
      h2 = Math.imul(h2 ^ (h2 >>> 16), 2246822507);
      h2 ^= Math.imul(h1 ^ (h1 >>> 13), 3266489909);
      return 4294967296 * (2097151 & h2) + (h1 >>> 0);
    },
    currencyformat(value, currency = "USD") {
      return __vulcanVectorizeBinary(
        value,
        currency,
        (item, code) => {
          const number = __vulcanToNumber(item);
          if (number == null || code == null) {
            return null;
          }
          try {
            return new Intl.NumberFormat(undefined, {
              style: "currency",
              currency: String(code),
            }).format(number);
          } catch {
            return null;
          }
        },
        { rightVector: false }
      );
    },
    meta(value) {
      return __vulcanVectorizeUnary(value, (item) =>
        item == null ? null : __vulcanMeta(item)
      );
    },
  };
}

const __vulcanPrivateEval = globalThis.eval;
const __vulcanPrivateFunction = globalThis.Function;

// Dataview's Groupings.isGrouping: every entry exactly `{ key, rows }`.
function __vulcanIsGrouping(items) {
  return (
    items.length > 0 &&
    items.every(
      (entry) =>
        __vulcanIsPlainObject(entry) &&
        Object.keys(entry).length === 2 &&
        "key" in entry &&
        "rows" in entry
    )
  );
}

// A task list output; a task whose parent is also listed shows only
// beneath it.
function __vulcanEmitTaskList(items, groupByFile) {
  const lineKey = (item, line) => `${item?.path ?? ""}:${line}`;
  const present = new Set(items.map((item) => lineKey(item, item?.line)));
  const roots = items.filter(
    (item) => !(item && item.parent != null && present.has(lineKey(item, item.parent)))
  );
  __vulcan_emit(JSON.stringify({ kind: "task_list", tasks: roots.map(__vulcanPlain), group_by_file: !!groupByFile }));
}

// A dv.io path argument: a string, or a link's path.
function __vulcanIoPath(path, operation) {
  if (path instanceof Link) return path.path;
  if (typeof path === "string") return path;
  throw new Error(`dv.io.${operation} only handles string or link paths; was provided type '${typeof path}'.`);
}

// Dataview's renderErrorPre.
function __vulcanErrorBox(message) {
  const text = String(message);
  __vulcan_emit(
    JSON.stringify({ kind: "html", html: `<pre class="dataview dataview-error">${__vulcanEscapeHtml(text)}</pre>`, text })
  );
}

// What a dv.view() returned, rendered as Dataview's renderValue does with
// lists expanded.
function __vulcanRenderViewResult(result) {
  if (result instanceof VulcanNode) {
    dv.container.appendChild(result);
  } else if (result instanceof DataArray || Array.isArray(result)) {
    dv.list(result);
  } else if (result && typeof result === "object" && Object.getPrototypeOf(result) === Object.prototype) {
    dv.list(Object.entries(result).map(([key, value]) => `${key}: ${__vulcanValueToString(value)}`));
  } else {
    dv.span(__vulcanValueToString(result));
  }
}

const dv = {
  pages(source) {
    const { generation, set, pages } = __vulcanLazyPages(source);
    return new DataArray(pages.map((page) => __vulcanReviveSelectedPage(page, { generation, set })));
  },
  page(path) {
    const target = path instanceof Link ? path.path : path;
    // Lazy like dv.pages(): scripts often call dv.page() per link and read
    // one field, so the file's lists, tasks, links, and tags load on use.
    const { generation, set, page } = JSON.parse(__vulcan_lazy_page_json(target));
    // Dataview returns undefined, not null, for a missing page.
    return page == null ? undefined : __vulcanReviveSelectedPage(page, { generation, set });
  },
  current() {
    return __vulcanRevivePage(JSON.parse(__vulcan_current_json()));
  },
  pagePaths(source) {
    return new DataArray(__vulcanLazyPages(source).pages.map((page) => page.file.path));
  },
  // Dataview's query functions are asynchronous; `vault.query()` is the
  // synchronous equivalent.
  async query(dql, file, _settings) {
    const result = __vulcanQuerySync(dql, file);
    return result.successful
      ? { successful: true, value: __vulcanDataviewQueryResult(result.value, file ?? dv.currentFilePath) }
      : result;
  },
  async tryQuery(dql, file, _settings) {
    return __vulcanDataviewQueryResult(__vulcanTryQuerySync(dql, file), file ?? dv.currentFilePath);
  },
  async queryMarkdown(dql, file, settings) {
    const result = await dv.query(dql, file, settings);
    return result.successful
      ? { successful: true, value: __vulcanQueryResultMarkdown(result.value) }
      : result;
  },
  async tryQueryMarkdown(dql, file, settings) {
    return __vulcanQueryResultMarkdown(await dv.tryQuery(dql, file, settings));
  },
  async execute(dql) {
    const result = __vulcanTryQuerySync(dql);
    __vulcan_emit(JSON.stringify({ kind: "query", result }));
  },
  async executeJs(code) {
    return __vulcanPrivateEval(`(async () => {${code}\n})()`);
  },
  // Results come back typed as page fields are: dates, durations, and
  // links resolved from the current note.
  evaluate(expression, context) {
    const result = JSON.parse(
      __vulcan_evaluate_json(
        String(expression),
        context == null ? null : __vulcanSerialize(context)
      )
    );
    if (result.successful) {
      result.value = __vulcanReviveFieldValue(result.value, dv.currentFilePath);
    }
    return result;
  },
  tryEvaluate(expression, context) {
    const result = dv.evaluate(expression, context);
    if (!result.successful) {
      throw new Error(result.error);
    }
    return result.value;
  },
  table(headers, rows) {
    const normalizedRows = __vulcanAsArray(rows).map((row) => __vulcanAsArray(row).map(__vulcanRenderedValue));
    __vulcan_emit(JSON.stringify({ kind: "table", headers: __vulcanAsArray(headers).map(String), rows: normalizedRows }));
  },
  list(items) {
    __vulcan_emit(JSON.stringify({ kind: "list", items: __vulcanAsArray(items).map(__vulcanRenderedValue) }));
  },
  // As in Dataview, tasks are grouped by file unless `groupByFile` is
  // false, and a task whose parent is also listed shows only beneath it.
  // Tasks already grouped (`groupBy()`, at any depth) show their own
  // groups under <h4> headings, as Dataview's TaskGrouping shows them.
  taskList(tasks, groupByFile = true) {
    const items = __vulcanAsArray(tasks);
    if (__vulcanIsGrouping(items)) {
      const emitGroups = (groups) => {
        for (const group of groups) {
          dv.header(4, __vulcanValueToString(group.key));
          const rows = __vulcanAsArray(group.rows);
          if (__vulcanIsGrouping(rows)) emitGroups(rows);
          else __vulcanEmitTaskList(rows, false);
        }
      };
      emitGroups(items);
      return;
    }
    __vulcanEmitTaskList(items, groupByFile);
  },
  // Each returns the element it rendered into, as Dataview's do.
  paragraph(text, options) {
    return __vulcanRenderedElement("p", { kind: "paragraph" }, text, options);
  },
  header(level, text, options) {
    if (!["1", "2", "3", "4", "5", "6"].includes(String(level))) {
      throw new Error(`Unrecognized level '${level}' (expected 1, 2, 3, 4, 5, or 6)`);
    }
    const output = { kind: "header", level: Number(level) };
    return __vulcanRenderedElement(`h${Number(level)}`, output, text, options);
  },
  el(element, text, options) {
    return __vulcanRenderedElement(String(element), null, text, options);
  },
  span(text, options) {
    return __vulcanRenderedElement("span", { kind: "span" }, text, options);
  },
  container: new VulcanContainer(),
  // As Dataview's io API: paths or links, resolved beside the note first.
  io: {
    async load(path, originFile) {
      return __vulcan_load(__vulcanIoPath(path, "load"), originFile || null) ?? undefined;
    },
    async csv(path, originFile) {
      const rows = JSON.parse(__vulcan_csv_json(__vulcanIoPath(path, "csv"), originFile || null));
      if (rows === null) {
        const origin = originFile || dv.currentFilePath || "/";
        throw new Error(`Could not find CSV for path '${path}' (relative to origin '${origin}')`);
      }
      // As Dataview: text typed as frontmatter is, under each column's own
      // name and its canonical one.
      return new DataArray(
        rows.map((row) => {
          const typed = {};
          for (const [key, value] of Object.entries(row)) {
            const parsed = typeof value === "string" ? __vulcanParseFrontmatter(value) : value;
            typed[key] = parsed;
            typed[__vulcanCanonicalizeVarName(key)] = parsed;
          }
          return typed;
        })
      );
    },
    normalize(path, originFile) {
      return __vulcan_normalize(__vulcanIoPath(path, "normalize"), originFile || null);
    },
  },
  // Dataview runs a view as an async function when it uses `await`.
  // As Dataview: `name.js`, else `name/view.js`, found as a link from this
  // note, runs as a function of `dv` and `input`; what it returns renders,
  // and a missing view or a failure shows an error box in its place.
  async view(viewName, input) {
    const simplePath = `${viewName}.js`;
    const complexPath = `${viewName}/view.js`;
    const origin = dv.currentFilePath || null;
    // A link naming a folder resolves only to a file in that folder, never
    // to a namesake elsewhere (`missing/view.js` is not `views/card/view.js`).
    const resolve = (target) => {
      const path = __vulcan_resolve_link_path(target, origin);
      const wanted = target.replace(/^\/+/, "").toLowerCase();
      return path && (!wanted.includes("/") || `/${path.toLowerCase()}`.endsWith(`/${wanted}`)) ? path : null;
    };
    const simple = resolve(simplePath);
    const path = simple ?? resolve(complexPath);
    if (!path) {
      __vulcanErrorBox(`Dataview: custom view not found for '${simplePath}' or '${complexPath}'.`);
      return;
    }
    // As Dataview: a `name/view.js` view brings the optional `view.css`
    // beside it as a <style> in the container, taken out again if the view
    // fails.
    let style;
    if (simple === null) {
      const cssPath = resolve(`${viewName}/view.css`);
      if (cssPath) {
        const css = `${__vulcan_load_view(cssPath)}\n/*# sourceURL=${cssPath} */`;
        style = dv.container.createEl("style", { text: css, attr: { scope: " " } });
      }
    }
    let contents = __vulcan_load_view(path);
    if (contents.includes("await")) contents = "(async () => { " + contents + " })()";
    contents += `\n//# sourceURL=${path}`;
    const func = new __vulcanPrivateFunction("dv", "input", contents);
    try {
      const result = await Promise.resolve(func(dv, input));
      if (result) __vulcanRenderViewResult(result);
    } catch (error) {
      if (style) dv.container.removeChild(style);
      __vulcanErrorBox(`Dataview: Failed to execute view '${path}'.\n\n${error}`);
    }
  },
  array(raw) {
    return raw instanceof DataArray ? raw : new DataArray(__vulcanAsArray(raw));
  },
  isArray(raw) {
    return raw instanceof DataArray || Array.isArray(raw);
  },
  isDataArray(raw) {
    return raw instanceof DataArray;
  },
  // Dataview's date(): dates pass through, and strings may be the
  // shorthands `today`, `now`, `sow`, `end-of-month`, and so on. A link
  // gives the date in its display or path, or its note's `file.day`.
  date(input) {
    if (input == null) {
      return null;
    }
    if (input instanceof VulcanDateTime) {
      return input;
    }
    if (input instanceof Link) {
      return (
        __vulcanParseDataviewDate(input.display) ??
        __vulcanParseDataviewDate(input.path) ??
        dv.page(input)?.file?.day ??
        null
      );
    }
    if (typeof input === "string") {
      const shorthand = __vulcan_date_shorthand_millis(input.trim(), __vulcanLocalZone);
      if (shorthand != null) {
        return new VulcanDateTime(new Date(shorthand));
      }
      const parsed = __vulcanParseDataviewDate(input.trim());
      if (parsed !== null) {
        return parsed;
      }
    }
    const millis = __vulcan_date_millis(
      input instanceof Date ? input.toISOString() : String(input)
    );
    return millis == null ? null : new VulcanDateTime(new Date(millis));
  },
  // Dataview's dur(): `3 days`, `1h 30m`, `2 hours, 5 minutes`; an ISO
  // duration or Vulcan's duration text also works.
  duration(input) {
    return __vulcanVectorizeUnary(input, (item) => {
      if (item == null) {
        return null;
      }
      if (item instanceof VulcanDuration) {
        return item;
      }
      const text = String(item).trim();
      const parsed = __vulcanParseDuration(text) ?? VulcanDuration.fromISO(text);
      if (parsed !== null) {
        return parsed;
      }
      const millis = __vulcan_duration_millis(text);
      return millis == null ? null : VulcanDuration.fromMillis(millis);
    });
  },
  // Dataview's parse(): the inline-field grammar, so `2026-01-02`,
  // `3 days`, `[[Note]]`, `#tag`, `true`, `"text"`, and comma lists.
  parse(value) {
    return __vulcanParseInlineValue(value);
  },
  // Dataview's literal(): frontmatter typing for plain JS values.
  literal(value) {
    return __vulcanParseFrontmatter(value);
  },
  compare(left, right) {
    return __vulcan_compare(
      __vulcanSerializeComparable(left),
      __vulcanSerializeComparable(right)
    );
  },
  equal(left, right) {
    return __vulcan_equal(
      __vulcanSerializeComparable(left),
      __vulcanSerializeComparable(right)
    );
  },
  clone(value) {
    return __vulcanClone(value);
  },
  fileLink(path, embed = false, display = undefined) {
    return Link.file(path, embed, display);
  },
  sectionLink(path, section, embed = false, display = undefined) {
    return Link.header(path, section, embed, display);
  },
  blockLink(path, blockId, embed = false, display = undefined) {
    return Link.block(path, blockId, embed, display);
  },
  markdownTable(headers, values, _settings) {
    return __vulcanMarkdownTable(
      __vulcanAsArray(headers ?? []),
      __vulcanAsArray(values ?? []).map(__vulcanAsArray)
    );
  },
  markdownList(values, _settings) {
    return __vulcanMarkdownList(__vulcanAsArray(values ?? []), 0);
  },
  markdownTaskList(tasks, _settings) {
    return __vulcanMarkdownTaskList(__vulcanAsArray(tasks ?? []), 0);
  },
  currentFilePath: globalThis.__vulcan_current_file ?? "",
  func: null,
  luxon: {
    DateTime: VulcanDateTime,
    Duration: VulcanDuration,
    Interval: VulcanInterval,
  },
};

dv.func = buildDvFunctions(dv);
const __vulcanJsHelp = new Map();

function __vulcanRegisterHelp(target, text) {
  if (target != null && text) {
    __vulcanJsHelp.set(target, String(text).trim());
  }
}

function __vulcanHydrateAny(value) {
  if (Array.isArray(value)) {
    return value.map(__vulcanHydrateAny);
  }
  if (value && typeof value === "object" && value.file?.path) {
    return new Note(value);
  }
  return value;
}

function __vulcanHydrateRelationship(value) {
  if (!value || typeof value !== "object") {
    return value;
  }
  const hydrated = { ...value };
  if (hydrated.note?.file?.path) {
    hydrated.note = new Note(hydrated.note);
  }
  return hydrated;
}

class Note {
  constructor(data = {}) {
    this.__data = data ?? {};
    this.__details = null;
    return new Proxy(this, {
      get(target, prop, receiver) {
        if (prop in target) {
          const value = Reflect.get(target, prop, receiver);
          return typeof value === "function" ? value.bind(target) : value;
        }
        if (typeof prop === "string" && prop in target.__data) {
          return __vulcanHydrateAny(target.__data[prop]);
        }
        return undefined;
      },
      has(target, prop) {
        return prop in target || prop in target.__data;
      },
      ownKeys(target) {
        return Reflect.ownKeys(target.__data);
      },
      getOwnPropertyDescriptor(target, prop) {
        if (typeof prop === "string" && prop in target.__data) {
          return { configurable: true, enumerable: true };
        }
        return Object.getOwnPropertyDescriptor(target, prop);
      }
    });
  }

  __ensureDetails() {
    if (this.__details == null) {
      this.__details = JSON.parse(__vulcan_note_details_json(this.file.path));
      if (this.__details?.page && typeof this.__details.page === "object") {
        this.__data = { ...this.__data, ...this.__details.page };
      }
      if (this.__details?.file && typeof this.__details.file === "object") {
        this.__data.file = this.__details.file;
      }
    }
    return this.__details ?? {};
  }

  get file() {
    return this.__data.file ?? {};
  }

  get path() {
    return this.file.path ?? null;
  }

  get name() {
    return this.file.name ?? null;
  }

  get content() {
    return this.__ensureDetails().content ?? "";
  }

  get html() {
    return this.__ensureDetails().html ?? "";
  }

  get frontmatter() {
    return this.file.frontmatter ?? this.__ensureDetails().frontmatter ?? {};
  }

  get tags() {
    return this.file.tags ?? [];
  }

  get aliases() {
    return this.file.aliases ?? [];
  }

  get headings() {
    return this.__ensureDetails().headings ?? [];
  }

  get blocks() {
    return this.__ensureDetails().blocks ?? [];
  }

  outline() {
    return this.__ensureDetails().outline ?? { total_lines: 0, sections: [], block_refs: [] };
  }

  get tasks() {
    return this.file.tasks ?? [];
  }

  get dataview_fields() {
    return this.__ensureDetails().dataview_fields ?? [];
  }

  read(opts = {}) {
    return JSON.parse(
      __vulcan_note_read_json(this.file.path, JSON.stringify(__vulcanPlain(opts)))
    );
  }

  section(opts = {}) {
    return this.read(opts);
  }

  block(id) {
    return this.read({ block_ref: String(id) });
  }

  patch(find, replace, opts = {}) {
    return vault.patch(this.file.path, find, replace, opts);
  }

  append(text, opts = {}) {
    return vault.append(this.file.path, text, opts);
  }

  update(key, value) {
    return vault.update(this.file.path, key, value);
  }

  unset(key) {
    return vault.unset(this.file.path, key);
  }

  get properties() {
    const note = this;
    return {
      get(key) {
        return note.frontmatter?.[key] ?? note.__data?.[key] ?? null;
      },
      set(key, value) {
        return vault.update(note.file.path, key, value);
      },
      unset(key) {
        return vault.unset(note.file.path, key);
      },
      merge(values = {}) {
        let updated = note;
        for (const [key, value] of Object.entries(values ?? {})) {
          updated = vault.update(note.file.path, key, value);
        }
        return updated;
      },
    };
  }

  links() {
    return new DataArray(
      JSON.parse(__vulcan_note_links_json(this.file.path, "outgoing")).map(__vulcanHydrateRelationship)
    );
  }

  backlinks() {
    return new DataArray(
      JSON.parse(__vulcan_note_links_json(this.file.path, "incoming")).map(__vulcanHydrateRelationship)
    );
  }

  neighbors(depth = 1) {
    return new DataArray(
      JSON.parse(__vulcan_note_neighbors_json(this.file.path, Number(depth) || 1)).map(
        __vulcanHydrateAny
      )
    );
  }

  toJSON() {
    const merged = { ...this.__data };
    if (this.__details != null) {
      merged.content = this.__details.content ?? merged.content;
      merged.html = this.__details.html ?? merged.html;
      merged.frontmatter = this.__details.frontmatter ?? merged.frontmatter;
      merged.headings = this.__details.headings ?? merged.headings;
      merged.blocks = this.__details.blocks ?? merged.blocks;
      merged.outline = this.__details.outline ?? merged.outline;
      merged.dataview_fields = this.__details.dataview_fields ?? merged.dataview_fields;
    }
    return merged;
  }
}

function __vulcanNote(value) {
  return value == null ? null : new Note(value);
}

function __vulcanNotes(values) {
  return new DataArray(__vulcanAsArray(values).map(__vulcanNote));
}

function __vulcanMutation(kind, payload) {
  return JSON.parse(__vulcan_mutate_json(String(kind), JSON.stringify(__vulcanPlain(payload))));
}

function __vulcanGetPath(value) {
  if (value instanceof Note) {
    return value.file.path;
  }
  if (value && typeof value === "object" && value.file?.path) {
    return value.file.path;
  }
  return String(value);
}

function __vulcanUnifiedDiff(before, after, path = "content") {
  const beforeLines = String(before ?? "").split("\n");
  const afterLines = String(after ?? "").split("\n");
  if (beforeLines.length && beforeLines[beforeLines.length - 1] === "") beforeLines.pop();
  if (afterLines.length && afterLines[afterLines.length - 1] === "") afterLines.pop();
  const lines = [`--- ${path}`, `+++ ${path}`];
  const max = Math.max(beforeLines.length, afterLines.length);
  for (let index = 0; index < max; index += 1) {
    const left = beforeLines[index];
    const right = afterLines[index];
    if (left === right) {
      lines.push(` ${left ?? ""}`);
    } else {
      if (left !== undefined) lines.push(`-${left}`);
      if (right !== undefined) lines.push(`+${right}`);
    }
  }
  return lines.join("\n");
}

class VaultMutationPlan {
  constructor(opts = {}) {
    this.dryRun = !!(opts?.dry_run ?? opts?.dryRun);
    this.operations = [];
  }

  set(path, content, opts = {}) {
    this.operations.push({ kind: "set", path: __vulcanGetPath(path), content, opts });
    return this;
  }

  writeNote(path, content, opts = {}) {
    return this.set(path, content, opts);
  }

  create(path, opts = {}) {
    this.operations.push({ kind: "create", path: __vulcanGetPath(path), opts });
    return this;
  }

  append(path, text, opts = {}) {
    this.operations.push({ kind: "append", path: __vulcanGetPath(path), text, opts });
    return this;
  }

  appendNote(path, text, opts = {}) {
    return this.append(path, text, opts);
  }

  patch(path, find, replace, opts = {}) {
    this.operations.push({ kind: "patch", path: __vulcanGetPath(path), find, replace, opts });
    return this;
  }

  update(path, key, value) {
    this.operations.push({ kind: "update", path: __vulcanGetPath(path), key, value });
    return this;
  }

  unset(path, key) {
    this.operations.push({ kind: "unset", path: __vulcanGetPath(path), key });
    return this;
  }

  diff(path, before, after) {
    this.operations.push({ kind: "diff", path: __vulcanGetPath(path), before, after });
    return this;
  }

  preview() {
    const changedPaths = [...new Set(this.operations.map((op) => op.path).filter(Boolean))];
    return {
      ok: true,
      dry_run: true,
      applied: false,
      changed_paths: changedPaths,
      operations: this.operations.map(__vulcanPlain),
      diffs: this.operations
        .filter((op) => op.kind === "diff")
        .map((op) => ({ path: op.path, diff: __vulcanUnifiedDiff(op.before, op.after, op.path) })),
    };
  }

  apply() {
    if (this.dryRun) {
      return this.preview();
    }
    const results = [];
    vault.transaction(() => {
      for (const op of this.operations) {
        if (op.kind === "set") results.push(vault.set(op.path, op.content, op.opts));
        if (op.kind === "create") results.push(vault.create(op.path, op.opts));
        if (op.kind === "append") results.push(vault.append(op.path, op.text, op.opts));
        if (op.kind === "patch") results.push(vault.patch(op.path, op.find, op.replace, op.opts));
        if (op.kind === "update") results.push(vault.update(op.path, op.key, op.value));
        if (op.kind === "unset") results.push(vault.unset(op.path, op.key));
      }
    });
    const changedPaths = [...new Set(this.operations.map((op) => op.path).filter(Boolean))];
    return {
      ok: true,
      dry_run: false,
      applied: true,
      changed_paths: changedPaths,
      operations: this.operations.map(__vulcanPlain),
      results,
    };
  }

  result() {
    return this.apply();
  }
}

class VaultQueryBuilder {
  constructor() {
    this.source = "";
    this.filters = [];
    this.sorts = [];
    this.limitValue = null;
  }

  from(source) {
    this.source = String(source);
    return this;
  }

  tag(tag) {
    this.source = "#" + String(tag).replace(/^#/, "");
    return this;
  }

  path(path) {
    this.source = `"${String(path).replace(/"/g, '\\"')}"`;
    return this;
  }

  where(field, op, value) {
    const rendered = typeof value === "string" ? `"${value.replace(/"/g, '\\"')}"` : String(value);
    this.filters.push(`${field} ${op} ${rendered}`);
    return this;
  }

  sort(field, direction = "ASC") {
    this.sorts.push(`${field} ${String(direction).toUpperCase()}`);
    return this;
  }

  limit(value) {
    this.limitValue = Number(value);
    return this;
  }

  toString() {
    const parts = ["TABLE file.link"];
    if (this.source) parts.push("FROM", this.source);
    for (const filter of this.filters) parts.push("WHERE", filter);
    if (this.sorts.length) parts.push("SORT", this.sorts.join(", "));
    if (this.limitValue != null) parts.push("LIMIT", String(this.limitValue));
    return parts.join(" ");
  }

  run(opts = {}) {
    return vault.query(this.toString(), opts);
  }
}

class VaultSearchBuilder {
  constructor() {
    this.parts = [];
    this.limitValue = null;
  }

  text(value) {
    this.parts.push(String(value));
    return this;
  }

  tag(value) {
    this.parts.push(`tag:${String(value).replace(/^#/, "")}`);
    return this;
  }

  path(value) {
    this.parts.push(`path:${String(value)}`);
    return this;
  }

  limit(value) {
    this.limitValue = Number(value);
    return this;
  }

  toString() {
    return this.parts.join(" ").trim();
  }

  run(opts = {}) {
    return vault.search(this.toString(), { ...opts, limit: opts?.limit ?? this.limitValue });
  }
}

const vault = {
  note(path) {
    return __vulcanNote(JSON.parse(__vulcan_page_json(path)));
  },
  notes(source) {
    return __vulcanNotes(JSON.parse(__vulcan_pages_json(source)));
  },
  query(dql, opts = {}) {
    if (dql == null) {
      return new VaultQueryBuilder();
    }
    return __vulcanTryQuerySync(dql, opts?.file ?? null);
  },
  search(query, opts = {}) {
    if (query == null) {
      return new VaultSearchBuilder();
    }
    return JSON.parse(__vulcan_search_json(String(query), opts?.limit ?? null));
  },
  diffText(before, after, opts = {}) {
    return __vulcanUnifiedDiff(before, after, opts?.path ?? "content");
  },
  mutation(opts = {}) {
    return new VaultMutationPlan(opts);
  },
  plan(opts = {}) {
    return new VaultMutationPlan(opts);
  },
  withLock(_paths, callback) {
    return callback();
  },
  set(path, content, opts = {}) {
    return __vulcanNote(
      __vulcanMutation("set", {
        path,
        content,
        preserveFrontmatter: !!(opts?.preserveFrontmatter ?? opts?.noFrontmatter),
      }).note
    );
  },
  create(path, opts = {}) {
    // A string is the content, as in `vault.set(path, content)`.
    const options = typeof opts === "string" ? { content: opts } : opts;
    return __vulcanNote(
      __vulcanMutation("create", {
        path,
        content: options?.content ?? "",
        frontmatter: options?.frontmatter ?? null,
      }).note
    );
  },
  append(path, text, opts = {}) {
    return __vulcanNote(
      __vulcanMutation("append", {
        path,
        text,
        heading: opts?.heading ?? null,
        prepend: !!opts?.prepend,
      }).note
    );
  },
  patch(path, find, replace, opts = {}) {
    const regex = find instanceof RegExp;
    const response = __vulcanMutation("patch", {
      path,
      find: regex ? find.source : String(find),
      replace,
      regex,
      replaceAll: !!opts?.all,
    });
    return response.note ? __vulcanNote(response.note) : response;
  },
  update(path, key, value) {
    return __vulcanNote(
      __vulcanMutation("update", { path, key, value }).note
    );
  },
  unset(path, key) {
    return __vulcanNote(
      __vulcanMutation("unset", { path, key }).note
    );
  },
  inbox(text) {
    return __vulcanMutation("inbox", { text });
  },
  transaction(callback) {
    __vulcan_tx_begin();
    const tx = {
      set: (...args) => vault.set(...args),
      create: (...args) => vault.create(...args),
      append: (...args) => vault.append(...args),
      patch: (...args) => vault.patch(...args),
      update: (...args) => vault.update(...args),
      unset: (...args) => vault.unset(...args),
      inbox: (...args) => vault.inbox(...args),
      daily: {
        append: (...args) => vault.daily.append(...args),
      },
      refactor: null,
    };
    tx.refactor = vault.refactor;
    try {
      const result = callback(tx);
      __vulcan_tx_commit();
      return result;
    } catch (error) {
      __vulcan_tx_rollback();
      throw error;
    }
  },
  refactor: {
    renameAlias(note, oldAlias, newAlias) {
      return __vulcanMutation("refactor.renameAlias", {
        note,
        oldAlias,
        newAlias,
      });
    },
    renameHeading(note, oldHeading, newHeading) {
      return __vulcanMutation("refactor.renameHeading", {
        note,
        oldHeading,
        newHeading,
      });
    },
    renameBlockRef(note, oldBlockId, newBlockId) {
      return __vulcanMutation("refactor.renameBlockRef", {
        note,
        oldBlockId,
        newBlockId,
      });
    },
    renameProperty(oldKey, newKey) {
      return __vulcanMutation("refactor.renameProperty", { oldKey, newKey });
    },
    mergeTags(fromTag, toTag) {
      return __vulcanMutation("refactor.mergeTags", { fromTag, toTag });
    },
    move(source, destination) {
      return __vulcanMutation("refactor.move", { source, destination });
    },
  },
  graph: {
    shortestPath(from, to) {
      return JSON.parse(__vulcan_graph_path_json(String(from), String(to)));
    },
    hubs(opts = {}) {
      return JSON.parse(__vulcan_graph_hubs_json(opts?.limit ?? null));
    },
    components(opts = {}) {
      return JSON.parse(__vulcan_graph_components_json(opts?.limit ?? null));
    },
    deadEnds(opts = {}) {
      return JSON.parse(__vulcan_graph_dead_ends_json(opts?.limit ?? null));
    },
  },
  daily: {
    today() {
      return __vulcanNote(JSON.parse(__vulcan_vault_daily_json(__vulcan_today())));
    },
    path(date = "today") {
      return __vulcan_daily_path(String(date));
    },
    get(date) {
      return __vulcanNote(JSON.parse(__vulcan_vault_daily_json(String(date))));
    },
    range(from, to) {
      return __vulcanNotes(JSON.parse(__vulcan_vault_daily_range_json(String(from), String(to))));
    },
    append(text, opts = {}) {
      return __vulcanNote(
        __vulcanMutation("daily.append", {
          text,
          heading: opts?.heading ?? null,
          date: opts?.date ?? null,
        }).note
      );
    },
  },
  events(options = {}) {
    return new DataArray(
      JSON.parse(__vulcan_vault_events_json(options?.from ?? null, options?.to ?? null))
    );
  },
};

function __vulcanPermissionCheck(action, path = null) {
  return JSON.parse(__vulcan_permission_check_json(String(action), path == null ? null : String(path)));
}

const vulcan = {
  permissions() {
    const summary = JSON.parse(__vulcan_permissions_json());
    summary.canRead = (path) => __vulcanPermissionCheck("read", path).allowed;
    summary.canWrite = (path) => __vulcanPermissionCheck("write", path).allowed;
    summary.canRefactor = (path) => __vulcanPermissionCheck("refactor", path).allowed;
    summary.can = (capability, path = null) => __vulcanPermissionCheck(capability, path).allowed;
    return summary;
  },
  date: {
    today() {
      return __vulcan_today();
    },
    parse(input) {
      const millis = __vulcan_date_millis(String(input));
      return millis == null ? null : new VulcanDateTime(new Date(millis));
    },
    format(input, format = "yyyy-MM-dd") {
      if (input instanceof VulcanDateTime) {
        return input.toFormat(String(format));
      }
      const millis = __vulcan_date_millis(String(input));
      return millis == null ? null : __vulcan_format_date(millis, String(format));
    },
  },
  dataTemplate: {
    render(template, data = null) {
      const json = JSON.stringify(__vulcanPlain(data ?? null));
      return JSON.parse(__vulcan_data_template_render_json(String(template), json));
    },
  },
  tempDir() {
    const files = new Map();
    return {
      writeJson(path, value) {
        files.set(String(path), JSON.stringify(__vulcanPlain(value), null, 2));
        return String(path);
      },
      writeText(path, value) {
        files.set(String(path), String(value));
        return String(path);
      },
      readText(path) {
        return files.get(String(path)) ?? null;
      },
      readJson(path) {
        const value = files.get(String(path));
        return value == null ? null : JSON.parse(value);
      },
      list() {
        return Array.from(files.keys());
      },
    };
  },
};

class ToolResultBuilder {
  constructor(ok = true) {
    this.payload = { ok };
  }

  summary(text) {
    this.payload.summary = String(text);
    return this;
  }

  changedPath(path) {
    if (!this.payload.changed_paths) this.payload.changed_paths = [];
    this.payload.changed_paths.push(String(path));
    return this;
  }

  diff(diff) {
    if (!this.payload.diffs) this.payload.diffs = [];
    this.payload.diffs.push(diff);
    return this;
  }

  data(value) {
    this.payload.data = value;
    return this;
  }

  error(code, message, details = undefined) {
    this.payload.ok = false;
    this.payload.error = { code: String(code), message: String(message) };
    if (details !== undefined) this.payload.error.details = details;
    return this;
  }

  ok(value = undefined) {
    if (value && typeof value === "object") {
      Object.assign(this.payload, value);
    }
    return this.payload;
  }
}

const tool = {
  input(defaults = {}) {
    return { ...defaults, ...(globalThis.input ?? {}) };
  },
  boolean(name, fallback = false) {
    const value = (globalThis.input ?? {})[name];
    return value == null ? !!fallback : !!value;
  },
  result() {
    return new ToolResultBuilder(true);
  },
  ok(value = {}) {
    return new ToolResultBuilder(true).ok(value);
  },
  error(code, message, details = undefined) {
    return new ToolResultBuilder(false).error(code, message, details).ok();
  },
  progress(message, data = {}) {
    __vulcan_emit(JSON.stringify({ kind: "paragraph", text: String(message) }));
    return { kind: "progress", message: String(message), data };
  },
  notice(message, data = {}) {
    __vulcan_emit(JSON.stringify({ kind: "paragraph", text: String(message) }));
    return { kind: "notice", message: String(message), data };
  },
  config(defaults = {}) {
    return { ...defaults };
  },
  audit(event = {}) {
    return { kind: "audit", ...__vulcanPlain(event) };
  },
  output(value) {
    return value;
  },
  confirm(request = {}) {
    throw new Error("tool.confirm() requires an interactive approval-capable host");
  },
  idempotencyKey(value = globalThis.input ?? {}) {
    return JSON.stringify(__vulcanPlain(value));
  },
};

const web = {
  search(query, opts = {}) {
    return JSON.parse(
      __vulcan_web_search_json(String(query), opts?.limit ?? null)
    );
  },
  fetch(url, opts = {}) {
    return JSON.parse(__vulcan_web_fetch_json(String(url), opts?.mode ?? "markdown"));
  },
};

// Scripts and the REPL print console output. A rendered note does not
// show it, as Obsidian sends it to the developer console.
function __vulcanConsoleWrite(...args) {
  if (globalThis.__vulcan_rendering) {
    return;
  }
  __vulcan_emit(JSON.stringify({
    kind: "paragraph",
    text: args.map((value) => __vulcanRenderScalar(value)).join(" ")
  }));
}

const console = {
  log: __vulcanConsoleWrite,
  info: __vulcanConsoleWrite,
  warn: __vulcanConsoleWrite,
  error: __vulcanConsoleWrite,
  debug: __vulcanConsoleWrite,
};

const tools = {
  list() {
    return JSON.parse(__vulcan_tools_list_json());
  },
  get(name) {
    return JSON.parse(__vulcan_tools_get_json(String(name)));
  },
  call(name, input = {}, opts = undefined) {
    return JSON.parse(
      __vulcan_tools_call_json(
        String(name),
        JSON.stringify(input),
        JSON.stringify(opts ?? null)
      )
    );
  },
  callChecked(name, input = {}, opts = undefined) {
    const result = tools.call(name, input, opts);
    if (result && typeof result === "object") {
      Object.defineProperty(result, "expect", {
        enumerable: false,
        value(path) {
          const value = String(path)
            .split(".")
            .filter(Boolean)
            .reduce((current, key) => current?.[key], result);
          if (value === undefined || value === null) {
            throw new Error(`tools.callChecked(${name}) missing expected path: ${path}`);
          }
          return value;
        },
      });
    }
    return result;
  },
};

function __vulcanSkillToolName(skillName, commandId) {
  const normalize = (value) => String(value)
    .replace(/[^A-Za-z0-9]+/g, "_")
    .replace(/^_+|_+$/g, "")
    .toLowerCase();
  return "skill_" + normalize(skillName) + "_" + normalize(commandId);
}

const skills = {
  list() {
    return tools.list().filter((tool) => String(tool.name ?? "").startsWith("skill_"));
  },
  get(name) {
    return tools.get(String(name));
  },
  commands(skillName = undefined) {
    const prefix = skillName == null ? "skill_" : "skill_" + __vulcanSkillToolName(skillName, "").slice(6);
    return skills.list().filter((tool) => String(tool.name ?? "").startsWith(prefix));
  },
  run(skillName, commandId, input = {}, opts = undefined) {
    return tools.call(__vulcanSkillToolName(skillName, commandId), input, opts);
  },
};

const host = {
  exec(argv, opts = {}) {
    return JSON.parse(
      __vulcan_host_exec_json(JSON.stringify(argv), JSON.stringify(opts ?? null))
    );
  },
  shell(command, opts = {}) {
    return JSON.parse(
      __vulcan_host_shell_json(String(command), JSON.stringify(opts ?? null))
    );
  },
};

function help(obj) {
  if (obj === undefined) {
    return [
      "Vulcan JS Runtime — available globals:",
      "  vault    — note reading, writing, search, graph, daily notes",
      "  vulcan   — permission, date, and scratch helpers",
      "  dv       — Dataview-compatible query API (dv.pages, dv.table, etc.)",
      "  tools    — registry-backed skill command tools (tools.list, tools.get, tools.call)",
      "  tool     — custom-tool input, result, progress, and audit helpers",
      "  host     — permission-gated host process execution (host.exec, host.shell)",
      "  web      — external web search and fetch (requires --sandbox net)",
      "  console  — console.log() for output",
      "  app      — Obsidian API compatibility stub (app.vault.*)",
      "  _        — last successful result",
      "  _error   — last error message",
      "",
      "Usage: help(vault), help(vulcan.permissions), help(tool.result), etc.",
    ].join("\n");
  }
  if (typeof obj === "function" && !__vulcanJsHelp.has(obj)) {
    const name = obj.name || "this function";
    return 'Tip: "' + name + '" is a function — did you mean ' + name + '() ?';
  }
  return __vulcanJsHelp.get(obj) ?? "No help available for this object.";
}

__vulcanRegisterHelp(
  vault.note,
  `vault.note(path: string): Note

Resolve one note and return a rich Note object.

Parameters:
  path - Vault-relative path, filename, or alias-like note identifier.

Example:
  vault.note("Projects/Alpha").content  // raw markdown from disk

Note properties:
  note.content       - raw markdown source
  note.html          - rendered HTML using Vulcan's markdown pipeline
  note.outline()     - section and block outline with semantic ids and line spans
  note.read(opts)    - partial note read using heading/section/block/line/match selectors
  note.section(opts) - alias for note.read(opts)
  note.properties.*  - frontmatter get/set/unset/merge helpers

See also: vault.notes(), vault.query()`
);
__vulcanRegisterHelp(
  vault.notes,
  `vault.notes(source?: string): DataArray<Note>

Return note collections compatible with DataArray chaining.

Parameters:
  source - Optional Dataview-style source selector such as a folder or tag filter.

Example:
  vault.notes('"Projects"').where((note) => note.status === "active").limit(5)

See also: vault.note(), vault.query()`
);
__vulcanRegisterHelp(
  vault.query,
  `vault.query(dql?: string, opts?: { file?: string }): QueryResult | QueryBuilder

Run one DQL query against the indexed vault, or call without arguments to build one.

Parameters:
  dql  - Query DSL string.
  opts - Optional execution settings such as the current file context.

Example:
  vault.query('TABLE status FROM "Projects"')
  vault.query().path("Projects").where("status", "=", "active").limit(5).run()

See also: vault.notes(), vault.search()`
);
__vulcanRegisterHelp(
  vault.search,
  `vault.search(query?: string, opts?: { limit?: number }): SearchReport | SearchBuilder

Run indexed full-text search, or call without arguments to build one.

Parameters:
  query - Search text or phrase.
  opts  - Optional result controls such as limit.

Example:
  vault.search("Alpha", { limit: 3 })
  vault.search().text("Alpha").path("Projects").limit(3).run()

See also: vault.notes(), vault.query()`
);
__vulcanRegisterHelp(
  vault.plan,
  `vault.plan(opts?: { dry_run?: boolean }): MutationPlan

Build a reusable mutation plan for custom tools. Dry-run plans return changed_paths,
operations, and explicit diffs without writing files.

Example:
  vault.plan({ dry_run: input.dry_run }).append("Daily.md", "- [ ] Review").result()

See also: vault.mutation(), tool.result(), vulcan.permissions()`
);
__vulcanRegisterHelp(vault.mutation, __vulcanJsHelp.get(vault.plan));
__vulcanRegisterHelp(
  vault.diffText,
  `vault.diffText(before: string, after: string, opts?: { path?: string }): string

Return a small unified diff string suitable for dry-run output.

Example:
  vault.diffText(oldText, newText, { path: "Scratch.md" })`
);
__vulcanRegisterHelp(
  vault.graph.shortestPath,
  `vault.graph.shortestPath(from: string, to: string): GraphPathReport

Return the shortest resolved path between two notes.

Parameters:
  from - Source note identifier.
  to   - Destination note identifier.

Example:
  vault.graph.shortestPath("Dashboard", "Projects/Beta")

See also: vault.note().neighbors(), vault.graph.hubs()`
);
__vulcanRegisterHelp(
  vault.daily.today,
  `vault.daily.today(): Note

Return today's daily note, enriched with parsed periodic events.

Example:
  vault.daily.today().events

See also: vault.daily.get(), vault.events()`
);
__vulcanRegisterHelp(
  vault.daily.append,
  `vault.daily.append(text: string, opts?: { heading?: string, date?: string }): Note

Append text to a daily note. Requires --sandbox fs or higher.

Parameters:
  text - Markdown text to append.
  opts - Optional heading target and explicit date override.

Example:
  vault.daily.append("- [ ] Review plan", { heading: "Tasks", date: "2026-04-01" })

See also: vault.append(), vault.daily.today()`
);
__vulcanRegisterHelp(
  vault.daily.path,
  `vault.daily.path(date?: string): string

Resolve a daily note path using the vault's periodic-note configuration.

Example:
  vault.daily.path("2026-04-01")`
);
__vulcanRegisterHelp(
  vault.events,
  `vault.events(opts?: { from?: string, to?: string }): DataArray<Event>

Aggregate periodic events across daily notes.

Parameters:
  opts - Optional date window bounds in YYYY-MM-DD form.

Example:
  vault.events({ from: "2026-04-01", to: "2026-04-07" })

See also: vault.daily.range(), vault.daily.today()`
);
__vulcanRegisterHelp(
  vault.set,
  `vault.set(path: string, content: string, opts?: { preserveFrontmatter?: boolean }): Note

Replace note contents. Requires --sandbox fs or higher.

Parameters:
  path    - Target note path.
  content - Complete replacement markdown body.
  opts    - Optional flags such as preserveFrontmatter.

Example:
  vault.set("Scratch", '# Scratch\\n\\nUpdated body')

See also: vault.create(), vault.patch()`
);
__vulcanRegisterHelp(
  vault.create,
  `vault.create(path: string, opts?: string | { content?: string, frontmatter?: object }): Note

Create a new note and return it as a Note object. Requires --sandbox fs or higher.

Parameters:
  path - Target note path.
  opts - The new note's content as a string, or optional content and frontmatter fields.

Example:
  vault.create("Projects/New", { frontmatter: { status: "draft" } })

See also: vault.set(), vault.transaction()`
);
__vulcanRegisterHelp(
  vault.append,
  `vault.append(path: string, text: string, opts?: { heading?: string, prepend?: boolean }): Note

Append or prepend text in one note. Requires --sandbox fs or higher.

Parameters:
  path - Target note path.
  text - Markdown snippet to insert.
  opts - Optional heading target or prepend flag.

Example:
  vault.append("Scratch", "- item", { heading: "Log" })

See also: vault.patch(), vault.daily.append()`
);
__vulcanRegisterHelp(
  vault.patch,
  `vault.patch(path: string, find: string | RegExp, replace: string, opts?: { all?: boolean }): Note

Patch one note. Regex patterns use the JS RegExp source. Requires --sandbox fs or higher.

Parameters:
  path    - Target note path.
  find    - Literal string or JS RegExp.
  replace - Replacement text.
  opts    - Optional all=true for multi-match replacement.

Example:
  vault.patch("Scratch", /TODO/g, "DONE", { all: true })

See also: vault.set(), vault.update()`
);
__vulcanRegisterHelp(
  vault.update,
  `vault.update(path: string, key: string, value: unknown): Note

Set one frontmatter property. Requires --sandbox fs or higher.

Parameters:
  path  - Target note path.
  key   - Frontmatter key.
  value - New serialized property value.

Example:
  vault.update("Scratch", "status", "active")

See also: vault.unset(), vault.transaction()`
);
__vulcanRegisterHelp(
  vault.unset,
  `vault.unset(path: string, key: string): Note

Remove one frontmatter property. Requires --sandbox fs or higher.

Parameters:
  path - Target note path.
  key  - Frontmatter key to remove.

Example:
  vault.unset("Scratch", "status")

See also: vault.update(), vault.transaction()`
);
__vulcanRegisterHelp(
  vault.transaction,
  `vault.transaction(fn: (tx) => unknown): unknown

Run several fs mutations with rollback on JS exceptions. Notes open in
the web editor are saved first and held until the transaction ends.

Parameters:
  fn - Callback that receives transactional mutation helpers.

Example:
  vault.transaction((tx) => { const note = tx.create("Scratch"); tx.append("Index", "- [[" + note.name + "]]"); })

See also: vault.create(), vault.update(), vault.daily.append()`
);
__vulcanRegisterHelp(
  web.search,
  `web.search(query: string, opts?: { limit?: number }): WebSearchReport

Run external web search via the configured backend. Requires --sandbox net or higher.

Parameters:
  query - Search text.
  opts  - Optional result controls such as limit.

Example:
  web.search("Alpha release notes", { limit: 3 })

See also: web.fetch(), vault.search()`
);
__vulcanRegisterHelp(
  web.fetch,
  `web.fetch(url: string, opts?: { mode?: "markdown" | "html" | "raw" }): WebFetchReport

Fetch one URL through Vulcan's web client. Requires --sandbox net or higher.

Parameters:
  url  - Absolute URL to fetch.
  opts - Optional fetch mode.

Example:
  web.fetch("https://example.com", { mode: "markdown" })

See also: web.search(), vault.transaction()`
);

__vulcanRegisterHelp(
  tools.list,
  `tools.list(): Array<CustomTool>

List visible exposed skill command tools with metadata such as description, sandbox, and
callability.

Example:
  tools.list().map((tool) => tool.name)

See also: tools.get(), tools.call()`
);
__vulcanRegisterHelp(
  tools.get,
  `tools.get(name: string): CustomTool

Read one exposed skill command tool definition, including static metadata and the Markdown documentation body.

Parameters:
  name - Tool name, directory name, or manifest path.

Example:
  tools.get("summarize_meeting").body

See also: tools.list(), tools.call()`
);
__vulcanRegisterHelp(
  tools.call,
  `tools.call(name: string, input?: object, opts?: object): unknown

Invoke one exposed skill command tool with validated JSON input.

Parameters:
  name  - Tool name to execute.
  input - Optional JSON-serializable input object; defaults to {}.
  opts  - Reserved for future call options.

Returns:
  The tool's JSON result, or { result, text } when the called tool provided a human fallback.

Notes:
  Nested tool calls preserve the current permission ceiling.
  Recursive tool-call loops are rejected, with a maximum nested depth of 8.

Example:
  tools.call("summarize_meeting", { note: "Meetings/Weekly.md" })

See also: tools.list(), tools.get()`
);
__vulcanRegisterHelp(
  tools.callChecked,
  `tools.callChecked(name: string, input?: object, opts?: object): object

Call a registered tool and attach expect(path) for checked composition.

Example:
  const result = tools.callChecked("task-create", { text: "Call Alex" });
  const id = result.expect("task.id");

See also: tools.call(), skills.run()`
);
__vulcanRegisterHelp(
  vault,
  `vault — Vulcan vault API

Available methods and namespaces:
  vault.note(path)       — resolve one note
  vault.notes(source?)   — query a note collection (DataArray)
  vault.query(dql)       — run a DQL query string, or build one with vault.query()
  vault.search(q, opts?) — full-text search, or build one with vault.search()
  vault.graph.*          — link graph traversal (shortestPath, hubs, deadEnds, etc.)
  vault.daily.*          — periodic/daily note helpers (today, get, range, append)
  vault.plan(opts)       — collect dry-run/apply mutation plans for custom tools
  vault.diffText(a, b)   — produce a small unified diff
  vault.create(path, ...) — create a new note
  vault.set(path, ...)   — overwrite a note
  vault.append(path, ...) — append content to a note
  vault.patch(path, ...)  — patch frontmatter properties
  vault.update(path, ...) — update matching content
  vault.unset(path, ...)  — remove frontmatter properties
  vault.transaction(fn)   — run multiple mutations atomically
  vault.refactor.*        — rename and reorganize helpers

Use help(vault.note), help(vault.search), etc. for details on each method.`
);

__vulcanRegisterHelp(
  vulcan.permissions,
  `vulcan.permissions(): PermissionSummary

Return the active permission profile summary with canRead(path), canWrite(path),
canRefactor(path), and can(capability, resource?) helpers.

Example:
  if (!vulcan.permissions().canWrite("Daily/")) return tool.error("permission_denied", "Cannot write daily notes");`
);
__vulcanRegisterHelp(
  vulcan.dataTemplate.render,
  `vulcan.dataTemplate.render(template: string, data?: object): DataTemplateReport

Render a data template (the Knap language) over data and return the report:
{ language, language_commit, output, errors, warnings }. The render is pure: it
reads no files, so it works at every sandbox tier, under the vault's
[data_templates] limits.

Example:
  const report = vulcan.dataTemplate.render("# {{ title }}", { title: "Hello" });
  if (report.errors.length === 0) vault.create("Hello.md", report.output);`
);
__vulcanRegisterHelp(
  vulcan.date.today,
  `vulcan.date.today(): string

Return today's date string using Vulcan's runtime date policy.

See also: vulcan.date.parse(), vault.daily.path()`
);
__vulcanRegisterHelp(
  tool.result,
  `tool.result(): ToolResultBuilder

Build a standard custom-tool result with summary, changed_paths, diffs, data, or error fields.

Example:
  return tool.result().summary("Updated note").changedPath("Daily.md").data({ count: 1 }).ok();`
);
__vulcanRegisterHelp(
  tool.input,
  `tool.input(defaults?: object): object

Return the validated custom-tool input merged over optional defaults.

Example:
  const input = tool.input({ dry_run: true });`
);
__vulcanRegisterHelp(
  tool.progress,
  `tool.progress(message: string, data?: object): object

Emit a progress message for CLI/MCP-capable hosts and return a structured progress object.

Example:
  tool.progress("Scanning notes", { current: 10, total: 200 });`
);

__vulcanRegisterHelp(
  dv,
  `dv — Dataview-compatible JS API

  dv.current()             — metadata for the current note
  dv.page(path)            — single page metadata object
  dv.pages(source?)        — DataArray of all pages (filterable)
  dv.table(headers, rows)  — render a table output
  dv.list(items)           — render a bullet list
  dv.taskList(tasks, group?) — render a task list
  dv.paragraph(text)       — render a text paragraph
  dv.header(level, text)   — render a heading (level 1-6)
  dv.span(text)            — render inline text
  dv.el(tag, text, attrs?) — render an arbitrary HTML element
  dv.pagePaths(source?)    — DataArray of matching page paths
  await dv.query(dql)      — run DQL, resolving to { successful, value | error } with
                             Dataview's { type, values, headers? } result
  await dv.tryQuery(dql)   — run DQL, resolving to the result or rejecting
  await dv.queryMarkdown(dql) — run DQL, resolving to rendered Markdown
  dv.execute(dql)          — run a DQL query and emit its output
  dv.evaluate(expr, ctx?)  — evaluate a Dataview expression ({ successful, value })
  dv.tryEvaluate(expr, ctx?) — evaluate a Dataview expression, throwing on failure
  dv.markdownTable(headers, rows) — render rows as Markdown table text
  dv.markdownList(values)  — render values as Markdown list text
  await dv.io.csv(path)    — load a CSV file as DataArray
  await dv.io.load(path)   — load a file as raw text
  await dv.view(name, input) — run name.js or name/view.js with dv and input
  dv.func.*                — DataviewJS utility functions (date, duration, etc.)
  dv.luxon.*               — Luxon DateTime and Duration classes

Use dv.pages('#tag') or dv.pages('"Folder"') to filter.`
);

__vulcanRegisterHelp(
  tools,
  `tools — Exposed skill command tool registry

  tools.list()             — list visible skill command tools
  tools.get(name)          — read one tool definition plus documentation body
  tools.call(name, input?) — invoke one skill command tool with validated JSON input
  tools.callChecked(name, input?) — call a tool and assert expected result paths

Use help(tools.call) for execution details and nested-call limits.`
);

__vulcanRegisterHelp(
  skills,
  `skills — Agent Skills-compatible command registry

  skills.list()                    — list projected skill-command tools
  skills.get(toolName)             — read one projected skill-command tool definition
  skills.commands(skillName?)      — list commands, optionally scoped to one skill
  skills.run(skill, command, input?) — invoke a skill command via the shared tool registry

Skill commands are permission-checked like tools.call() and use names such as
skill_daily_review_prepare_day on tool surfaces.`
);

__vulcanRegisterHelp(
  host.exec,
  `host.exec(argv: string[], opts?: { cwd?: string, env?: object, timeout_ms?: number, max_output_bytes?: number }): HostProcessReport

Run one local command without shell parsing.

Parameters:
  argv             - Explicit argument vector. argv[0] is the program to execute.
  opts.cwd         - Optional working directory relative to the current script file or vault root.
  opts.env         - Optional environment overrides. null removes one inherited variable.
  opts.timeout_ms  - Optional tighter timeout cap for this subprocess.
  opts.max_output_bytes - Optional per-stream stdout/stderr capture cap.

Returns:
  A structured process report with success, exit_code, stdout, stderr, truncation flags, and
  duration_ms.

Permissions:
  Requires execute access under the active permission profile.
  The effective timeout is capped by the surrounding JS runtime timeout.

Example:
  host.exec(["git", "status", "--short"], { cwd: "." })

See also: host.shell(), tools.call()`
);
__vulcanRegisterHelp(
  host.shell,
  `host.shell(command: string, opts?: { cwd?: string, env?: object, timeout_ms?: number, max_output_bytes?: number }): HostProcessReport

Run one local command string through the configured shell.

Parameters:
  command          - Shell command string.
  opts.cwd         - Optional working directory relative to the current script file or vault root.
  opts.env         - Optional environment overrides. null removes one inherited variable.
  opts.timeout_ms  - Optional tighter timeout cap for this subprocess.
  opts.max_output_bytes - Optional per-stream stdout/stderr capture cap.

Permissions:
  Requires shell access under the active permission profile.
  This is higher risk than host.exec() because shell parsing and expansion are involved.

Example:
  host.shell("git status --short", { cwd: "." })

See also: host.exec(), help(host)`
);
__vulcanRegisterHelp(
  host,
  `host — Permission-gated host process execution

  host.exec(argv, opts?)     — execute one argument vector without a shell
  host.shell(command, opts?) — execute one shell command string

Prefer host.exec() whenever argument-vector execution is sufficient.
Use help(host.exec) or help(host.shell) for timeout, cwd, and output details.`
);

__vulcanRegisterHelp(
  web,
  `web — External web access (requires --sandbox net)

  web.search(query, opts?)  — search using the configured web backend
  web.fetch(url, opts?)     — fetch and convert a URL to markdown/html/raw

Use help(web.search) or help(web.fetch) for parameter details.`
);

__vulcanRegisterHelp(
  console,
  `console — REPL output helpers

  console.log(...args)   — print space-joined text output`
);

// Obsidian API compatibility stub
const app = {
  vault: {
    getName() {
      return __vulcan_vault_name_json();
    },
    getMarkdownFiles() {
      return JSON.parse(__vulcan_pages_json(null)).map((page) => ({
        path: page.file?.path ?? page.path ?? "",
        name: page.file?.name ?? page.name ?? "",
        basename: page.file?.name ?? page.name ?? "",
        extension: "md",
        stat: { mtime: __vulcanInstantMillis(page.file?.mtime) ?? 0, ctime: 0, size: 0 },
      }));
    },
    read(file) {
      const path = typeof file === "string" ? file : (file?.path ?? String(file));
      return vault.note(path).content;
    },
    modify(file, content) {
      const path = typeof file === "string" ? file : (file?.path ?? String(file));
      vault.set(path, { content });
    },
    getAbstractFileByPath(path) {
      try {
        const note = vault.note(path);
        if (note) {
          return { path: note.path, name: note.file?.name ?? path, basename: note.file?.name ?? path, extension: "md" };
        }
        return null;
      } catch (_) {
        return null;
      }
    },
  },
  workspace: new Proxy({}, {
    get(_, prop) {
      throw new Error(
        "app.workspace is not supported in Vulcan — use vault.* instead. Accessed: app.workspace." + String(prop)
      );
    },
  }),
  metadataCache: new Proxy({}, {
    get(_, prop) {
      throw new Error(
        "app.metadataCache is not supported in Vulcan — use vault.query() or vault.notes() instead. Accessed: app.metadataCache." + String(prop)
      );
    },
  }),
};

__vulcanRegisterHelp(
  app,
  `app — Obsidian API compatibility stub

  app.vault.getName()                    — vault root folder name
  app.vault.getMarkdownFiles()           — all notes as TFile-like objects
  app.vault.read(file)                   — read note content (path string or TFile)
  app.vault.modify(file, content)        — overwrite note content
  app.vault.getAbstractFileByPath(path)  — resolve path to TFile-like object

Note: app.workspace and app.metadataCache throw descriptive errors.
Prefer vault.* over app.vault.* for full Vulcan-native functionality.`
);

globalThis.dv = dv;
// As Dataview's block preamble (`const dataview = this; const dv = this;`).
globalThis.dataview = dv;
// Obsidian exposes Moment.js as a global; it loads on first use.
Object.defineProperty(globalThis, "moment", {
  configurable: true,
  get() {
    delete globalThis.moment;
    __vulcan_load_moment();
    return globalThis.moment;
  },
  set(value) {
    Object.defineProperty(globalThis, "moment", {
      value,
      writable: true,
      configurable: true,
      enumerable: true,
    });
  },
});
globalThis.document = __vulcanDocument;
globalThis.activeDocument = __vulcanDocument;
globalThis.createEl = (tag, options, callback) => {
  const element = __vulcanCreateEl(tag, options);
  if (typeof callback === "function") callback(element);
  return element;
};
globalThis.createDiv = (options, callback) => globalThis.createEl("div", options, callback);
globalThis.createSpan = (options, callback) => globalThis.createEl("span", options, callback);
globalThis.createFragment = (callback) => {
  const fragment = new VulcanFragment();
  if (typeof callback === "function") callback(fragment);
  return fragment;
};
// Calendar and contact sources: device-local replicas of remote
// calendars, task lists and address books, read through the profile's
// `sources` scopes. Results carry `reproducible: false`.
function __vulcanPim(method, args) {
  return JSON.parse(__vulcan_pim_json(method, JSON.stringify(args ?? {})));
}
vault.calendar = {
  sources() {
    return __vulcanPim("calendar.sources", {});
  },
  agenda(opts = {}) {
    return __vulcanPim("calendar.agenda", opts ?? {});
  },
  events(opts = {}) {
    return __vulcanPim("calendar.events", opts ?? {});
  },
  event(source, uid, recurrenceId = null) {
    return __vulcanPim("calendar.event", { source: source ?? null, uid, recurrenceId });
  },
  free(opts = {}) {
    return __vulcanPim("calendar.free", opts ?? {});
  },
  tasks(opts = {}) {
    return __vulcanPim("calendar.tasks", opts ?? {});
  },
  materialize(source, uid, recurrenceId = null, opts = {}) {
    return __vulcanPim("calendar.materialize", {
      source: source ?? null,
      uid,
      recurrenceId,
      path: opts?.path ?? null,
      template: opts?.template ?? null,
    });
  },
};
vault.contacts = {
  search(text = "", opts = {}) {
    return __vulcanPim("contacts.search", { ...(opts ?? {}), text: String(text ?? "") });
  },
  get(source, uid) {
    return __vulcanPim("contacts.get", { source: source ?? null, uid });
  },
  forNote(note, opts = {}) {
    const path = note instanceof Link ? note.path : note?.file?.path ?? note?.path ?? String(note);
    return __vulcanPim("contacts.forNote", { ...(opts ?? {}), path });
  },
};
// `dv.calendar(opts)` and `dv.contacts(text)` return DataArrays of
// occurrences and contacts; the `vault.calendar` and `vault.contacts`
// functions hang off them too.
dv.calendar = Object.assign(
  (opts = {}) => new DataArray(vault.calendar.agenda(opts).occurrences),
  vault.calendar
);
dv.contacts = Object.assign(
  (text = "", opts = {}) => new DataArray(vault.contacts.search(text, opts).contacts),
  vault.contacts
);
__vulcanRegisterHelp(
  vault.calendar.agenda,
  `vault.calendar.agenda(opts?: { from?: string, to?: string, zone?: string, sources?: string[] }): Agenda

The events of the calendar sources the profile reads in a window (default today plus 7 days),
with the open tasks of task lists due in it. Reads device-local replicas; reproducible: false.

Example:
  vault.calendar.agenda({ from: "2026-12-01", to: "2026-12-08" }).occurrences

See also: vault.calendar.free(), vault.calendar.tasks(), dv.calendar()`
);
__vulcanRegisterHelp(
  vault.calendar.free,
  `vault.calendar.free(opts?: { minutes?: number, from?: string, to?: string, zone?: string, dayStart?: string, dayEnd?: string, allDayBusy?: boolean, sources?: string[] }): Free

Open slots of at least \`minutes\` (default 30) over the merged agenda.

Example:
  vault.calendar.free({ minutes: 60, dayStart: "09:00", dayEnd: "17:00" }).slots`
);
__vulcanRegisterHelp(
  vault.contacts.search,
  `vault.contacts.search(text: string, opts?: { source?: string, limit?: number }): { contacts }

Contacts whose name, nickname, organization or email contains text, or whose phone has its digits.

See also: vault.contacts.get(), vault.contacts.forNote(), dv.contacts()`
);
globalThis.vault = vault;
globalThis.tools = tools;
globalThis.skills = skills;
globalThis.host = host;
globalThis.web = web;
globalThis.console = console;
globalThis.help = help;
globalThis.app = app;
globalThis._ = undefined;
globalThis._error = undefined;
"##;

    pub fn evaluate_dataview_js(
        paths: &VaultPaths,
        source: &str,
        current_file: Option<&str>,
    ) -> Result<DataviewJsResult, DataviewJsError> {
        evaluate_dataview_js_with_options(
            paths,
            source,
            current_file,
            DataviewJsEvalOptions::default(),
        )
    }

    pub fn evaluate_dataview_js_with_options(
        paths: &VaultPaths,
        source: &str,
        current_file: Option<&str>,
        options: DataviewJsEvalOptions,
    ) -> Result<DataviewJsResult, DataviewJsError> {
        DataviewJsSession::new(paths, current_file, options)?.evaluate(source)
    }

    pub fn evaluate_dataview_js_query(
        paths: &VaultPaths,
        source: &str,
        current_file: Option<&str>,
    ) -> Result<DataviewJsResult, DataviewJsError> {
        evaluate_dataview_js(paths, source, current_file)
    }

    impl DataviewJsSession {
        #[allow(clippy::needless_pass_by_value, clippy::too_many_lines)]
        pub fn new(
            paths: &VaultPaths,
            current_file: Option<&str>,
            options: DataviewJsEvalOptions,
        ) -> Result<Self, DataviewJsError> {
            let loaded_config = load_vault_config(paths).config;
            if !loaded_config.dataview.enable_dataview_js {
                return Err(DataviewJsError::Disabled);
            }

            let permission_selection = if let Some(selection) = options.resolved_permissions.clone()
            {
                Some(selection)
            } else {
                options
                    .permission_profile
                    .as_deref()
                    .map(|profile| resolve_permission_profile(paths, Some(profile)))
                    .transpose()
                    .map_err(|error| DataviewJsError::Message(error.to_string()))?
            };
            let permissions = permission_selection.map(|selection| {
                if options.disable_policy_hooks {
                    ProfilePermissionGuard::without_policy_hooks(paths, selection)
                } else {
                    ProfilePermissionGuard::new(paths, selection)
                }
            });
            let load = || load_scoped_note_index(paths, permissions.as_ref());
            let (note_index, retired_note_indexes) = match options.universe.as_ref() {
                // An explicitly resolved profile has no name to compare.
                Some(universe) if options.resolved_permissions.is_none() => universe.share(
                    UniverseScope {
                        vault_root: paths.vault_root().to_path_buf(),
                        permission_profile: options.permission_profile.clone(),
                        policy_hooks: !options.disable_policy_hooks,
                    },
                    load,
                )?,
                _ => own_universe(load()?),
            };
            let sandbox = options
                .sandbox
                .unwrap_or(loaded_config.js_runtime.default_sandbox);
            // `execute` governs host processes (design document, "Host
            // process execution"). The sandboxed tiers reach the vault only
            // through profile-checked APIs and run under the profile's
            // JavaScript limits; only `none`, which lifts those limits and
            // can start processes, needs it up front.
            if sandbox == JsRuntimeSandbox::None {
                if let Some(permissions) = permissions.as_ref() {
                    permissions
                        .check_execute()
                        .map_err(|error| DataviewJsError::Message(error.to_string()))?;
                }
            }
            let timeout = effective_timeout(
                &loaded_config,
                sandbox,
                options.timeout,
                permissions.as_ref(),
            )?;
            if timeout.is_some_and(|timeout| timeout.is_zero()) {
                return Err(DataviewJsError::Message(
                    "DataviewJS timeout must be greater than 0ms".to_string(),
                ));
            }
            let state = Arc::new(JsEvalState {
                paths: paths.clone(),
                current_file: current_file.map(ToOwned::to_owned),
                note_index,
                retired_note_indexes,
                own_page_sets: Mutex::new(Vec::new()),
                periodic_config: loaded_config.periodic.clone(),
                inbox_config: loaded_config.inbox.clone(),
                web_config: loaded_config.web.clone(),
                data_templates_config: loaded_config.data_templates.clone(),
                shell_path: loaded_config.templates.shell_path.clone(),
                sandbox,
                permissions,
                deterministic_static: options.deterministic_static,
                read_only: options.read_only,
                link_resolution: loaded_config.link_resolution,
                spaces: SpaceContext {
                    scopes: crate::silverbullet::SpaceScopes::from_config(&loaded_config),
                    paths: paths.clone(),
                },
                runtime_timeout: timeout,
                transaction: Mutex::new(None),
                tool_registry: options.tool_registry,
                mutation_committer: options.mutation_committer,
                granted_host_commands: options.granted_host_commands,
            });
            let outputs = Arc::new(Mutex::new(Vec::new()));
            let runtime =
                Runtime::new().map_err(|error| DataviewJsError::Message(error.to_string()))?;
            if sandbox_uses_resource_limits(sandbox) {
                runtime.set_memory_limit(runtime_memory_limit_bytes(
                    &loaded_config.js_runtime,
                    state.permissions.as_ref(),
                ));
                runtime.set_max_stack_size(crate::resource_limits::quickjs_stack_bytes(
                    runtime_stack_limit_bytes(
                        &loaded_config.js_runtime,
                        state.permissions.as_ref(),
                    ),
                ));
            }
            let timeout_description =
                timeout.map_or_else(|| "no limit".to_string(), format_timeout);

            let context = Context::full(&runtime)
                .map_err(|error| DataviewJsError::Message(error.to_string()))?;
            runtime.set_host_promise_rejection_tracker(Some(Box::new(
                |ctx, promise, reason, handled| {
                    if let Ok(track) = ctx
                        .globals()
                        .get::<_, rquickjs::Function>("__vulcanTrackRejection")
                    {
                        let _ = track.call::<_, ()>((promise, reason, handled));
                    }
                },
            )));
            context.with(|ctx| -> Result<(), DataviewJsError> {
                install_dataview_globals(ctx.clone(), Arc::clone(&state), Arc::clone(&outputs))?;
                ctx.globals()
                    .set(
                        "__vulcan_dataview_settings_json",
                        serde_json::json!({
                            "defaultDateFormat": loaded_config.dataview.default_date_format,
                            "defaultDateTimeFormat":
                                loaded_config.dataview.default_datetime_format,
                            "localZone": crate::expression::value::DataviewTimeZone::resolve_local(
                                loaded_config.dataview.timezone.as_deref(),
                            )
                            .name(),
                        })
                        .to_string(),
                    )
                    .map_err(|error| DataviewJsError::Message(error.to_string()))?;
                ctx.eval::<(), _>(DATAVIEW_JS_PRELUDE)
                    .catch(&ctx)
                    .map_err(|error| map_caught_runtime_error(&error, &timeout_description))?;
                if loaded_config.customjs.is_configured() {
                    install_customjs(
                        &ctx,
                        &state,
                        loaded_config.customjs.clone(),
                        &timeout_description,
                    )?;
                }
                Ok(())
            })?;

            Ok(Self {
                runtime,
                context,
                outputs,
                timeout,
            })
        }

        pub fn evaluate(&self, source: &str) -> Result<DataviewJsResult, DataviewJsError> {
            self.evaluate_with_mode(source, true)
        }

        /// Evaluate `source` as non-strict global code, as Dataview runs a
        /// note's scripts: assigning an undeclared name (`test = 3`) creates
        /// a global that later evaluations in this session can read.
        pub fn evaluate_sloppy(&self, source: &str) -> Result<DataviewJsResult, DataviewJsError> {
            self.evaluate_with_mode(source, false)
        }

        /// Evaluate a `dataviewjs` block non-strictly as a function called
        /// with `this` = `dv`, as Dataview runs each block: its declarations
        /// stay local, while plain assignments (`fmt = (x) => …`) reach the
        /// session's shared scope.
        ///
        /// A block that uses `await` runs as an async function, as Dataview
        /// runs every block, so `await cJS()` and `await dv.io.load()` work;
        /// a rejection is rethrown once the session has drained its jobs.
        pub fn evaluate_block(&self, source: &str) -> Result<DataviewJsResult, DataviewJsError> {
            // The opening shares the first line so error line numbers match.
            if !uses_await(source) {
                return self.evaluate_with_mode(
                    &format!("(function () {{{source}\n}}).call(globalThis.dv);"),
                    false,
                );
            }
            let mut result = self.evaluate_with_mode(
                &format!(
                    "globalThis.__vulcanBlockError = undefined; \
                     (async function () {{{source}\n}}).call(globalThis.dv)\
                     .catch((error) => {{ globalThis.__vulcanBlockError = error; }}); undefined"
                ),
                false,
            )?;
            let settled = self.evaluate_with_mode(
                "if (globalThis.__vulcanBlockError !== undefined) { \
                 const error = globalThis.__vulcanBlockError; \
                 globalThis.__vulcanBlockError = undefined; throw error; }",
                false,
            )?;
            result.outputs.extend(settled.outputs);
            Ok(result)
        }

        /// Run `body` as the body of an async function and return what it
        /// returned (awaited), as JSON; `None` for `undefined`. Hosts that
        /// run scripts with their own globals, such as Meta Bind JS views
        /// and buttons, declare them at the top of `body`.
        pub fn evaluate_async_function(
            &self,
            body: &str,
        ) -> Result<Option<Value>, DataviewJsError> {
            self.evaluate_with_mode(
                &format!(
                    "globalThis.__vulcanFnResult = undefined; globalThis.__vulcanFnError = undefined; \
                     (async () => {{{body}\n}})().then(\
                     (value) => {{ globalThis.__vulcanFnResult = {{ value }}; }}, \
                     (error) => {{ globalThis.__vulcanFnError = error; }}); undefined"
                ),
                false,
            )?;
            Ok(self
                .evaluate_with_mode(
                    "(() => { const error = globalThis.__vulcanFnError; \
                     const result = globalThis.__vulcanFnResult; \
                     globalThis.__vulcanFnError = undefined; \
                     globalThis.__vulcanFnResult = undefined; \
                     if (error !== undefined) throw error; \
                     return result === undefined ? undefined : result.value; })()",
                    false,
                )?
                .value)
        }

        fn evaluate_with_mode(
            &self,
            source: &str,
            strict: bool,
        ) -> Result<DataviewJsResult, DataviewJsError> {
            {
                let mut outputs = self.outputs.lock().map_err(|_| {
                    DataviewJsError::Message("DataviewJS output lock poisoned".to_string())
                })?;
                outputs.clear();
            }

            let timeout_description = self
                .timeout
                .map_or_else(|| "no limit".to_string(), format_timeout);
            if let Some(timeout) = self.timeout {
                let deadline = Instant::now();
                self.runtime
                    .set_interrupt_handler(Some(Box::new(move || deadline.elapsed() >= timeout)));
            } else {
                self.runtime.set_interrupt_handler(None);
            }

            let eval_result = self
                .context
                .with(|ctx| evaluate_value(&ctx, source, strict, &timeout_description));
            let drain_result = drain_pending_jobs(&self.context, &timeout_description);
            self.runtime.set_interrupt_handler(None);
            drain_result?;
            let value = match eval_result? {
                EvaluatedValue::Ready(value) => value,
                EvaluatedValue::Awaiting => self
                    .context
                    .with(|ctx| take_awaited_value(&ctx, &timeout_description))?,
            };
            // A promise rejected with no handler fails the evaluation, as an
            // uncaught exception would, instead of vanishing.
            self.context.with(|ctx| {
                ctx.eval::<(), _>("__vulcanThrowUnhandledRejection()")
                    .catch(&ctx)
                    .map_err(|error| map_caught_runtime_error(&error, &timeout_description))
            })?;
            let container_nodes = self.context.with(|ctx| {
                ctx.eval::<String, _>("__vulcanTakeContainerNodes()")
                    .catch(&ctx)
                    .map_err(|error| map_caught_runtime_error(&error, &timeout_description))
            })?;
            let mut outputs = self.outputs.lock().map_err(|_| {
                DataviewJsError::Message("DataviewJS output lock poisoned".to_string())
            })?;
            fill_container_outputs(&mut outputs, &container_nodes);

            Ok(DataviewJsResult {
                outputs: outputs.clone(),
                value,
            })
        }
    }

    /// Bring the outputs made from `dv.container`'s children up to date,
    /// from the prelude's `__vulcanTakeContainerNodes()`: an attached node's
    /// final HTML, a rendered element's new text, or nothing for one taken
    /// off the container.
    fn fill_container_outputs(outputs: &mut [DataviewJsOutput], updates_json: &str) {
        #[derive(Deserialize)]
        struct ContainerUpdate {
            index: usize,
            html: Option<String>,
            text: Option<String>,
            #[serde(default)]
            removed: bool,
        }
        let updates: Vec<ContainerUpdate> = serde_json::from_str(updates_json).unwrap_or_default();
        for update in updates {
            let Some(output) = outputs.get_mut(update.index) else {
                continue;
            };
            if update.removed {
                *output = DataviewJsOutput::Html {
                    html: String::new(),
                    text: String::new(),
                };
                continue;
            }
            match (output, update.html, update.text) {
                (DataviewJsOutput::Html { html, text }, Some(new_html), new_text) => {
                    *html = new_html;
                    *text = new_text.unwrap_or_default();
                }
                (
                    DataviewJsOutput::Paragraph { text }
                    | DataviewJsOutput::Header { text, .. }
                    | DataviewJsOutput::Span { text }
                    | DataviewJsOutput::Element { text, .. },
                    None,
                    Some(new_text),
                ) => *text = new_text,
                // New text replaces the value.
                (output @ DataviewJsOutput::ValueElement { .. }, None, Some(new_text)) => {
                    if let DataviewJsOutput::ValueElement { element, attrs, .. } = output {
                        *output = DataviewJsOutput::Element {
                            element: std::mem::take(element),
                            text: new_text,
                            attrs: std::mem::take(attrs),
                        };
                    }
                }
                (
                    output @ (DataviewJsOutput::Paragraph { .. }
                    | DataviewJsOutput::Header { .. }
                    | DataviewJsOutput::Span { .. }
                    | DataviewJsOutput::Element { .. }
                    | DataviewJsOutput::ValueElement { .. }),
                    Some(html),
                    text,
                ) => {
                    *output = DataviewJsOutput::Html {
                        html,
                        text: text.unwrap_or_default(),
                    };
                }
                _ => {}
            }
        }
    }

    /// Define `customJS`, `cJS()`, and `forceLoadCustomJS()`. The class
    /// files are read, through the session's read permissions, only when a
    /// script first uses them.
    fn install_customjs(
        ctx: &Ctx<'_>,
        state: &Arc<JsEvalState>,
        config: crate::config::CustomJsConfig,
        timeout_description: &str,
    ) -> Result<(), DataviewJsError> {
        let sources_state = Arc::clone(state);
        ctx.globals()
            .set(
                "__vulcan_customjs_sources",
                Func::from(move |ctx: Ctx<'_>| {
                    let guard = sources_state
                        .permissions
                        .as_ref()
                        .map(|guard| guard as &dyn crate::permissions::PermissionGuard);
                    let sources = crate::customjs::load_customjs_sources(
                        &sources_state.paths,
                        &config,
                        guard,
                    );
                    to_json_string(&ctx, sources)
                }),
            )
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;
        ctx.eval::<(), _>(CUSTOMJS_PRELUDE)
            .catch(ctx)
            .map_err(|error| map_caught_runtime_error(&error, timeout_description))
    }

    use crate::customjs::CUSTOMJS_PRELUDE;

    /// Whether `source` contains `await` as a word, so its block needs an
    /// async function. A mention in a string or comment only costs the
    /// block its completion value, which blocks with output never show.
    fn uses_await(source: &str) -> bool {
        source.match_indices("await").any(|(index, _)| {
            let word_char = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
            let before = source[..index].chars().next_back();
            let after = source[index + "await".len()..].chars().next();
            !before.is_some_and(word_char) && !after.is_some_and(word_char)
        })
    }

    #[allow(clippy::needless_pass_by_value, clippy::too_many_lines)]
    fn install_dataview_globals(
        ctx: Ctx<'_>,
        state: Arc<JsEvalState>,
        outputs: Arc<Mutex<Vec<DataviewJsOutput>>>,
    ) -> Result<(), DataviewJsError> {
        let globals = ctx.globals();

        globals
            .set("__vulcan_deterministic_static", state.deterministic_static)
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;
        globals
            .set("__vulcan_recording", crate::render_inputs::capturing())
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;
        globals
            .set(
                "__vulcan_record_time",
                Func::from(|| {
                    crate::render_inputs::record_clock(crate::render_inputs::ClockRead::Time);
                }),
            )
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;
        globals
            .set(
                "__vulcan_record_random",
                Func::from(|| crate::render_inputs::record_unrepeatable("Math.random()")),
            )
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;
        globals
            .set("__vulcan_rendering", state.read_only)
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;
        globals
            .set("__vulcan_current_file", state.current_file.clone())
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;

        globals
            .set(
                "__vulcan_emit",
                // Returns the output's index, which `dv.container` uses to
                // update it when the script finishes.
                Func::from(move |ctx: Ctx<'_>, json: String| {
                    let output: DataviewJsOutput = parse_json_string(&ctx, &json)?;
                    let mut outputs = outputs.lock().map_err(|_| {
                        Exception::throw_message(&ctx, "DataviewJS output lock poisoned")
                    })?;
                    outputs.push(output);
                    Ok::<usize, rquickjs::Error>(outputs.len() - 1)
                }),
            )
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;

        let pages_state = Arc::clone(&state);
        globals
            .set(
                "__vulcan_pages_json",
                Func::from(move |ctx: Ctx<'_>, source: Option<String>| {
                    with_note_index(
                        &pages_state,
                        &ctx,
                        |note_index| select_pages(&pages_state, note_index, source.as_deref()),
                        |note_index, selected| {
                            to_json_string(
                                &ctx,
                                pages_for_paths(
                                    note_index,
                                    &selected,
                                    Some(pages_state.paths.vault_root()),
                                ),
                            )
                        },
                    )
                }),
            )
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;

        let lazy_pages_state = Arc::clone(&state);
        globals
            .set(
                "__vulcan_lazy_pages_json",
                Func::from(move |ctx: Ctx<'_>, source: Option<String>| {
                    let mut note_index = lazy_pages_state.note_index.lock().map_err(|_| {
                        Exception::throw_message(&ctx, "DataviewJS note index lock poisoned")
                    })?;
                    let (_, selected) =
                        select_pages(&lazy_pages_state, &note_index, source.as_deref())
                            .map_err(|error| Exception::throw_message(&ctx, &error.to_string()))?;
                    let json = serde_json::to_string(&LazyPagesJson {
                        generation: note_index.generation,
                        set: note_index.page_sets.len(),
                        notes: lazy_page_notes(&note_index, &selected),
                    })
                    .map_err(|error| Exception::throw_message(&ctx, &error.to_string()))?;
                    crate::work_counters::record_json(json.len());
                    note_index.page_sets.push(selected);
                    record_page_set(&lazy_pages_state, &mut note_index);
                    Ok::<_, rquickjs::Error>(json)
                }),
            )
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;

        let single_lazy_state = Arc::clone(&state);
        globals
            .set(
                "__vulcan_lazy_page_json",
                Func::from(move |ctx: Ctx<'_>, path: String| {
                    let mut note_index = single_lazy_state.note_index.lock().map_err(|_| {
                        Exception::throw_message(&ctx, "DataviewJS note index lock poisoned")
                    })?;
                    let resolved = match indexed_page_path(&note_index, &path) {
                        Some(resolved) => resolved,
                        None => resolve_page_path(&single_lazy_state.paths, &path)
                            .map_err(|error| Exception::throw_message(&ctx, &error.to_string()))?,
                    };
                    // Dataview has pages for Markdown notes only.
                    let page = crate::paths::has_markdown_extension(&resolved)
                        .then(|| {
                            lazy_pages_for_paths(&note_index, std::slice::from_ref(&resolved)).pop()
                        })
                        .flatten();
                    let Some(page) = page else {
                        return to_json_string(&ctx, serde_json::json!({ "page": null }));
                    };
                    note_index.page_sets.push(vec![resolved]);
                    record_page_set(&single_lazy_state, &mut note_index);
                    to_json_string(
                        &ctx,
                        serde_json::json!({
                            "generation": note_index.generation,
                            "set": note_index.page_sets.len() - 1,
                            "page": page,
                        }),
                    )
                }),
            )
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;

        let page_field_state = Arc::clone(&state);
        globals
            .set(
                "__vulcan_page_file_field_json",
                Func::from(
                    move |ctx: Ctx<'_>,
                          generation: usize,
                          set: usize,
                          path: String,
                          key: String| {
                        read_lazy_page_field(&page_field_state, generation, set, &path, &key)
                            .map_err(|error| Exception::throw_message(&ctx, &error.to_string()))
                            .and_then(|field| match field {
                                LazyField::Json(json) => {
                                    crate::work_counters::record_json(json.len());
                                    Ok(json)
                                }
                                LazyField::Value(value) => to_json_string(&ctx, value),
                            })
                    },
                ),
            )
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;

        let single_page_state = Arc::clone(&state);
        globals
            .set(
                "__vulcan_page_json",
                Func::from(move |ctx: Ctx<'_>, path: String| {
                    with_note_index(
                        &single_page_state,
                        &ctx,
                        |note_index| {
                            let resolved = match indexed_page_path(note_index, &path) {
                                Some(resolved) => resolved,
                                None => resolve_page_path(&single_page_state.paths, &path)?,
                            };
                            Ok((IndexNeed::Paths(vec![resolved.clone()]), resolved))
                        },
                        |note_index, resolved| {
                            to_json_string(
                                &ctx,
                                note_index
                                    .note(&resolved)
                                    .filter(|_| crate::paths::has_markdown_extension(&resolved))
                                    .map_or(Value::Null, |note| {
                                        page_object(
                                            note,
                                            Some(single_page_state.paths.vault_root()),
                                        )
                                    }),
                            )
                        },
                    )
                }),
            )
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;

        let current_state = Arc::clone(&state);
        globals
            .set(
                "__vulcan_load_moment",
                Func::from(|ctx: Ctx<'_>| -> rquickjs::Result<()> {
                    // Moment's UMD wrapper assigns `this.moment` globally.
                    ctx.eval::<(), _>(crate::MOMENT_JS)
                }),
            )
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;
        globals
            .set(
                "__vulcan_current_json",
                Func::from(move |ctx: Ctx<'_>| {
                    with_note_index(
                        &current_state,
                        &ctx,
                        |_| {
                            Ok((
                                IndexNeed::Paths(
                                    current_state.current_file.iter().cloned().collect(),
                                ),
                                (),
                            ))
                        },
                        |note_index, ()| {
                            let note_index = &note_index.notes;
                            to_json_string(
                                &ctx,
                                current_state
                                    .current_file
                                    .as_deref()
                                    .map(|path| {
                                        page_object_by_reference(
                                            &current_state.paths,
                                            note_index,
                                            path,
                                        )
                                    })
                                    .transpose()
                                    .map_err(|error| {
                                        Exception::throw_message(&ctx, &error.to_string())
                                    })?
                                    .unwrap_or(Value::Null),
                            )
                        },
                    )
                }),
            )
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;

        let note_details_state = Arc::clone(&state);
        globals
            .set(
                "__vulcan_note_details_json",
                Func::from(move |ctx: Ctx<'_>, path: String| {
                    with_note_index(
                        &note_details_state,
                        &ctx,
                        |_| Ok((IndexNeed::All, ())),
                        |note_index, ()| {
                            let note_index = &note_index.notes;
                            to_json_string(
                                &ctx,
                                load_note_details(&note_details_state, note_index, &path).map_err(
                                    |error| Exception::throw_message(&ctx, &error.to_string()),
                                )?,
                            )
                        },
                    )
                }),
            )
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;

        let note_read_state = Arc::clone(&state);
        globals
            .set(
                "__vulcan_note_read_json",
                Func::from(move |ctx: Ctx<'_>, path: String, options_json: String| {
                    let options = parse_json_string::<crate::NoteReadOptions>(&ctx, &options_json)?;
                    with_note_index(
                        &note_read_state,
                        &ctx,
                        |_| Ok((IndexNeed::Nothing, ())),
                        |_note_index, ()| {
                            to_json_string(
                                &ctx,
                                read_note_selection(&note_read_state, &path, &options).map_err(
                                    |error| Exception::throw_message(&ctx, &error.to_string()),
                                )?,
                            )
                        },
                    )
                }),
            )
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;

        let note_links_state = Arc::clone(&state);
        globals
            .set(
                "__vulcan_note_links_json",
                Func::from(move |ctx: Ctx<'_>, path: String, direction: String| {
                    with_note_index(
                        &note_links_state,
                        &ctx,
                        |_| Ok((IndexNeed::All, ())),
                        |note_index, ()| {
                            let note_index = &note_index.notes;
                            to_json_string(
                                &ctx,
                                load_note_relationships(
                                    &note_links_state.paths,
                                    note_index,
                                    &path,
                                    &direction,
                                    note_links_state.permissions.as_ref(),
                                )
                                .map_err(|error| {
                                    Exception::throw_message(&ctx, &error.to_string())
                                })?,
                            )
                        },
                    )
                }),
            )
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;

        let note_neighbors_state = Arc::clone(&state);
        globals
            .set(
                "__vulcan_note_neighbors_json",
                Func::from(move |ctx: Ctx<'_>, path: String, depth: i32| {
                    with_note_index(
                        &note_neighbors_state,
                        &ctx,
                        |_| Ok((IndexNeed::All, ())),
                        |note_index, ()| {
                            let note_index = &note_index.notes;
                            to_json_string(
                                &ctx,
                                load_note_neighbors(
                                    &note_neighbors_state.paths,
                                    note_index,
                                    &path,
                                    depth,
                                    note_neighbors_state.permissions.as_ref(),
                                )
                                .map_err(|error| {
                                    Exception::throw_message(&ctx, &error.to_string())
                                })?,
                            )
                        },
                    )
                }),
            )
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;

        let shorthand_state = Arc::clone(&state);
        globals
            .set(
                "__vulcan_date_shorthand_millis",
                Func::from(move |ctx: Ctx<'_>, name: String, zone: String| {
                    // On the wall clock of the script's local zone, as DQL
                    // reads `date(today)`.
                    let now = crate::current_utc_timestamp_ms();
                    let zone = crate::expression::value::DataviewTimeZone::parse_zone(&zone)
                        .unwrap_or_default();
                    let Some(millis) = crate::expression::functions::date_shortcut_value(
                        &name,
                        zone.localize_utc_ms(now),
                    ) else {
                        return Ok(None);
                    };
                    if shorthand_state.deterministic_static {
                        return Err(Exception::throw_message(
                            &ctx,
                            &static_mode_time_denied(&format!("dv.date(\"{name}\")")).to_string(),
                        ));
                    }
                    // Every shorthand but `now` names a day.
                    crate::render_inputs::record_clock(if name == "now" {
                        crate::render_inputs::ClockRead::Time
                    } else {
                        crate::render_inputs::ClockRead::Date
                    });
                    Ok::<Option<i64>, rquickjs::Error>(Some(millis))
                }),
            )
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;

        globals
            .set(
                "__vulcan_zone_offset",
                Func::from(|zone: String, millis: f64, wall: bool| {
                    // The offset in minutes of `zone` at an instant, or at a
                    // wall-clock time when `wall` is set; null for a zone
                    // Luxon would not know.
                    let zone = crate::expression::value::DataviewTimeZone::parse_zone(&zone)?;
                    if !millis.is_finite() {
                        return None;
                    }
                    #[allow(clippy::cast_possible_truncation)]
                    let millis = millis as i64;
                    let offset = if wall {
                        zone.offset_ms_for_wall(millis)
                    } else {
                        zone.offset_ms_at(millis)
                    };
                    i32::try_from(offset / 60_000).ok()
                }),
            )
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;

        let today_state = Arc::clone(&state);
        globals
            .set(
                "__vulcan_today",
                Func::from(move |ctx: Ctx<'_>| {
                    current_today(&today_state, "vault.daily.today()")
                        .map_err(|error| Exception::throw_message(&ctx, &error.to_string()))
                }),
            )
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;

        let vault_daily_state = Arc::clone(&state);
        globals
            .set(
                "__vulcan_vault_daily_json",
                Func::from(move |ctx: Ctx<'_>, date: String| {
                    with_note_index(
                        &vault_daily_state,
                        &ctx,
                        |_| Ok((IndexNeed::All, ())),
                        |note_index, ()| {
                            let note_index = &note_index.notes;
                            to_json_string(
                                &ctx,
                                load_daily_page_object(
                                    &vault_daily_state.paths,
                                    &vault_daily_state.periodic_config,
                                    note_index,
                                    &date,
                                    vault_daily_state.deterministic_static,
                                    "vault.daily.get()",
                                )
                                .map_err(|error| {
                                    Exception::throw_message(&ctx, &error.to_string())
                                })?,
                            )
                        },
                    )
                }),
            )
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;

        let daily_path_state = Arc::clone(&state);
        globals
            .set(
                "__vulcan_daily_path",
                Func::from(move |ctx: Ctx<'_>, date: String| {
                    let date = normalize_daily_event_date(
                        Some(&date),
                        daily_path_state.deterministic_static,
                        "vault.daily.path()",
                    )
                    .map_err(|error| Exception::throw_message(&ctx, &error.to_string()))?;
                    crate::expected_periodic_note_path(
                        &daily_path_state.periodic_config,
                        "daily",
                        &date,
                    )
                    .ok_or_else(|| {
                        Exception::throw_message(
                            &ctx,
                            &format!("failed to resolve daily note path for {date}"),
                        )
                    })
                }),
            )
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;

        let vault_daily_range_state = Arc::clone(&state);
        globals
            .set(
                "__vulcan_vault_daily_range_json",
                Func::from(move |ctx: Ctx<'_>, from: String, to: String| {
                    with_note_index(
                        &vault_daily_range_state,
                        &ctx,
                        |_| Ok((IndexNeed::All, ())),
                        |note_index, ()| {
                            let note_index = &note_index.notes;
                            to_json_string(
                                &ctx,
                                load_daily_range_objects(
                                    &vault_daily_range_state.paths,
                                    note_index,
                                    &from,
                                    &to,
                                    vault_daily_range_state.deterministic_static,
                                    "vault.daily.range()",
                                )
                                .map_err(|error| {
                                    Exception::throw_message(&ctx, &error.to_string())
                                })?,
                            )
                        },
                    )
                }),
            )
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;

        let vault_events_state = Arc::clone(&state);
        globals
            .set(
                "__vulcan_vault_events_json",
                Func::from(
                    move |ctx: Ctx<'_>, from: Option<String>, to: Option<String>| {
                        let (from, to) = normalize_daily_event_range(
                            from.as_deref(),
                            to.as_deref(),
                            vault_events_state.deterministic_static,
                            "vault.events()",
                        )
                        .map_err(|error| Exception::throw_message(&ctx, &error.to_string()))?;
                        to_json_string(
                            &ctx,
                            list_events_between(&vault_events_state.paths, &from, &to).map_err(
                                |error| Exception::throw_message(&ctx, &error.to_string()),
                            )?,
                        )
                    },
                ),
            )
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;

        let query_state = Arc::clone(&state);
        globals
            .set(
                "__vulcan_query_json",
                Func::from(move |ctx: Ctx<'_>, dql: String, file: Option<String>| {
                    let current_file = resolved_current_file(
                        &query_state.paths,
                        file.as_deref(),
                        query_state.current_file.as_deref(),
                    )
                    .map_err(|error| Exception::throw_message(&ctx, &error.to_string()))?;
                    let response =
                        match evaluate_dql(&query_state.paths, &dql, current_file.as_deref()) {
                            Ok(value) => QueryResponse {
                                successful: true,
                                value: Some(value),
                                error: None,
                            },
                            Err(error) => QueryResponse {
                                successful: false,
                                value: None,
                                error: Some(error.to_string()),
                            },
                        };
                    to_json_string(&ctx, response)
                }),
            )
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;

        let resolve_state = Arc::clone(&state);
        globals
            .set(
                "__vulcan_resolve_link_path",
                Func::from(
                    move |ctx: Ctx<'_>, target: String, origin: Option<String>| {
                        let mut note_index = resolve_state.note_index.lock().map_err(|_| {
                            Exception::throw_message(&ctx, "DataviewJS note index lock poisoned")
                        })?;
                        Ok::<_, rquickjs::Error>(note_index.resolve_link_path(
                            &target,
                            origin.as_deref(),
                            resolve_state.link_resolution,
                            &resolve_state.spaces,
                        ))
                    },
                ),
            )
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;

        // dv.evaluate(): a Dataview expression whose fields come from the
        // context object and whose `this` is the current page.
        let evaluate_state = Arc::clone(&state);
        globals
            .set(
                "__vulcan_evaluate_json",
                Func::from(
                    move |ctx: Ctx<'_>, expression: String, context_json: Option<String>| {
                        let fields = match context_json
                            .as_deref()
                            .map(serde_json::from_str::<Value>)
                            .transpose()
                        {
                            Ok(Some(Value::Object(fields))) => fields,
                            Ok(_) => Map::new(),
                            Err(error) => {
                                return Err(Exception::throw_message(&ctx, &error.to_string()))
                            }
                        };
                        with_note_index(
                            &evaluate_state,
                            &ctx,
                            |_| {
                                Ok((
                                    IndexNeed::Paths(
                                        evaluate_state.current_file.iter().cloned().collect(),
                                    ),
                                    (),
                                ))
                            },
                            |note_index, ()| {
                                // Links written in SilverBullet spaces
                                // resolve as there.
                                let spaced =
                                    note_index.space_aware_lookup(&evaluate_state.spaces);
                                let notes: &dyn crate::note_lookup::NoteLookup =
                                    spaced.as_ref().map_or(&note_index.notes, |spaced| {
                                        spaced as &dyn crate::note_lookup::NoteLookup
                                    });
                                let row = crate::dql::eval::synthetic_group_note(&fields);
                                let formulas = std::collections::BTreeMap::new();
                                let this_note = evaluate_state
                                    .current_file
                                    .as_deref()
                                    .and_then(|path| note_index.note(path));
                                let mut eval_ctx = crate::expression::eval::EvalContext::new(
                                    &row, &formulas,
                                )
                                .with_note_lookup(notes)
                                .with_this_null_when_missing();
                                if let Some(this_note) = this_note {
                                    eval_ctx = eval_ctx.with_this_note(this_note);
                                }
                                let result = crate::expression::parse_expression(&expression)
                                    .map_err(|error| {
                                        format!("Failed to parse expression \"{expression}\": {error}")
                                    })
                                    .and_then(|expr| {
                                        crate::expression::eval::evaluate(&expr, &eval_ctx)
                                    });
                                to_json_string(
                                    &ctx,
                                    match result {
                                        Ok(value) => {
                                            serde_json::json!({ "successful": true, "value": value })
                                        }
                                        Err(error) => {
                                            serde_json::json!({ "successful": false, "error": error })
                                        }
                                    },
                                )
                            },
                        )
                    },
                ),
            )
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;

        let search_state = Arc::clone(&state);
        globals
            .set(
                "__vulcan_search_json",
                Func::from(move |ctx: Ctx<'_>, query: String, limit: Option<usize>| {
                    let read_filter = search_state
                        .permissions
                        .as_ref()
                        .map(PermissionGuard::read_filter);
                    to_json_string(
                        &ctx,
                        search_vault_with_filter(
                            &search_state.paths,
                            &SearchQuery {
                                text: query,
                                limit,
                                ..SearchQuery::default()
                            },
                            read_filter.as_ref(),
                        )
                        .map_err(|error| Exception::throw_message(&ctx, &error.to_string()))?,
                    )
                }),
            )
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;

        let graph_path_state = Arc::clone(&state);
        globals
            .set(
                "__vulcan_graph_path_json",
                Func::from(move |ctx: Ctx<'_>, from: String, to: String| {
                    let read_filter = graph_path_state
                        .permissions
                        .as_ref()
                        .map(PermissionGuard::read_filter);
                    to_json_string(
                        &ctx,
                        query_graph_path_with_filter(
                            &graph_path_state.paths,
                            &from,
                            &to,
                            read_filter.as_ref(),
                        )
                        .map_err(|error| Exception::throw_message(&ctx, &error.to_string()))?,
                    )
                }),
            )
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;

        let graph_hubs_state = Arc::clone(&state);
        globals
            .set(
                "__vulcan_graph_hubs_json",
                Func::from(move |ctx: Ctx<'_>, limit: Option<usize>| {
                    let read_filter = graph_hubs_state
                        .permissions
                        .as_ref()
                        .map(PermissionGuard::read_filter);
                    let mut report =
                        query_graph_hubs_with_filter(&graph_hubs_state.paths, read_filter.as_ref())
                            .map_err(|error| Exception::throw_message(&ctx, &error.to_string()))?;
                    if let Some(limit) = limit {
                        report.notes.truncate(limit);
                    }
                    to_json_string(&ctx, report)
                }),
            )
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;

        let graph_components_state = Arc::clone(&state);
        globals
            .set(
                "__vulcan_graph_components_json",
                Func::from(move |ctx: Ctx<'_>, limit: Option<usize>| {
                    let read_filter = graph_components_state
                        .permissions
                        .as_ref()
                        .map(PermissionGuard::read_filter);
                    let mut report = query_graph_components_with_filter(
                        &graph_components_state.paths,
                        read_filter.as_ref(),
                    )
                    .map_err(|error| Exception::throw_message(&ctx, &error.to_string()))?;
                    if let Some(limit) = limit {
                        report.components.truncate(limit);
                    }
                    to_json_string(&ctx, report)
                }),
            )
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;

        let graph_dead_ends_state = Arc::clone(&state);
        globals
            .set(
                "__vulcan_graph_dead_ends_json",
                Func::from(move |ctx: Ctx<'_>, limit: Option<usize>| {
                    let read_filter = graph_dead_ends_state
                        .permissions
                        .as_ref()
                        .map(PermissionGuard::read_filter);
                    let mut report = query_graph_dead_ends_with_filter(
                        &graph_dead_ends_state.paths,
                        read_filter.as_ref(),
                    )
                    .map_err(|error| Exception::throw_message(&ctx, &error.to_string()))?;
                    if let Some(limit) = limit {
                        report.notes.truncate(limit);
                    }
                    to_json_string(&ctx, report)
                }),
            )
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;

        let load_state = Arc::clone(&state);
        globals
            .set(
                "__vulcan_load",
                Func::from(
                    move |ctx: Ctx<'_>, path: String, origin_file: Option<String>| {
                        read_text_file(
                            &load_state,
                            &path,
                            origin_file
                                .as_deref()
                                .or(load_state.current_file.as_deref()),
                            "dv.io.load()",
                        )
                        .map_err(|error| Exception::throw_message(&ctx, &error.to_string()))
                    },
                ),
            )
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;

        let csv_state = Arc::clone(&state);
        globals
            .set(
                "__vulcan_csv_json",
                Func::from(
                    move |ctx: Ctx<'_>, path: String, origin_file: Option<String>| {
                        to_json_string(
                            &ctx,
                            read_csv_file(
                                &csv_state,
                                &path,
                                origin_file.as_deref().or(csv_state.current_file.as_deref()),
                            )
                            .map_err(|error| Exception::throw_message(&ctx, &error.to_string()))?,
                        )
                    },
                ),
            )
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;

        let normalize_state = Arc::clone(&state);
        globals
            .set(
                "__vulcan_normalize",
                Func::from(
                    move |ctx: Ctx<'_>, path: String, origin_file: Option<String>| {
                        dataview_io_path(
                            &normalize_state,
                            &path,
                            origin_file
                                .as_deref()
                                .or(normalize_state.current_file.as_deref()),
                        )
                        .map_err(|error| Exception::throw_message(&ctx, &error.to_string()))
                    },
                ),
            )
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;

        let view_state = Arc::clone(&state);
        globals
            .set(
                "__vulcan_load_view",
                Func::from(move |ctx: Ctx<'_>, path: String| {
                    read_view_file(&view_state, &path)
                        .map_err(|error| Exception::throw_message(&ctx, &error.to_string()))
                }),
            )
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;

        globals
            .set(
                "__vulcan_compare",
                Func::from(move |ctx: Ctx<'_>, left_json: String, right_json: String| {
                    let left_json: Value = parse_json_string(&ctx, &left_json)?;
                    let right_json: Value = parse_json_string(&ctx, &right_json)?;
                    Ok::<i32, rquickjs::Error>(compare_json_values(&left_json, &right_json))
                }),
            )
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;

        globals
            .set(
                "__vulcan_equal",
                Func::from(move |ctx: Ctx<'_>, left_json: String, right_json: String| {
                    let left_json: Value = parse_json_string(&ctx, &left_json)?;
                    let right_json: Value = parse_json_string(&ctx, &right_json)?;
                    Ok::<bool, rquickjs::Error>(group_keys_equal(&left_json, &right_json))
                }),
            )
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;

        globals
            .set(
                "__vulcan_date_millis",
                Func::from(move |ctx: Ctx<'_>, input: String| {
                    let _ = ctx;
                    Ok::<Option<i64>, rquickjs::Error>(parse_date_like_string(&input))
                }),
            )
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;

        globals
            .set(
                "__vulcan_duration_millis",
                Func::from(move |ctx: Ctx<'_>, input: String| {
                    let _ = ctx;
                    Ok::<Option<i64>, rquickjs::Error>(parse_duration_string(&input))
                }),
            )
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;

        globals
            .set(
                "__vulcan_format_date",
                Func::from(move |ctx: Ctx<'_>, millis: i64, format: String| {
                    let _ = ctx;
                    Ok::<String, rquickjs::Error>(format_luxon_date(millis, &format))
                }),
            )
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;

        globals
            .set(
                "__vulcan_format_duration",
                Func::from(move |ctx: Ctx<'_>, millis: i64, format: String| {
                    let _ = ctx;
                    Ok::<String, rquickjs::Error>(format_duration(millis, &format))
                }),
            )
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;

        globals
            .set(
                "__vulcan_link_meta_json",
                Func::from(move |ctx: Ctx<'_>, value_json: String| {
                    let value: Value = parse_json_string(&ctx, &value_json)?;
                    to_json_string(&ctx, link_meta_value(&value))
                }),
            )
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;

        let mutation_state = Arc::clone(&state);
        globals
            .set(
                "__vulcan_mutate_json",
                Func::from(move |ctx: Ctx<'_>, kind: String, payload_json: String| {
                    let payload: Value = parse_json_string(&ctx, &payload_json)?;
                    to_json_string(
                        &ctx,
                        apply_js_mutation(&mutation_state, &kind, payload)
                            .map_err(|error| Exception::throw_message(&ctx, &error.to_string()))?,
                    )
                }),
            )
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;

        let data_template_state = Arc::clone(&state);
        globals
            .set(
                "__vulcan_data_template_render_json",
                Func::from(
                    move |ctx: Ctx<'_>, template: String, data_json: Option<String>| {
                        let data = crate::data_templates::parse_data(
                            data_json.as_deref().unwrap_or_default(),
                        )
                        .map_err(|error| Exception::throw_message(&ctx, &error))?;
                        let report = crate::data_templates::render(
                            &data_template_state.data_templates_config,
                            &template,
                            &data,
                        )
                        .map_err(|error| Exception::throw_message(&ctx, &error))?;
                        to_json_string(&ctx, report)
                    },
                ),
            )
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;

        let permissions_state = Arc::clone(&state);
        globals
            .set(
                "__vulcan_permissions_json",
                Func::from(move |ctx: Ctx<'_>| {
                    to_json_string(&ctx, js_permissions_summary(&permissions_state))
                }),
            )
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;

        let permission_check_state = Arc::clone(&state);
        globals
            .set(
                "__vulcan_permission_check_json",
                Func::from(move |ctx: Ctx<'_>, action: String, path: Option<String>| {
                    to_json_string(
                        &ctx,
                        js_permission_check(&permission_check_state, &action, path.as_deref()),
                    )
                }),
            )
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;

        let tx_begin_state = Arc::clone(&state);
        globals
            .set(
                "__vulcan_tx_begin",
                Func::from(move |ctx: Ctx<'_>| {
                    begin_transaction(&tx_begin_state)
                        .map_err(|error| Exception::throw_message(&ctx, &error.to_string()))
                }),
            )
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;

        let tx_commit_state = Arc::clone(&state);
        globals
            .set(
                "__vulcan_tx_commit",
                Func::from(move |ctx: Ctx<'_>| {
                    commit_transaction(&tx_commit_state)
                        .map_err(|error| Exception::throw_message(&ctx, &error.to_string()))
                }),
            )
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;

        let tx_rollback_state = Arc::clone(&state);
        globals
            .set(
                "__vulcan_tx_rollback",
                Func::from(move |ctx: Ctx<'_>| {
                    rollback_transaction(&tx_rollback_state)
                        .map_err(|error| Exception::throw_message(&ctx, &error.to_string()))
                }),
            )
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;

        let web_search_state = Arc::clone(&state);
        globals
            .set(
                "__vulcan_web_search_json",
                Func::from(move |ctx: Ctx<'_>, query: String, limit: Option<usize>| {
                    to_json_string(
                        &ctx,
                        run_js_web_search(&web_search_state, &query, limit.unwrap_or(10))
                            .map_err(|error| Exception::throw_message(&ctx, &error.to_string()))?,
                    )
                }),
            )
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;

        let web_fetch_state = Arc::clone(&state);
        globals
            .set(
                "__vulcan_web_fetch_json",
                Func::from(move |ctx: Ctx<'_>, url: String, mode: String| {
                    to_json_string(
                        &ctx,
                        run_js_web_fetch(&web_fetch_state, &url, &mode)
                            .map_err(|error| Exception::throw_message(&ctx, &error.to_string()))?,
                    )
                }),
            )
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;

        let vault_name_state = Arc::clone(&state);
        globals
            .set(
                "__vulcan_vault_name_json",
                Func::from(move || {
                    vault_name_state
                        .paths
                        .vault_root()
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("")
                        .to_string()
                }),
            )
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;

        let tools_list_registry = state.tool_registry.clone();
        globals
            .set(
                "__vulcan_tools_list_json",
                Func::from(move |ctx: Ctx<'_>| {
                    let Some(registry) = tools_list_registry.as_ref() else {
                        return to_json_string(&ctx, Vec::<DataviewJsToolDescriptor>::new());
                    };
                    to_json_string(
                        &ctx,
                        registry
                            .list()
                            .map_err(|error| Exception::throw_message(&ctx, &error))?,
                    )
                }),
            )
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;

        let tools_get_registry = state.tool_registry.clone();
        globals
            .set(
                "__vulcan_tools_get_json",
                Func::from(move |ctx: Ctx<'_>, name: String| {
                    let Some(registry) = tools_get_registry.as_ref() else {
                        return Err(Exception::throw_message(
                            &ctx,
                            "tool registry is not available in this runtime",
                        ));
                    };
                    to_json_string(
                        &ctx,
                        registry
                            .get(&name)
                            .map_err(|error| Exception::throw_message(&ctx, &error))?,
                    )
                }),
            )
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;

        let tools_call_registry = state.tool_registry.clone();
        globals
            .set(
                "__vulcan_tools_call_json",
                Func::from(
                    move |ctx: Ctx<'_>, name: String, input_json: String, options_json: String| {
                        let Some(registry) = tools_call_registry.as_ref() else {
                            return Err(Exception::throw_message(
                                &ctx,
                                "tool registry is not available in this runtime",
                            ));
                        };
                        let input = parse_json_string::<Value>(&ctx, &input_json)?;
                        let options = parse_json_string::<Option<Value>>(&ctx, &options_json)?;
                        to_json_string(
                            &ctx,
                            registry
                                .call(&name, &input, options.as_ref())
                                .map_err(|error| Exception::throw_message(&ctx, &error))?,
                        )
                    },
                ),
            )
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;

        let pim_state = Arc::clone(&state);
        globals
            .set(
                "__vulcan_pim_json",
                Func::from(move |ctx: Ctx<'_>, method: String, args_json: String| {
                    let args = parse_json_string::<Value>(&ctx, &args_json)?;
                    let result = pim_call(&pim_state, &method, &args)
                        .map_err(|error| Exception::throw_message(&ctx, &error.to_string()))?;
                    to_json_string(&ctx, result)
                }),
            )
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;

        let host_exec_state = Arc::clone(&state);
        globals
            .set(
                "__vulcan_host_exec_json",
                Func::from(
                    move |ctx: Ctx<'_>, argv_json: String, options_json: String| {
                        let argv = parse_json_string::<Value>(&ctx, &argv_json)?;
                        let options =
                            parse_json_string::<Option<HostCommandOptions>>(&ctx, &options_json)?
                                .unwrap_or_default();
                        to_json_string(
                            &ctx,
                            run_host_exec(&host_exec_state, &argv, &options).map_err(|error| {
                                Exception::throw_message(&ctx, &error.to_string())
                            })?,
                        )
                    },
                ),
            )
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;

        let host_shell_state = Arc::clone(&state);
        globals
            .set(
                "__vulcan_host_shell_json",
                Func::from(move |ctx: Ctx<'_>, command: String, options_json: String| {
                    let options =
                        parse_json_string::<Option<HostCommandOptions>>(&ctx, &options_json)?
                            .unwrap_or_default();
                    to_json_string(
                        &ctx,
                        run_host_shell(&host_shell_state, &command, &options)
                            .map_err(|error| Exception::throw_message(&ctx, &error.to_string()))?,
                    )
                }),
            )
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;

        Ok(())
    }

    /// Run `f` over the page universe after hydrating what `select` says
    /// the call reads; `select` sees stored fields only.
    fn with_note_index<S, T>(
        state: &JsEvalState,
        ctx: &Ctx<'_>,
        select: impl FnOnce(&JsNoteIndex) -> Result<(IndexNeed, S), DataviewJsError>,
        f: impl FnOnce(&JsNoteIndex, S) -> rquickjs::Result<T>,
    ) -> rquickjs::Result<T> {
        let mut note_index = state
            .note_index
            .lock()
            .map_err(|_| Exception::throw_message(ctx, "DataviewJS note index lock poisoned"))?;
        let (need, selection) = select(&note_index)
            .map_err(|error| Exception::throw_message(ctx, &error.to_string()))?;
        note_index
            .hydrate(state, need)
            .map_err(|error| Exception::throw_message(ctx, &error.to_string()))?;
        f(&note_index, selection)
    }

    /// Load the page universe under the runtime's read authority. Path/tag
    /// grants and policy apply before hydration so `file.inlinks` and linked
    /// pages never include hidden sources. Reloads after mutations must use
    /// this too, or the scope would silently widen mid-script.
    fn load_scoped_note_index(
        paths: &VaultPaths,
        permissions: Option<&ProfilePermissionGuard>,
    ) -> Result<HashMap<String, NoteRecord>, DataviewJsError> {
        match permissions {
            Some(guard) => {
                crate::properties::load_note_index_with_guard_deferring_hydration(paths, guard)
            }
            None => crate::properties::load_note_index_with_filter_deferring_hydration(paths, None),
        }
        .map_err(|error| DataviewJsError::Message(error.to_string()))
    }

    fn reload_note_index(state: &JsEvalState) -> Result<(), DataviewJsError> {
        let note_index = load_scoped_note_index(&state.paths, state.permissions.as_ref())?;
        let mut current = state.note_index.lock().map_err(|_| {
            DataviewJsError::Message("DataviewJS note index lock poisoned".to_string())
        })?;
        let generation = current.generation + 1;
        let retired = std::mem::replace(&mut *current, JsNoteIndex::new(note_index, generation));
        state
            .retired_note_indexes
            .lock()
            .map_err(|_| {
                DataviewJsError::Message("DataviewJS note index lock poisoned".to_string())
            })?
            .push(retired);
        Ok(())
    }

    fn resolve_existing_note_path(
        paths: &VaultPaths,
        note: &str,
    ) -> Result<String, DataviewJsError> {
        if let Ok(resolved) = resolve_note_reference(paths, note) {
            Ok(resolved.path)
        } else {
            let normalized = normalize_vault_path(paths.vault_root(), note, None, true)?;
            if paths.vault_root().join(&normalized).is_file() {
                Ok(normalized)
            } else {
                Err(DataviewJsError::Message(format!("note not found: {note}")))
            }
        }
    }

    fn normalize_note_path_for_write(
        paths: &VaultPaths,
        note: &str,
    ) -> Result<String, DataviewJsError> {
        let normalized = normalize_vault_path(paths.vault_root(), note, None, false)?;
        if Path::new(&normalized).extension().is_none() {
            Ok(PathBuf::from(normalized)
                .with_extension("md")
                .to_string_lossy()
                .replace('\\', "/"))
        } else {
            Ok(normalized)
        }
    }

    fn load_note_details(
        state: &JsEvalState,
        note_index: &HashMap<String, NoteRecord>,
        note: &str,
    ) -> Result<Value, DataviewJsError> {
        let paths = &state.paths;
        let path = resolve_existing_note_path(paths, note)?;
        ensure_read_access(state, &path, "vault.note().details()")?;
        let source = read_recorded(paths.vault_root(), &path)
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;
        let note = note_by_path(note_index, &path)
            .ok_or_else(|| DataviewJsError::Message(format!("note is not indexed: {path}")))?;
        let config = load_vault_config(paths).config;
        let parsed = parse_document(&source, &config);
        let outline = crate::outline_note(&source, &parsed);
        Ok(serde_json::json!({
            "page": page_object(note, Some(paths.vault_root())),
            "file": dataview_file_object(note, Some(paths.vault_root())),
            "frontmatter": note.frontmatter.clone(),
            "content": source,
            "html": render_note_html(paths, &path, &source).html,
            "outline": outline,
            "headings": parsed.headings.into_iter().map(|heading| serde_json::json!({
                "level": heading.level,
                "text": heading.text,
                "byteOffset": heading.byte_offset,
            })).collect::<Vec<_>>(),
            "blocks": parsed.block_refs.into_iter().map(|block| serde_json::json!({
                "id": block.block_id_text,
                "byteOffset": block.block_id_byte_offset,
                "targetStart": block.target_block_byte_start,
                "targetEnd": block.target_block_byte_end,
            })).collect::<Vec<_>>(),
            "dataview_fields": parsed.inline_fields.into_iter().map(|field| serde_json::json!({
                "key": field.key,
                "value": field.value_text,
                "line": field.line_number,
                "kind": format!("{:?}", field.kind).to_ascii_lowercase(),
            })).collect::<Vec<_>>(),
        }))
    }

    fn read_note_selection(
        state: &JsEvalState,
        note: &str,
        options: &crate::NoteReadOptions,
    ) -> Result<crate::NoteReadSelection, DataviewJsError> {
        let paths = &state.paths;
        let path = resolve_existing_note_path(paths, note)?;
        ensure_read_access(state, &path, "vault.note().read()")?;
        let source = read_recorded(paths.vault_root(), &path)
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;
        let config = load_vault_config(paths).config;
        let parsed = parse_document(&source, &config);
        crate::read_note(&source, &parsed, options)
            .map_err(|error| DataviewJsError::Message(error.to_string()))
    }

    fn load_note_relationships(
        paths: &VaultPaths,
        note_index: &HashMap<String, NoteRecord>,
        note: &str,
        direction: &str,
        permissions: Option<&ProfilePermissionGuard>,
    ) -> Result<Vec<Value>, DataviewJsError> {
        let path = resolve_existing_note_path(paths, note)?;
        let read_filter = permissions.map(PermissionGuard::read_filter);
        match direction {
            "outgoing" => query_links_with_filter(paths, &path, read_filter.as_ref())
                .map_err(|error| DataviewJsError::Message(error.to_string()))?
                .links
                .into_iter()
                .map(|record| {
                    let resolved_target_path = record.resolved_target_path.clone();
                    Ok(serde_json::json!({
                        "rawText": record.raw_text,
                        "linkKind": record.link_kind,
                        "displayText": record.display_text,
                        "targetPathCandidate": record.target_path_candidate,
                        "targetHeading": record.target_heading,
                        "targetBlock": record.target_block,
                        "resolvedTargetPath": resolved_target_path,
                        "resolutionStatus": format!("{:?}", record.resolution_status).to_ascii_lowercase(),
                        "context": record.context,
                        "note": resolved_target_path
                            .as_deref()
                            .and_then(|target| note_by_path(note_index, target))
                            .map_or(Value::Null, |note| page_object(note, Some(paths.vault_root()))),
                    }))
                })
                .collect(),
            "incoming" => query_backlinks_with_filter(paths, &path, read_filter.as_ref())
                .map_err(|error| DataviewJsError::Message(error.to_string()))?
                .backlinks
                .into_iter()
                .map(|record| {
                    let source_path = record.source_path.clone();
                    Ok(serde_json::json!({
                        "sourcePath": source_path,
                        "rawText": record.raw_text,
                        "linkKind": record.link_kind,
                        "displayText": record.display_text,
                        "context": record.context,
                        "note": note_by_path(note_index, &source_path)
                            .map_or(Value::Null, |note| page_object(note, Some(paths.vault_root()))),
                    }))
                })
                .collect(),
            other => Err(DataviewJsError::Message(format!(
                "unsupported note relationship direction: {other}"
            ))),
        }
    }

    fn load_note_neighbors(
        paths: &VaultPaths,
        note_index: &HashMap<String, NoteRecord>,
        note: &str,
        depth: i32,
        permissions: Option<&ProfilePermissionGuard>,
    ) -> Result<Vec<Value>, DataviewJsError> {
        let path = resolve_existing_note_path(paths, note)?;
        let read_filter = permissions.map(PermissionGuard::read_filter);
        let max_depth = usize::try_from(depth.max(1)).unwrap_or(1);
        let mut seen = HashSet::from([path.clone()]);
        let mut queue = VecDeque::from([(path.clone(), 0_usize)]);
        let mut neighbors = Vec::new();

        while let Some((current, current_depth)) = queue.pop_front() {
            if current_depth >= max_depth {
                continue;
            }
            let outgoing = query_links_with_filter(paths, &current, read_filter.as_ref())
                .map_err(|error| DataviewJsError::Message(error.to_string()))?
                .links
                .into_iter()
                .filter_map(|record| record.resolved_target_path)
                .collect::<Vec<_>>();
            let incoming = query_backlinks_with_filter(paths, &current, read_filter.as_ref())
                .map_err(|error| DataviewJsError::Message(error.to_string()))?
                .backlinks
                .into_iter()
                .map(|record| record.source_path)
                .collect::<Vec<_>>();
            for related in outgoing.into_iter().chain(incoming) {
                if !seen.insert(related.clone()) {
                    continue;
                }
                if let Some(related_note) = note_by_path(note_index, &related) {
                    neighbors.push(page_object(related_note, Some(paths.vault_root())));
                    queue.push_back((related.clone(), current_depth + 1));
                }
            }
        }

        neighbors.sort_by(|left, right| {
            compare_json_ordering(
                left.get("file")
                    .and_then(|file| file.get("path"))
                    .unwrap_or(&Value::Null),
                right
                    .get("file")
                    .and_then(|file| file.get("path"))
                    .unwrap_or(&Value::Null),
            )
        });
        Ok(neighbors)
    }

    fn begin_transaction(state: &JsEvalState) -> Result<(), DataviewJsError> {
        ensure_static_mode_allows(state, "vault.transaction()", "filesystem writes")?;
        ensure_fs_access(state, "vault.transaction()")?;
        let mut transaction = state.transaction.lock().map_err(|_| {
            DataviewJsError::Message("DataviewJS transaction lock poisoned".to_string())
        })?;
        if transaction.is_some() {
            return Err(DataviewJsError::Message(
                "a JS transaction is already active".to_string(),
            ));
        }
        *transaction = Some(JsTransactionState::default());
        Ok(())
    }

    fn commit_transaction(state: &JsEvalState) -> Result<(), DataviewJsError> {
        let transaction = {
            let mut transaction = state.transaction.lock().map_err(|_| {
                DataviewJsError::Message("DataviewJS transaction lock poisoned".to_string())
            })?;
            transaction.take()
        };
        let Some(transaction) = transaction else {
            return Ok(());
        };
        let Some(committer) = state.mutation_committer.as_ref() else {
            return scan_and_reload_state(state);
        };

        let mut transaction = transaction;
        let changes = transaction_changes(state, &transaction)?;
        restore_transaction_originals(state, &transaction)?;
        // The notes are back as they were, so a co-edited note the
        // transaction deletes flushes onto its file and its text is kept.
        // The other held notes stay held until the commit is written.
        if let Some(host) = dataview_js_coedit_host() {
            for change in changes
                .iter()
                .filter(|change| change.before.is_some() && change.after.is_none())
            {
                if let Some(hold) = transaction.holds.remove(&change.path) {
                    hold.release();
                }
                if let Err(error) = host.before_delete(&state.paths, &change.path) {
                    scan_and_reload_state(state)?;
                    return Err(DataviewJsError::Message(error));
                }
            }
        }
        let handled = match committer.commit(&changes) {
            Ok(handled) => handled,
            Err(error) => {
                scan_and_reload_state(state)?;
                return Err(DataviewJsError::Message(error));
            }
        };
        if !handled {
            if let Err(error) = apply_transaction_changes(state, &changes) {
                restore_transaction_originals(state, &transaction)?;
                return Err(error);
            }
        }
        scan_and_reload_state(state)
    }

    fn rollback_transaction(state: &JsEvalState) -> Result<(), DataviewJsError> {
        let originals = {
            let mut transaction = state.transaction.lock().map_err(|_| {
                DataviewJsError::Message("DataviewJS transaction lock poisoned".to_string())
            })?;
            transaction.take()
        };
        let Some(transaction) = originals else {
            return Ok(());
        };

        restore_transaction_originals(state, &transaction)?;
        scan_and_reload_state(state)
    }

    fn transaction_changes(
        state: &JsEvalState,
        transaction: &JsTransactionState,
    ) -> Result<Vec<DataviewJsMutationChange>, DataviewJsError> {
        let mut paths = transaction.originals.keys().cloned().collect::<Vec<_>>();
        paths.sort();
        paths
            .into_iter()
            .map(|path| {
                let absolute = state.paths.vault_root().join(&path);
                let after = if absolute.is_file() {
                    Some(
                        fs::read_to_string(&absolute)
                            .map_err(|error| DataviewJsError::Message(error.to_string()))?,
                    )
                } else {
                    None
                };
                Ok(DataviewJsMutationChange {
                    before: transaction.originals.get(&path).cloned().flatten(),
                    path,
                    after,
                })
            })
            .collect()
    }

    fn restore_transaction_originals(
        state: &JsEvalState,
        transaction: &JsTransactionState,
    ) -> Result<(), DataviewJsError> {
        let mut originals = transaction.originals.iter().collect::<Vec<_>>();
        originals.sort_by_key(|(left, _)| *left);
        for (path, original) in originals {
            let absolute = state.paths.vault_root().join(path);
            match original {
                Some(contents) => {
                    if let Some(parent) = absolute.parent() {
                        fs::create_dir_all(parent)
                            .map_err(|error| DataviewJsError::Message(error.to_string()))?;
                    }
                    write_vault_file(&absolute, contents)?;
                }
                None => {
                    if absolute.is_file() {
                        fs::remove_file(&absolute)
                            .map_err(|error| DataviewJsError::Message(error.to_string()))?;
                    }
                }
            }
        }
        Ok(())
    }

    fn apply_transaction_changes(
        state: &JsEvalState,
        changes: &[DataviewJsMutationChange],
    ) -> Result<(), DataviewJsError> {
        for change in changes {
            let absolute = state.paths.vault_root().join(&change.path);
            match change.after.as_ref() {
                Some(contents) => {
                    if let Some(parent) = absolute.parent() {
                        fs::create_dir_all(parent)
                            .map_err(|error| DataviewJsError::Message(error.to_string()))?;
                    }
                    write_vault_file(&absolute, contents)?;
                }
                None if absolute.is_file() => fs::remove_file(&absolute)
                    .map_err(|error| DataviewJsError::Message(error.to_string()))?,
                None => {}
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_lines, clippy::needless_pass_by_value)]
    fn apply_js_mutation(
        state: &JsEvalState,
        kind: &str,
        payload: Value,
    ) -> Result<Value, DataviewJsError> {
        let needs_implicit_transaction = state.mutation_committer.is_some()
            && state
                .transaction
                .lock()
                .map_err(|_| {
                    DataviewJsError::Message("DataviewJS transaction lock poisoned".to_string())
                })?
                .is_none();
        // Refactors cannot join a transaction; each commits its own plan.
        if !needs_implicit_transaction || kind.starts_with("refactor.") {
            return apply_js_mutation_inner(state, kind, payload);
        }

        begin_transaction(state)?;
        match apply_js_mutation_inner(state, kind, payload) {
            Ok(mut value) => {
                commit_transaction(state)?;
                if let Some(path) = value
                    .pointer("/note/file/path")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                {
                    let authoritative = mutation_note_response(state, &path)?;
                    value["note"] = authoritative["note"].clone();
                }
                Ok(value)
            }
            Err(error) => {
                rollback_transaction(state)?;
                Err(error)
            }
        }
    }

    #[allow(clippy::too_many_lines, clippy::needless_pass_by_value)]
    fn apply_js_mutation_inner(
        state: &JsEvalState,
        kind: &str,
        payload: Value,
    ) -> Result<Value, DataviewJsError> {
        match kind {
            "set" => {
                let path = payload_string(&payload, "path")?;
                let content = payload_string(&payload, "content")?.to_string();
                let preserve_frontmatter = payload_bool(&payload, "preserveFrontmatter");
                let resolved_path = resolve_existing_note_path(&state.paths, path)?;
                ensure_write_access(state, &resolved_path, "vault.set()")?;
                record_transaction_original(state, &resolved_path)?;
                let existing = fs::read_to_string(state.paths.vault_root().join(&resolved_path))
                    .map_err(|error| DataviewJsError::Message(error.to_string()))?;
                let updated = if preserve_frontmatter {
                    preserve_existing_frontmatter(&existing, &content)
                } else {
                    content
                };
                write_vault_file(state.paths.vault_root().join(&resolved_path), updated)?;
                scan_and_reload_state(state)?;
                mutation_note_response(state, &resolved_path)
            }
            "create" => {
                let path =
                    normalize_note_path_for_write(&state.paths, payload_string(&payload, "path")?)?;
                ensure_write_access(state, &path, "vault.create()")?;
                let absolute = state.paths.vault_root().join(&path);
                if absolute.exists() {
                    return Err(DataviewJsError::Message(format!(
                        "destination note already exists: {path}"
                    )));
                }
                record_transaction_original(state, &path)?;
                if let Some(parent) = absolute.parent() {
                    fs::create_dir_all(parent)
                        .map_err(|error| DataviewJsError::Message(error.to_string()))?;
                }
                let content = payload
                    .get("content")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let rendered = render_note_document(payload.get("frontmatter"), content)?;
                write_vault_file(&absolute, rendered)?;
                scan_and_reload_state(state)?;
                mutation_note_response(state, &path)
            }
            "append" => {
                let path =
                    resolve_existing_note_path(&state.paths, payload_string(&payload, "path")?)?;
                ensure_write_access(state, &path, "vault.append()")?;
                let absolute = state.paths.vault_root().join(&path);
                let existing = fs::read_to_string(&absolute)
                    .map_err(|error| DataviewJsError::Message(error.to_string()))?;
                record_transaction_original(state, &path)?;
                let text = payload_string(&payload, "text")?;
                let heading = payload.get("heading").and_then(Value::as_str);
                let prepend = payload_bool(&payload, "prepend");
                let updated = if prepend {
                    prepend_entry_after_frontmatter(&existing, text)
                } else if let Some(heading) = heading {
                    append_under_heading(&existing, heading, text)
                } else {
                    append_at_end(&existing, text)
                };
                write_vault_file(&absolute, updated)?;
                scan_and_reload_state(state)?;
                mutation_note_response(state, &path)
            }
            "patch" => {
                let path =
                    resolve_existing_note_path(&state.paths, payload_string(&payload, "path")?)?;
                ensure_write_access(state, &path, "vault.patch()")?;
                let absolute = state.paths.vault_root().join(&path);
                let existing = fs::read_to_string(&absolute)
                    .map_err(|error| DataviewJsError::Message(error.to_string()))?;
                record_transaction_original(state, &path)?;
                let find = payload_string(&payload, "find")?;
                let replace = payload_string(&payload, "replace")?;
                let regex = payload_bool(&payload, "regex");
                let replace_all = payload_bool(&payload, "replaceAll");
                let (updated, match_count) =
                    apply_note_patch(&existing, find, replace, regex, replace_all)?;
                write_vault_file(&absolute, updated)?;
                scan_and_reload_state(state)?;
                let mut response = mutation_note_response(state, &path)?;
                if let Value::Object(ref mut object) = response {
                    object.insert(
                        "matchCount".to_string(),
                        Value::from(u64::try_from(match_count).unwrap_or(u64::MAX)),
                    );
                }
                Ok(response)
            }
            "update" => {
                let path =
                    resolve_existing_note_path(&state.paths, payload_string(&payload, "path")?)?;
                ensure_write_access(state, &path, "vault.update()")?;
                record_transaction_original(state, &path)?;
                let key = payload_string(&payload, "key")?;
                let value = render_property_value(payload.get("value").unwrap_or(&Value::Null))?;
                set_note_property(&state.paths, &path, key, Some(value.as_str()), false)
                    .map_err(|error| DataviewJsError::Message(error.to_string()))?;
                reload_note_index(state)?;
                mutation_note_response(state, &path)
            }
            "unset" => {
                let path =
                    resolve_existing_note_path(&state.paths, payload_string(&payload, "path")?)?;
                ensure_write_access(state, &path, "vault.unset()")?;
                record_transaction_original(state, &path)?;
                let key = payload_string(&payload, "key")?;
                set_note_property(&state.paths, &path, key, None, false)
                    .map_err(|error| DataviewJsError::Message(error.to_string()))?;
                reload_note_index(state)?;
                mutation_note_response(state, &path)
            }
            "inbox" => {
                let path = normalize_note_path_for_write(&state.paths, &state.inbox_config.path)?;
                ensure_write_access(state, &path, "vault.inbox()")?;
                record_transaction_original(state, &path)?;
                let absolute = state.paths.vault_root().join(&path);
                if let Some(parent) = absolute.parent() {
                    fs::create_dir_all(parent)
                        .map_err(|error| DataviewJsError::Message(error.to_string()))?;
                }
                let existing = read_existing_or_empty(&absolute)?;
                let entry = render_inbox_entry(
                    &state.inbox_config.format,
                    payload_string(&payload, "text")?,
                    &current_local_timestamp_string(),
                    &today_local_string(),
                );
                let rendered_entry = state
                    .inbox_config
                    .stamp_entry(entry, &current_local_timestamp_string());
                let updated = state.inbox_config.heading.as_deref().map_or_else(
                    || append_at_end(&existing, &rendered_entry),
                    |heading| append_under_heading(&existing, heading, &rendered_entry),
                );
                write_vault_file(&absolute, updated)?;
                scan_and_reload_state(state)?;
                Ok(serde_json::json!({ "path": path, "appended": true }))
            }
            "daily.append" => {
                let date = normalize_daily_event_date(
                    payload.get("date").and_then(Value::as_str),
                    state.deterministic_static,
                    "vault.daily.append()",
                )?;
                let path =
                    crate::expected_periodic_note_path(&state.periodic_config, "daily", &date)
                        .ok_or_else(|| {
                            DataviewJsError::Message(format!(
                                "failed to resolve daily note path for {date}"
                            ))
                        })?;
                ensure_write_access(state, &path, "vault.daily.append()")?;
                record_transaction_original(state, &path)?;
                let absolute = state.paths.vault_root().join(&path);
                if let Some(parent) = absolute.parent() {
                    fs::create_dir_all(parent)
                        .map_err(|error| DataviewJsError::Message(error.to_string()))?;
                }
                let existing = read_existing_or_empty(&absolute)?;
                let text = payload_string(&payload, "text")?;
                let updated = payload.get("heading").and_then(Value::as_str).map_or_else(
                    || append_at_end(&existing, text),
                    |heading| append_under_heading(&existing, heading, text),
                );
                write_vault_file(&absolute, updated)?;
                scan_and_reload_state(state)?;
                mutation_note_response(state, &path)
            }
            "refactor.renameAlias" => {
                ensure_no_transaction(state, "vault.refactor.renameAlias()")?;
                let note = payload_string(&payload, "note")?;
                let resolved_note = resolve_existing_note_path(&state.paths, note)?;
                ensure_refactor_access(state, &resolved_note, "vault.refactor.renameAlias()")?;
                let old_alias = payload_string(&payload, "oldAlias")?;
                let new_alias = payload_string(&payload, "newAlias")?;
                commit_refactor_plan(
                    state,
                    plan_rename_alias(&state.paths, note, old_alias, new_alias),
                )
            }
            "refactor.renameHeading" => {
                ensure_no_transaction(state, "vault.refactor.renameHeading()")?;
                let note = payload_string(&payload, "note")?;
                let resolved_note = resolve_existing_note_path(&state.paths, note)?;
                ensure_refactor_access(state, &resolved_note, "vault.refactor.renameHeading()")?;
                let old_heading = payload_string(&payload, "oldHeading")?;
                let new_heading = payload_string(&payload, "newHeading")?;
                commit_refactor_plan(
                    state,
                    plan_rename_heading(&state.paths, note, old_heading, new_heading),
                )
            }
            "refactor.renameBlockRef" => {
                ensure_no_transaction(state, "vault.refactor.renameBlockRef()")?;
                let note = payload_string(&payload, "note")?;
                let resolved_note = resolve_existing_note_path(&state.paths, note)?;
                ensure_refactor_access(state, &resolved_note, "vault.refactor.renameBlockRef()")?;
                let old_block_id = payload_string(&payload, "oldBlockId")?;
                let new_block_id = payload_string(&payload, "newBlockId")?;
                commit_refactor_plan(
                    state,
                    plan_rename_block_ref(&state.paths, note, old_block_id, new_block_id),
                )
            }
            "refactor.renameProperty" => {
                ensure_no_transaction(state, "vault.refactor.renameProperty()")?;
                ensure_unrestricted_refactor_scope(state, "vault.refactor.renameProperty()")?;
                let old_key = payload_string(&payload, "oldKey")?;
                let new_key = payload_string(&payload, "newKey")?;
                commit_refactor_plan(state, plan_rename_property(&state.paths, old_key, new_key))
            }
            "refactor.mergeTags" => {
                ensure_no_transaction(state, "vault.refactor.mergeTags()")?;
                ensure_unrestricted_refactor_scope(state, "vault.refactor.mergeTags()")?;
                let from_tag = payload_string(&payload, "fromTag")?;
                let to_tag = payload_string(&payload, "toTag")?;
                commit_refactor_plan(state, plan_merge_tags(&state.paths, from_tag, to_tag))
            }
            "refactor.move" => {
                ensure_no_transaction(state, "vault.refactor.move()")?;
                let source = payload_string(&payload, "source")?;
                let resolved_source = resolve_existing_note_path(&state.paths, source)?;
                ensure_refactor_access(state, &resolved_source, "vault.refactor.move()")?;
                let destination = normalize_note_path_for_write(
                    &state.paths,
                    payload_string(&payload, "destination")?,
                )?;
                ensure_refactor_access(state, &destination, "vault.refactor.move()")?;
                let host = dataview_js_coedit_host();
                let live_editors =
                    host.map_or(0, |host| host.live_editors(&state.paths, &resolved_source));
                let routed = state
                    .mutation_committer
                    .as_ref()
                    .and_then(|committer| committer.move_note(&resolved_source, &destination));
                let report = if let Some(result) = routed {
                    result.map_err(DataviewJsError::Message)?
                } else {
                    // A co-edited note flushes first and its editors follow
                    // it (the committer's move does the same).
                    let finish = host
                        .map(|host| host.before_move(&state.paths, &resolved_source, &destination))
                        .transpose()
                        .map_err(DataviewJsError::Message)?;
                    let moved = move_note(&state.paths, source, &destination, false);
                    if let Some(finish) = finish {
                        finish(moved.is_ok());
                    }
                    moved.map_err(|error| DataviewJsError::Message(error.to_string()))?
                };
                scan_and_reload_state(state)?;
                let mut report = serde_json::to_value(report)
                    .map_err(|error| DataviewJsError::Message(error.to_string()))?;
                report["live_editors"] = Value::from(live_editors);
                Ok(report)
            }
            other => Err(DataviewJsError::Message(format!(
                "unsupported JS mutation kind: {other}"
            ))),
        }
    }

    fn static_mode_denied(operation: &str, capability: &str) -> DataviewJsError {
        DataviewJsError::Message(format!(
            "DataviewJS static mode does not allow {capability} via {operation}"
        ))
    }

    fn js_permissions_summary(state: &JsEvalState) -> Value {
        state.permissions.as_ref().map_or_else(
            || {
                serde_json::json!({
                    "profile": null,
                    "unrestricted": true,
                    "grant": null,
                })
            },
            |permissions| {
                serde_json::json!({
                    "profile": permissions.profile_name(),
                    "unrestricted": false,
                    "grant": permissions.grant(),
                })
            },
        )
    }

    fn js_permission_check(state: &JsEvalState, action: &str, path: Option<&str>) -> Value {
        let Some(permissions) = state.permissions.as_ref() else {
            return serde_json::json!({ "allowed": true, "error": null });
        };
        let result = match action {
            "read" => permissions.check_read_path(path.unwrap_or_default()),
            "write" => permissions.check_write_path(path.unwrap_or_default()),
            "refactor" => permissions.check_refactor_path(path.unwrap_or_default()),
            "git" => permissions.check_git(),
            "index" => permissions.check_index(),
            "execute" => permissions.check_execute(),
            "shell" => permissions.check_shell(),
            "config_read" | "config-read" => permissions.check_config_read(),
            "config_write" | "config-write" => permissions.check_config_write(),
            "network" => permissions.check_network(path.unwrap_or_default()),
            other => {
                return serde_json::json!({
                    "allowed": false,
                    "error": format!("unknown permission capability `{other}`"),
                });
            }
        };
        match result {
            Ok(()) => serde_json::json!({ "allowed": true, "error": null }),
            Err(error) => serde_json::json!({ "allowed": false, "error": error.to_string() }),
        }
    }

    fn static_mode_time_denied(operation: &str) -> DataviewJsError {
        DataviewJsError::Message(format!(
            "DataviewJS static mode does not allow wall-clock time via {operation}; pass an explicit date or timestamp instead"
        ))
    }

    fn ensure_static_mode_allows(
        state: &JsEvalState,
        operation: &str,
        capability: &str,
    ) -> Result<(), DataviewJsError> {
        if state.deterministic_static {
            return Err(static_mode_denied(operation, capability));
        }
        // A read-only render may still read the web; it must not change
        // anything.
        if state.read_only && capability != "network access" {
            return Err(DataviewJsError::Message(format!(
                "{capability} via {operation} is not allowed while rendering a note"
            )));
        }
        Ok(())
    }

    fn current_today(state: &JsEvalState, operation: &str) -> Result<String, DataviewJsError> {
        if state.deterministic_static {
            return Err(static_mode_time_denied(operation));
        }
        crate::render_inputs::record_clock(crate::render_inputs::ClockRead::Date);
        Ok(today_local_string())
    }

    /// A vault file's text, recorded as read for a render that may be
    /// reused.
    fn read_recorded(vault_root: &Path, relative: &str) -> std::io::Result<String> {
        let source = secure_read_to_string(vault_root, Path::new(relative));
        crate::render_inputs::record_file(
            &vault_root.join(relative),
            source.as_ref().ok().map(String::as_bytes),
        );
        source
    }

    fn ensure_fs_access(state: &JsEvalState, operation: &str) -> Result<(), DataviewJsError> {
        if !sandbox_allows_fs(state.sandbox) {
            return Err(DataviewJsError::Message(format!(
                "{operation} requires --sandbox fs or higher"
            )));
        }
        Ok(())
    }

    fn ensure_network_access(state: &JsEvalState, operation: &str) -> Result<(), DataviewJsError> {
        ensure_static_mode_allows(state, operation, "network access")?;
        // Checked before every network call: what comes back can change.
        crate::render_inputs::record_unrepeatable(operation);
        if !sandbox_allows_network(state.sandbox) {
            return Err(DataviewJsError::Message(format!(
                "{operation} requires --sandbox net or higher"
            )));
        }
        if state
            .permissions
            .as_ref()
            .is_some_and(|permissions| !permissions.grant().network)
        {
            return Err(DataviewJsError::Message(format!(
                "permission denied: {operation} requires network access under the selected profile"
            )));
        }
        Ok(())
    }

    fn ensure_execute_access(state: &JsEvalState, operation: &str) -> Result<(), DataviewJsError> {
        ensure_static_mode_allows(state, operation, "host execution")?;
        crate::render_inputs::record_unrepeatable(operation);
        if state.sandbox != JsRuntimeSandbox::None {
            return Err(DataviewJsError::Message(format!(
                "{operation} requires --sandbox none"
            )));
        }
        let permissions = state.permissions.as_ref().ok_or_else(|| {
            DataviewJsError::Message(format!(
                "permission denied: {operation} requires an explicit profile with execute access"
            ))
        })?;
        permissions
            .check_execute()
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;
        Ok(())
    }

    fn ensure_shell_access(state: &JsEvalState, operation: &str) -> Result<(), DataviewJsError> {
        ensure_static_mode_allows(state, operation, "shell execution")?;
        if state.sandbox != JsRuntimeSandbox::None {
            return Err(DataviewJsError::Message(format!(
                "{operation} requires --sandbox none"
            )));
        }
        let permissions = state.permissions.as_ref().ok_or_else(|| {
            DataviewJsError::Message(format!(
                "permission denied: {operation} requires an explicit profile with shell and execute access"
            ))
        })?;
        permissions
            .check_shell()
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;
        permissions
            .check_execute()
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;
        Ok(())
    }

    /// `vault.calendar.*` and `vault.contacts.*`: reads work in every tier
    /// (they read device-local replicas, never the network), but not in
    /// reproducible renders, since replicas change with every refresh.
    /// `calendar.materialize` writes a note and needs the `fs` tier.
    fn pim_call(state: &JsEvalState, method: &str, args: &Value) -> Result<Value, DataviewJsError> {
        let operation = format!("vault.{method}()");
        if state.deterministic_static {
            return Err(static_mode_denied(
                &operation,
                "calendar and contact sources",
            ));
        }
        if method == "calendar.materialize" {
            ensure_static_mode_allows(state, &operation, "filesystem writes")?;
            ensure_fs_access(state, &operation)?;
        }
        crate::render_inputs::record_unrepeatable("calendar and contact sources");
        let host = dataview_js_pim_host().ok_or_else(|| {
            DataviewJsError::Message(format!(
                "{operation} is not available: calendar and contact sources need the Vulcan application"
            ))
        })?;
        host.call(&state.paths, state.permissions.as_ref(), method, args)
            .map_err(DataviewJsError::Message)
    }

    fn ensure_write_access(
        state: &JsEvalState,
        path: &str,
        operation: &str,
    ) -> Result<(), DataviewJsError> {
        ensure_static_mode_allows(state, operation, "filesystem writes")?;
        ensure_fs_access(state, operation)?;
        if let Some(permissions) = state.permissions.as_ref() {
            permissions
                .check_write_path(path)
                .map_err(|error| DataviewJsError::Message(error.to_string()))?;
        }
        Ok(())
    }

    fn ensure_read_access(
        state: &JsEvalState,
        path: &str,
        operation: &str,
    ) -> Result<(), DataviewJsError> {
        ensure_fs_access(state, operation)?;
        if let Some(permissions) = state.permissions.as_ref() {
            permissions
                .check_read_path(path)
                .map_err(|error| DataviewJsError::Message(error.to_string()))?;
        }
        Ok(())
    }

    fn ensure_refactor_access(
        state: &JsEvalState,
        path: &str,
        operation: &str,
    ) -> Result<(), DataviewJsError> {
        ensure_static_mode_allows(state, operation, "filesystem writes")?;
        ensure_fs_access(state, operation)?;
        if let Some(permissions) = state.permissions.as_ref() {
            permissions
                .check_refactor_path(path)
                .map_err(|error| DataviewJsError::Message(error.to_string()))?;
        }
        Ok(())
    }

    fn ensure_unrestricted_refactor_scope(
        state: &JsEvalState,
        operation: &str,
    ) -> Result<(), DataviewJsError> {
        ensure_static_mode_allows(state, operation, "filesystem writes")?;
        ensure_fs_access(state, operation)?;
        if let Some(permissions) = state.permissions.as_ref() {
            let filter = permissions.refactor_filter();
            if !filter.path_permission().is_unrestricted() {
                return Err(DataviewJsError::Message(format!(
                    "permission denied: {operation} requires unrestricted refactor scope under the selected profile"
                )));
            }
        }
        Ok(())
    }

    /// Apply a planned refactor: through the host's committer when it
    /// manages a touched note (an mdbase record), otherwise as an ordinary
    /// batch that refuses files changed since planning.
    fn commit_refactor_plan(
        state: &JsEvalState,
        plan: Result<crate::refactor::RefactorWritePlan, crate::refactor::RefactorError>,
    ) -> Result<Value, DataviewJsError> {
        let plan = plan.map_err(|error| DataviewJsError::Message(error.to_string()))?;
        if !plan.changes.is_empty() {
            let changes = plan
                .changes
                .iter()
                .map(|change| DataviewJsMutationChange {
                    path: change.path.clone(),
                    before: change.before.clone(),
                    after: change.after.clone(),
                })
                .collect::<Vec<_>>();
            let handled = match state.mutation_committer.as_ref() {
                Some(committer) => committer
                    .commit(&changes)
                    .map_err(DataviewJsError::Message)?,
                None => false,
            };
            if !handled {
                crate::ordinary_write::apply_ordinary_write_batch(&state.paths, &plan.changes)
                    .map_err(|error| DataviewJsError::Message(error.to_string()))?;
            }
        }
        scan_and_reload_state(state)?;
        let mut report = plan.report;
        report.dry_run = false;
        serde_json::to_value(report).map_err(|error| DataviewJsError::Message(error.to_string()))
    }

    fn ensure_no_transaction(state: &JsEvalState, operation: &str) -> Result<(), DataviewJsError> {
        let transaction = state.transaction.lock().map_err(|_| {
            DataviewJsError::Message("DataviewJS transaction lock poisoned".to_string())
        })?;
        if transaction.is_some() {
            Err(DataviewJsError::Message(format!(
                "{operation} is not supported inside vault.transaction()"
            )))
        } else {
            Ok(())
        }
    }

    fn record_transaction_original(state: &JsEvalState, path: &str) -> Result<(), DataviewJsError> {
        let mut transaction = state.transaction.lock().map_err(|_| {
            DataviewJsError::Message("DataviewJS transaction lock poisoned".to_string())
        })?;
        let Some(transaction) = transaction.as_mut() else {
            return Ok(());
        };
        if transaction.originals.contains_key(path) {
            return Ok(());
        }
        // Editors' unsaved text lands first, so the transaction starts from
        // and rolls back to it, and their document sees no uncommitted state.
        if let Some(host) = dataview_js_coedit_host() {
            if let Some(release) = host
                .hold(&state.paths, path)
                .map_err(DataviewJsError::Message)?
            {
                transaction
                    .holds
                    .insert(path.to_string(), JsHold(Some(release)));
            }
        }
        let absolute = state.paths.vault_root().join(path);
        let original = if absolute.is_file() {
            Some(
                fs::read_to_string(&absolute)
                    .map_err(|error| DataviewJsError::Message(error.to_string()))?,
            )
        } else {
            None
        };
        transaction.originals.insert(path.to_string(), original);
        Ok(())
    }

    fn scan_and_reload_state(state: &JsEvalState) -> Result<(), DataviewJsError> {
        scan_vault(&state.paths, ScanMode::Incremental)
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;
        reload_note_index(state)
    }

    fn run_host_exec(
        state: &JsEvalState,
        argv: &Value,
        options: &HostCommandOptions,
    ) -> Result<HostProcessReport, DataviewJsError> {
        let argv = parse_host_argv(argv)?;
        if state.granted_host_commands.contains(&argv) {
            // A device-granted command runs from any sandbox tier, exactly
            // as granted: no environment overrides that could change what
            // the program does.
            ensure_static_mode_allows(state, "host.exec()", "host execution")?;
            if options.env.as_ref().is_some_and(|env| !env.is_empty()) {
                return Err(DataviewJsError::Message(
                    "host.exec() cannot override the environment of a granted host command"
                        .to_string(),
                ));
            }
        } else {
            ensure_execute_access(state, "host.exec()").map_err(|error| {
                if state.granted_host_commands.is_empty() {
                    error
                } else {
                    DataviewJsError::Message(format!(
                        "{error}; this tool's granted host commands are {:?}",
                        state.granted_host_commands
                    ))
                }
            })?;
        }
        let cwd = resolve_host_cwd(state, options.cwd.as_deref())?;
        let timeout = effective_host_timeout(options.timeout_ms, state.runtime_timeout)?;
        let max_output_bytes = effective_host_max_output_bytes(options.max_output_bytes)?;
        let mut process = ProcessCommand::new(&argv[0]);
        process
            .args(&argv[1..])
            .current_dir(&cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        apply_host_env_overrides(&mut process, options.env.as_ref());
        run_host_process(
            process,
            HostInvocation::Exec { argv },
            &cwd,
            timeout,
            max_output_bytes,
        )
    }

    fn run_host_shell(
        state: &JsEvalState,
        command: &str,
        options: &HostCommandOptions,
    ) -> Result<HostProcessReport, DataviewJsError> {
        ensure_shell_access(state, "host.shell()")?;
        let command = command.trim();
        if command.is_empty() {
            return Err(DataviewJsError::Message(
                "host.shell() requires a non-empty command".to_string(),
            ));
        }
        let cwd = resolve_host_cwd(state, options.cwd.as_deref())?;
        let timeout = effective_host_timeout(options.timeout_ms, state.runtime_timeout)?;
        let max_output_bytes = effective_host_max_output_bytes(options.max_output_bytes)?;
        let shell = state
            .shell_path
            .as_deref()
            .unwrap_or(default_system_shell());
        let mut process = ProcessCommand::new(shell);
        configure_host_shell_command(&mut process, state.shell_path.as_deref(), command);
        process
            .current_dir(&cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        apply_host_env_overrides(&mut process, options.env.as_ref());
        run_host_process(
            process,
            HostInvocation::Shell {
                command: command.to_string(),
                shell: shell.display().to_string(),
            },
            &cwd,
            timeout,
            max_output_bytes,
        )
    }

    fn parse_host_argv(argv: &Value) -> Result<Vec<String>, DataviewJsError> {
        let Value::Array(items) = argv else {
            return Err(DataviewJsError::Message(
                "host.exec() requires argv to be a JSON array of strings".to_string(),
            ));
        };
        if items.is_empty() {
            return Err(DataviewJsError::Message(
                "host.exec() requires argv[0] to name a program".to_string(),
            ));
        }
        items
            .iter()
            .map(|item| match item {
                Value::String(value) => Ok(value.clone()),
                _ => Err(DataviewJsError::Message(
                    "host.exec() requires argv to be a JSON array of strings".to_string(),
                )),
            })
            .collect()
    }

    fn resolve_host_cwd(
        state: &JsEvalState,
        cwd: Option<&str>,
    ) -> Result<PathBuf, DataviewJsError> {
        let Some(cwd) = cwd.filter(|value| !value.trim().is_empty()) else {
            return Ok(state.paths.vault_root().to_path_buf());
        };
        let normalized = normalize_vault_path(
            state.paths.vault_root(),
            cwd,
            state.current_file.as_deref(),
            false,
        )?;
        let absolute = state.paths.vault_root().join(&normalized);
        if !absolute.is_dir() {
            return Err(DataviewJsError::Message(format!(
                "host execution cwd `{normalized}` is not a directory"
            )));
        }
        Ok(absolute)
    }

    fn effective_host_timeout(
        requested_timeout_ms: Option<u64>,
        runtime_timeout: Option<Duration>,
    ) -> Result<Duration, DataviewJsError> {
        let inherited_timeout = runtime_timeout.unwrap_or(DEFAULT_HOST_TIMEOUT);
        match requested_timeout_ms {
            Some(0) => Err(DataviewJsError::Message(
                "host execution timeout must be greater than 0ms".to_string(),
            )),
            Some(timeout_ms) => Ok(inherited_timeout.min(Duration::from_millis(timeout_ms))),
            None => Ok(inherited_timeout),
        }
    }

    fn effective_host_max_output_bytes(
        requested_max_output_bytes: Option<usize>,
    ) -> Result<usize, DataviewJsError> {
        match requested_max_output_bytes {
            Some(0) => Err(DataviewJsError::Message(
                "host execution max_output_bytes must be greater than 0".to_string(),
            )),
            Some(max_output_bytes) => Ok(max_output_bytes.min(MAX_HOST_MAX_OUTPUT_BYTES)),
            None => Ok(DEFAULT_HOST_MAX_OUTPUT_BYTES),
        }
    }

    fn apply_host_env_overrides(process: &mut ProcessCommand, env: Option<&Map<String, Value>>) {
        let Some(env) = env else {
            return;
        };
        for (key, value) in env {
            match value {
                Value::Null => {
                    process.env_remove(key);
                }
                other => {
                    process.env(key, json_value_to_host_env_string(other));
                }
            }
        }
    }

    fn json_value_to_host_env_string(value: &Value) -> String {
        match value {
            Value::Null => String::new(),
            Value::Bool(value) => value.to_string(),
            Value::Number(value) => value.to_string(),
            Value::String(value) => value.clone(),
            Value::Array(items) => items
                .iter()
                .map(json_value_to_host_env_string)
                .collect::<Vec<_>>()
                .join(","),
            Value::Object(object) => Value::Object(object.clone()).to_string(),
        }
    }

    fn run_host_process(
        mut process: ProcessCommand,
        invocation: HostInvocation,
        cwd: &Path,
        timeout: Duration,
        max_output_bytes: usize,
    ) -> Result<HostProcessReport, DataviewJsError> {
        let mut child = process
            .spawn()
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| DataviewJsError::Message("failed to capture stdout".to_string()))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| DataviewJsError::Message("failed to capture stderr".to_string()))?;
        let stdout_handle =
            thread::spawn(move || read_captured_process_output(stdout, max_output_bytes));
        let stderr_handle =
            thread::spawn(move || read_captured_process_output(stderr, max_output_bytes));
        let started = Instant::now();
        let mut timed_out = false;
        let status = loop {
            if let Some(status) = child
                .try_wait()
                .map_err(|error| DataviewJsError::Message(error.to_string()))?
            {
                break status;
            }
            if started.elapsed() >= timeout {
                timed_out = true;
                let _ = child.kill();
                break child
                    .wait()
                    .map_err(|error| DataviewJsError::Message(error.to_string()))?;
            }
            thread::sleep(Duration::from_millis(10));
        };
        let stdout = stdout_handle
            .join()
            .map_err(|_| DataviewJsError::Message("stdout capture thread panicked".to_string()))?
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;
        let stderr = stderr_handle
            .join()
            .map_err(|_| DataviewJsError::Message("stderr capture thread panicked".to_string()))?
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;

        Ok(HostProcessReport {
            invocation,
            cwd: cwd.display().to_string(),
            success: status.success() && !timed_out,
            exit_code: status.code(),
            stdout: stdout.text,
            stderr: stderr.text,
            truncated_stdout: stdout.truncated,
            truncated_stderr: stderr.truncated,
            timed_out,
            duration_ms: started.elapsed().as_millis(),
        })
    }

    fn read_captured_process_output(
        mut reader: impl Read,
        max_output_bytes: usize,
    ) -> std::io::Result<CapturedProcessOutput> {
        let mut buffer = Vec::new();
        let mut chunk = [0_u8; 8192];
        let mut truncated = false;
        loop {
            let read = reader.read(&mut chunk)?;
            if read == 0 {
                break;
            }
            if buffer.len() < max_output_bytes {
                let remaining = max_output_bytes - buffer.len();
                let take = remaining.min(read);
                buffer.extend_from_slice(&chunk[..take]);
                if take < read {
                    truncated = true;
                }
            } else {
                truncated = true;
            }
        }
        Ok(CapturedProcessOutput {
            text: String::from_utf8_lossy(&buffer).into_owned(),
            truncated,
        })
    }

    fn default_system_shell() -> &'static Path {
        #[cfg(target_os = "windows")]
        {
            Path::new("powershell")
        }
        #[cfg(not(target_os = "windows"))]
        {
            Path::new("/bin/sh")
        }
    }

    fn configure_host_shell_command(
        process: &mut ProcessCommand,
        shell: Option<&Path>,
        command: &str,
    ) {
        #[cfg(target_os = "windows")]
        {
            let shell_name = shell
                .and_then(|value| value.file_name())
                .and_then(|value| value.to_str())
                .unwrap_or("powershell")
                .to_ascii_lowercase();
            if shell_name == "cmd" || shell_name == "cmd.exe" {
                process.arg("/C").arg(command);
            } else if shell_name.contains("powershell")
                || shell_name == "pwsh"
                || shell_name == "pwsh.exe"
            {
                process.arg("-NoProfile").arg("-Command").arg(command);
            } else {
                process.arg("-lc").arg(command);
            }
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _ = shell;
            process.arg("-lc").arg(command);
        }
    }

    fn mutation_note_response(state: &JsEvalState, path: &str) -> Result<Value, DataviewJsError> {
        let mut note_index = state.note_index.lock().map_err(|_| {
            DataviewJsError::Message("DataviewJS note index lock poisoned".to_string())
        })?;
        note_index.hydrate(state, IndexNeed::Paths(vec![path.to_string()]))?;
        let note = note_index
            .note(path)
            .ok_or_else(|| DataviewJsError::Message(format!("note is not indexed: {path}")))?;
        Ok(serde_json::json!({
            "note": page_object(note, Some(state.paths.vault_root())),
        }))
    }

    fn payload_string<'a>(payload: &'a Value, key: &str) -> Result<&'a str, DataviewJsError> {
        payload
            .get(key)
            .and_then(Value::as_str)
            .ok_or_else(|| DataviewJsError::Message(format!("missing string field `{key}`")))
    }

    fn payload_bool(payload: &Value, key: &str) -> bool {
        payload.get(key).and_then(Value::as_bool).unwrap_or(false)
    }

    fn render_note_document(
        frontmatter: Option<&Value>,
        body: &str,
    ) -> Result<String, DataviewJsError> {
        let mut rendered = String::new();
        if let Some(frontmatter) = frontmatter.filter(|value| !value.is_null()) {
            if !frontmatter.is_object() {
                return Err(DataviewJsError::Message(
                    "note frontmatter must be a JSON object".to_string(),
                ));
            }
            let yaml_source = crate::frontmatter_yaml::to_string(frontmatter)
                .map_err(|error| DataviewJsError::Message(error.to_string()))?;
            let yaml = strip_yaml_doc_marker(&yaml_source);
            rendered.push_str("---\n");
            rendered.push_str(yaml.trim_end_matches('\n'));
            rendered.push_str("\n---");
            if body.is_empty() {
                rendered.push('\n');
            } else {
                rendered.push_str("\n\n");
            }
        }
        rendered.push_str(body);
        Ok(rendered)
    }

    fn preserve_existing_frontmatter(existing: &str, body: &str) -> String {
        find_frontmatter_block(existing).map_or_else(
            || body.to_string(),
            |(_, _, body_start)| {
                let mut rendered = existing[..body_start].to_string();
                rendered.push_str(body);
                rendered
            },
        )
    }

    fn strip_yaml_doc_marker(yaml: &str) -> &str {
        yaml.strip_prefix("---\n").unwrap_or(yaml)
    }

    fn render_property_value(value: &Value) -> Result<String, DataviewJsError> {
        let yaml = yaml_serde::to_string(value)
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;
        Ok(strip_yaml_doc_marker(&yaml).trim().to_string())
    }

    fn find_frontmatter_block(source: &str) -> Option<(usize, usize, usize)> {
        let mut lines = source.split_inclusive('\n');
        let first_line = lines.next()?;
        if !matches!(first_line, "---\n" | "---\r\n" | "---") {
            return None;
        }

        let yaml_start = first_line.len();
        let mut offset = yaml_start;
        for line in lines {
            let trimmed = line.trim_end_matches(['\n', '\r']);
            if trimmed == "---" {
                return Some((yaml_start, offset, offset + line.len()));
            }
            offset += line.len();
        }
        None
    }

    fn append_at_end(contents: &str, entry: &str) -> String {
        let mut prefix = contents.trim_end_matches('\n').to_string();
        if !prefix.is_empty() {
            prefix.push_str("\n\n");
        }
        prefix.push_str(entry.trim_end());
        prefix.push('\n');
        prefix
    }

    fn prepend_entry_after_frontmatter(contents: &str, entry: &str) -> String {
        let body_start =
            find_frontmatter_block(contents).map_or(0, |(_, _, body_start)| body_start);
        let prefix = &contents[..body_start];
        let body = contents[body_start..].trim_start_matches('\n');
        let mut updated = prefix.to_string();
        updated.push_str(entry.trim_end());
        updated.push('\n');
        if !body.is_empty() {
            updated.push('\n');
            updated.push_str(body.trim_end_matches('\n'));
            updated.push('\n');
        }
        updated
    }

    fn append_under_heading(contents: &str, heading: &str, entry: &str) -> String {
        let heading = heading.trim();
        if heading.is_empty() {
            return append_at_end(contents, entry);
        }

        let heading_level = markdown_heading_level(heading);
        let mut offset = 0usize;
        let mut insert_at = None;
        for line in contents.split_inclusive('\n') {
            let trimmed = line.trim_end_matches(['\n', '\r']);
            if insert_at.is_none() && trimmed == heading {
                insert_at = Some(offset + line.len());
            } else if insert_at.is_some()
                && markdown_heading_level(trimmed).is_some_and(|level| Some(level) <= heading_level)
            {
                insert_at = Some(offset);
                break;
            }
            offset += line.len();
        }

        if let Some(insert_at) = insert_at {
            let mut prefix = String::new();
            prefix.push_str(&contents[..insert_at]);
            if !prefix.ends_with('\n') {
                prefix.push('\n');
            }
            if !prefix.ends_with("\n\n") {
                prefix.push('\n');
            }
            let mut updated = prefix;
            updated.push_str(entry.trim_end());
            updated.push('\n');
            if insert_at < contents.len() && !contents[insert_at..].starts_with('\n') {
                updated.push('\n');
            }
            updated.push_str(&contents[insert_at..]);
            updated
        } else {
            let mut prefix = contents.trim_end_matches('\n').to_string();
            if !prefix.is_empty() {
                prefix.push_str("\n\n");
            }
            prefix.push_str(heading);
            prefix.push_str("\n\n");
            prefix.push_str(entry.trim_end());
            prefix.push('\n');
            prefix
        }
    }

    fn markdown_heading_level(line: &str) -> Option<usize> {
        let hashes = line.chars().take_while(|ch| *ch == '#').count();
        (hashes > 0 && hashes <= 6 && line.chars().nth(hashes).is_some_and(char::is_whitespace))
            .then_some(hashes)
    }

    fn apply_note_patch(
        source: &str,
        find: &str,
        replace: &str,
        regex: bool,
        replace_all: bool,
    ) -> Result<(String, usize), DataviewJsError> {
        let matches = if regex {
            let regex =
                Regex::new(find).map_err(|error| DataviewJsError::Message(error.to_string()))?;
            regex
                .find_iter(source)
                .map(|matched| {
                    if matched.start() == matched.end() {
                        Err(DataviewJsError::Message(
                            "regex patterns for vault.patch() must not match empty strings"
                                .to_string(),
                        ))
                    } else {
                        Ok((
                            matched.start(),
                            matched.end(),
                            regex.replace(matched.as_str(), replace).into_owned(),
                        ))
                    }
                })
                .collect::<Result<Vec<_>, _>>()?
        } else {
            source
                .match_indices(find)
                .map(|(start, matched)| (start, start + matched.len(), replace.to_string()))
                .collect::<Vec<_>>()
        };

        match matches.len() {
            0 => Err(DataviewJsError::Message(
                "pattern not found in note".to_string(),
            )),
            count if count > 1 && !replace_all => Err(DataviewJsError::Message(format!(
                "pattern matched {count} times; rerun with opts.all = true to replace every match"
            ))),
            count => {
                let mut updated = source.to_string();
                for (start, end, replacement) in matches.iter().rev() {
                    updated.replace_range(*start..*end, replacement);
                }
                Ok((updated, count))
            }
        }
    }

    fn render_inbox_entry(format: &str, text: &str, datetime: &str, date: &str) -> String {
        format
            .replace("{text}", text.trim_end())
            .replace("{date}", date)
            .replace("{time}", datetime.split('T').nth(1).unwrap_or(datetime))
            .replace("{datetime}", datetime)
    }

    /// Now on the local wall clock with its UTC offset (`Z` in UTC), as the
    /// CLI inbox renders `{datetime}`.
    fn current_local_timestamp_string() -> String {
        let utc = crate::current_utc_timestamp_ms();
        let local = crate::expression::value::DataviewTimeZone::System.localize_utc_ms(utc);
        let offset_minutes = (local - utc) / 60_000;
        let suffix = if offset_minutes == 0 {
            "Z".to_string()
        } else {
            let sign = if offset_minutes < 0 { '-' } else { '+' };
            let minutes = offset_minutes.abs();
            format!("{sign}{:02}:{:02}", minutes / 60, minutes % 60)
        };
        let seconds = local.div_euclid(1_000);
        let days_since_epoch = seconds.div_euclid(86_400);
        let seconds_of_day = seconds.rem_euclid(86_400);
        let hour = seconds_of_day / 3_600;
        let minute = (seconds_of_day % 3_600) / 60;
        let second = seconds_of_day % 60;
        let (year, month, day) = civil_from_days(days_since_epoch);
        format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}{suffix}")
    }

    fn civil_from_days(days_since_epoch: i64) -> (i64, i64, i64) {
        let z = days_since_epoch + 719_468;
        let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
        let doe = z - era * 146_097;
        let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
        let y = yoe + era * 400;
        let day_of_year = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * day_of_year + 2) / 153;
        let day = day_of_year - (153 * mp + 2) / 5 + 1;
        let month = mp + if mp < 10 { 3 } else { -9 };
        let year = y + i64::from(month <= 2);
        (year, month, day)
    }

    #[cfg(not(feature = "web"))]
    fn run_js_web_search(
        state: &JsEvalState,
        _query: &str,
        _limit: usize,
    ) -> Result<WebSearchReport, DataviewJsError> {
        ensure_network_access(state, "web.search()")?;
        Err(DataviewJsError::Message(
            "web.search() needs a Vulcan build with the `web` feature".to_string(),
        ))
    }

    #[cfg(not(feature = "web"))]
    fn run_js_web_fetch(
        state: &JsEvalState,
        _url: &str,
        _mode: &str,
    ) -> Result<WebFetchReport, DataviewJsError> {
        ensure_network_access(state, "web.fetch()")?;
        Err(DataviewJsError::Message(
            "web.fetch() needs a Vulcan build with the `web` feature".to_string(),
        ))
    }

    #[cfg(feature = "web")]
    fn run_js_web_search(
        state: &JsEvalState,
        query: &str,
        limit: usize,
    ) -> Result<WebSearchReport, DataviewJsError> {
        ensure_network_access(state, "web.search()")?;
        let prepared =
            prepare_search_backend(&state.web_config, None).map_err(DataviewJsError::Message)?;
        if let Some(permissions) = state.permissions.as_ref() {
            permissions
                .check_network(&prepared.base_url)
                .map_err(|error| DataviewJsError::Message(error.to_string()))?;
        }
        search_web(&state.web_config.user_agent, &prepared, query, limit)
            .map_err(DataviewJsError::Message)
    }

    #[cfg(feature = "web")]
    fn run_js_web_fetch(
        state: &JsEvalState,
        url: &str,
        mode: &str,
    ) -> Result<WebFetchReport, DataviewJsError> {
        ensure_network_access(state, "web.fetch()")?;
        if let Some(permissions) = state.permissions.as_ref() {
            permissions
                .check_network(url)
                .map_err(|error| DataviewJsError::Message(error.to_string()))?;
        }
        fetch_web(&state.web_config, url, mode).map_err(DataviewJsError::Message)
    }

    /// The paths `dv.pages(source)` returns, sorted: every readable note
    /// without a source, else the source's selection within the runtime's
    /// readable universe (QRY.2), so hidden notes neither appear nor resolve.
    fn select_pages(
        state: &JsEvalState,
        note_index: &JsNoteIndex,
        source: Option<&str>,
    ) -> Result<(IndexNeed, Vec<String>), DataviewJsError> {
        let Some(source) = source.filter(|value| !value.trim().is_empty()) else {
            // Dataview indexes Markdown notes only, as `FROM ""` selects.
            let mut all = note_index
                .by_path
                .keys()
                .filter(|path| crate::paths::has_markdown_extension(path))
                .cloned()
                .collect::<Vec<_>>();
            all.sort();
            return Ok((IndexNeed::All, all));
        };
        let filter = state.permissions.as_ref().map(PermissionGuard::read_filter);
        let mut selected = crate::dql::select_source_paths(
            &state.paths,
            source,
            state.current_file.as_deref(),
            &note_index.notes,
            filter.as_ref(),
        )
        .map_err(|error| DataviewJsError::Message(error.to_string()))?
        .into_iter()
        .collect::<Vec<_>>();
        selected.sort();
        Ok((IndexNeed::Paths(selected.clone()), selected))
    }

    /// Page objects for `paths`; list and task positions need `vault_root`.
    fn pages_for_paths(
        note_index: &JsNoteIndex,
        paths: &[String],
        vault_root: Option<&Path>,
    ) -> Vec<Value> {
        let mut pages = paths
            .iter()
            .filter_map(|path| note_index.note(path))
            .map(|note| page_object(note, vault_root))
            .collect::<Vec<_>>();
        pages.sort_by(|left, right| {
            compare_json_ordering(
                left.get("file")
                    .and_then(|file| file.get("path"))
                    .unwrap_or(&Value::Null),
                right
                    .get("file")
                    .and_then(|file| file.get("path"))
                    .unwrap_or(&Value::Null),
            )
        });
        pages
    }

    /// File-object fields read from hydrated rows (tags, links, tasks,
    /// lists); lazy page objects omit them until first read.
    ///
    /// `properties` is stored, not hydrated, but repeats the page's own
    /// fields, so lazy pages leave it out until read rather than carry
    /// every field twice.
    const LAZY_FILE_FIELDS: [&str; 7] = [
        "etags",
        "inlinks",
        "lists",
        "outlinks",
        "properties",
        "tags",
        "tasks",
    ];

    /// Page objects for `paths` without [`LAZY_FILE_FIELDS`], from stored
    /// fields only.
    ///
    /// Each lazy field is a `null` placeholder in its place among the file
    /// object's sorted keys, so the reviver defines the fields in order
    /// without sorting, and none of them is computed here.
    fn lazy_pages_for_paths(note_index: &JsNoteIndex, paths: &[String]) -> Vec<Value> {
        lazy_page_notes(note_index, paths)
            .into_iter()
            .map(lazy_page_object)
            .collect()
    }

    /// The notes of `paths` in page order: sorted by path before the pages
    /// are built, rather than comparing the built pages' `file.path` values.
    fn lazy_page_notes<'a>(note_index: &'a JsNoteIndex, paths: &[String]) -> Vec<&'a NoteRecord> {
        let mut notes = paths
            .iter()
            .filter_map(|path| note_index.note(path))
            .collect::<Vec<_>>();
        notes.sort_by(|left, right| compare_page_paths(&left.document_path, &right.document_path));
        notes
    }

    /// Pages' order by path, as `compare_json_ordering` orders the paths as
    /// strings. A Markdown path is never a date, duration, or link, so two
    /// of them compare as plain strings; anything else takes the full
    /// comparison.
    fn compare_page_paths(left: &str, right: &str) -> Ordering {
        let plain = |path: &str| {
            std::path::Path::new(path)
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
        };
        if plain(left) && plain(right) {
            left.cmp(right)
        } else {
            compare_json_ordering(
                &Value::String(left.to_string()),
                &Value::String(right.to_string()),
            )
        }
    }

    fn lazy_page_object(note: &NoteRecord) -> Value {
        let file = FileMetadataResolver::object_with_placeholders(note, &LAZY_FILE_FIELDS);
        page_object_with_file(note, file)
    }

    /// A lazy file field, as a value or already written as JSON.
    enum LazyField {
        Value(Value),
        Json(String),
    }

    /// Note the page set just added to `note_index` as `state`'s.
    fn record_page_set(state: &JsEvalState, note_index: &mut JsNoteIndex) {
        if let Ok(mut own) = state.own_page_sets.lock() {
            own.push((note_index.generation, note_index.page_sets.len() - 1));
            note_index.live_page_sets += 1;
        }
    }

    /// One lazy file field of a page from a lazy page set, hydrating the
    /// whole set on first read, in the universe the page came from.
    fn read_lazy_page_field(
        state: &JsEvalState,
        generation: usize,
        set: usize,
        path: &str,
        key: &str,
    ) -> Result<LazyField, DataviewJsError> {
        if !LAZY_FILE_FIELDS.contains(&key) {
            return Err(DataviewJsError::Message(format!(
                "`{key}` is not a lazy page field"
            )));
        }
        let poisoned =
            || DataviewJsError::Message("DataviewJS note index lock poisoned".to_string());
        let mut current = state.note_index.lock().map_err(|_| poisoned())?;
        let mut retired = state.retired_note_indexes.lock().map_err(|_| poisoned())?;
        let note_index = if current.generation == generation {
            &mut *current
        } else {
            retired
                .iter_mut()
                .find(|index| index.generation == generation)
                .ok_or_else(|| DataviewJsError::Message("unknown page generation".to_string()))?
        };
        if key != "properties" && !note_index.hydrated.contains(path) && !note_index.complete {
            let selection = note_index
                .page_sets
                .get(set)
                .cloned()
                .ok_or_else(|| DataviewJsError::Message("unknown page set".to_string()))?;
            note_index.hydrate(state, IndexNeed::Paths(selection))?;
        }
        let vault_root = Some(state.paths.vault_root());
        let Some(note) = note_index.note(path) else {
            return Ok(LazyField::Value(Value::Null));
        };
        Ok(if key == "lists" {
            // Each item once, children by index: the reviver links them to
            // the same objects, as Dataview shares them. `keys` names every
            // key the items use, so the reviver reads them by name.
            LazyField::Json(crate::file_metadata::dataview_lists_json(
                note,
                note_source(note, vault_root).as_deref(),
            ))
        } else {
            LazyField::Value(dataview_file_field(note, key, vault_root))
        })
    }

    /// The note's source when its list items need it for Dataview's
    /// `list` and `position`: only rows indexed before those were stored do.
    fn note_source(note: &NoteRecord, vault_root: Option<&Path>) -> Option<String> {
        if !crate::file_metadata::dataview_lists_need_source(note) {
            return None;
        }
        crate::work_counters::record_note_read();
        vault_root.and_then(|root| read_recorded(root, &note.document_path).ok())
    }

    /// A `file` field as Dataview reports it: tags carry `#` and come in
    /// Dataview's order, body tags before frontmatter tags, and `tags` adds
    /// each tag's parents after it; lists and tasks are shaped as Dataview
    /// serializes them, with positions read from the note under
    /// `vault_root`.
    fn dataview_file_field(note: &NoteRecord, key: &str, vault_root: Option<&Path>) -> Value {
        match key {
            "lists" | "tasks" => {
                let source = note_source(note, vault_root);
                let items = crate::file_metadata::dataview_list_objects(note, source.as_deref());
                Value::Array(if key == "tasks" {
                    items
                        .into_iter()
                        .filter(|item| item["task"] == Value::Bool(true))
                        .collect()
                } else {
                    items
                })
            }
            "etags" => Value::Array(
                dataview_explicit_tags(note)
                    .into_iter()
                    .map(Value::String)
                    .collect(),
            ),
            "tags" => {
                let mut tags = Vec::<String>::new();
                for tag in dataview_explicit_tags(note) {
                    let mut current = tag.as_str();
                    loop {
                        if !tags.iter().any(|seen| seen == current) {
                            tags.push(current.to_string());
                        }
                        match current.rfind('/') {
                            Some(slash) => current = &current[..slash],
                            None => break,
                        }
                    }
                }
                Value::Array(tags.into_iter().map(Value::String).collect())
            }
            _ => FileMetadataResolver::field(note, key),
        }
    }

    fn dataview_file_object(note: &NoteRecord, vault_root: Option<&Path>) -> Value {
        let mut object = FileMetadataResolver::object(note);
        if let Value::Object(fields) = &mut object {
            for key in ["tags", "etags", "lists", "tasks"] {
                if fields.contains_key(key) {
                    fields.insert(key.to_string(), dataview_file_field(note, key, vault_root));
                }
            }
        }
        object
    }

    /// The note's tags with `#`, deduplicated: body tags first, then the
    /// frontmatter `tags`/`tag` values, split on commas and spaces as
    /// Dataview splits them.
    fn dataview_explicit_tags(note: &NoteRecord) -> Vec<String> {
        fn collect(value: &Value, into: &mut Vec<String>) {
            match value {
                Value::Array(items) => items.iter().for_each(|item| collect(item, into)),
                Value::Null | Value::Bool(false) => {}
                Value::String(text) => into.extend(
                    text.split(|ch: char| ch == ',' || ch.is_whitespace())
                        .filter(|part| !part.is_empty())
                        .map(str::to_string),
                ),
                other => into.push(other.to_string()),
            }
        }
        let with_hash = |tag: &str| {
            if tag.starts_with('#') {
                tag.to_string()
            } else {
                format!("#{tag}")
            }
        };
        let mut frontmatter = Vec::new();
        if let Value::Object(fields) = &note.frontmatter {
            for (key, value) in fields {
                if key.eq_ignore_ascii_case("tags") || key.eq_ignore_ascii_case("tag") {
                    collect(value, &mut frontmatter);
                }
            }
        }
        let frontmatter = frontmatter
            .iter()
            .map(|tag| with_hash(tag))
            .collect::<Vec<_>>();
        let mut tags = Vec::<String>::new();
        let body = note
            .tags
            .iter()
            .map(|tag| with_hash(tag))
            .filter(|tag| !frontmatter.contains(tag));
        for tag in body.chain(frontmatter.iter().cloned()) {
            if !tags.contains(&tag) {
                tags.push(tag);
            }
        }
        tags
    }

    /// `file` as a page's exact path, with or without `.md`: the match note
    /// resolution tries first, found in the page universe without a cache
    /// query, so scripts that call `dv.page()` per link stay fast.
    fn indexed_page_path(note_index: &JsNoteIndex, file: &str) -> Option<String> {
        if note_index.note(file).is_some() {
            return Some(file.to_string());
        }
        let with_extension = format!("{file}.md");
        note_index
            .note(&with_extension)
            .is_some()
            .then_some(with_extension)
    }

    fn resolve_page_path(paths: &VaultPaths, file: &str) -> Result<String, DataviewJsError> {
        resolve_note_reference(paths, file)
            .map(|resolved| resolved.path)
            .or_else(|_| normalize_note_path_for_write(paths, file))
    }

    fn page_object_by_reference(
        paths: &VaultPaths,
        note_index: &std::collections::HashMap<String, NoteRecord>,
        file: &str,
    ) -> Result<Value, DataviewJsError> {
        let resolved_path = resolve_note_reference(paths, file)
            .map(|resolved| resolved.path)
            .or_else(|_| normalize_note_path_for_write(paths, file))?;
        Ok(
            note_by_path(note_index, &resolved_path).map_or(Value::Null, |note| {
                page_object(note, Some(paths.vault_root()))
            }),
        )
    }

    fn note_by_path<'a>(
        note_index: &'a std::collections::HashMap<String, NoteRecord>,
        path: &str,
    ) -> Option<&'a NoteRecord> {
        note_index.values().find(|note| note.document_path == path)
    }

    fn page_object(note: &NoteRecord, vault_root: Option<&Path>) -> Value {
        page_object_with_file(note, dataview_file_object(note, vault_root))
    }

    fn page_object_with_file(note: &NoteRecord, file: Value) -> Value {
        let mut fields = note
            .properties
            .as_object()
            .cloned()
            .unwrap_or_else(Map::new);
        fields.insert("file".to_string(), file);
        if !note.property_order.is_empty() {
            fields.insert(
                PAGE_KEY_ORDER.to_string(),
                Value::Array(
                    note.property_order
                        .iter()
                        .cloned()
                        .map(Value::String)
                        .collect(),
                ),
            );
        }
        Value::Object(fields)
    }

    /// `__vulcan_lazy_pages_json`'s response, written straight from the
    /// notes: building each page as a `Value` first would clone every
    /// page's properties and frontmatter only to drop them once written.
    /// It writes what serializing [`lazy_page_object`]s through
    /// [`ScriptJson`] writes, byte for byte.
    struct LazyPagesJson<'a> {
        generation: usize,
        set: usize,
        notes: Vec<&'a NoteRecord>,
    }

    impl Serialize for LazyPagesJson<'_> {
        fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            use serde::ser::SerializeMap;
            let mut map = serializer.serialize_map(Some(3))?;
            map.serialize_entry("generation", &self.generation)?;
            map.serialize_entry(
                "pages",
                &SerializeIter(self.notes.iter().copied().map(LazyPageJson)),
            )?;
            map.serialize_entry("set", &self.set)?;
            map.end()
        }
    }

    /// A sequence written from an iterator, once.
    struct SerializeIter<I>(I);

    impl<I> Serialize for SerializeIter<I>
    where
        I: Iterator + Clone,
        I::Item: Serialize,
    {
        fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            serializer.collect_seq(self.0.clone())
        }
    }

    /// One [`lazy_page_object`] as [`ScriptJson`] writes it: with the
    /// note's property order, `file` first and then the properties in that
    /// order; without, every key sorted, `file` among them. A property
    /// named `file` gives way to the file object either way.
    struct LazyPageJson<'a>(&'a NoteRecord);

    impl Serialize for LazyPageJson<'_> {
        fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            use serde::ser::SerializeMap;
            let note = self.0;
            let empty = Map::new();
            let properties = note.properties.as_object().unwrap_or(&empty);
            let file = LazyFileJson(note);
            let mut map = serializer.serialize_map(None)?;
            if note.property_order.is_empty() {
                let mut file_written = false;
                for (key, value) in properties {
                    if !file_written && key.as_str() >= "file" {
                        map.serialize_entry("file", &file)?;
                        file_written = true;
                    }
                    if key != "file" {
                        map.serialize_entry(key, &ScriptJson(value))?;
                    }
                }
                if !file_written {
                    map.serialize_entry("file", &file)?;
                }
            } else {
                map.serialize_entry("file", &file)?;
                let mut seen = std::collections::HashSet::new();
                let listed = note.property_order.iter().map(String::as_str);
                let rest = properties.keys().map(String::as_str);
                for key in listed.chain(rest) {
                    if key != PAGE_KEY_ORDER && key != "file" && seen.insert(key) {
                        if let Some(value) = properties.get(key) {
                            map.serialize_entry(key, &ScriptJson(value))?;
                        }
                    }
                }
            }
            map.end()
        }
    }

    /// A lazy page's `file` object as
    /// `FileMetadataResolver::object_with_placeholders(note, &LAZY_FILE_FIELDS)`
    /// serializes: its keys sorted, the lazy fields `null`, and the stored
    /// fields borrowed from the note rather than cloned.
    struct LazyFileJson<'a>(&'a NoteRecord);

    /// The file object's keys in the order a JSON object map sorts them.
    const FILE_KEYS_SORTED: [&str; 22] = [
        "aliases",
        "basename",
        "cday",
        "ctime",
        "day",
        "etags",
        "ext",
        "folder",
        "frontmatter",
        "inlinks",
        "link",
        "lists",
        "mday",
        "mtime",
        "name",
        "outlinks",
        "path",
        "properties",
        "size",
        "starred",
        "tags",
        "tasks",
    ];

    impl Serialize for LazyFileJson<'_> {
        fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            use serde::ser::SerializeMap;
            let note = self.0;
            let mut map = serializer.serialize_map(Some(FILE_KEYS_SORTED.len()))?;
            for key in FILE_KEYS_SORTED {
                if LAZY_FILE_FIELDS.contains(&key) {
                    map.serialize_entry(key, &Value::Null)?;
                    continue;
                }
                match key {
                    "path" => map.serialize_entry(key, &note.document_path)?,
                    "name" | "basename" => map.serialize_entry(key, &note.file_name)?,
                    "ext" => map.serialize_entry(key, &note.file_ext)?,
                    "size" => map.serialize_entry(key, &note.file_size)?,
                    "mtime" => map.serialize_entry(key, &note.file_mtime)?,
                    "ctime" => map.serialize_entry(key, &note.file_ctime)?,
                    "aliases" => map.serialize_entry(key, &note.aliases)?,
                    "starred" => map.serialize_entry(key, &note.starred)?,
                    "frontmatter" => map.serialize_entry(key, &ScriptJson(&note.frontmatter))?,
                    _ => map.serialize_entry(
                        key,
                        &ScriptJson(&FileMetadataResolver::field(note, key)),
                    )?,
                }
            }
            map.end()
        }
    }

    /// Marks a page object with its keys in Dataview's order; JSON handed
    /// to scripts writes the page's keys in that order and drops the mark.
    const PAGE_KEY_ORDER: &str = "\u{0}vulcan:key-order";

    /// A value serialized for scripts: objects marked with
    /// [`PAGE_KEY_ORDER`] list `file` first and then their keys in that
    /// order, then any others, as a Dataview page does.
    struct ScriptJson<'a>(&'a Value);

    impl Serialize for ScriptJson<'_> {
        fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            match self.0 {
                Value::Array(items) => serializer.collect_seq(items.iter().map(ScriptJson)),
                Value::Object(object) => {
                    let Some(order) = object.get(PAGE_KEY_ORDER).and_then(Value::as_array) else {
                        return serializer.collect_map(
                            object.iter().map(|(key, value)| (key, ScriptJson(value))),
                        );
                    };
                    let mut keys = Vec::with_capacity(object.len());
                    if object.contains_key("file") {
                        keys.push("file");
                    }
                    let mut seen = std::collections::HashSet::new();
                    let listed = order.iter().filter_map(Value::as_str);
                    let rest = object.keys().map(String::as_str);
                    for key in listed.chain(rest) {
                        if key != PAGE_KEY_ORDER
                            && key != "file"
                            && object.contains_key(key)
                            && seen.insert(key)
                        {
                            keys.push(key);
                        }
                    }
                    serializer
                        .collect_map(keys.into_iter().map(|key| (key, ScriptJson(&object[key]))))
                }
                other => other.serialize(serializer),
            }
        }
    }

    fn load_daily_page_object(
        paths: &VaultPaths,
        periodic_config: &crate::PeriodicConfig,
        note_index: &std::collections::HashMap<String, NoteRecord>,
        date: &str,
        deterministic_static: bool,
        operation: &str,
    ) -> Result<Value, DataviewJsError> {
        let normalized_date =
            normalize_daily_event_date(Some(date), deterministic_static, operation)?;
        let Some(path) = resolve_periodic_note(
            paths.vault_root(),
            periodic_config,
            "daily",
            &normalized_date,
        ) else {
            return Ok(Value::Null);
        };
        let Some(note) = note_by_path(note_index, &path) else {
            return Ok(Value::Null);
        };
        let events = load_events_for_periodic_note(paths, &path)
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;
        Ok(decorate_daily_page_object(
            note,
            &normalized_date,
            events,
            paths.vault_root(),
        ))
    }

    fn load_daily_range_objects(
        paths: &VaultPaths,
        note_index: &std::collections::HashMap<String, NoteRecord>,
        from: &str,
        to: &str,
        deterministic_static: bool,
        operation: &str,
    ) -> Result<Vec<Value>, DataviewJsError> {
        let (from, to) =
            normalize_daily_event_range(Some(from), Some(to), deterministic_static, operation)?;
        let daily_notes = list_daily_note_events(paths, &from, &to)
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;
        Ok(daily_notes
            .into_iter()
            .filter_map(|note| {
                note_by_path(note_index, &note.path).map(|record| {
                    decorate_daily_page_object(record, &note.date, note.events, paths.vault_root())
                })
            })
            .collect())
    }

    fn decorate_daily_page_object(
        note: &NoteRecord,
        date: &str,
        events: Vec<crate::PeriodicEvent>,
        vault_root: &Path,
    ) -> Value {
        let mut page = page_object(note, Some(vault_root));
        if let Value::Object(ref mut fields) = page {
            fields.insert(
                "events".to_string(),
                serde_json::to_value(events).unwrap_or(Value::Null),
            );
            fields.insert(
                "periodic".to_string(),
                serde_json::json!({
                    "type": "daily",
                    "date": date,
                    "path": note.document_path,
                }),
            );
        }
        page
    }

    fn normalize_daily_event_range(
        from: Option<&str>,
        to: Option<&str>,
        deterministic_static: bool,
        operation: &str,
    ) -> Result<(String, String), DataviewJsError> {
        let today = if deterministic_static {
            None
        } else {
            Some(today_local_string())
        };
        let from_date = match from {
            Some(value) => {
                normalize_daily_event_date(Some(value), deterministic_static, operation)?
            }
            None if to.is_some() => {
                normalize_daily_event_date(to, deterministic_static, operation)?
            }
            None => today
                .clone()
                .ok_or_else(|| static_mode_time_denied(operation))?,
        };
        let to_date = match to {
            Some(value) => {
                normalize_daily_event_date(Some(value), deterministic_static, operation)?
            }
            None if from.is_some() => from_date.clone(),
            None => today.ok_or_else(|| static_mode_time_denied(operation))?,
        };
        if from_date > to_date {
            return Err(DataviewJsError::Message(format!(
                "start date must be before or equal to end date: {from_date} > {to_date}"
            )));
        }
        Ok((from_date, to_date))
    }

    fn normalize_daily_event_date(
        raw: Option<&str>,
        deterministic_static: bool,
        operation: &str,
    ) -> Result<String, DataviewJsError> {
        let value = raw
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or("today");
        if value.eq_ignore_ascii_case("today") {
            return if deterministic_static {
                Err(static_mode_time_denied(operation))
            } else {
                Ok(today_local_string())
            };
        }
        let bytes = value.as_bytes();
        let valid_shape = bytes.len() == 10
            && bytes[4] == b'-'
            && bytes[7] == b'-'
            && bytes
                .iter()
                .enumerate()
                .all(|(index, byte)| matches!(index, 4 | 7) || byte.is_ascii_digit());
        if valid_shape && parse_date_like_string(value).is_some() {
            Ok(value.to_string())
        } else {
            Err(DataviewJsError::Message(format!(
                "invalid daily note date: {value}"
            )))
        }
    }

    /// Dataview's `resolveRelative`: `path` beside `origin_file` when that
    /// file exists, else from the vault root; a leading `/` always means
    /// the vault root. The result stays inside the vault.
    fn dataview_io_path(
        state: &JsEvalState,
        path: &str,
        origin_file: Option<&str>,
    ) -> Result<String, DataviewJsError> {
        let vault_root = state.paths.vault_root();
        let chosen = match origin_file {
            None => path.to_string(),
            Some(_) if path.starts_with('/') => path[1..].to_string(),
            Some(origin) => {
                let parent = Path::new(origin).parent().unwrap_or_else(|| Path::new(""));
                let beside = parent.join(path).to_string_lossy().replace('\\', "/");
                match normalize_vault_path(vault_root, &beside, None, false) {
                    Ok(normalized)
                        if !parent.as_os_str().is_empty()
                            && vault_root.join(&normalized).is_file() =>
                    {
                        normalized
                    }
                    _ => path.to_string(),
                }
            }
        };
        normalize_vault_path(vault_root, &chosen, None, false)
    }

    /// `dv.io.load()`: the file's text, or `None` when there is none.
    fn read_text_file(
        state: &JsEvalState,
        path: &str,
        origin_file: Option<&str>,
        operation: &str,
    ) -> Result<Option<String>, DataviewJsError> {
        let normalized = dataview_io_path(state, path, origin_file)?;
        ensure_read_access(state, &normalized, operation)?;
        if !state.paths.vault_root().join(&normalized).is_file() {
            crate::render_inputs::record_file(&state.paths.vault_root().join(&normalized), None);
            return Ok(None);
        }
        read_recorded(state.paths.vault_root(), &normalized)
            .map(Some)
            .map_err(|error| DataviewJsError::Message(error.to_string()))
    }

    /// A `dv.view()` script. Views are code, as `CustomJS` classes are, so
    /// they load at every sandbox tier, within the read permissions; only
    /// `.js` files load, so this reads no other vault content.
    fn read_view_file(state: &JsEvalState, path: &str) -> Result<String, DataviewJsError> {
        let normalized = normalize_vault_path(state.paths.vault_root(), path, None, false)?;
        // A view's script, or the `view.css` beside it.
        if Path::new(&normalized)
            .extension()
            .is_none_or(|extension| extension != "js" && extension != "css")
        {
            return Err(DataviewJsError::Message(format!(
                "dv.view() loads .js and .css files only, not {normalized}"
            )));
        }
        if let Some(permissions) = state.permissions.as_ref() {
            permissions
                .check_read_path(&normalized)
                .map_err(|error| DataviewJsError::Message(error.to_string()))?;
        }
        read_recorded(state.paths.vault_root(), &normalized)
            .map_err(|error| DataviewJsError::Message(error.to_string()))
    }

    /// `dv.io.csv()`'s rows, or `None` when there is no such file. As
    /// Papa Parse with Dataview's options: a header row, `#` comment lines
    /// and empty lines skipped, numbers and booleans typed, empty cells
    /// null; the script types the remaining text as frontmatter.
    fn read_csv_file(
        state: &JsEvalState,
        path: &str,
        origin_file: Option<&str>,
    ) -> Result<Option<Vec<Map<String, Value>>>, DataviewJsError> {
        let normalized = dataview_io_path(state, path, origin_file)?;
        ensure_read_access(state, &normalized, "dv.io.csv()")?;
        if !state.paths.vault_root().join(&normalized).is_file() {
            crate::render_inputs::record_file(&state.paths.vault_root().join(&normalized), None);
            return Ok(None);
        }
        let contents = read_recorded(state.paths.vault_root(), &normalized)
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;
        let mut reader = ReaderBuilder::new()
            .flexible(true)
            .comment(Some(b'#'))
            .from_reader(contents.as_bytes());
        let headers = reader
            .headers()
            .map_err(|error| DataviewJsError::Message(error.to_string()))?
            .iter()
            .map(ToOwned::to_owned)
            .collect::<Vec<_>>();
        let mut rows = Vec::new();
        for record in reader.records() {
            let record = record.map_err(|error| DataviewJsError::Message(error.to_string()))?;
            if record.iter().all(str::is_empty) {
                continue;
            }
            let mut row = Map::new();
            for (index, value) in record.iter().enumerate() {
                let key = headers
                    .get(index)
                    .cloned()
                    .unwrap_or_else(|| format!("column_{index}"));
                row.insert(key, papa_dynamic_value(value));
            }
            rows.push(row);
        }
        Ok(Some(rows))
    }

    /// A CSV cell as Papa Parse's `dynamicTyping` reads it: `true`/`false`
    /// (or upper case), decimal numbers within 2^53, null for an empty
    /// cell, else text.
    fn papa_dynamic_value(cell: &str) -> Value {
        static FLOAT: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
            regex::Regex::new(r"^\s*-?(\d+\.?|\.\d+|\d+\.\d+)([eE][-+]?\d+)?\s*$")
                .expect("valid regex")
        });
        const MAX_SAFE: f64 = 9_007_199_254_740_992.0;
        match cell {
            "" => Value::Null,
            "true" | "TRUE" => Value::Bool(true),
            "false" | "FALSE" => Value::Bool(false),
            _ if FLOAT.is_match(cell) => cell
                .trim()
                .parse::<f64>()
                .ok()
                .filter(|number| number.abs() <= MAX_SAFE)
                .map_or_else(|| Value::String(cell.to_string()), Value::from),
            _ => Value::String(cell.to_string()),
        }
    }

    fn normalize_vault_path(
        vault_root: &Path,
        path: &str,
        origin_file: Option<&str>,
        append_markdown_extension: bool,
    ) -> Result<String, DataviewJsError> {
        let relative =
            if let Some(origin_file) = origin_file.filter(|_| !Path::new(path).is_absolute()) {
                Path::new(origin_file)
                    .parent()
                    .unwrap_or_else(|| Path::new(""))
                    .join(path)
            } else {
                PathBuf::from(path)
            };

        let mut normalized = PathBuf::new();
        for component in relative.components() {
            match component {
                Component::CurDir => {}
                Component::Normal(part) => normalized.push(part),
                Component::ParentDir => {
                    if !normalized.pop() {
                        return Err(DataviewJsError::Message(
                            "DataviewJS paths must stay inside the vault root".to_string(),
                        ));
                    }
                }
                Component::RootDir | Component::Prefix(_) => {
                    return Err(DataviewJsError::Message(
                        "DataviewJS paths must be vault-relative".to_string(),
                    ));
                }
            }
        }

        if append_markdown_extension && normalized.extension().is_none() {
            let markdown_path = normalized.with_extension("md");
            if vault_root.join(&markdown_path).exists() {
                normalized = markdown_path;
            }
        }

        let normalized = normalized.to_string_lossy().replace('\\', "/");
        if normalized.is_empty() {
            return Err(DataviewJsError::Message(
                "DataviewJS paths must resolve to a file inside the vault".to_string(),
            ));
        }
        if !vault_root.join(&normalized).starts_with(vault_root) {
            return Err(DataviewJsError::Message(
                "DataviewJS paths must stay inside the vault root".to_string(),
            ));
        }
        Ok(normalized)
    }

    fn resolved_current_file(
        paths: &VaultPaths,
        requested_file: Option<&str>,
        current_file: Option<&str>,
    ) -> Result<Option<String>, DataviewJsError> {
        match requested_file {
            Some(file) => {
                let resolved = resolve_note_reference(paths, file)
                    .map_err(|error| DataviewJsError::Message(error.to_string()))?;
                Ok(Some(resolved.path))
            }
            None => Ok(current_file.map(ToOwned::to_owned)),
        }
    }

    fn evaluate_value<'js>(
        ctx: &Ctx<'js>,
        source: &str,
        strict: bool,
        timeout_description: &str,
    ) -> Result<EvaluatedValue, DataviewJsError> {
        // `EvalOptions` is non-exhaustive, so it can only be built by
        // changing a default.
        #[allow(clippy::field_reassign_with_default)]
        let top_level_await = uses_await(source);
        let options = {
            let mut options = EvalOptions::default();
            options.strict = strict;
            options.promise = top_level_await;
            options
        };
        let value: JsValue<'js> = ctx
            .eval_with_options(source, options)
            .catch(ctx)
            .map_err(|error| map_caught_runtime_error(&error, timeout_description))?;
        // A promise completion value (always the case with top-level
        // `await`, which wraps the value as `{ value }`) settles once pending
        // jobs have run; `take_awaited_value` reads it then.
        if value.is_promise() {
            let await_fn: rquickjs::Function<'js> = ctx
                .globals()
                .get("__vulcanAwaitResult")
                .map_err(|error| DataviewJsError::Message(error.to_string()))?;
            await_fn
                .call::<_, ()>((value, top_level_await))
                .catch(ctx)
                .map_err(|error| map_caught_runtime_error(&error, timeout_description))?;
            return Ok(EvaluatedValue::Awaiting);
        }
        if value.is_undefined() {
            Ok(EvaluatedValue::Ready(None))
        } else {
            serialize_value(ctx, value, timeout_description)
                .map(|value| EvaluatedValue::Ready(Some(value)))
        }
    }

    enum EvaluatedValue {
        Ready(Option<Value>),
        /// A promise handed to `__vulcanAwaitResult`.
        Awaiting,
    }

    /// The settled value of the promise `evaluate_value` left awaiting.
    fn take_awaited_value(
        ctx: &Ctx<'_>,
        timeout_description: &str,
    ) -> Result<Option<Value>, DataviewJsError> {
        let value: JsValue<'_> = ctx
            .eval("__vulcanTakeResult()")
            .catch(ctx)
            .map_err(|error| map_caught_runtime_error(&error, timeout_description))?;
        if value.is_undefined() {
            Ok(None)
        } else {
            serialize_value(ctx, value, timeout_description).map(Some)
        }
    }

    fn serialize_value<'js>(
        ctx: &Ctx<'js>,
        value: JsValue<'js>,
        timeout_description: &str,
    ) -> Result<Value, DataviewJsError> {
        let serialize_fn: rquickjs::Function<'js> = ctx
            .globals()
            .get("__vulcanSerialize")
            .map_err(|error| DataviewJsError::Message(error.to_string()))?;
        let serialized_json: String = serialize_fn
            .call((value,))
            .catch(ctx)
            .map_err(|error| map_caught_runtime_error(&error, timeout_description))?;
        serde_json::from_str(&serialized_json)
            .map_err(|error| DataviewJsError::Message(error.to_string()))
    }

    fn format_timeout(timeout: Duration) -> String {
        if timeout.as_secs() > 0 && timeout.subsec_nanos() == 0 {
            match timeout.as_secs() {
                1 => "1 second".to_string(),
                seconds => format!("{seconds} seconds"),
            }
        } else {
            format!("{} ms", timeout.as_millis().max(1))
        }
    }

    fn sandbox_uses_resource_limits(sandbox: JsRuntimeSandbox) -> bool {
        sandbox != JsRuntimeSandbox::None
    }

    fn sandbox_allows_fs(sandbox: JsRuntimeSandbox) -> bool {
        matches!(
            sandbox,
            JsRuntimeSandbox::Fs | JsRuntimeSandbox::Net | JsRuntimeSandbox::None
        )
    }

    fn sandbox_allows_network(sandbox: JsRuntimeSandbox) -> bool {
        matches!(sandbox, JsRuntimeSandbox::Net | JsRuntimeSandbox::None)
    }

    fn runtime_memory_limit_bytes(
        config: &JsRuntimeConfig,
        permissions: Option<&ProfilePermissionGuard>,
    ) -> usize {
        let configured = config.memory_limit_mb;
        permissions
            .and_then(|permissions| permissions.resource_limits().memory_limit_mb)
            .map_or(configured, |limit| configured.min(limit))
            .saturating_mul(1024 * 1024)
    }

    fn runtime_stack_limit_bytes(
        config: &JsRuntimeConfig,
        permissions: Option<&ProfilePermissionGuard>,
    ) -> usize {
        let configured = config.stack_limit_kb;
        permissions
            .and_then(|permissions| permissions.resource_limits().stack_limit_kb)
            .map_or(configured, |limit| configured.min(limit))
            .saturating_mul(1024)
    }

    fn effective_timeout(
        config: &VaultConfig,
        sandbox: JsRuntimeSandbox,
        requested: Option<Duration>,
        permissions: Option<&ProfilePermissionGuard>,
    ) -> Result<Option<Duration>, DataviewJsError> {
        let timeout = if let Some(timeout) = requested {
            if timeout.is_zero() {
                return Err(DataviewJsError::Message(
                    "DataviewJS timeout must be greater than 0ms".to_string(),
                ));
            }
            Some(timeout)
        } else if sandbox == JsRuntimeSandbox::None {
            None
        } else {
            Some(Duration::from_secs(
                u64::try_from(config.js_runtime.default_timeout_seconds).unwrap_or(u64::MAX),
            ))
        };
        let Some(timeout) = timeout else {
            return Ok(None);
        };
        let timeout = permissions
            .and_then(|permissions| permissions.resource_limits().cpu_limit_ms)
            .map_or(timeout, |limit_ms| {
                timeout.min(Duration::from_millis(
                    u64::try_from(limit_ms).unwrap_or(u64::MAX),
                ))
            });
        Ok(Some(timeout))
    }

    fn map_runtime_message(message: &str, timeout_description: &str) -> DataviewJsError {
        let lower = message.to_ascii_lowercase();
        if lower.contains("interrupted") {
            DataviewJsError::Message(format!(
                "DataviewJS execution timed out after {timeout_description}"
            ))
        } else if lower.contains("out of memory") || message.trim().ends_with("Null\"null\"") {
            // QuickJS throws null when it cannot allocate the error object.
            DataviewJsError::Message(
                "DataviewJS threw null, which usually means it ran out of memory; \
                 raise `js_runtime.memory_limit_mb` if the script is expected to need more"
                    .to_string(),
            )
        } else {
            DataviewJsError::Message(message.trim().to_string())
        }
    }

    fn map_caught_runtime_error(
        error: &CaughtError<'_>,
        timeout_description: &str,
    ) -> DataviewJsError {
        map_runtime_message(&error.to_string(), timeout_description)
    }

    /// Runs the queued jobs (promise reactions) until none is left, failing
    /// with the first job's uncaught exception.
    fn drain_pending_jobs(
        context: &Context,
        timeout_description: &str,
    ) -> Result<(), DataviewJsError> {
        context.with(|ctx| {
            ctx.drain_jobs().map_err(|failed| {
                // The failed job's exception, thrown again so it is caught
                // like any other uncaught exception.
                let caught = match failed.into_value(&ctx) {
                    Ok(value) => CaughtError::from_error(&ctx, ctx.throw(value)),
                    Err(error) => CaughtError::from_error(&ctx, error),
                };
                map_caught_runtime_error(&caught, timeout_description)
            })
        })
    }

    fn compare_json_values(left: &Value, right: &Value) -> i32 {
        let ordering = compare_json_ordering(left, right);
        match ordering {
            Ordering::Less => -1,
            Ordering::Equal => 0,
            Ordering::Greater => 1,
        }
    }

    fn compare_json_ordering(left: &Value, right: &Value) -> Ordering {
        compare_values(left, right)
            .unwrap_or_else(|| value_to_display(left).cmp(&value_to_display(right)))
    }

    fn group_keys_equal(left: &Value, right: &Value) -> bool {
        compare_values(left, right) == Some(Ordering::Equal) || left == right
    }

    fn to_json_string<T>(ctx: &Ctx<'_>, value: T) -> rquickjs::Result<String>
    where
        T: Serialize + 'static,
    {
        // Pages and list items arrive as a `Value` already; converting them
        // again would deep-copy every page a script reads.
        let result = match (&value as &dyn std::any::Any).downcast_ref::<Value>() {
            Some(value) => serde_json::to_string(&ScriptJson(value)),
            None => serde_json::to_value(value)
                .and_then(|value| serde_json::to_string(&ScriptJson(&value))),
        };
        result
            .inspect(|json| crate::work_counters::record_json(json.len()))
            .map_err(|error| Exception::throw_message(ctx, &error.to_string()))
    }

    fn parse_json_string<T>(ctx: &Ctx<'_>, json: &str) -> rquickjs::Result<T>
    where
        T: DeserializeOwned,
    {
        serde_json::from_str(json)
            .map_err(|error| Exception::throw_message(ctx, &error.to_string()))
    }

    /// Writes a vault file atomically, so an interrupted script never leaves
    /// a truncated note behind.
    fn write_vault_file(
        path: impl AsRef<Path>,
        contents: impl AsRef<[u8]>,
    ) -> Result<(), DataviewJsError> {
        crate::paths::write_file_atomic(path.as_ref(), contents)
            .map_err(|error| DataviewJsError::Message(error.to_string()))
    }

    /// A note's contents for appending, empty only when it does not exist
    /// yet; an unreadable note is an error rather than something to overwrite.
    fn read_existing_or_empty(path: &Path) -> Result<String, DataviewJsError> {
        match fs::read_to_string(path) {
            Ok(contents) => Ok(contents),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
            Err(error) => Err(DataviewJsError::Message(format!(
                "cannot read {}: {error}",
                path.display()
            ))),
        }
    }

    #[cfg(test)]
    mod work_guards;

    #[cfg(test)]
    mod tests {
        use std::fs;
        #[cfg(feature = "web")]
        use std::io::{Read, Write};
        #[cfg(feature = "web")]
        use std::net::TcpListener;
        use std::path::Path;
        #[cfg(feature = "web")]
        use std::thread;
        use std::time::{Duration, Instant};

        use tempfile::tempdir;

        use crate::{scan_vault, ScanMode};

        use super::*;

        #[test]
        fn link_objects_in_silverbullet_spaces_resolve_by_silverbullet_rules() {
            let dir = tempdir().unwrap();
            let root = dir.path();
            for (path, text) in [
                (
                    ".vulcan/config.toml",
                    "[silverbullet]\nspaces = [\"Space\"]\n",
                ),
                ("Space/Notes.md", "root\n"),
                ("Space/docs/Notes.md", "near\n"),
                ("Space/Anchors.md", "Pete $top\n"),
                (
                    "Space/docs/Page.md",
                    "---\nup: \"[[Notes]]\"\nmark: \"[[$top]]\"\n---\npage\n",
                ),
            ] {
                let target = root.join(path);
                fs::create_dir_all(target.parent().unwrap()).unwrap();
                fs::write(target, text).unwrap();
            }
            let paths = VaultPaths::new(root);
            scan_vault(&paths, ScanMode::Full).unwrap();
            let result = evaluate_dataview_js(
                &paths,
                "const page = dv.current(); dv.paragraph([page.up.path, page.mark.path].join(','))",
                Some("Space/docs/Page.md"),
            )
            .unwrap();
            assert_eq!(
                result.outputs,
                vec![DataviewJsOutput::Paragraph {
                    text: "Space/Notes.md,Space/Anchors.md".to_string()
                }]
            );
        }

        struct RecordingMutationCommitter {
            calls: Mutex<Vec<Vec<DataviewJsMutationChange>>>,
            reject: bool,
        }

        impl DataviewJsMutationCommitter for RecordingMutationCommitter {
            fn commit(&self, changes: &[DataviewJsMutationChange]) -> Result<bool, String> {
                self.calls
                    .lock()
                    .map_err(|_| "recording committer lock poisoned".to_string())?
                    .push(changes.to_vec());
                if self.reject {
                    Err("proposed script write rejected".to_string())
                } else {
                    Ok(false)
                }
            }
        }

        #[test]
        fn dataviewjs_exposes_current_page_lookup_and_pages_helpers() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            std::fs::create_dir_all(vault_root.join(".vulcan"))
                .expect(".vulcan dir should be created");
            copy_fixture_vault("dataview", &vault_root);
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");

            let result = evaluate_dataview_js_query(
                &paths,
                r##"
                dv.table(
                  ["Current", "Alpha", "Pages"],
                  [[
                    dv.current().status,
                    dv.page("Projects/Alpha").status,
                    dv.pages("#project").file.name.sort().array().join(", ")
                  ]]
                )
                "##,
                Some("Dashboard.md"),
            )
            .expect("DataviewJS should evaluate");

            assert_eq!(result.outputs.len(), 1);
            match &result.outputs[0] {
                DataviewJsOutput::Table { headers, rows } => {
                    assert_eq!(
                        headers,
                        &vec![
                            "Current".to_string(),
                            "Alpha".to_string(),
                            "Pages".to_string(),
                        ]
                    );
                    assert_eq!(rows.len(), 1);
                    assert_eq!(rows[0][0], Value::String("draft".to_string()));
                    assert_eq!(rows[0][1], Value::String("active".to_string()));
                    assert_eq!(
                        rows[0][2],
                        Value::String("Alpha, Beta, Dashboard".to_string())
                    );
                }
                other => panic!("expected table output, got {other:?}"),
            }
        }

        #[test]
        fn dataviewjs_supports_render_helpers_and_execute() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            std::fs::create_dir_all(vault_root.join(".vulcan"))
                .expect(".vulcan dir should be created");
            copy_fixture_vault("dataview", &vault_root);
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");

            let result = evaluate_dataview_js_query(
                &paths,
                r#"
                dv.list(dv.pages('"Projects"').file.name.sort().array());
                dv.execute('TABLE status FROM "Projects" SORT file.name ASC');
                "#,
                Some("Dashboard.md"),
            )
            .expect("DataviewJS should evaluate");

            assert_eq!(result.outputs.len(), 2);
            assert!(
                matches!(&result.outputs[0], DataviewJsOutput::List { items } if items == &vec![
                    Value::String("Alpha".to_string()),
                    Value::String("Beta".to_string()),
                ])
            );
            assert!(
                matches!(&result.outputs[1], DataviewJsOutput::Query { result } if result.query_type == crate::dql::DqlQueryType::Table && result.result_count == 2)
            );
        }

        #[test]
        fn lazy_page_hydration_equals_eager_hydration() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            std::fs::create_dir_all(vault_root.join(".vulcan")).unwrap();
            for (path, contents) in [
                (
                    "A/One.md",
                    "---\ntags: [t, visible]\nstatus: open\nup: '[[Two]]'\n---\n[[Two]]\n- [ ] task one\n- item\n",
                ),
                ("A/Three.md", "---\ntags: [visible]\n---\n[[Deux]]\n- [x] done\n"),
                (
                    "B/Two.md",
                    "---\ntags: [t, visible]\naliases: [Deux]\nup: '[[One]]'\n---\n[[One]]\n",
                ),
                ("Hidden.md", "---\ntags: [t]\n---\n[[One]] [[Two]]\n"),
            ] {
                let target = vault_root.join(path);
                std::fs::create_dir_all(target.parent().unwrap()).unwrap();
                std::fs::write(target, contents).unwrap();
            }
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");
            let mut scoped = crate::permissions::resolve_permission_profile(&paths, None).unwrap();
            scoped.grant.read = crate::permissions::PathPermission {
                allow: vec![crate::permissions::ResourceSpecifier::Tag("visible".into())],
                deny: Vec::new(),
            };
            let describe =
                "(p) => p ? [p.file.path, p.file.tags, p.file.inlinks, p.file.outlinks, \
                p.file.tasks.length, p.file.lists.length, p.up] : null";
            for snippet in [
                "dv.pages('\"A\"').map(describe).array()",
                "dv.pages('#t').map(describe).array()",
                "dv.pages('[[One]]').map(describe).array()",
                "dv.pages('#t and -\"A\"').map(describe).array()",
                "describe(dv.page('Deux'))",
                "describe(dv.current())",
                "dv.pages('\"A\"').map((p) => p.up ? describe(dv.page(String(p.up))) : null).array()",
                "dv.pages().map(describe).array()",
            ] {
                for permissions in [None, Some(scoped.clone())] {
                    let run = |prefix: &str| {
                        evaluate_dataview_js_with_options(
                            &paths,
                            &format!("const describe = {describe}; {prefix} dv.paragraph(JSON.stringify({snippet}));"),
                            Some("A/One.md"),
                            DataviewJsEvalOptions {
                                resolved_permissions: permissions.clone(),
                                ..DataviewJsEvalOptions::default()
                            },
                        )
                        .unwrap_or_else(|error| panic!("{snippet}: {error}"))
                        .outputs
                    };
                    assert_eq!(
                        run(""),
                        run("dv.pages();"),
                        "{snippet} scoped={}",
                        permissions.is_some()
                    );
                }
            }
        }

        /// `file.lists` comes from the index alone: once a note is indexed,
        /// reading its items' `list` and `position` opens no file, so a
        /// render over many pages costs no file reads. Here the note changes
        /// on disk after the scan, and the items still report the indexed
        /// positions.
        #[test]
        fn pages_are_markdown_notes_only() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            fs::create_dir_all(vault_root.join(".vulcan")).unwrap();
            fs::create_dir_all(vault_root.join("data")).unwrap();
            fs::write(vault_root.join("Note.md"), "# Note\n").unwrap();
            fs::write(vault_root.join("data/owners.csv"), "name\nBob\n").unwrap();
            fs::write(vault_root.join("data/view.js"), "dv.paragraph(1)\n").unwrap();
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");
            let result = evaluate_dataview_js(
                &paths,
                "({
                   all: dv.pages().file.path.array(),
                   quoted: dv.pages('\"\"').file.path.array(),
                   csv: dv.page('data/owners.csv') === undefined,
                   missing: dv.page('Nowhere') === undefined,
                   note: dv.page('Note')?.file.path,
                 })",
                Some("Note.md"),
            )
            .expect("evaluates");
            assert_eq!(
                result.value,
                Some(serde_json::json!({
                    "all": ["Note.md"],
                    "quoted": ["Note.md"],
                    "csv": true,
                    "missing": true,
                    "note": "Note.md",
                }))
            );
        }

        #[test]
        fn file_lists_read_no_note_files() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            std::fs::create_dir_all(vault_root.join(".vulcan")).unwrap();
            std::fs::write(
                vault_root.join("Log.md"),
                "- first\n    - child\n\n- second\n",
            )
            .unwrap();
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");
            let positions = || {
                let script = "const positions = (lists) => lists.map((item) =>
                       [item.list, item.position.start.line, item.position.start.offset,
                        item.position.end.offset].join(',')).array().join(' ');
                     const lazy = dv.pages().where((page) => page.file.name === 'Log').array()[0];
                     dv.paragraph(positions(lazy.file.lists) + ' | ' +
                       positions(dv.page('Log').file.lists));";
                let result =
                    evaluate_dataview_js(&paths, script, Some("Log.md")).expect("evaluates");
                match result.outputs.as_slice() {
                    [DataviewJsOutput::Paragraph { text }] => text.clone(),
                    other => panic!("unexpected outputs: {other:?}"),
                }
            };
            let indexed = positions();
            assert!(indexed.starts_with("0,0,0,7 "), "{indexed}");

            std::fs::write(
                vault_root.join("Log.md"),
                "Added later\n\n\n- first\n    - child\n\n- second\n",
            )
            .unwrap();
            assert_eq!(positions(), indexed);

            // A scan picks up the change, so the rewrite does move them.
            scan_vault(&paths, ScanMode::Incremental).expect("vault should rescan");
            assert_ne!(positions(), indexed);
        }

        /// `dv.pages()` JSON written straight from the notes is the JSON of
        /// the lazy page objects, byte for byte: with and without a property
        /// order, keys sorting either side of `file`, a property named
        /// `file`, nested values, and the stored file fields.
        #[test]
        fn lazy_pages_json_is_the_lazy_page_objects_json() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            std::fs::create_dir_all(vault_root.join("A")).unwrap();
            std::fs::create_dir_all(vault_root.join(".vulcan")).unwrap();
            for (path, contents) in [
                (
                    "A/One.md",
                    "---\nzeta: 1\nalpha: [a, b]\nfile: shadowed\nFile: kept\nfiles: x\nfil: y\nnested: {b: 2, a: {c: 1.5}}\naliases: [Uno]\ntags: [t]\n---\n#inline [[Two]]\nfield:: [[Two]]\n- [ ] task\n",
                ),
                ("A/2026-01-01.md", "---\nü: ✓\n---\n[[One]]\n"),
                ("A/Bare.md", "no frontmatter\n"),
                ("A/Order.md", "---\nb: 1\na: 2\n---\nc:: 3\n"),
            ] {
                std::fs::write(vault_root.join(path), contents).unwrap();
            }
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");
            let index = crate::properties::load_note_index(&paths).unwrap();
            let mut notes = index.values().cloned().collect::<Vec<_>>();
            notes.sort_by(|left, right| left.document_path.cmp(&right.document_path));
            // The same notes again without a property order, and odd
            // property shapes, so both key orders are covered.
            let mut variants = notes
                .iter()
                .map(|note| {
                    let mut note = note.clone();
                    note.property_order.clear();
                    note
                })
                .collect::<Vec<_>>();
            let mut odd = notes[0].clone();
            odd.properties = Value::Null;
            odd.frontmatter = serde_json::json!("not an object");
            variants.push(odd);
            let mut only_after = notes[0].clone();
            only_after.property_order.clear();
            only_after.properties = serde_json::json!({ "zz": [1, { "y": null }] });
            variants.push(only_after);
            notes.extend(variants);
            assert!(notes.iter().any(|note| !note.property_order.is_empty()));
            let written = serde_json::to_string(&LazyPagesJson {
                generation: 3,
                set: 7,
                notes: notes.iter().collect(),
            })
            .unwrap();
            let mut response = Map::new();
            response.insert("generation".to_string(), 3.into());
            response.insert("set".to_string(), 7.into());
            response.insert(
                "pages".to_string(),
                Value::Array(notes.iter().map(lazy_page_object).collect()),
            );
            let built = serde_json::to_string(&ScriptJson(&Value::Object(response))).unwrap();
            assert_eq!(written, built);
            assert!(written.contains("\"File\":\"kept\""), "{written}");
        }

        #[test]
        #[allow(clippy::too_many_lines)]
        fn lazy_page_fields_serialize_like_eager_pages() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            std::fs::create_dir_all(vault_root.join(".vulcan")).unwrap();
            for (path, contents) in [
                (
                    "A/One.md",
                    "---\ntags: [t]\nstatus: open\ndue: 2026-01-02\n---\n#inline [[Two]]\n- [ ] task one\n  - sub [[Two]]\n    - [x] deep\n- item\n",
                ),
                ("A/2026-01-01.md", "---\ntags: [t/sub]\n---\n[[One]]\n- [x] done\n"),
                ("B/Two.md", "---\naliases: [Deux]\n---\n[[One]]\n"),
                // Inline fields that take alias names, dates, links, and a
                // block ID, so lazy and eager revival agree on them too.
                (
                    "C/Fields.md",
                    "Due Date:: 2026-03-04\nSome Key:: a\nsome KEY:: [[Two]]\n## Log\n- logged [when:: 2026-01-03] [header:: [[Two]]] [real:: yes] [ref:: [[Two]]] [subtasks:: 3] ^blk\n  - child [n:: 2] [span:: 3 days]\n- [ ] dated [due:: 2026-02-01]\n",
                ),
            ] {
                let target = vault_root.join(path);
                std::fs::create_dir_all(target.parent().unwrap()).unwrap();
                std::fs::write(target, contents).unwrap();
            }
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");
            let check = |script: &str| {
                let result = evaluate_dataview_js(&paths, script, Some("A/One.md"))
                    .unwrap_or_else(|error| panic!("{script}: {error}"));
                assert_eq!(
                    result.outputs,
                    vec![DataviewJsOutput::Paragraph {
                        text: "ok".to_string()
                    }],
                    "{script}"
                );
            };
            for source in ["'\"A\"'", "'#t'", "'[[One]]'", "null", "'\"B\" or #t'"] {
                check(&format!(
                    "const eager = JSON.parse(__vulcan_pages_json({source})).map(__vulcanRevivePage);
                     const lazy = dv.pages({source}).array();
                     const same = (a, b) => JSON.stringify(a) === JSON.stringify(b);
                     if (!same(lazy, eager)) throw new Error(JSON.stringify([lazy, eager]));
                     const keys = (pages) => pages.map((p) => Object.keys(p.file).join());
                     if (!same(keys(dv.pages({source}).array()), keys(eager))) throw new Error('order');
                     if (!same(dv.pages({source}).array().map((p) => ({{...p.file}})), eager.map((p) => p.file)))
                       throw new Error('spread');
                     dv.paragraph('ok');"
                ));
            }
            check(
                "const page = dv.pages('\"A\"').array()[0];
                 page.file.tags = ['x'];
                 if (page.file.tags.join() !== 'x') throw new Error('assign');
                 const other = dv.pages('\"A\"').array()[0];
                 if (other.file.tags.join() === 'x') throw new Error('shared');
                 if (other.file.day.toFormat('yyyy-MM-dd') !== '2026-01-01') throw new Error('day');
                 dv.paragraph('ok');",
            );
            // A page's `file` builds on first read, in its place as the
            // first key, settles into one object, and takes assignment; a
            // filter on the page's own fields leaves it unbuilt.
            check(
                "const pages = dv.pages('\"A\"').array();
                 const state = (page) => page[__vulcanLazyFieldState];
                 if (pages.filter((p) => p.status === 'open').length !== 1) throw new Error('filter');
                 if (pages.some((p) => state(p).file === undefined)) throw new Error('built by a filter');
                 if (Object.keys(pages[0])[0] !== 'file') throw new Error('first key');
                 const file = pages[0].file;
                 if (pages[0].file !== file || state(pages[0]).file !== undefined) throw new Error('settle');
                 if (!Object.getOwnPropertyDescriptor(pages[0], 'file').writable) throw new Error('data');
                 pages[1].file = 'replaced';
                 if (pages[1].file !== 'replaced' || state(pages[1]).file !== undefined) throw new Error('assign');
                 dv.paragraph('ok');",
            );
            // Lazy fields revive once: a canonical alias holds the field's
            // own value, and pooled aliases collect each field's value.
            check(
                "const page = dv.page('C/Fields.md');
                 const eager = __vulcanRevivePage(JSON.parse(__vulcan_page_json('C/Fields.md')));
                 if (JSON.stringify(Object.keys(page)) !== JSON.stringify(Object.keys(eager)))
                   throw new Error(JSON.stringify([Object.keys(page), Object.keys(eager)]));
                 if (page['due-date'] !== page['Due Date'] || !page['due-date'].toISODate)
                   throw new Error('alias identity');
                 const pooled = page['some-key'];
                 if (!Array.isArray(pooled) || pooled.length !== 2 || pooled[1] !== page['some KEY'])
                   throw new Error('pooled ' + JSON.stringify(pooled));
                 page['Due Date'] = 1;
                 if (page['Due Date'] !== 1 || !page['due-date'].toISODate) throw new Error('assign');
                 dv.paragraph('ok');",
            );
            // `dv.page()` is lazy too and serializes like the eager page.
            check(
                "for (const path of ['A/One.md', 'A/2026-01-01.md', 'B/Two.md']) {
                   const eager = __vulcanRevivePage(JSON.parse(__vulcan_page_json(path)));
                   const lazy = dv.page(path);
                   if (JSON.stringify(lazy) !== JSON.stringify(eager))
                     throw new Error(JSON.stringify([lazy, eager]));
                   if (Object.keys(lazy.file).join() !== Object.keys(eager.file).join())
                     throw new Error('order ' + path);
                 }
                 if (dv.page('Missing') != null) throw new Error('missing');
                 dv.paragraph('ok');",
            );
            // `dv.page()` finds a page by exact path from the page universe,
            // and by name or alias through note resolution, alike.
            check(
                "const paths = ['B/Two.md', 'B/Two', 'Two', 'Deux', '[[Two]]']
                   .map((name) => dv.page(name)?.file.path ?? 'none');
                 if (paths.join() !== 'B/Two.md,B/Two.md,B/Two.md,B/Two.md,none')
                   throw new Error(paths.join());
                 dv.paragraph('ok');",
            );
            // As in Dataview, an item's children and a page's tasks are the
            // same objects as the page's list items.
            check(
                "const file = dv.page('A/One').file;
                 const lists = file.lists;
                 if (lists.length !== 4) throw new Error('count ' + lists.length);
                 if (lists[0].children[0] !== lists[1]) throw new Error('child');
                 if (lists[1].children[0] !== lists[2]) throw new Error('grandchild');
                 if (lists[0].subtasks !== lists[0].children) throw new Error('subtasks');
                 if (lists[1].outlinks[0].path !== 'B/Two.md') throw new Error('outlink');
                 const tasks = file.tasks;
                 if (tasks.length !== 2 || tasks[0] !== lists[0] || tasks[1] !== lists[2])
                   throw new Error('tasks');
                 const lazy = dv.pages('\"A\"').where((p) => p.file.name === 'One').array()[0].file;
                 if (lazy.lists[0].children[0] !== lazy.lists[1]) throw new Error('lazy child');
                 if (lazy.tasks[1] !== lazy.lists[2]) throw new Error('lazy tasks');
                 if (lazy.lists[2].fullyCompleted !== true) throw new Error('fully');
                 const tasksFirst = dv.pages('\"A\"').where((p) => p.file.name === 'One').array()[0].file;
                 const firstTasks = tasksFirst.tasks;
                 if (firstTasks.length !== 2 || firstTasks[0].children[0].text !== 'sub [[Two]]')
                   throw new Error('tasks first');
                 if (tasksFirst.lists[0] !== firstTasks[0] || tasksFirst.lists[1] !== firstTasks[0].children[0])
                   throw new Error('tasks first identity');
                 // Without a block ID an item links to its section, with one Link object.
                 for (const item of tasksFirst.lists)
                   if (item.link !== item.section) throw new Error('section link ' + item.text);
                 dv.paragraph('ok');",
            );
        }

        #[test]
        fn dataviewjs_supports_csv_loading_and_external_views() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            std::fs::create_dir_all(vault_root.join(".vulcan"))
                .expect(".vulcan dir should be created");
            copy_fixture_vault("dataview", &vault_root);
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");

            let result = evaluate_dataview_js_with_options(
                &paths,
                r#"
                (async () => {
                  const rows = await dv.io.csv("data/owners.csv");
                  dv.paragraph(rows.where((row) => row.role === "editor").name.array().join(", "));
                  await dv.view("views/status-table", { title: "Statuses" });
                })();
                "#,
                Some("Dashboard.md"),
                DataviewJsEvalOptions {
                    sandbox: Some(JsRuntimeSandbox::Fs),
                    ..DataviewJsEvalOptions::default()
                },
            )
            .expect("DataviewJS should evaluate");

            assert_eq!(result.outputs.len(), 3);
            assert_eq!(
                result.outputs[0],
                DataviewJsOutput::Paragraph {
                    text: "Bob".to_string(),
                }
            );
            assert_eq!(
                result.outputs[1],
                DataviewJsOutput::Header {
                    level: 2,
                    text: "Statuses".to_string(),
                }
            );
            assert!(
                matches!(&result.outputs[2], DataviewJsOutput::Table { headers, rows } if headers == &vec!["Name".to_string(), "Status".to_string()] && rows.len() == 3)
            );
        }

        #[test]
        fn dataviewjs_exposes_dataview_helper_members() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            copy_fixture_vault("dataview", &vault_root);
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");

            let result = evaluate_dataview_js_query(
                &paths,
                r#"
                const failed = dv.evaluate("1 +");
                let thrown = null;
                try { dv.tryEvaluate("1 +"); } catch (error) { thrown = error.message; }
                ({
                  path: dv.currentFilePath,
                  pagePaths: dv.pagePaths('"Projects"').sort().array(),
                  sum: dv.tryEvaluate("a + b", { a: 2, b: 3 }),
                  thisStatus: dv.tryEvaluate("this.status"),
                  failed: failed.successful,
                  thrownMatches: thrown === failed.error,
                  table: dv.markdownTable(["Name", "N"], [["Alpha", 1], ["B|eta", [1, 2]]]),
                  list: dv.markdownList([1, [2, 3], { a: null }]),
                  tasks: dv.markdownTaskList([
                    { key: "Group", rows: [
                      { path: "a.md", line: 1, task: true, status: "x", text: "Parent",
                        children: [{ path: "a.md", line: 2, parent: 1, task: true, status: " ", text: "Child", children: [] }] },
                      { path: "a.md", line: 2, parent: 1, task: true, status: " ", text: "Child", children: [] },
                    ] },
                  ]),
                  queryIsPromise: dv.query("LIST") instanceof Promise,
                  loadIsPromise: dv.io.load("Dashboard.md").catch(() => null) instanceof Promise,
                })
                "#,
                Some("Dashboard.md"),
            )
            .expect("DataviewJS should evaluate");

            assert_eq!(
                result.value,
                Some(serde_json::json!({
                    "path": "Dashboard.md",
                    "pagePaths": ["Projects/Alpha.md", "Projects/Beta.md"],
                    "sum": 5,
                    "thisStatus": "draft",
                    "failed": false,
                    "thrownMatches": true,
                    "table": "| Name   | N                             |\n\
                              | ------ | ----------------------------- |\n\
                              | Alpha  | 1                             |\n\
                              | B\\|eta | <ul><li>1</li><li>2</li></ul> |\n",
                    // Dataview passes the same depth to nested values, so
                    // they render as a run-on item, and indents group rows.
                    "list": "- 1\n- - 2\n- 3\n\n- - a: \\-\n\n",
                    "tasks": "# Group\n\n    - [x] Parent\n        - [ ] Child\n",
                    "queryIsPromise": true,
                    "loadIsPromise": true,
                }))
            );
        }

        #[test]
        fn dataviewjs_pages_expose_canonical_field_names() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            copy_fixture_vault("dataview", &vault_root);
            fs::write(
                vault_root.join("Keys.md"),
                concat!(
                    "---\nProject Status: active\nkept-name: frontmatter\n---\n",
                    "kept name:: inline\n",
                    "twice  over:: 2\n",
                    "Twice Over:: 1\n",
                    "- Item [Item Kind:: list]\n",
                ),
            )
            .expect("note should be written");
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");

            let result = evaluate_dataview_js_query(
                &paths,
                r#"
                const page = dv.page("Keys");
                const dashboard = dv.page("Dashboard");
                ({
                  status: page["project-status"],
                  kept: page["kept-name"],
                  twice: page["twice-over"],
                  itemKind: page["item-kind"],
                  dueDate: dashboard["due-date"].month,
                  emoji: dashboard["🎅"],
                  accented: dashboard["noël"],
                  keys: Object.keys(page),
                  lazyKeys: Object.keys(dv.pages('"Keys"')[0]),
                })
                "#,
                Some("Dashboard.md"),
            )
            .expect("DataviewJS should evaluate");

            let value = result.value.expect("script value");
            assert_eq!(value["status"], "active");
            // An existing field keeps its name and value.
            assert_eq!(value["kept"], "frontmatter");
            // Pooled in the order the keys first appear, as in Dataview.
            assert_eq!(value["twice"], serde_json::json!([2, 1]));
            // `file`, then frontmatter keys, list-item fields, and the other
            // inline fields as written, then the canonical names.
            let keys = serde_json::json!([
                "file",
                "Project Status",
                "kept-name",
                "Item Kind",
                "kept name",
                "twice  over",
                "Twice Over",
                "project-status",
                "item-kind",
                "twice-over",
            ]);
            assert_eq!(value["keys"], keys);
            assert_eq!(value["lazyKeys"], keys);
            assert_eq!(value["itemKind"], "list");
            assert_eq!(value["dueDate"], 4);
            assert_eq!(value["emoji"], "gifts");
            assert_eq!(value["accented"], "un jeu de console");
        }

        #[test]
        fn dataviewjs_dates_carry_zones_as_luxon_does() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            copy_fixture_vault("dataview", &vault_root);
            std::fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir");
            std::fs::write(
                vault_root.join(".vulcan/config.toml"),
                "[dataview]\ntimezone = \"Europe/Berlin\"\n",
            )
            .expect("config should be written");
            // Modified at 23:30 UTC, which is 00:30 the next day in Berlin.
            let modified = std::time::UNIX_EPOCH + std::time::Duration::from_mins(29_455_170);
            std::fs::File::options()
                .append(true)
                .open(vault_root.join("Dashboard.md"))
                .and_then(|file| file.set_modified(modified))
                .expect("mtime should be set");
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");

            let result = evaluate_dataview_js_query(
                &paths,
                r#"
                const { DateTime } = dv.luxon;
                const summer = dv.date("2026-07-01T10:00");
                const fixed = dv.date("2026-01-01T10:00:00+05:30");
                const spring = DateTime.fromObject({ year: 2026, month: 3, day: 29, hour: 1, minute: 30 });
                const file = dv.page("Dashboard").file;
                ({
                  summer: [summer.zoneName, summer.offset, summer.toISO(), summer.toMillis() === Date.UTC(2026, 6, 1, 8)],
                  fixed: [fixed.zoneName, fixed.hour, fixed.toISO(), fixed.toUTC().toISO()],
                  utc: [dv.date("2026-01-01T10:00:00Z").zoneName, dv.date("2026-01-01T10:00:00Z").toISO()],
                  moved: [summer.setZone("America/New_York").hour, summer.setZone("utc").toISO()],
                  kept: summer.setZone("UTC+3", { keepLocalTime: true }).toISO(),
                  invalid: summer.setZone("Nowhere/Else").isValid,
                  fromMillis: DateTime.fromMillis(Date.UTC(2026, 0, 1, 23, 30)).toISO(),
                  fromISO: [DateTime.fromISO("2026-01-01T10:00:00+05:00").toISO(),
                            DateTime.fromISO("2026-01-01T10:00:00+05:00", { setZone: true }).toISO()],
                  dst: [spring.plus({ hours: 1 }).toISO(), spring.plus({ days: 1 }).toISO(), spring.isInDST,
                        summer.isInDST],
                  transitions: [spring.offset, DateTime.fromObject({ year: 2026, month: 3, day: 29, hour: 3 }).offset,
                                DateTime.fromMillis(Date.UTC(2026, 9, 25, 0, 30)).offset,
                                DateTime.fromMillis(Date.UTC(2026, 9, 25, 1, 30)).offset],
                  ordered: dv.array([summer, fixed]).sort().map((date) => date.zoneName).array(),
                  formatted: [summer.toFormat("HH:mm ZZ z"), dv.func.dateformat(summer, "yyyy-MM-dd HH:mm")],
                  file: [file.mtime.toISO(), file.mday.toISO(), file.mtime.zoneName],
                  local: [dv.date("today").zoneName, dv.date("today").hour,
                          dv.date("today").toISODate() === DateTime.now().toISODate(),
                          dv.date("2026-07-01T10:00:00+02:00").toLocal().equals(summer)],
                })
                "#,
                Some("Dashboard.md"),
            )
            .expect("DataviewJS should evaluate");

            let value = result.value.expect("script value");
            assert_eq!(
                value,
                serde_json::json!({
                    "summer": ["Europe/Berlin", 120, "2026-07-01T10:00:00.000+02:00", true],
                    "fixed": ["UTC+5:30", 10, "2026-01-01T10:00:00.000+05:30", "2026-01-01T04:30:00.000Z"],
                    "utc": ["UTC", "2026-01-01T10:00:00.000Z"],
                    "moved": [4, "2026-07-01T08:00:00.000Z"],
                    "kept": "2026-07-01T10:00:00.000+03:00",
                    "invalid": false,
                    "fromMillis": "2026-01-02T00:30:00.000+01:00",
                    "fromISO": ["2026-01-01T06:00:00.000+01:00", "2026-01-01T10:00:00.000+05:00"],
                    "dst": ["2026-03-29T03:30:00.000+02:00", "2026-03-30T01:30:00.000+02:00", false, true],
                    "transitions": [60, 120, 120, 60],
                    "ordered": ["UTC+5:30", "Europe/Berlin"],
                    "formatted": ["10:00 +02:00 Europe/Berlin", "2026-07-01 10:00"],
                    "file": ["2026-01-02T00:30:00.000+01:00", "2026-01-02T00:00:00.000+01:00", "Europe/Berlin"],
                    "local": ["Europe/Berlin", 0, true, true],
                })
            );
        }

        #[test]
        fn dataviewjs_table_and_list_cells_show_dates_as_dataview_does() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            copy_fixture_vault("dataview", &vault_root);
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");

            let result = evaluate_dataview_js_query(
                &paths,
                r#"
                const day = dv.date("2026-10-05");
                const moment = dv.date("2026-10-05T14:30");
                dv.table(["Day", "When", "Both"], [[day, moment, [day, dv.duration("2 hours")]]]);
                dv.list([day]);
                "#,
                Some("Dashboard.md"),
            )
            .expect("DataviewJS should evaluate");

            assert_eq!(
                result.outputs,
                vec![
                    DataviewJsOutput::Table {
                        headers: vec!["Day".to_string(), "When".to_string(), "Both".to_string()],
                        rows: vec![vec![
                            Value::String("October 05, 2026".to_string()),
                            Value::String("2:30 PM - October 05, 2026".to_string()),
                            serde_json::json!(["October 05, 2026", "2 hours"]),
                        ]],
                    },
                    DataviewJsOutput::List {
                        items: vec![Value::String("October 05, 2026".to_string())],
                    },
                ]
            );
        }

        #[test]
        fn dataviewjs_output_helpers_return_their_elements() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            copy_fixture_vault("dataview", &vault_root);
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");

            let result = evaluate_dataview_js_query(
                &paths,
                r#"
                dv.paragraph("note", { cls: "callout" }).addClass("wide");
                const title = dv.header(2, "Draft");
                const status = dv.span("loading");
                const gone = dv.el("b", "gone");
                status.setText("ready");
                gone.remove();
                ({
                  title: title.tagName,
                  children: dv.container.children.map((child) => child.tagName),
                  html: dv.container.innerHTML,
                })
                "#,
                Some("Dashboard.md"),
            )
            .expect("DataviewJS should evaluate");

            assert_eq!(
                result.outputs,
                vec![
                    // Options become attributes, and later changes show.
                    DataviewJsOutput::Html {
                        html: "<p class=\"callout wide\">note</p>".to_string(),
                        text: "note".to_string()
                    },
                    DataviewJsOutput::Header {
                        level: 2,
                        text: "Draft".to_string()
                    },
                    // Text set after the call shows; a removed element shows nothing.
                    DataviewJsOutput::Span {
                        text: "ready".to_string()
                    },
                    DataviewJsOutput::Html {
                        html: String::new(),
                        text: String::new()
                    },
                ]
            );
            let value = result.value.expect("script value");
            assert_eq!(value["title"], "H2");
            assert_eq!(value["children"], serde_json::json!(["P", "H2", "SPAN"]));
            assert_eq!(
                value["html"],
                "<p class=\"callout wide\">note</p><h2>Draft</h2><span>ready</span>"
            );
        }

        #[test]
        fn dataviewjs_scripts_can_build_output_from_dom_elements() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            copy_fixture_vault("dataview", &vault_root);
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");

            let result = evaluate_dataview_js_query(
                &paths,
                r#"
                dv.paragraph("before");
                const style = document.createElement("style");
                style.textContent = ".grid > .rhs { color: red; }";
                dv.container.appendChild(style);
                const grid = document.createElement("div");
                grid.className = "grid";
                dv.container.appendChild(grid);
                // Filled after it is attached, as Obsidian scripts often do.
                for (const [lhs, rhs] of [["a <b>", "1"], ["c", "2"]]) {
                  const left = document.createElement("div");
                  left.className = "lhs";
                  left.textContent = lhs;
                  grid.appendChild(left);
                  grid.createDiv({ cls: "rhs", text: rhs });
                }
                dv.paragraph("after");
                const card = dv.container.createEl("p", { cls: ["card", "wide"], attr: { "data-id": 7 } });
                card.style.marginTop = "1em";
                card.innerHTML = "<em>raw</em>";
                const gone = dv.container.createSpan({ text: "gone" });
                gone.remove();
                ({
                  node: grid.firstChild,
                  found: grid.querySelectorAll("div.rhs").map((cell) => cell.textContent),
                  classes: [...card.classList],
                  text: grid.textContent,
                })
                "#,
                Some("Dashboard.md"),
            )
            .expect("DataviewJS should evaluate");

            let html = |html: &str, text: &str| DataviewJsOutput::Html {
                html: html.to_string(),
                text: text.to_string(),
            };
            assert_eq!(
                result.outputs,
                vec![
                    DataviewJsOutput::Paragraph {
                        text: "before".to_string()
                    },
                    // A style shows no text, as in a browser.
                    html("<style>.grid > .rhs { color: red; }</style>", ""),
                    html(
                        "<div class=\"grid\"><div class=\"lhs\">a &lt;b&gt;</div><div class=\"rhs\">1</div>\
                         <div class=\"lhs\">c</div><div class=\"rhs\">2</div></div>",
                        "a <b>1c2",
                    ),
                    DataviewJsOutput::Paragraph {
                        text: "after".to_string()
                    },
                    html(
                        "<p class=\"card wide\" data-id=\"7\" style=\"margin-top: 1em;\"><em>raw</em></p>",
                        "raw",
                    ),
                    html("", ""),
                ]
            );
            let value = result.value.expect("script value");
            // Nodes in values are their HTML; their parents make them cyclic.
            assert_eq!(value["node"], "<div class=\"lhs\">a &lt;b&gt;</div>");
            assert_eq!(value["found"], serde_json::json!(["1", "2"]));
            assert_eq!(value["classes"], serde_json::json!(["card", "wide"]));
            assert_eq!(value["text"], "a <b>1c2");
        }

        #[test]
        fn dataviewjs_query_results_follow_dataview() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            copy_fixture_vault("dataview", &vault_root);
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");

            let result = evaluate_dataview_js_query(
                &paths,
                r#"
                const sorted = 'FROM "Projects" SORT file.name ASC';
                const ids = await dv.tryQuery(`LIST ${sorted}`);
                const pairs = await dv.tryQuery(`LIST status ${sorted}`);
                const bare = await dv.tryQuery(`LIST WITHOUT ID priority ${sorted}`);
                const table = await dv.tryQuery(`TABLE status, priority ${sorted}`);
                const tasks = await dv.tryQuery('TASK FROM "Projects"');
                const grouped = await dv.tryQuery('LIST rows.file.name FROM "Projects" GROUP BY status');
                ({
                  ids: [ids.type, ids.primaryMeaning.type, ids.values.map((link) => link.path)],
                  pairs: pairs.values.map((pair) => [pair.$widget, pair.key.path, pair.value, String(pair)]),
                  bare: [bare.values, Array.isArray(bare.values)],
                  table: [table.type, table.headers, table.idMeaning.type, table.values[1].slice(1)],
                  task: [tasks.type, tasks.values[0].text, tasks.values[0].line, tasks.values[0].due.toISODate(), "reviewed" in tasks.values[0]],
                  grouped: [grouped.primaryMeaning.type, grouped.primaryMeaning.name, grouped.values.length],
                  groupedTable: (await dv.tryQuery('TABLE length(rows) AS n FROM "Projects" GROUP BY status AS state')).headers,
                  markdown: await dv.tryQueryMarkdown(`TABLE status ${sorted}`),
                  pairMarkdown: await dv.tryQueryMarkdown(`LIST status ${sorted}`),
                })
                "#,
                Some("Dashboard.md"),
            )
            .expect("DataviewJS should evaluate");

            let value = result.value.expect("script value");
            assert_eq!(
                value["ids"],
                serde_json::json!(["list", "path", ["Projects/Alpha.md", "Projects/Beta.md"]])
            );
            assert_eq!(
                value["pairs"],
                serde_json::json!([
                    [
                        "dataview:list-pair",
                        "Projects/Alpha.md",
                        "active",
                        "[[Projects/Alpha.md|Alpha]]: active"
                    ],
                    [
                        "dataview:list-pair",
                        "Projects/Beta.md",
                        "backlog",
                        "[[Projects/Beta.md|Beta]]: backlog"
                    ],
                ])
            );
            assert_eq!(value["bare"], serde_json::json!([[1, 5], true]));
            assert_eq!(
                value["table"],
                serde_json::json!([
                    "table",
                    ["File", "status", "priority"],
                    "path",
                    ["backlog", 5]
                ])
            );
            assert_eq!(
                value["task"],
                serde_json::json!([
                    "task",
                    "Follow up [due:: 2026-04-02]",
                    8,
                    "2026-04-02",
                    false
                ])
            );
            assert_eq!(value["grouped"], serde_json::json!(["group", "status", 2]));
            assert_eq!(value["groupedTable"], serde_json::json!(["state", "n"]));
            assert_eq!(
                value["markdown"],
                "| File                         | status  |\n| ---------------------------- | ------- |\n| [[Projects/Alpha.md\\|Alpha]] | active  |\n| [[Projects/Beta.md\\|Beta]]   | backlog |\n"
            );
            assert_eq!(
                value["pairMarkdown"],
                "- [[Projects/Alpha.md|Alpha]]: active\n- [[Projects/Beta.md|Beta]]: backlog\n"
            );
        }

        #[test]
        fn dataviewjs_task_lists_group_by_file_by_default() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            copy_fixture_vault("dataview", &vault_root);
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");

            let result = evaluate_dataview_js_query(
                &paths,
                "const tasks = dv.current().file.tasks;\n\
                 dv.taskList(tasks);\n\
                 dv.taskList(tasks, false);",
                Some("Dashboard.md"),
            )
            .expect("DataviewJS should evaluate");

            let lists = result
                .outputs
                .iter()
                .map(|output| match output {
                    DataviewJsOutput::TaskList {
                        tasks,
                        group_by_file,
                    } => (
                        *group_by_file,
                        tasks
                            .iter()
                            .map(|task| task["text"].clone())
                            .collect::<Vec<_>>(),
                    ),
                    other => panic!("unexpected output: {other:?}"),
                })
                .collect::<Vec<_>>();
            // `Ship release` sits under `Write docs`, so it shows only there.
            let roots = vec![serde_json::json!("Write docs [due:: 2026-04-01]")];
            assert_eq!(lists, vec![(true, roots.clone()), (false, roots)]);
        }

        #[test]
        fn dataviewjs_list_items_follow_dataview() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            copy_fixture_vault("dataview", &vault_root);
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");

            let result = evaluate_dataview_js_query(
                &paths,
                r#"
                const eager = dv.page("Dashboard").file;
                const lazy = dv.pages().where((page) => page.file.name === "Dashboard")[0].file;
                const [item, nested] = eager.lists;
                const [write, ship] = eager.tasks;
                ({
                  item: [item.line, item.list, item.symbol, "parent" in item, item.kind],
                  nested: [nested.line, nested.parent, nested.symbol, nested.blockId, nested.link.subpath],
                  aliases: [item.subtasks === item.children, item.real, item.header.subpath, item.header.type],
                  position: item.position,
                  lazySame: JSON.stringify(lazy.lists.array()) === JSON.stringify(eager.lists.array()),
                  write: [write.status, write.due.toISODate(), write.fullyCompleted, "status" in item],
                  ship: [ship.parent, ship.owner.path, ship.completed, "reviewed" in ship],
                })
                "#,
                Some("Dashboard.md"),
            )
            .expect("DataviewJS should evaluate");

            let value = result.value.expect("script value");
            assert_eq!(
                value["item"],
                serde_json::json!([18, 18, "-", false, "note"])
            );
            assert_eq!(
                value["nested"],
                serde_json::json!([19, 18, "1.", "list-child", "list-child"])
            );
            assert_eq!(
                value["aliases"],
                serde_json::json!([true, false, "Lists", "header"])
            );
            assert_eq!(
                value["position"],
                serde_json::json!({
                    "start": { "line": 18, "col": 0, "offset": 258 },
                    "end": { "line": 18, "col": 64, "offset": 322 },
                })
            );
            assert_eq!(value["lazySame"], true);
            assert_eq!(
                value["write"],
                serde_json::json!([" ", "2026-04-01", false, false])
            );
            assert_eq!(
                value["ship"],
                serde_json::json!([22, "People/Bob.md", true, false])
            );
        }

        #[test]
        fn dataviewjs_file_tags_follow_dataview() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            copy_fixture_vault("dataview", &vault_root);
            fs::write(
                vault_root.join("Tagged.md"),
                "---\ntags: \"front/one, #front/two shared\"\n---\nBody #body/deep/er and #shared.\n",
            )
            .expect("note should be written");
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");

            let result = evaluate_dataview_js_query(
                &paths,
                r#"
                const eager = dv.page("Tagged").file;
                const lazy = dv.pages().where((page) => page.file.name === "Tagged")[0].file;
                ({
                  etags: eager.etags.array(),
                  tags: eager.tags.array(),
                  lazyTags: lazy.tags.array(),
                })
                "#,
                Some("Dashboard.md"),
            )
            .expect("DataviewJS should evaluate");

            let value = result.value.expect("script value");
            assert_eq!(
                value["etags"],
                serde_json::json!(["#body/deep/er", "#front/one", "#front/two", "#shared"])
            );
            let tags = serde_json::json!([
                "#body/deep/er",
                "#body/deep",
                "#body",
                "#front/one",
                "#front",
                "#front/two",
                "#shared"
            ]);
            assert_eq!(value["tags"], tags);
            assert_eq!(value["lazyTags"], tags);
        }

        #[test]
        fn dataviewjs_dates_and_durations_are_luxon_like() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            copy_fixture_vault("dataview", &vault_root);
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");

            let result = evaluate_dataview_js_query(
                &paths,
                r##"
                const page = dv.current();
                const { DateTime, Duration } = dv.luxon;
                const lateJanuary = DateTime.fromObject({ year: 2026, month: 1, day: 31 });
                ({
                  month: [page.month instanceof DateTime, page.month.toFormat("yyyy-MM-dd")],
                  duration: [Duration.isDuration(page.duration), page.duration.as("hours")],
                  durationFormat: page.duration.toFormat("d'd' h'h'"),
                  durationShift: page.duration.shiftTo("hours").toObject(),
                  durationText: String(dv.duration("90 min").shiftToAll().normalize().toHuman()),
                  durationNull: dv.duration("soon"),
                  mtimeIsDate: page.file.mtime instanceof DateTime,
                  monthArithmetic: lateJanuary.plus({ months: 1 }).toISODate(),
                  diffDays: lateJanuary.diff(DateTime.fromObject({ year: 2026, month: 1, day: 1 }), "days").days,
                  parse: [
                    dv.parse("2026-01-02").toISODate(),
                    dv.parse("3 days").days,
                    dv.parse("[[People/Bob|Bob]]").display,
                    dv.parse("#tag/child"),
                    dv.parse("true"),
                    dv.parse("1, 2"),
                    dv.parse('"quoted, text"'),
                    dv.parse("plain words"),
                    dv.parse("2026-13-01"),
                  ],
                  literal: dv.literal({ when: "2026-02-03", link: "[[People/Bob]]" }).when.month,
                  literalTypes: ["2026-02-03", "3 days", "-2 hours", "[[People/Bob]]", "![[People/Bob]]",
                                 " 2026-02-03", "work", "", "x 3 days", "08:45"].map((text) => {
                    const typed = dv.literal(text);
                    if (typeof typed === "string") return "string";
                    if (typed instanceof DateTime) return "date";
                    if (Duration.isDuration(typed)) return "duration";
                    return typed.embed ? "embed" : "link";
                  }),
                  evaluated: dv.evaluate("this.month").value.toFormat("MMMM yyyy"),
                  dateFromLink: dv.date(dv.fileLink("Journal", false, "2026-05-06")).day,
                  durationformat: dv.func.durationformat(dv.duration("2 hours"), "m 'minutes'"),
                  rendered: dv.markdownList([page.month]),
                })
                "##,

                Some("Dashboard.md"),
            )
            .expect("DataviewJS should evaluate");

            let value = result.value.expect("script value");
            assert_eq!(value["month"], serde_json::json!([true, "2026-04-01"]));
            assert_eq!(value["duration"], serde_json::json!([true, 27]));
            assert_eq!(value["durationFormat"], "1d 3h");
            assert_eq!(value["durationShift"], serde_json::json!({ "hours": 27 }));
            assert_eq!(
                value["durationText"],
                "0 years, 0 months, 0 weeks, 0 days, 1 hour, 30 minutes, 0 seconds, 0 milliseconds"
            );
            assert!(value["durationNull"].is_null());
            assert_eq!(value["mtimeIsDate"], true);
            assert_eq!(value["monthArithmetic"], "2026-02-28");
            assert_eq!(value["diffDays"], 30);
            assert_eq!(
                value["parse"],
                serde_json::json!([
                    "2026-01-02",
                    3,
                    "Bob",
                    "#tag/child",
                    true,
                    [1, 2],
                    "quoted, text",
                    "plain words",
                    "2026-13-01",
                ])
            );
            assert_eq!(value["literal"], 2);
            assert_eq!(
                value["literalTypes"],
                serde_json::json!([
                    "date", "duration", "duration", "link", "embed", "string", "string", "string",
                    "string", "string",
                ])
            );
            assert_eq!(value["evaluated"], "April 2026");
            assert_eq!(value["dateFromLink"], 6);
            assert_eq!(value["durationformat"], "120 minutes");
            assert_eq!(value["rendered"], "- April 01, 2026\n");
        }

        #[test]
        fn dataviewjs_links_are_dataview_link_objects() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            copy_fixture_vault("dataview", &vault_root);
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");

            let result = evaluate_dataview_js_query(
                &paths,
                r#"
                const owner = dv.current().owner;
                const section = dv.sectionLink("People/Bob", "Contact & Notes!", true);
                const missing = dv.func.link("Nowhere");
                ({
                  owner: [owner.path, owner.type, owner.embed, owner.display ?? null],
                  ownerPage: dv.page(owner).file.name,
                  fileLink: String(dv.current().file.link),
                  section: [section.subpath, section.markdown(), section.obsidianLink()],
                  block: dv.blockLink("Projects/Alpha", "abc").markdown(),
                  missing: missing.path,
                  equal: dv.equal(owner, dv.fileLink("People/Bob.md", false, "Shown")),
                  sameLink: owner.equals(dv.fileLink("People/Bob.md")),
                  toObject: owner.withDisplay("Bob").toObject(),
                  embed: dv.func.embed(owner).markdown(),
                  meta: dv.func.meta(owner),
                  clonedIsLink: typeof dv.clone({ owner }).owner.obsidianLink,
                  outlinkDisplays: dv.current().file.outlinks.map((link) => link.display).distinct().sort().array(),
                })
                "#,
                Some("Dashboard.md"),
            )
            .expect("DataviewJS should evaluate");

            let value = result.value.expect("script value");
            assert_eq!(
                value["owner"],
                serde_json::json!(["People/Bob.md", "file", false, null])
            );
            assert_eq!(value["ownerPage"], "Bob");
            assert_eq!(value["fileLink"], "[[Dashboard.md|Dashboard]]");
            assert_eq!(
                value["section"],
                serde_json::json!([
                    "Contact Notes",
                    "![[People/Bob#Contact Notes|Bob > Contact Notes]]",
                    "People/Bob#Contact Notes"
                ])
            );
            assert_eq!(value["block"], "[[Projects/Alpha#^abc|Alpha > abc]]");
            assert_eq!(value["missing"], "Nowhere");
            assert_eq!(value["equal"], true);
            assert_eq!(value["sameLink"], true);
            assert_eq!(
                value["toObject"],
                serde_json::json!({
                    "path": "People/Bob.md",
                    "type": "file",
                    "display": "Bob",
                    "embed": false,
                })
            );
            assert_eq!(value["embed"], "![[People/Bob.md|Bob]]");
            assert_eq!(
                value["meta"],
                serde_json::json!({
                    "display": null,
                    "embed": false,
                    "path": "People/Bob.md",
                    "subpath": null,
                    "type": "file",
                })
            );
            assert_eq!(value["clonedIsLink"], "function");
            assert!(value["outlinkDisplays"]
                .as_array()
                .is_some_and(|displays| displays
                    .iter()
                    .any(|display| display == "Projects/Alpha")));
        }

        #[test]
        fn dataviewjs_reports_unhandled_rejections_and_awaits_views() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            copy_fixture_vault("dataview", &vault_root);
            fs::write(
                vault_root.join("views/awaiting.js"),
                "const markdown = await dv.tryQueryMarkdown('LIST FROM \"Projects\" SORT file.name ASC');\n\
                 dv.paragraph(input.prefix + markdown.split('\\n').length);\n",
            )
            .expect("view should be written");
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");
            let options = || DataviewJsEvalOptions {
                sandbox: Some(JsRuntimeSandbox::Fs),
                ..DataviewJsEvalOptions::default()
            };

            let error = evaluate_dataview_js_with_options(
                &paths,
                "(async () => { throw new Error('lost in a promise'); })();",
                Some("Dashboard.md"),
                options(),
            )
            .expect_err("an unhandled rejection should fail the evaluation");
            assert!(
                error.to_string().contains("lost in a promise"),
                "unexpected error: {error}"
            );

            let handled = evaluate_dataview_js_with_options(
                &paths,
                "dv.tryQuery('NOT A QUERY').catch(() => dv.paragraph('caught'));\n\
                 dv.view('views/awaiting', { prefix: 'lines: ' });",
                Some("Dashboard.md"),
                options(),
            )
            .expect("handled rejections and awaiting views should evaluate");

            let awaited = evaluate_dataview_js_with_options(
                &paths,
                "const result = await dv.query('LIST FROM \"Projects\"');\n\
                 result.successful",
                Some("Dashboard.md"),
                options(),
            )
            .expect("top-level await should evaluate");
            assert_eq!(awaited.value, Some(Value::Bool(true)));
            let promised = evaluate_dataview_js_with_options(
                &paths,
                "dv.io.load('views/awaiting.js').then((text) => text.startsWith('const'))",
                Some("Dashboard.md"),
                options(),
            )
            .expect("a promise completion value should settle");
            assert_eq!(promised.value, Some(Value::Bool(true)));
            assert_eq!(
                handled.outputs,
                vec![
                    DataviewJsOutput::Paragraph {
                        text: "caught".to_string(),
                    },
                    DataviewJsOutput::Paragraph {
                        text: "lines: 3".to_string(),
                    },
                ]
            );
        }

        #[test]
        fn dataviewjs_supports_query_markdown_and_return_values() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            std::fs::create_dir_all(vault_root.join(".vulcan"))
                .expect(".vulcan dir should be created");
            copy_fixture_vault("dataview", &vault_root);
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");

            let result = evaluate_dataview_js_query(
                &paths,
                r#"
                dv.tryQueryMarkdown('LIST FROM "Projects" SORT file.name ASC').then(dv.paragraph);
                dv.current().status
                "#,
                Some("Dashboard.md"),
            )
            .expect("DataviewJS should evaluate");

            assert_eq!(
                result.outputs,
                vec![DataviewJsOutput::Paragraph {
                    text: "- [[Projects/Alpha.md|Alpha]]\n- [[Projects/Beta.md|Beta]]\n"
                        .to_string(),
                }]
            );
            assert_eq!(result.value, Some(Value::String("draft".to_string())));
        }

        #[test]
        fn dataviewjs_exposes_vault_daily_namespace_and_events() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            std::fs::create_dir_all(vault_root.join(".vulcan"))
                .expect(".vulcan dir should be created");
            fs::create_dir_all(vault_root.join(".vulcan")).expect("config dir should exist");
            fs::write(
                vault_root.join(".vulcan/config.local.toml"),
                "[periodic.daily]\nschedule_heading = \"Schedule\"\n",
            )
            .expect("config should be written");
            fs::create_dir_all(vault_root.join("Journal/Daily"))
                .expect("daily directory should be created");
            fs::write(
                vault_root.join("Journal/Daily/2026-04-03.md"),
                "# 2026-04-03\n\nstatus: active\n\n## Schedule\n- 09:00-10:00 Team standup @location(Zoom)\n- 14:00 Dentist #personal\n",
            )
            .expect("first daily note should be written");
            fs::write(
                vault_root.join("Journal/Daily/2026-04-04.md"),
                "# 2026-04-04\n\n## Schedule\n- all-day Company offsite\n",
            )
            .expect("second daily note should be written");

            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");

            let result = evaluate_dataview_js_query(
                &paths,
                r#"
                const note = vault.daily.get("2026-04-03");
                const range = vault.daily.range("2026-04-03", "2026-04-04");
                const events = vault.events({ from: "2026-04-03", to: "2026-04-04" });
                dv.table(
                  ["name", "range", "events", "location", "source"],
                  [[
                    note.file.name,
                    range.length,
                    events.length,
                    note.events[0].metadata.location,
                    events[2].path
                  ]]
                );
                "#,
                Some("Journal/Daily/2026-04-03.md"),
            )
            .expect("DataviewJS should evaluate");

            assert!(
                matches!(&result.outputs[0], DataviewJsOutput::Table { headers, rows }
                if headers == &vec![
                    "name".to_string(),
                    "range".to_string(),
                    "events".to_string(),
                    "location".to_string(),
                    "source".to_string(),
                ]
                && rows == &vec![vec![
                    Value::String("2026-04-03".to_string()),
                    Value::from(2),
                    Value::from(3),
                    Value::String("Zoom".to_string()),
                    Value::String("Journal/Daily/2026-04-04.md".to_string()),
                ]])
            );
        }

        #[test]
        fn dataviewjs_exposes_vault_note_query_search_graph_and_help_helpers() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            std::fs::create_dir_all(vault_root.join(".vulcan"))
                .expect(".vulcan dir should be created");
            copy_fixture_vault("dataview", &vault_root);
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");

            let result = evaluate_dataview_js_query(
                &paths,
                r#"
                const note = vault.note("Projects/Alpha");
                const notes = vault.notes('"Projects"').sortBy((row) => row.file.name);
                const query = vault.query('TABLE status FROM "Projects" SORT file.name ASC');
                const search = vault.search("Alpha", { limit: 1 });
                const path = vault.graph.shortestPath("Dashboard", "Projects/Beta");
                console.log(help(vault.search));
                dv.table(
                  ["note", "notes", "query", "search", "path"],
                  [[
                    note.file.name,
                    notes.length,
                    query.result_count,
                    search.hits.length,
                    path.path.length
                  ]]
                );
                "#,
                Some("Dashboard.md"),
            )
            .expect("DataviewJS should evaluate");

            match &result.outputs[0] {
                DataviewJsOutput::Paragraph { text } => {
                    assert!(text.contains(
                        "vault.search(query?: string, opts?: { limit?: number }): SearchReport | SearchBuilder"
                    ));
                    assert!(text.contains("Parameters:"));
                    assert!(text.contains("Example:"));
                    assert!(text.contains("See also: vault.notes(), vault.query()"));
                }
                other => panic!("expected paragraph output, got {other:?}"),
            }
            match &result.outputs[1] {
                DataviewJsOutput::Table { headers, rows } => {
                    assert_eq!(
                        headers,
                        &vec![
                            "note".to_string(),
                            "notes".to_string(),
                            "query".to_string(),
                            "search".to_string(),
                            "path".to_string(),
                        ]
                    );
                    assert_eq!(rows.len(), 1);
                    assert_eq!(rows[0][0], Value::String("Alpha".to_string()));
                    assert!(rows[0][1].as_i64().is_some_and(|value| value >= 2));
                    assert!(rows[0][2].as_i64().is_some_and(|value| value >= 2));
                    assert_eq!(rows[0][3], Value::from(1));
                    assert_ne!(rows[0][4], Value::Null);
                }
                other => panic!("expected table output, got {other:?}"),
            }
        }

        #[test]
        fn data_template_render_is_pure_and_uses_the_vault_limits() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            std::fs::create_dir_all(vault_root.join(".vulcan"))
                .expect(".vulcan dir should be created");
            std::fs::write(
                vault_root.join(".vulcan/config.toml"),
                "[data_templates]\nmax_output_length = 8\n",
            )
            .expect("config should be written");
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");

            let result = evaluate_dataview_js_with_options(
                &paths,
                r##"
                const ok = vulcan.dataTemplate.render("# {{ title }}", { title: "Hi" });
                const none = vulcan.dataTemplate.render("[{{ title }}]");
                const long = vulcan.dataTemplate.render("{{ title }}", { title: "much too long" });
                const broken = vulcan.dataTemplate.render("{% if x %}");
                let refused = null;
                try { vulcan.dataTemplate.render("x", [1]); } catch (error) { refused = String(error); }
                ({ ok, none: none.output, long: long.errors[0].code, broken: broken.errors[0], refused })
                "##,

                None,
                DataviewJsEvalOptions {
                    sandbox: Some(JsRuntimeSandbox::Strict),
                    ..DataviewJsEvalOptions::default()
                },
            )
            .expect("data template render should evaluate");

            let value = result.value.expect("result should be serializable");
            assert_eq!(value["ok"]["output"], "# Hi");
            assert_eq!(value["ok"]["language"], "knap");
            assert_eq!(value["ok"]["errors"], serde_json::json!([]));
            assert_eq!(value["none"], "[]");
            assert_eq!(value["long"], "LIMIT_EXCEEDED");
            assert_eq!(value["broken"]["code"], "PARSE_ERROR");
            assert_eq!(value["broken"]["line"], 1);
            assert!(value["refused"]
                .as_str()
                .is_some_and(|message| message.contains("JSON object")));
        }

        #[test]
        fn dataviewjs_exposes_custom_tool_authoring_helpers() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            std::fs::create_dir_all(vault_root.join(".vulcan"))
                .expect(".vulcan dir should be created");
            copy_fixture_vault("dataview", &vault_root);
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");

            let result = evaluate_dataview_js_with_options(
                &paths,
                r##"
                const note = vault.note("Projects/Alpha");
                const section = note.section();
                const query = vault.query().path("Projects").where("status", "=", "active").limit(2);
                const search = vault.search().text("Alpha").path("Projects").limit(1);
                const plan = vault.plan({ dry_run: true })
                  .append("Projects/Alpha", "- [ ] Planned")
                  .diff("Projects/Alpha", "old", "new")
                  .result();
                const permissions = vulcan.permissions();
                const tmp = vulcan.tempDir();
                tmp.writeJson("input.json", { ok: true });
                ({
                  section_has_content: String(section.content ?? "").includes("#project"),
                  query_count: query.run().result_count,
                  search_hits: search.run().hits.length,
                  plan_dry_run: plan.dry_run,
                  plan_paths: plan.changed_paths,
                  diff_has_plus: vault.diffText("a", "b", { path: "X.md" }).includes("+b"),
                  daily_path: vault.daily.path("2026-04-03"),
                  can_write: permissions.canWrite("Projects/Alpha.md"),
                  tmp_ok: tmp.readJson("input.json").ok,
                  result_ok: tool.result().summary("done").changedPath("Projects/Alpha.md").ok().ok
                })
                "##,
                Some("Dashboard.md"),
                DataviewJsEvalOptions {
                    timeout: None,
                    sandbox: Some(JsRuntimeSandbox::Fs),
                    permission_profile: None,
                    deterministic_static: true,
                    ..DataviewJsEvalOptions::default()
                },
            )
            .expect("DataviewJS helper surface should evaluate");

            let value = result.value.expect("helper result should be serializable");
            assert_eq!(value["section_has_content"], Value::Bool(true));
            assert!(value["query_count"]
                .as_i64()
                .is_some_and(|count| count >= 1));
            assert_eq!(value["search_hits"], Value::from(1));
            assert_eq!(value["plan_dry_run"], Value::Bool(true));
            assert_eq!(
                value["plan_paths"],
                Value::Array(vec![Value::String("Projects/Alpha".to_string())])
            );
            assert_eq!(value["diff_has_plus"], Value::Bool(true));
            assert_eq!(
                value["daily_path"],
                Value::String("Journal/Daily/2026-04-03.md".to_string())
            );
            assert_eq!(value["can_write"], Value::Bool(true));
            assert_eq!(value["tmp_ok"], Value::Bool(true));
            assert_eq!(value["result_ok"], Value::Bool(true));
        }

        #[test]
        fn dataviewjs_rejects_paths_outside_the_vault() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            std::fs::create_dir_all(vault_root.join(".vulcan"))
                .expect(".vulcan dir should be created");
            copy_fixture_vault("dataview", &vault_root);
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");

            let error = evaluate_dataview_js_with_options(
                &paths,
                r#"dv.io.load("../outside.md")"#,
                Some("Dashboard.md"),
                DataviewJsEvalOptions {
                    sandbox: Some(JsRuntimeSandbox::Fs),
                    ..DataviewJsEvalOptions::default()
                },
            )
            .expect_err("DataviewJS should reject vault escapes");
            assert!(matches!(
                error,
                DataviewJsError::Message(message)
                    if message.contains("must stay inside the vault root")
            ));
        }

        #[test]
        fn dataviewjs_io_load_respects_the_selected_read_profile() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            std::fs::create_dir_all(vault_root.join(".vulcan"))
                .expect(".vulcan dir should be created");
            copy_fixture_vault("dataview", &vault_root);
            fs::write(
                vault_root.join(".vulcan/config.toml"),
                "[permissions.profiles.blind]\nread = \"none\"\n",
            )
            .expect("permission config should be written");
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");

            let error = evaluate_dataview_js_with_options(
                &paths,
                r#"dv.io.load("Projects/Alpha.md")"#,
                Some("Dashboard.md"),
                DataviewJsEvalOptions {
                    sandbox: Some(JsRuntimeSandbox::Fs),
                    permission_profile: Some("blind".to_string()),
                    ..DataviewJsEvalOptions::default()
                },
            )
            .expect_err("denied file should not be readable");

            assert!(error.to_string().contains("permission denied"));
        }

        #[test]
        fn dataviewjs_page_universe_keeps_read_scope_after_mutation_reloads() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            for (path, contents) in [
                ("Public/Target.md", "# Target\n"),
                ("Public/Visible.md", "[[Public/Target]]\n"),
                (
                    "Public/Secret.md",
                    "---\ntags: [secret]\n---\n[[Public/Target]]\n",
                ),
                ("Private/Hidden.md", "[[Public/Target]]\n"),
            ] {
                fs::create_dir_all(vault_root.join(path).parent().unwrap()).unwrap();
                fs::write(vault_root.join(path), contents).unwrap();
            }
            fs::create_dir_all(vault_root.join(".vulcan")).unwrap();
            fs::write(
                vault_root.join(".vulcan/config.toml"),
                concat!(
                    "[permissions.profiles.scoped]\n",
                    "read = { allow = [\"folder:Public/**\"], deny = [\"tag:secret\"] }\n",
                    "write = { allow = [\"folder:Public/**\"] }\n",
                    "execute = \"allow\"\n",
                ),
            )
            .unwrap();
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");

            let result = evaluate_dataview_js_with_options(
                &paths,
                r#"
                const snapshot = () => ({
                  pages: dv.pages().file.path.array().sort(),
                  inlinks: Array.from(dv.page("Public/Target").file.inlinks, link => String(link.path ?? link)).sort(),
                });
                const before = snapshot();
                vault.create("Public/New", { content: "[[Public/Target]]\n" });
                ({ before, after: snapshot() })
                "#,
                Some("Public/Visible.md"),
                DataviewJsEvalOptions {
                    sandbox: Some(JsRuntimeSandbox::Fs),
                    permission_profile: Some("scoped".to_string()),
                    ..DataviewJsEvalOptions::default()
                },
            )
            .expect("scoped script should run");

            let value = result.value.expect("script value");
            assert_eq!(
                value["before"],
                serde_json::json!({
                    "pages": ["Public/Target.md", "Public/Visible.md"],
                    "inlinks": ["Public/Visible.md"],
                })
            );
            assert_eq!(
                value["after"],
                serde_json::json!({
                    "pages": ["Public/New.md", "Public/Target.md", "Public/Visible.md"],
                    "inlinks": ["Public/New.md", "Public/Visible.md"],
                })
            );
        }

        #[cfg(unix)]
        #[test]
        fn dataviewjs_io_load_rejects_symlinks_to_outside_files() {
            use std::os::unix::fs::symlink;

            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            std::fs::create_dir_all(vault_root.join(".vulcan"))
                .expect(".vulcan dir should be created");
            copy_fixture_vault("dataview", &vault_root);
            let outside = temp_dir.path().join("secret.md");
            fs::write(&outside, "outside secret").expect("outside file should be written");
            symlink(&outside, vault_root.join("linked.md")).expect("symlink should be created");
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");

            let error = evaluate_dataview_js_with_options(
                &paths,
                r#"dv.io.load("linked.md")"#,
                Some("Dashboard.md"),
                DataviewJsEvalOptions {
                    sandbox: Some(JsRuntimeSandbox::Fs),
                    ..DataviewJsEvalOptions::default()
                },
            )
            .expect_err("symlinked file should not be readable");

            assert!(!error.to_string().contains("outside secret"));
        }

        #[test]
        fn dataviewjs_times_out_infinite_loops() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            std::fs::create_dir_all(vault_root.join(".vulcan"))
                .expect(".vulcan dir should be created");
            copy_fixture_vault("dataview", &vault_root);
            fs::create_dir_all(vault_root.join(".vulcan")).expect("config dir should exist");
            fs::write(
                vault_root.join(".vulcan/config.toml"),
                "[dataview]\njs_timeout_seconds = 1\n",
            )
            .expect("config should be written");

            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");

            let started = Instant::now();
            let error = evaluate_dataview_js_query(&paths, "while (true) {}", Some("Dashboard.md"))
                .expect_err("DataviewJS should time out");

            assert!(matches!(
                error,
                DataviewJsError::Message(message)
                    if message.contains("timed out after 1 second")
            ));
            // The loop never ends on its own; the bound only needs to sit
            // above the 1 s limit plus a loaded runner's delays.
            assert!(started.elapsed() < vulcan_test_support::patient(Duration::from_secs(10)));
        }

        /// A loop that only starts after an `await` runs as a queued job:
        /// the timeout still stops it, and says so.
        #[test]
        fn dataviewjs_times_out_inside_a_queued_job() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            copy_fixture_vault("dataview", &vault_root);
            fs::create_dir_all(vault_root.join(".vulcan")).expect("config dir should exist");
            fs::write(
                vault_root.join(".vulcan/config.toml"),
                "[dataview]\njs_timeout_seconds = 1\n",
            )
            .expect("config should be written");
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");

            let started = Instant::now();
            let error = evaluate_dataview_js_query(
                &paths,
                "(async () => { await null; while (true) {} })();",
                Some("Dashboard.md"),
            )
            .expect_err("the queued job should time out");

            assert!(
                matches!(&error, DataviewJsError::Message(message)
                    if message.contains("timed out after 1 second")),
                "unexpected error: {error}"
            );
            assert!(started.elapsed() < vulcan_test_support::patient(Duration::from_secs(10)));
        }

        #[test]
        fn dataviewjs_permission_profile_caps_runtime_timeout() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            std::fs::create_dir_all(vault_root.join(".vulcan"))
                .expect(".vulcan dir should be created");
            copy_fixture_vault("dataview", &vault_root);
            fs::create_dir_all(vault_root.join(".vulcan")).expect("config dir should exist");
            fs::write(
                vault_root.join(".vulcan/config.toml"),
                r#"[dataview]
js_timeout_seconds = 60

[permissions.profiles.fast]
read = "all"
execute = "allow"
cpu_limit_ms = 25
"#,
            )
            .expect("config should be written");

            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");

            let started = Instant::now();
            let error = evaluate_dataview_js_with_options(
                &paths,
                "while (true) {}",
                Some("Dashboard.md"),
                DataviewJsEvalOptions {
                    timeout: None,
                    sandbox: Some(JsRuntimeSandbox::Strict),
                    permission_profile: Some("fast".to_string()),
                    ..DataviewJsEvalOptions::default()
                },
            )
            .expect_err("permission profile should cap JS runtime");

            assert!(matches!(
                error,
                DataviewJsError::Message(message)
                    if message.contains("timed out after 25 ms")
            ));
            // Far below the 60 s the vault allows, so the profile's cap won.
            assert!(started.elapsed() < vulcan_test_support::patient(Duration::from_secs(10)));
        }

        #[test]
        fn dataviewjs_reports_running_out_of_memory() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            copy_fixture_vault("dataview", &vault_root);
            fs::create_dir_all(vault_root.join(".vulcan")).expect("config dir should exist");
            fs::write(
                vault_root.join(".vulcan/config.toml"),
                "[js_runtime]\nmemory_limit_mb = 16\n",
            )
            .expect("config should be written");
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");

            let error = evaluate_dataview_js_with_options(
                &paths,
                "const chunks = []; while (true) chunks.push(new Array(100000).fill('x'));",
                Some("Dashboard.md"),
                DataviewJsEvalOptions::default(),
            )
            .expect_err("the script should exhaust the memory limit");

            assert!(
                matches!(
                    &error,
                    DataviewJsError::Message(message) if message.contains("memory_limit_mb")
                ),
                "{error:?}"
            );
        }

        #[test]
        fn dataviewjs_session_preserves_values_between_evaluations() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            std::fs::create_dir_all(vault_root.join(".vulcan"))
                .expect(".vulcan dir should be created");
            copy_fixture_vault("dataview", &vault_root);
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");

            let session = DataviewJsSession::new(
                &paths,
                Some("Dashboard.md"),
                DataviewJsEvalOptions::default(),
            )
            .expect("session should initialize");
            session
                .evaluate("const project = vault.note('Projects/Alpha').file.name;")
                .expect("first evaluation should succeed");
            let result = session
                .evaluate("project")
                .expect("second evaluation should reuse the same context");

            assert_eq!(result.value, Some(Value::String("Alpha".to_string())));
        }

        #[test]
        fn dataviewjs_note_class_exposes_details_and_relationships() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            std::fs::create_dir_all(vault_root.join(".vulcan"))
                .expect(".vulcan dir should be created");
            copy_fixture_vault("dataview", &vault_root);
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");

            let result = evaluate_dataview_js_with_options(
                &paths,
                r#"
                const dashboard = vault.note("Dashboard");
                const alpha = vault.note("Projects/Alpha");
                dv.table(
                  ["name", "content", "headings", "fields", "links", "backlinks", "neighbors"],
                  [[
                    dashboard.name,
                    dashboard.content.includes("priority:: 2"),
                    dashboard.headings.length,
                    dashboard.dataview_fields.length,
                    dashboard.links().length,
                    alpha.backlinks().length,
                    dashboard.neighbors(1).length
                  ]]
                );
                "#,
                Some("Dashboard.md"),
                DataviewJsEvalOptions {
                    sandbox: Some(JsRuntimeSandbox::Fs),
                    ..DataviewJsEvalOptions::default()
                },
            )
            .expect("DataviewJS should evaluate");

            match &result.outputs[0] {
                DataviewJsOutput::Table { headers, rows } => {
                    assert_eq!(
                        headers,
                        &vec![
                            "name".to_string(),
                            "content".to_string(),
                            "headings".to_string(),
                            "fields".to_string(),
                            "links".to_string(),
                            "backlinks".to_string(),
                            "neighbors".to_string(),
                        ]
                    );
                    assert_eq!(rows[0][0], Value::String("Dashboard".to_string()));
                    assert_eq!(rows[0][1], Value::Bool(true));
                    assert!(rows[0][2].as_i64().is_some_and(|value| value >= 2));
                    assert!(rows[0][3].as_i64().is_some_and(|value| value >= 6));
                    assert!(rows[0][4].as_i64().is_some_and(|value| value >= 2));
                    assert!(rows[0][5].as_i64().is_some_and(|value| value >= 1));
                    assert!(rows[0][6].as_i64().is_some_and(|value| value >= 1));
                }
                other => panic!("expected table output, got {other:?}"),
            }
        }

        #[test]
        fn dataviewjs_note_content_is_raw_markdown_and_html_is_rendered() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            std::fs::create_dir_all(vault_root.join(".vulcan"))
                .expect(".vulcan dir should be created");
            copy_fixture_vault("dataview", &vault_root);
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");

            let result = evaluate_dataview_js_with_options(
                &paths,
                r#"
                const note = vault.note("Dashboard");
                dv.table(
                  ["raw", "html"],
                  [[
                    note.content.startsWith("---\nstatus: draft"),
                    note.html.includes("Lists</h2>") && !note.html.includes("status: draft")
                  ]]
                );
                "#,
                Some("Dashboard.md"),
                DataviewJsEvalOptions {
                    sandbox: Some(JsRuntimeSandbox::Fs),
                    ..DataviewJsEvalOptions::default()
                },
            )
            .expect("DataviewJS should evaluate");

            match &result.outputs[0] {
                DataviewJsOutput::Table { headers, rows } => {
                    assert_eq!(headers, &vec!["raw".to_string(), "html".to_string()]);
                    assert_eq!(rows, &vec![vec![Value::Bool(true), Value::Bool(true)]]);
                }
                other => panic!("expected table output, got {other:?}"),
            }
        }

        #[test]
        fn dataviewjs_note_outline_and_partial_reads_share_cli_selectors() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            std::fs::create_dir_all(vault_root.join(".vulcan"))
                .expect(".vulcan dir should be created");
            copy_fixture_vault("dataview", &vault_root);
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");

            let result = evaluate_dataview_js_with_options(
                &paths,
                r#"
                const note = vault.note("Dashboard");
                const outline = note.outline();
                const tasks = outline.sections.find((section) => section.heading === "Tasks");
                const selection = note.read({ section: tasks.id, match: "Write", context: 1 });
                dv.table(
                  ["sections", "section", "start", "content", "before", "after"],
                  [[
                    outline.sections.length,
                    selection.section_id,
                    selection.line_spans[0].start_line,
                    selection.content.includes("Write docs") && selection.content.includes("Ship release"),
                    selection.has_more_before,
                    selection.has_more_after
                  ]]
                );
                "#,
                Some("Dashboard.md"),
                DataviewJsEvalOptions {
                    sandbox: Some(JsRuntimeSandbox::Fs),
                    ..DataviewJsEvalOptions::default()
                },
            )
            .expect("DataviewJS should evaluate");

            match &result.outputs[0] {
                DataviewJsOutput::Table { headers, rows } => {
                    assert_eq!(
                        headers,
                        &vec![
                            "sections".to_string(),
                            "section".to_string(),
                            "start".to_string(),
                            "content".to_string(),
                            "before".to_string(),
                            "after".to_string(),
                        ]
                    );
                    assert!(rows[0][0].as_i64().is_some_and(|value| value >= 2));
                    assert_eq!(rows[0][1], Value::String("tasks@22".to_string()));
                    assert_eq!(rows[0][2], Value::from(22));
                    assert_eq!(rows[0][3], Value::Bool(true));
                    assert_eq!(rows[0][4], Value::Bool(true));
                    assert_eq!(rows[0][5], Value::Bool(true));
                }
                other => panic!("expected table output, got {other:?}"),
            }
        }

        #[test]
        fn dataviewjs_enforces_fs_sandbox_and_supports_transactions() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            std::fs::create_dir_all(vault_root.join(".vulcan"))
                .expect(".vulcan dir should be created");
            copy_fixture_vault("dataview", &vault_root);
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");

            let error = evaluate_dataview_js_with_options(
                &paths,
                r##"vault.create("Scratch", { content: "# Scratch" })"##,
                Some("Dashboard.md"),
                DataviewJsEvalOptions {
                    timeout: None,
                    sandbox: Some(JsRuntimeSandbox::Strict),
                    permission_profile: None,
                    ..DataviewJsEvalOptions::default()
                },
            )
            .expect_err("strict sandbox should reject writes");
            assert!(matches!(
                error,
                DataviewJsError::Message(message)
                    if message.contains("requires --sandbox fs or higher")
            ));

            let session = DataviewJsSession::new(
                &paths,
                Some("Dashboard.md"),
                DataviewJsEvalOptions {
                    timeout: None,
                    sandbox: Some(JsRuntimeSandbox::Fs),
                    permission_profile: None,
                    ..DataviewJsEvalOptions::default()
                },
            )
            .expect("fs sandbox session should initialize");
            let result = session
                .evaluate(
                    r###"
                    const created = vault.create("Scratch", {
                      content: "Body",
                      frontmatter: { status: "draft" }
                    });
                    vault.create("Shorthand", "# Shorthand\n");
                    vault.plan().create("PlanShorthand", "In a plan\n").apply();
                    vault.append("Scratch", "Follow-up", { heading: "## Log" });
                    vault.update("Scratch", "owner", "alice");
                    vault.unset("Scratch", "status");
                    vault.note("Scratch").properties.set("phase", "active");
                    vault.mutation()
                      .appendNote("Scratch", "From plan")
                      .update("Scratch", "planned", true)
                      .result();
                    created.name
                    "###,
                )
                .expect("fs sandbox mutations should succeed");
            assert_eq!(result.value, Some(Value::String("Scratch".to_string())));

            let scratch = fs::read_to_string(vault_root.join("Scratch.md"))
                .expect("scratch note should exist");
            assert!(scratch.contains("owner: alice"));
            assert!(scratch.contains("phase: active"));
            assert!(scratch.contains("planned: true"));
            assert!(!scratch.contains("status: draft"));
            assert!(scratch.contains("## Log"));
            assert!(scratch.contains("Follow-up"));
            assert!(scratch.contains("From plan"));
            // A string second argument is the content.
            assert_eq!(
                fs::read_to_string(vault_root.join("Shorthand.md")).unwrap(),
                "# Shorthand\n"
            );
            assert_eq!(
                fs::read_to_string(vault_root.join("PlanShorthand.md")).unwrap(),
                "In a plan\n"
            );

            let error = session
                .evaluate(
                    r#"
                    vault.transaction((tx) => {
                      tx.create("Temp", { content: "temporary" });
                      throw new Error("rollback");
                    });
                    "#,
                )
                .expect_err("transaction should roll back on error");
            assert!(matches!(
                error,
                DataviewJsError::Message(message) if message.contains("rollback")
            ));
            assert!(!vault_root.join("Temp.md").exists());
        }

        #[test]
        fn dataviewjs_inbox_refuses_to_overwrite_an_unreadable_note() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan directory");
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");
            let original = b"# Inbox\n\xff\xfe keep me\n".to_vec();
            fs::write(vault_root.join("Inbox.md"), &original).expect("inbox note");
            let error = evaluate_dataview_js_with_options(
                &paths,
                r#"vault.inbox("new entry")"#,
                None,
                DataviewJsEvalOptions {
                    timeout: None,
                    sandbox: Some(JsRuntimeSandbox::Fs),
                    permission_profile: None,
                    ..DataviewJsEvalOptions::default()
                },
            )
            .expect_err("an unreadable inbox must not be replaced");
            assert!(matches!(
                error,
                DataviewJsError::Message(message) if message.contains("cannot read")
            ));
            assert_eq!(
                fs::read(vault_root.join("Inbox.md")).expect("inbox"),
                original
            );
        }

        #[test]
        fn dataviewjs_routes_implicit_and_explicit_transaction_commits() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan directory");
            fs::write(vault_root.join("Alpha.md"), "# Alpha\n").expect("alpha note");
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");
            let committer = Arc::new(RecordingMutationCommitter {
                calls: Mutex::new(Vec::new()),
                reject: false,
            });

            evaluate_dataview_js_with_options(
                &paths,
                r##"
                vault.append("Alpha", "implicit");
                vault.transaction((tx) => {
                  tx.append("Alpha", "explicit");
                  tx.create("Beta", { content: "# Beta" });
                });
                "##,
                None,
                DataviewJsEvalOptions {
                    sandbox: Some(JsRuntimeSandbox::Fs),
                    mutation_committer: Some(committer.clone()),
                    ..DataviewJsEvalOptions::default()
                },
            )
            .expect("script writes should commit");

            let calls = committer.calls.lock().expect("committer calls");
            assert_eq!(calls.len(), 2);
            assert_eq!(calls[0].len(), 1);
            assert_eq!(calls[0][0].path, "Alpha.md");
            assert_eq!(calls[1].len(), 2);
            assert_eq!(calls[1][0].path, "Alpha.md");
            assert_eq!(calls[1][1].path, "Beta.md");
            assert!(fs::read_to_string(vault_root.join("Alpha.md"))
                .expect("alpha note")
                .contains("explicit"));
            assert!(vault_root.join("Beta.md").exists());
        }

        #[test]
        fn dataviewjs_refactors_commit_their_plan_through_the_committer() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan directory");
            fs::write(
                vault_root.join("Alpha.md"),
                "---\naliases: [Old]\n---\n# Alpha\n",
            )
            .expect("alpha note");
            fs::write(vault_root.join("Beta.md"), "See [[Alpha#Alpha]].\n").expect("beta");
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");
            let run = |reject, script: &str| {
                let committer = Arc::new(RecordingMutationCommitter {
                    calls: Mutex::new(Vec::new()),
                    reject,
                });
                let result = evaluate_dataview_js_with_options(
                    &paths,
                    script,
                    None,
                    DataviewJsEvalOptions {
                        sandbox: Some(JsRuntimeSandbox::Fs),
                        mutation_committer: Some(committer.clone()),
                        ..DataviewJsEvalOptions::default()
                    },
                );
                let calls = committer.calls.lock().expect("calls").clone();
                (result, calls)
            };

            // A rejected refactor writes nothing.
            let (result, calls) = run(true, r#"vault.refactor.renameAlias("Alpha", "Old", "New")"#);
            assert!(result.is_err());
            assert_eq!(calls.len(), 1);
            assert!(fs::read_to_string(vault_root.join("Alpha.md"))
                .unwrap()
                .contains("[Old]"));

            // Unhandled changes apply as an ordinary batch, across notes.
            let (result, calls) = run(
                false,
                r#"vault.refactor.renameAlias("Alpha", "Old", "New");
                   vault.refactor.renameHeading("Alpha", "Alpha", "Top");"#,
            );
            result.expect("refactors apply");
            assert_eq!(calls.len(), 2);
            assert_eq!(
                calls[1]
                    .iter()
                    .map(|change| change.path.as_str())
                    .collect::<Vec<_>>(),
                ["Alpha.md", "Beta.md"]
            );
            assert!(fs::read_to_string(vault_root.join("Alpha.md"))
                .unwrap()
                .contains("New"));
            assert_eq!(
                fs::read_to_string(vault_root.join("Beta.md")).unwrap(),
                "See [[Alpha#Top]].\n"
            );

            // Inside an explicit transaction they are still refused.
            let (result, _) = run(
                false,
                r#"vault.transaction(() => vault.refactor.renameAlias("Alpha", "New", "Newer"))"#,
            );
            assert!(result.is_err());
        }

        #[test]
        fn dataviewjs_commit_rejection_restores_originals() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan directory");
            fs::write(vault_root.join("Alpha.md"), "# Alpha\n").expect("alpha note");
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");
            let committer = Arc::new(RecordingMutationCommitter {
                calls: Mutex::new(Vec::new()),
                reject: true,
            });

            let error = evaluate_dataview_js_with_options(
                &paths,
                r##"vault.transaction((tx) => {
                  tx.append("Alpha", "rejected");
                  tx.create("Beta", { content: "# Beta" });
                })"##,
                None,
                DataviewJsEvalOptions {
                    sandbox: Some(JsRuntimeSandbox::Fs),
                    mutation_committer: Some(committer),
                    ..DataviewJsEvalOptions::default()
                },
            )
            .expect_err("committer should reject the transaction");

            assert!(error.to_string().contains("proposed script write rejected"));
            assert_eq!(
                fs::read_to_string(vault_root.join("Alpha.md")).expect("alpha note"),
                "# Alpha\n"
            );
            assert!(!vault_root.join("Beta.md").exists());
        }

        #[test]
        fn dataviewjs_static_mode_rejects_wall_clock_helpers_and_host_side_effects() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            std::fs::create_dir_all(vault_root.join(".vulcan"))
                .expect(".vulcan dir should be created");
            copy_fixture_vault("dataview", &vault_root);
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");

            let exec_argv =
                serde_json::to_string(&test_host_exec_argv(&test_host_output_command("alpha")))
                    .expect("argv json should serialize");
            let shell_command =
                serde_json::to_string(&test_host_output_command("alpha")).expect("shell string");
            let cases = vec![
                ("Date.now()".to_string(), "wall-clock time via Date.now()"),
                ("new Date()".to_string(), "wall-clock time via new Date()"),
                (
                    "VulcanDateTime.now()".to_string(),
                    "wall-clock time via VulcanDateTime.now()",
                ),
                (
                    "vault.daily.today()".to_string(),
                    "wall-clock time via vault.daily.today()",
                ),
                (
                    r#"vault.daily.get("today")"#.to_string(),
                    "wall-clock time via vault.daily.get()",
                ),
                (
                    "vault.events()".to_string(),
                    "wall-clock time via vault.events()",
                ),
                ("Math.random()".to_string(), "randomness via Math.random()"),
                (
                    format!("host.exec({exec_argv})"),
                    "host execution via host.exec()",
                ),
                (
                    format!("host.shell({shell_command})"),
                    "shell execution via host.shell()",
                ),
                (
                    r#"web.fetch("https://example.test")"#.to_string(),
                    "network access via web.fetch()",
                ),
                (
                    "dv.calendar()".to_string(),
                    "calendar and contact sources via vault.calendar.agenda()",
                ),
            ];

            for (source, expected) in cases {
                let error = evaluate_dataview_js_with_options(
                    &paths,
                    &source,
                    Some("Dashboard.md"),
                    DataviewJsEvalOptions {
                        timeout: None,
                        sandbox: Some(JsRuntimeSandbox::Strict),
                        deterministic_static: true,
                        ..DataviewJsEvalOptions::default()
                    },
                )
                .expect_err("static DataviewJS should reject non-deterministic helpers");
                assert!(
                    error.to_string().contains(expected),
                    "expected `{expected}` in `{error}` for source `{source}`"
                );
            }
        }

        #[test]
        fn dataviewjs_calendar_needs_the_application_host() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            std::fs::create_dir_all(vault_root.join(".vulcan"))
                .expect(".vulcan dir should be created");
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");
            // vulcan-core's tests register no host.
            let error = evaluate_dataview_js(&paths, "vault.contacts.search(\"kim\")", None)
                .expect_err("no host is registered");
            assert!(
                error.to_string().contains("need the Vulcan application"),
                "{error}"
            );
        }

        #[test]
        fn dataviewjs_static_mode_rejects_filesystem_writes_and_transactions() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            std::fs::create_dir_all(vault_root.join(".vulcan"))
                .expect(".vulcan dir should be created");
            copy_fixture_vault("dataview", &vault_root);
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");

            for (source, expected) in [
                (
                    r##"vault.create("Scratch", { content: "# Scratch" })"##,
                    "filesystem writes via vault.create()",
                ),
                (
                    "vault.transaction(() => null)",
                    "filesystem writes via vault.transaction()",
                ),
            ] {
                let error = evaluate_dataview_js_with_options(
                    &paths,
                    source,
                    Some("Dashboard.md"),
                    DataviewJsEvalOptions {
                        timeout: None,
                        sandbox: Some(JsRuntimeSandbox::Strict),
                        deterministic_static: true,
                        ..DataviewJsEvalOptions::default()
                    },
                )
                .expect_err("static DataviewJS should reject filesystem writes");
                assert!(
                    error.to_string().contains(expected),
                    "expected `{expected}` in `{error}` for source `{source}`"
                );
            }
        }

        #[cfg(feature = "web")]
        #[allow(clippy::too_many_lines)]
        #[test]
        fn dataviewjs_web_helpers_require_net_sandbox_and_can_fetch() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            std::fs::create_dir_all(vault_root.join(".vulcan"))
                .expect(".vulcan dir should be created");
            copy_fixture_vault("dataview", &vault_root);
            fs::create_dir_all(vault_root.join(".vulcan")).expect("config dir should exist");
            let listener = TcpListener::bind("127.0.0.1:0").expect("listener should bind");
            let address = listener
                .local_addr()
                .expect("listener should have a local address");
            let base_url = format!("http://{address}");
            let handle = thread::spawn(move || {
                for _ in 0..3 {
                    let (mut stream, _) = listener.accept().expect("connection should be accepted");
                    let mut buffer = [0_u8; 4096];
                    let read = stream
                        .read(&mut buffer)
                        .expect("request should be readable");
                    let request = String::from_utf8_lossy(&buffer[..read]);
                    let path = request
                        .lines()
                        .next()
                        .and_then(|line| line.split_whitespace().nth(1))
                        .unwrap_or("/");
                    let (content_type, body) = match path {
                        "/robots.txt" => ("text/plain", "User-agent: *\nAllow: /\n".to_string()),
                        path if path.starts_with("/search") => (
                            "text/html",
                            r#"<!doctype html><html><body>
<div class="result">
  <a class="result__a" href="https://example.test/alpha">Alpha</a>
  <a class="result__snippet">Alpha result</a>
</div>
</body></html>"#
                                .to_string(),
                        ),
                        _ => (
                            "text/html",
                            "<html><body><article><h1>Hello</h1><p>Alpha page</p></article></body></html>"
                                .to_string(),
                        ),
                    };
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: {content_type}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    stream
                        .write_all(response.as_bytes())
                        .expect("response should be writable");
                }
            });
            fs::write(
                vault_root.join(".vulcan/config.local.toml"),
                format!("[web.search]\nbase_url = \"{base_url}/search\"\n"),
            )
            .expect("config should be written");

            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");

            let error = evaluate_dataview_js_with_options(
                &paths,
                r#"web.fetch("http://127.0.0.1")"#,
                Some("Dashboard.md"),
                DataviewJsEvalOptions {
                    timeout: None,
                    sandbox: Some(JsRuntimeSandbox::Strict),
                    permission_profile: None,
                    ..DataviewJsEvalOptions::default()
                },
            )
            .expect_err("strict sandbox should reject network");
            assert!(matches!(
                error,
                DataviewJsError::Message(message)
                    if message.contains("requires --sandbox net or higher")
            ));

            let result = evaluate_dataview_js_with_options(
                &paths,
                &format!(
                    r#"
                    const search = web.search("Alpha", {{ limit: 1 }});
                    const fetched = web.fetch("{base_url}/article", {{ mode: "markdown" }});
                    dv.table(["title", "status", "content"], [[search.results[0].title, fetched.status, fetched.content.includes("Alpha page")]]);
                    "#
                ),
                Some("Dashboard.md"),
                DataviewJsEvalOptions {
                    timeout: None,
                    sandbox: Some(JsRuntimeSandbox::Net),
                    permission_profile: None,
                    ..DataviewJsEvalOptions::default()
                },
            )
            .expect("net sandbox should allow web helpers");

            handle.join().expect("server thread should finish");

            match &result.outputs[0] {
                DataviewJsOutput::Table { rows, .. } => {
                    assert_eq!(rows[0][0], Value::String("Alpha".to_string()));
                    assert_eq!(rows[0][1], Value::from(200));
                    assert_eq!(rows[0][2], Value::Bool(true));
                }
                other => panic!("expected table output, got {other:?}"),
            }
        }

        #[test]
        fn dataviewjs_data_arrays_follow_dataview_semantics() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            std::fs::create_dir_all(vault_root.join(".vulcan"))
                .expect(".vulcan dir should be created");
            copy_fixture_vault("dataview", &vault_root);
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");

            let result = evaluate_dataview_js_query(
                &paths,
                r#"
                const numbers = dv.array([3, 1, 2]);
                const nodes = dv.array([{ name: "a", kids: [{ name: "b", kids: [] }] }]);
                const rows = dv.array([{ k: "b" }, { k: "a" }, { k: "b" }, { k: null }]);
                ({
                  keyArgs: numbers.sort((value, index, values) => [typeof index, values.length].join()).length,
                  desc: numbers.sort((value) => value, "desc").array(),
                  comparator: numbers.sort((value) => value, "asc", (a, b) => b - a).array(),
                  firstLast: [numbers.first(), numbers.last(), dv.array([]).first()],
                  stats: [numbers.sum(), numbers.avg(), numbers.min(), numbers.max()],
                  to: nodes.to("kids").map((kid) => kid.name).array(),
                  into: rows.into("k").array(),
                  expand: nodes.expand("kids").map((node) => node.name).array().sort(),
                  distinct: rows.distinct((row) => row.k).length,
                  groups: rows.groupBy((row) => row.k).map((group) => [group.key, group.rows.length]).array(),
                  // Links group and dedupe by where they point; groups keep the key itself.
                  linkGroups: dv.array([dv.fileLink("B.md"), dv.fileLink("A.md"), dv.fileLink("B.md", false, "shown")])
                    .groupBy((link) => link)
                    .map((group) => [group.key instanceof Link, group.key.path, group.rows.length])
                    .array(),
                  linkDistinct: dv.array([dv.fileLink("B.md"), dv.fileLink("B.md", false, "shown")]).distinct().length,
                  nullComparator: numbers.sort((value) => value, "asc", null).array(),
                  indexOf: [numbers.indexOf(2), numbers.indexOf(3, 1), numbers.findIndex((value) => value > 0, 1)],
                  text: numbers.toString(),
                })
                "#,
                Some("Dashboard.md"),
            )
            .expect("DataviewJS should evaluate");

            assert_eq!(
                result.value,
                Some(serde_json::json!({
                    "keyArgs": 3,
                    "desc": [3, 2, 1],
                    "comparator": [3, 2, 1],
                    "firstLast": [3, 2, null],
                    "stats": [6, 2, 1, 3],
                    "to": ["b"],
                    "into": ["b", "a", "b"],
                    "expand": ["a", "b"],
                    "distinct": 3,
                    "groups": [[null, 1], ["a", 1], ["b", 2]],
                    "linkGroups": [[true, "A.md", 1], [true, "B.md", 2]],
                    "linkDistinct": 1,
                    "nullComparator": [1, 2, 3],
                    "indexOf": [2, -1, 1],
                    "text": "[3, 1, 2]",
                }))
            );
        }

        #[test]
        fn dataviewjs_date_accepts_shorthands_and_static_mode_rejects_them() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            std::fs::create_dir_all(vault_root.join(".vulcan"))
                .expect(".vulcan dir should be created");
            copy_fixture_vault("dataview", &vault_root);
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");
            let source = r#"
                const day = 86400000;
                [
                  dv.date("tomorrow").toMillis() - dv.date("today").toMillis() === day,
                  dv.date("start-of-month").toMillis() === dv.date("som").toMillis(),
                  // Today on the local clock, as Dataview reads it.
                  dv.date("today").toFormat("yyyy-MM-dd") ===
                    [new Date().getFullYear(), new Date().getMonth() + 1, new Date().getDate()]
                      .map((part) => String(part).padStart(2, "0")).join("-"),
                  dv.date("not a date"),
                ]
            "#;

            let result = evaluate_dataview_js_query(&paths, source, Some("Dashboard.md"))
                .expect("DataviewJS should evaluate");
            assert_eq!(
                result.value,
                Some(serde_json::json!([true, true, true, null]))
            );

            let error = evaluate_dataview_js_with_options(
                &paths,
                "dv.date('today')",
                Some("Dashboard.md"),
                DataviewJsEvalOptions {
                    deterministic_static: true,
                    ..DataviewJsEvalOptions::default()
                },
            )
            .expect_err("static mode should reject the clock");
            assert!(error.to_string().contains("wall-clock time"), "{error}");
        }

        #[test]
        fn dataviewjs_console_output_is_hidden_only_while_rendering() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            std::fs::create_dir_all(vault_root.join(".vulcan"))
                .expect(".vulcan dir should be created");
            copy_fixture_vault("dataview", &vault_root);
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");
            let source = "console.log('log'); console.warn('warn'); dv.paragraph('shown')";
            let run = |read_only| {
                evaluate_dataview_js_with_options(
                    &paths,
                    source,
                    Some("Dashboard.md"),
                    DataviewJsEvalOptions {
                        read_only,
                        ..DataviewJsEvalOptions::default()
                    },
                )
                .expect("DataviewJS should evaluate")
                .outputs
            };
            let paragraph = |text: &str| DataviewJsOutput::Paragraph {
                text: text.to_string(),
            };

            assert_eq!(
                run(false),
                vec![paragraph("log"), paragraph("warn"), paragraph("shown")]
            );
            assert_eq!(run(true), vec![paragraph("shown")]);
        }

        #[test]
        fn dataviewjs_file_arrays_are_data_arrays() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            std::fs::create_dir_all(vault_root.join(".vulcan"))
                .expect(".vulcan dir should be created");
            copy_fixture_vault("dataview", &vault_root);
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");

            let result = evaluate_dataview_js_query(
                &paths,
                r#"
                const current = dv.current().file;
                const paged = dv.pages().where((p) => p.file.name === "Dashboard").array()[0].file;
                [
                  current.lists.where((item) => item.kind === "note").length,
                  current.tasks.where((task) => task.due).length,
                  paged.lists.where((item) => item.kind === "note").length,
                  JSON.stringify(current.tags) === JSON.stringify(current.tags.array()),
                ]
                "#,
                Some("Dashboard.md"),
            )
            .expect("DataviewJS should evaluate");

            assert_eq!(result.value, Some(serde_json::json!([1, 1, 1, true])));
        }

        #[test]
        fn dataviewjs_omits_fetch_but_keeps_eval_and_function() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            std::fs::create_dir_all(vault_root.join(".vulcan"))
                .expect(".vulcan dir should be created");
            copy_fixture_vault("dataview", &vault_root);
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");

            let result = evaluate_dataview_js_query(
                &paths,
                r#"
                dv.paragraph(
                  [
                    typeof fetch === "undefined" ? "no-fetch" : "fetch",
                    eval("1 + 1") === 2 ? "eval" : "no-eval",
                    new Function("return 6 / 3")() === 2 ? "function" : "no-function"
                  ].join(", ")
                )
                "#,
                Some("Dashboard.md"),
            )
            .expect("DataviewJS should evaluate");

            assert_eq!(
                result.outputs,
                vec![DataviewJsOutput::Paragraph {
                    text: "no-fetch, eval, function".to_string(),
                }]
            );
        }

        /// `dv.el` and its kin take Obsidian's `createEl` options and may
        /// render into another element, as in Dataview.
        #[test]
        fn element_options_become_attributes_and_containers_hold_children() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            fs::create_dir_all(vault_root.join(".vulcan")).unwrap();
            fs::write(vault_root.join("Note.md"), "# Note\n").unwrap();
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");
            let session =
                DataviewJsSession::new(&paths, Some("Note.md"), DataviewJsEvalOptions::default())
                    .expect("session should initialize");
            let outputs = session
                .evaluate_block(
                    "dv.paragraph('plain');
                     dv.paragraph('styled', { cls: 'note' });
                     dv.el('b', 'x', { cls: ['a', 'b'], attr: { 'data-n': 1, hidden: false }, title: 't' });
                     const box = dv.el('div', '');
                     dv.span('inside', { container: box });
                     dv.header(3, 'H', { container: box });",
                )
                .expect("block evaluates")
                .outputs;
            let element = |tag: &str, text: &str, attrs: Value| DataviewJsOutput::Element {
                element: tag.to_string(),
                text: text.to_string(),
                attrs: attrs.as_object().cloned().unwrap_or_default(),
            };
            assert_eq!(
                outputs,
                vec![
                    DataviewJsOutput::Paragraph {
                        text: "plain".to_string()
                    },
                    element("p", "styled", serde_json::json!({ "class": "note" })),
                    element(
                        "b",
                        "x",
                        serde_json::json!({ "class": "a b", "data-n": "1", "title": "t" })
                    ),
                    DataviewJsOutput::Html {
                        html: "<div><span>inside</span><h3>H</h3></div>".to_string(),
                        text: "insideH".to_string(),
                    },
                ]
            );
        }

        /// `dv.view` as Dataview's: `name.js`, else `name/view.js`, found
        /// as a link; the script is a function of `dv` and `input` whose
        /// return value renders; failures show an error box in place.
        /// Views are code and load in the strict sandbox, as `CustomJS` does.
        /// A `name/view.js` view brings the `view.css` beside it as a
        /// `<style>` (text nothing), taken out again if the view fails; a
        /// `name.js` view brings none.
        #[test]
        fn views_resolve_run_and_report_as_in_dataview() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            for dir in [
                ".vulcan",
                "views/card",
                "views/bad",
                "views/hello",
                "deep/scripts",
            ] {
                fs::create_dir_all(vault_root.join(dir)).unwrap();
            }
            fs::write(
                vault_root.join("views/card/view.css"),
                ".card > p { color: red }",
            )
            .unwrap();
            fs::write(
                vault_root.join("views/bad/view.js"),
                "throw new Error('bad');",
            )
            .unwrap();
            fs::write(vault_root.join("views/bad/view.css"), ".bad {}").unwrap();
            // Beside a `name.js` view, which brings no CSS.
            fs::write(vault_root.join("views/hello/view.css"), ".hello {}").unwrap();
            fs::write(vault_root.join("Note.md"), "# Note\n").unwrap();
            fs::write(
                vault_root.join("views/card/view.js"),
                "dv.paragraph('card ' + input.n); return ['a', 'b'];",
            )
            .unwrap();
            fs::write(
                vault_root.join("deep/scripts/hello.js"),
                // Dataview runs an awaiting view without returning its value.
                "await Promise.resolve(); dv.span(`hello ${input}`); return 'lost';",
            )
            .unwrap();
            fs::write(
                vault_root.join("views/broken.js"),
                "throw new Error('nope');",
            )
            .unwrap();
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");
            let session =
                DataviewJsSession::new(&paths, Some("Note.md"), DataviewJsEvalOptions::default())
                    .expect("session should initialize");
            let outputs = session
                .evaluate_block(
                    "await dv.view('views/card', { n: 1 });
                     await dv.view('views/broken');
                     await dv.view('missing');
                     await dv.view('hello', 'you');
                     await dv.view('views/bad');",
                )
                .expect("block evaluates")
                .outputs;
            let error_box = |text: &str| DataviewJsOutput::Html {
                html: format!("<pre class=\"dataview dataview-error\">{text}</pre>"),
                text: text.to_string(),
            };
            assert_eq!(
                outputs,
                vec![
                    DataviewJsOutput::Html {
                        html: "<style scope=\" \">.card > p { color: red }\n\
                               /*# sourceURL=views/card/view.css */</style>"
                            .to_string(),
                        text: String::new(),
                    },
                    DataviewJsOutput::Paragraph {
                        text: "card 1".to_string()
                    },
                    DataviewJsOutput::List {
                        items: vec![Value::from("a"), Value::from("b")]
                    },
                    error_box("Dataview: Failed to execute view 'views/broken.js'.\n\nError: nope"),
                    error_box(
                        "Dataview: custom view not found for 'missing.js' or 'missing/view.js'."
                    ),
                    DataviewJsOutput::Span {
                        text: "hello you".to_string()
                    },
                    // The failed view's style, taken out again.
                    DataviewJsOutput::Html {
                        html: String::new(),
                        text: String::new(),
                    },
                    error_box(
                        "Dataview: Failed to execute view 'views/bad/view.js'.\n\nError: bad"
                    ),
                ]
            );
        }

        /// A container node's text shows what a reader sees, as a browser's
        /// `innerText` does: styles and scripts, nested or in raw
        /// `innerHTML`, show nothing; `textContent` keeps their source.
        #[test]
        fn container_text_leaves_out_styles_and_scripts() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            fs::create_dir_all(vault_root.join(".vulcan")).unwrap();
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");
            let session = DataviewJsSession::new(&paths, None, DataviewJsEvalOptions::default())
                .expect("session should initialize");
            let outputs = session
                .evaluate_block(
                    "const a = dv.container.createDiv();
                     a.createEl('style', { text: 'p {}' });
                     a.createSpan({ text: 'shown' });
                     const b = dv.container.createDiv();
                     b.innerHTML = '<STYLE>q {}</STYLE>x<script type=\"t\">y()</script >z';
                     if (a.textContent !== 'p {}shown') throw new Error(a.textContent);",
                )
                .expect("block evaluates")
                .outputs;
            let texts = outputs
                .iter()
                .map(|output| match output {
                    DataviewJsOutput::Html { text, .. } => text.as_str(),
                    other => panic!("{other:?}"),
                })
                .collect::<Vec<_>>();
            assert_eq!(texts, ["shown", "xz"]);
        }

        /// `dv.io` as Dataview's: paths beside the note first, then from
        /// the vault root; links as paths; a missing file is `undefined`
        /// for `load` and an error for `csv`; CSV cells typed as Papa Parse
        /// and frontmatter type them, under canonical keys too.
        #[test]
        fn io_resolves_types_and_reports_as_in_dataview() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            for dir in [".vulcan", "Daily", "data"] {
                fs::create_dir_all(vault_root.join(dir)).unwrap();
            }
            fs::write(vault_root.join("Daily/Day.md"), "# Day\n").unwrap();
            fs::write(vault_root.join("Other.md"), "# Other\n").unwrap();
            fs::write(
                vault_root.join("data/owners.csv"),
                "Full Name,count,active,due,ref,note\n\
                 # a comment\n\
                 Bob,3,true,2026-01-05,[[Other]],\n\
                 \n\
                 Ann,2.5,FALSE,,x,1 hour\n",
            )
            .unwrap();
            fs::write(vault_root.join("Daily/local.csv"), "a\nlocal\n").unwrap();
            fs::write(vault_root.join("data/text.txt"), "hello").unwrap();
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");
            let session = DataviewJsSession::new(
                &paths,
                Some("Daily/Day.md"),
                DataviewJsEvalOptions {
                    sandbox: Some(JsRuntimeSandbox::Fs),
                    ..DataviewJsEvalOptions::default()
                },
            )
            .expect("session should initialize");
            let value = session
                .evaluate_async_function(
                    r#"
                      const rows = await dv.io.csv("data/owners.csv");
                      const [bob, ann] = rows.array();
                      let missing;
                      try { await dv.io.csv("nope.csv"); } catch (error) { missing = error.message; }
                      return {
                        count: rows.length,
                        names: rows["full-name"].array(),
                        original: bob["Full Name"],
                        types: [bob.count, bob.active, bob.note, ann.count, ann.active, ann.due],
                        due: dv.func.typeof(bob.due),
                        ref: dv.func.typeof(bob.ref),
                        duration: dv.func.typeof(ann.note),
                        local: (await dv.io.csv("local.csv")).a.array(),
                        rooted: (await dv.io.csv("/data/owners.csv")).length,
                        link: await dv.io.load(dv.fileLink("data/text.txt")),
                        absent: (await dv.io.load("data/none.txt")) === undefined,
                        normalized: [dv.io.normalize("local.csv"), dv.io.normalize("data/text.txt")],
                        missing,
                      };
                    "#,
                )
                .expect("evaluates");
            assert_eq!(
                value,
                Some(serde_json::json!({
                    "count": 2,
                    "names": ["Bob", "Ann"],
                    "original": "Bob",
                    "types": [3, true, null, 2.5, false, null],
                    "due": "date",
                    "ref": "link",
                    "duration": "duration",
                    "local": ["local"],
                    "rooted": 2,
                    "link": "hello",
                    "absent": true,
                    "normalized": ["Daily/local.csv", "data/text.txt"],
                    "missing": "Could not find CSV for path 'nope.csv' (relative to origin 'Daily/Day.md')",
                }))
            );
        }

        /// A grouping handed to `dv.taskList` keeps its groups, at any
        /// depth, each under an `<h4>` heading, as Dataview shows them.
        #[test]
        fn task_lists_show_groupings_as_dataview_does() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            fs::create_dir_all(vault_root.join(".vulcan")).unwrap();
            fs::write(
                vault_root.join("Note.md"),
                "- [ ] one [area:: home]\n- [x] two [area:: work]\n- [ ] three [area:: work]\n",
            )
            .unwrap();
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");
            let session =
                DataviewJsSession::new(&paths, Some("Note.md"), DataviewJsEvalOptions::default())
                    .expect("session should initialize");
            let summary = |block: &str| {
                session
                    .evaluate_block(block)
                    .expect("block evaluates")
                    .outputs
                    .into_iter()
                    .map(|output| match output {
                        DataviewJsOutput::Header { level, text } => format!("h{level} {text}"),
                        DataviewJsOutput::TaskList {
                            tasks,
                            group_by_file,
                        } => format!(
                            "tasks {group_by_file} {}",
                            tasks
                                .iter()
                                .map(|task| task["text"].as_str().unwrap_or_default().to_string())
                                .collect::<Vec<_>>()
                                .join(",")
                        ),
                        other => format!("{other:?}"),
                    })
                    .collect::<Vec<_>>()
            };
            assert_eq!(
                summary("dv.taskList(dv.current().file.tasks.groupBy((t) => t.area))"),
                [
                    "h4 home",
                    "tasks false one [area:: home]",
                    "h4 work",
                    "tasks false two [area:: work],three [area:: work]",
                ]
            );
            assert_eq!(
                summary(
                    "dv.taskList(dv.current().file.tasks.groupBy((t) => t.area)
                       .map((g) => ({ key: g.key, rows: g.rows.groupBy((t) => t.completed) })))"
                ),
                [
                    "h4 home",
                    "h4 false",
                    "tasks false one [area:: home]",
                    "h4 work",
                    "h4 false",
                    "tasks false three [area:: work]",
                    "h4 true",
                    "tasks false two [area:: work]",
                ]
            );
            assert_eq!(
                summary("dv.taskList(dv.current().file.tasks.where((t) => !t.completed))"),
                ["tasks true one [area:: home],three [area:: work]"]
            );
        }

        #[test]
        fn header_levels_outside_one_to_six_throw_as_in_dataview() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            fs::create_dir_all(vault_root.join(".vulcan")).unwrap();
            fs::write(vault_root.join("Note.md"), "# Note\n").unwrap();
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");
            let result = evaluate_dataview_js(
                &paths,
                "[0, 7, '2'].map((level) => { try { dv.header(level, 'x'); return 'ok'; } \
                 catch (error) { return error.message; } })",
                Some("Note.md"),
            )
            .expect("evaluates");
            assert_eq!(
                result.value,
                Some(serde_json::json!([
                    "Unrecognized level '0' (expected 1, 2, 3, 4, 5, or 6)",
                    "Unrecognized level '7' (expected 1, 2, 3, 4, 5, or 6)",
                    "ok",
                ]))
            );
        }

        /// Dataview runs each block with `this` and `dataview` bound to the
        /// API, and Obsidian exposes Moment.js as `moment`.
        #[test]
        fn blocks_see_this_dataview_and_moment() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            fs::create_dir_all(vault_root.join(".vulcan")).unwrap();
            fs::write(vault_root.join("Note.md"), "# Note\n").unwrap();
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");
            let session =
                DataviewJsSession::new(&paths, Some("Note.md"), DataviewJsEvalOptions::default())
                    .expect("session should initialize");
            session
                .evaluate_block("var local = 1; function helper() {} shared = typeof local")
                .expect("block evaluates");
            let outputs = session
                .evaluate_block("dv.paragraph(typeof moment.duration)")
                .expect("block evaluates")
                .outputs;
            assert_eq!(
                outputs,
                vec![DataviewJsOutput::Paragraph {
                    text: "function".to_string()
                }]
            );
            let texts = [
                "this.paragraph(this.current().file.name)",
                "dataview.paragraph(dataview === dv)",
                "dv.paragraph(moment('2026-01-05').format('dddd, D MMM YYYY'))",
                "dv.paragraph([typeof local, typeof helper, shared].join())",
                "await Promise.resolve(); this.paragraph(this === dv)",
            ]
            .map(|block| {
                match session
                    .evaluate_block(block)
                    .expect("evaluates")
                    .outputs
                    .as_slice()
                {
                    [DataviewJsOutput::Paragraph { text }] => text.clone(),
                    other => panic!("unexpected outputs {other:?}"),
                }
            });
            assert_eq!(
                texts,
                [
                    "Note",
                    "true",
                    "Monday, 5 Jan 2026",
                    "undefined,undefined,number",
                    "true",
                ]
            );
        }

        #[test]
        fn dataviewjs_supports_dv_func_and_luxon_helpers() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            std::fs::create_dir_all(vault_root.join(".vulcan"))
                .expect(".vulcan dir should be created");
            copy_fixture_vault("dataview", &vault_root);
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");

            let result = evaluate_dataview_js_query(
                &paths,
                r#"
                const dt = dv.luxon.DateTime.fromISO("2026-04-03").plus(
                  dv.luxon.Duration.fromObject({ days: 2 })
                );
                const lowered = dv.func.lower(["ALPHA", "BETA"]).join(", ");
                const ownerPath = dv.func.meta(dv.func.link("People/Bob")).path;
                dv.table(
                  ["lowered", "contains", "formatted", "owner", "plus"],
                  [[
                    lowered,
                    dv.func.contains("Release notes", "notes"),
                    dv.func.dateformat(dv.date("2026-04-03"), "yyyy-MM-dd"),
                    ownerPath,
                    dt.toFormat("yyyy-MM-dd")
                  ]]
                );
                "#,
                Some("Dashboard.md"),
            )
            .expect("DataviewJS should evaluate");

            assert_eq!(result.outputs.len(), 1);
            match &result.outputs[0] {
                DataviewJsOutput::Table { headers, rows } => {
                    assert_eq!(
                        headers,
                        &vec![
                            "lowered".to_string(),
                            "contains".to_string(),
                            "formatted".to_string(),
                            "owner".to_string(),
                            "plus".to_string(),
                        ]
                    );
                    assert_eq!(rows.len(), 1);
                    assert_eq!(rows[0][0], Value::String("alpha, beta".to_string()));
                    assert_eq!(rows[0][1], Value::Bool(true));
                    assert_eq!(rows[0][2], Value::String("2026-04-03".to_string()));
                    assert_eq!(rows[0][3], Value::String("People/Bob.md".to_string()));
                    assert_eq!(rows[0][4], Value::String("2026-04-05".to_string()));
                }
                other => panic!("expected table output, got {other:?}"),
            }
        }

        /// `dv.func` string and container functions as Dataview's
        /// `functions.ts` defines them.
        #[test]
        fn dv_func_regex_split_and_contains_follow_dataview() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            fs::create_dir_all(vault_root.join(".vulcan")).unwrap();
            fs::write(vault_root.join("Note.md"), "# Note\n").unwrap();
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");
            let result = evaluate_dataview_js(
                &paths,
                r#"({
                  matchPart: dv.func.regexmatch("a", "cat"),
                  matchWhole: dv.func.regexmatch("c.t", "cat"),
                  matchAnchored: dv.func.regexmatch("^c", "cat"),
                  matchNull: dv.func.regexmatch("a", null),
                  testNull: dv.func.regextest(null, "a"),
                  replaceAll: dv.func.regexreplace("a-b-c", "-", "+"),
                  replaceInvalid: (() => { try { dv.func.regexreplace("a", "(", "x"); return "no error"; } catch (error) { return error.message; } })(),
                  splitRegex: dv.func.split("a1b22c", "[0-9]+"),
                  splitLimit: dv.func.split("a,b,c", ",", 2),
                  splitGroup: dv.func.split("a-b", "(x)?-"),
                  objectKey: dv.func.contains({ due: 1 }, "due"),
                  objectValue: dv.func.contains({ due: "x" }, "x"),
                  linkText: dv.func.contains(dv.fileLink("Note"), "Note"),
                })"#,
                Some("Note.md"),
            )
            .expect("evaluates");
            assert_eq!(
                result.value,
                Some(serde_json::json!({
                    "matchPart": false,
                    "matchWhole": true,
                    "matchAnchored": true,
                    "matchNull": false,
                    "testNull": false,
                    "replaceAll": "a+b+c",
                    "replaceInvalid": "Invalid regexp '(' in regexreplace",
                    "splitRegex": ["a", "b", "c"],
                    "splitLimit": ["a", "b"],
                    "splitGroup": ["a", "", "b"],
                    "objectKey": true,
                    "objectValue": false,
                    "linkText": false,
                }))
            );
        }

        /// `string`, `join`, `display`, `sum`, `unique`, and `distinct` as
        /// Dataview's `functions.ts` and `data-array.ts` define them.
        #[test]
        fn dv_func_text_sum_and_distinct_follow_dataview() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            fs::create_dir_all(vault_root.join(".vulcan")).unwrap();
            fs::write(vault_root.join("Note.md"), "# Note\n").unwrap();
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");
            let result = evaluate_dataview_js(
                &paths,
                r#"(() => {
                  const day = dv.date("2026-01-05");
                  const f = dv.func;
                  return {
                    stringDate: f.string(day),
                    stringTime: f.string(dv.date("2026-01-05T14:30")),
                    stringList: f.string([1, "a"]),
                    stringNull: f.string(null),
                    joinDates: f.join([day, dv.date("2026-02-01")]),
                    joinOne: f.join(5),
                    joinSeparator: f.join([1, 2], " / "),
                    displayShown: f.display(dv.fileLink("Other", false, "Shown")),
                    displayBare: f.display(dv.fileLink("Other")),
                    displayMarkdown: f.display("**b** [[Other|x]] `c`"),
                    displayList: f.display([null, "_i_"]),
                    sumDurations: f.string(f.sum([dv.duration("1 hour"), dv.duration("30 minutes")])),
                    sumNumbers: f.sum([1, null, 2]),
                    sumNone: f.sum([]),
                    sumDate: f.string(f.sum([day, dv.duration("1 day")])),
                    unique: f.unique([3, 1, 3, 2]),
                    distinct: dv.array([{ k: 2, n: "a" }, { k: 1, n: "b" }, { k: 2, n: "c" }]).distinct((x) => x.k).n.array(),
                  };
                })()"#,
                Some("Note.md"),
            )
            .expect("evaluates");
            assert_eq!(
                result.value,
                Some(serde_json::json!({
                    "stringDate": "January 05, 2026",
                    "stringTime": "2:30 PM - January 05, 2026",
                    "stringList": "1, a",
                    "stringNull": "\\-",
                    "joinDates": "January 05, 2026, February 01, 2026",
                    "joinOne": "5",
                    "joinSeparator": "1 / 2",
                    "displayShown": "Shown",
                    "displayBare": "Other",
                    "displayMarkdown": "b x c",
                    "displayList": ", i",
                    "sumDurations": "1 hour, 30 minutes",
                    "sumNumbers": 3,
                    "sumNone": null,
                    "sumDate": "January 06, 2026",
                    "unique": [1, 2, 3],
                    "distinct": ["b", "a"],
                }))
            );
        }

        /// Pages sort by path as the full value comparison sorts the paths,
        /// including names that look like dates, durations, links, or
        /// numbers, mixed case, and non-Markdown paths.
        #[test]
        fn page_paths_sort_as_the_value_comparison_sorts_them() {
            let paths = [
                "2025-01-01.md",
                "2025-01-01",
                "2024-12-31.md",
                "Journal/2000-01-08.md",
                "P1D.md",
                "P1D",
                "1 day.md",
                "3 months",
                "1.md",
                "10.md",
                "2.md",
                "[[Target]].md",
                "[[Target]]",
                "a.MD",
                "B.md",
                "b.md",
                "Ünïcode.md",
                "folder/Note.md",
                "folder/Note.base",
                "",
            ];
            for left in paths {
                for right in paths {
                    let full = compare_json_ordering(
                        &Value::String(left.to_string()),
                        &Value::String(right.to_string()),
                    );
                    assert_eq!(compare_page_paths(left, right), full, "{left} vs {right}");
                }
            }
        }

        /// Luxon's parsing, presets, macros, relative times, calendar
        /// diffs, and `Interval`, as Luxon writes them in en-US.
        #[test]
        fn luxon_parses_formats_and_measures_as_luxon_does() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            fs::create_dir_all(vault_root.join(".vulcan")).unwrap();
            fs::write(vault_root.join("Note.md"), "# Note\n").unwrap();
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");
            let result = evaluate_dataview_js(
                &paths,
                r#"(() => {
                  const { DateTime, Interval } = dv.luxon;
                  const d = DateTime.fromISO("2026-01-05T14:30:00");
                  const iso = (date) => date.toFormat("yyyy-MM-dd HH:mm:ss");
                  return {
                    fromFormat: iso(DateTime.fromFormat("05.01.2026 2:30 pm", "dd.MM.yyyy h:mm a")),
                    fromFormatNames: iso(DateTime.fromFormat("Mon, 5 January 26", "EEE, d MMMM yy")),
                    fromFormatBad: DateTime.fromFormat("31.02.2026", "dd.MM.yyyy").invalidReason,
                    fromFormatMismatch: DateTime.fromFormat("2026", "dd.MM.yyyy").isValid,
                    fromSQL: iso(DateTime.fromSQL("2026-01-05 14:30:00")),
                    invalid: [DateTime.fromISO("garbage").isValid, String(DateTime.fromISO("garbage"))],
                    macros: d.toFormat("D | DD | DDD | DDDD | t | T | f | ff | F"),
                    presets: [DateTime.DATE_SHORT, DateTime.DATE_MED, DateTime.DATE_HUGE,
                              DateTime.TIME_SIMPLE, DateTime.TIME_24_WITH_SECONDS,
                              DateTime.DATETIME_MED, DateTime.DATETIME_MED_WITH_WEEKDAY]
                      .map((preset) => d.toLocaleString(preset)),
                    custom: d.toLocaleString({ month: "long", day: "numeric" }),
                    plain: d.toLocaleString(),
                    relative: [
                      d.toRelative({ base: d.plus({ days: 3 }) }),
                      d.toRelative({ base: d.minus({ hours: 1, minutes: 5 }) }),
                      d.toRelative({ base: d.minus({ months: 2 }), style: "short" }),
                      d.toRelative({ base: d, unit: "days" }),
                    ],
                    calendar: [
                      d.toRelativeCalendar({ base: d.plus({ days: 1 }) }),
                      d.toRelativeCalendar({ base: d }),
                      // Years come first, so across New Year it is "next year".
                      d.toRelativeCalendar({ base: d.minus({ months: 1 }) }),
                      d.plus({ months: 2 }).toRelativeCalendar({ base: d.plus({ months: 1 }) }),
                      d.plus({ months: 2 }).toRelativeCalendar({ base: d.plus({ months: 2, days: 5 }) }),
                    ],
                    months: DateTime.fromISO("2026-03-31").diff(DateTime.fromISO("2026-01-31"), "months").months,
                    monthsDays: DateTime.fromISO("2026-03-15").diff(DateTime.fromISO("2026-01-31"), ["months", "days"]).toObject(),
                    years: DateTime.fromISO("2025-01-05").diff(d, "years").years < -1,
                    interval: (() => {
                      const span = Interval.fromDateTimes(DateTime.fromISO("2026-01-01"), DateTime.fromISO("2026-01-10"));
                      return [span.length("days"), span.contains(d), span.count("days"),
                              span.splitBy({ days: 4 }).length, Interval.fromDateTimes(d, d.minus(1)).isValid];
                    })(),
                    locale: [d.setLocale("de").locale, d.setLocale("de").toFormat("D")],
                  };
                })()"#,
                Some("Note.md"),
            )
            .expect("evaluates");
            assert_eq!(
                result.value,
                Some(serde_json::json!({
                    "fromFormat": "2026-01-05 14:30:00",
                    "fromFormatNames": "2026-01-05 00:00:00",
                    "fromFormatBad": "unit out of range",
                    "fromFormatMismatch": false,
                    "fromSQL": "2026-01-05 14:30:00",
                    "invalid": [false, "Invalid DateTime"],
                    "macros": "1/5/2026 | Jan 5, 2026 | January 5, 2026 | Monday, January 5, 2026 | 2:30 PM | 14:30 | 1/5/2026, 2:30 PM | Jan 5, 2026, 2:30 PM | 1/5/2026, 2:30:00 PM",
                    "presets": ["1/5/2026", "Jan 5, 2026", "Monday, January 5, 2026", "2:30 PM",
                                "14:30:00", "Jan 5, 2026, 2:30 PM", "Mon, Jan 5, 2026, 2:30 PM"],
                    "custom": "January 5",
                    "plain": "1/5/2026",
                    "relative": ["3 days ago", "in 1 hour", "in 2 mo.", "in 0 days"],
                    "calendar": ["yesterday", "today", "next year", "next month", "5 days ago"],
                    "months": 2,
                    "monthsDays": { "months": 1, "days": 15 },
                    "years": true,
                    "interval": [9, true, 9, 3, false],
                    "locale": ["de", "1/5/2026"],
                }))
            );
        }

        #[test]
        fn dataviewjs_list_item_links_and_sections_name_their_note() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            for dir in [".vulcan", "Daily"] {
                std::fs::create_dir_all(vault_root.join(dir)).expect("dir should be created");
            }
            fs::write(
                vault_root.join("Daily/Day.md"),
                "## To-Do  List\n- first\n- also\n## Café ☕ / plan\n- second [ref:: ![[Other\\|x]]]\n",
            )
            .expect("note should be written");
            fs::write(vault_root.join("Other.md"), "# Other\n").expect("note should be written");
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");

            let result = evaluate_dataview_js_query(
                &paths,
                r#"
                const lists = dv.page("Daily/Day").file.lists;
                dv.paragraph(JSON.stringify(lists.map((item) => [
                  item.link.path, item.section.path, item.section.subpath, item.section.type
                ]).array()));
                const ref = lists[2].ref;
                dv.paragraph(JSON.stringify([ref?.path, ref?.embed]));
                // Items under one heading share equal links, each its own.
                dv.paragraph(JSON.stringify([
                  lists[0].link !== lists[1].link, lists[0].link.equals(lists[1].link),
                  lists[0].section !== lists[1].section, lists[0].section.equals(lists[1].section),
                ]));
                "#,
                Some("Daily/Day.md"),
            )
            .expect("DataviewJS should evaluate");

            let texts: Vec<&str> = result
                .outputs
                .iter()
                .map(|output| match output {
                    DataviewJsOutput::Paragraph { text } => text.as_str(),
                    other => panic!("expected paragraphs, got {other:?}"),
                })
                .collect();
            assert_eq!(
                texts[0],
                r#"[["Daily/Day.md","Daily/Day.md","To-Do List","header"],["Daily/Day.md","Daily/Day.md","To-Do List","header"],["Daily/Day.md","Daily/Day.md","Café ☕ plan","header"]]"#
            );
            assert_eq!(texts[1], r#"["Other|x",true]"#);
            assert_eq!(texts[2], "[true,true,true,true]");
        }

        #[test]
        fn dataviewjs_hash_and_display_match_dataview() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            std::fs::create_dir_all(vault_root.join(".vulcan"))
                .expect(".vulcan dir should be created");
            fs::write(vault_root.join("Note.md"), "# Note\n").expect("note should be written");
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");

            // Values from Dataview's own functions.test.ts.
            let result = evaluate_dataview_js_query(
                &paths,
                r#"
                dv.paragraph(JSON.stringify([
                  dv.func.hash("2024-03-17", ""),
                  dv.func.hash("2024-03-17", 2),
                  dv.func.hash("2024-03-17", "Home"),
                  dv.func.hash("2024-03-17", "note a1", 21),
                  dv.func.display(null),
                  dv.func.display(["a", null, 2])
                ]));
                "#,
                Some("Note.md"),
            )
            .expect("DataviewJS should evaluate");

            let DataviewJsOutput::Paragraph { text } = &result.outputs[0] else {
                panic!("expected a paragraph, got {:?}", result.outputs);
            };
            assert_eq!(
                text,
                r#"[3259376374957153,271608741894590,3041844187830523,1143088188331616,"","a, , 2"]"#
            );
        }

        #[test]
        fn dataviewjs_exposes_formattable_dates_for_dv_date_and_file_day() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            std::fs::create_dir_all(vault_root.join(".vulcan"))
                .expect(".vulcan dir should be created");
            copy_fixture_vault("dataview", &vault_root);
            fs::create_dir_all(vault_root.join("Journal")).expect("journal dir should exist");
            fs::write(vault_root.join("Journal/2026-04-03.md"), "# Daily\n")
                .expect("daily note should be written");
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");

            let result = evaluate_dataview_js_query(
                &paths,
                r#"
                dv.table(
                  ["fileDay", "parsed"],
                  [[
                    dv.page("Journal/2026-04-03").file.day.toFormat("yyyy-MM-dd"),
                    dv.date("2026-04-04").toFormat("yyyy-MM-dd")
                  ]]
                );
                "#,
                Some("Dashboard.md"),
            )
            .expect("DataviewJS should evaluate");

            assert_eq!(result.outputs.len(), 1);
            match &result.outputs[0] {
                DataviewJsOutput::Table { headers, rows } => {
                    assert_eq!(headers, &vec!["fileDay".to_string(), "parsed".to_string()]);
                    assert_eq!(
                        rows,
                        &vec![vec![
                            Value::String("2026-04-03".to_string()),
                            Value::String("2026-04-04".to_string())
                        ]]
                    );
                }
                other => panic!("expected table output, got {other:?}"),
            }
        }

        #[test]
        fn dataviewjs_plain_serializes_functions_as_string() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            std::fs::create_dir_all(vault_root.join(".vulcan"))
                .expect(".vulcan dir should be created");
            copy_fixture_vault("dataview", &vault_root);
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");

            // Bare function reference should no longer cause a type conversion error.
            let result = evaluate_dataview_js_query(&paths, "help", Some("Dashboard.md"))
                .expect("evaluating a bare function should succeed");
            let value = result.value.expect("should have a value");
            assert_eq!(
                value,
                Value::String("[function help]".to_string()),
                "function should serialize as [function name]"
            );
        }

        #[test]
        fn dataviewjs_help_no_arg_returns_welcome_message() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            std::fs::create_dir_all(vault_root.join(".vulcan"))
                .expect(".vulcan dir should be created");
            copy_fixture_vault("dataview", &vault_root);
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");

            let result = evaluate_dataview_js_query(&paths, "help()", Some("Dashboard.md"))
                .expect("help() should succeed");
            let value = result.value.expect("help() should return a value");
            let text = value.as_str().expect("help() should return a string");
            assert!(
                text.contains("Vulcan JS Runtime"),
                "help() should include welcome heading, got: {text}"
            );
            assert!(
                text.contains("vault"),
                "help() should mention vault, got: {text}"
            );
            assert!(text.contains("dv"), "help() should mention dv, got: {text}");
        }

        #[test]
        fn dataviewjs_help_vault_returns_api_overview() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            std::fs::create_dir_all(vault_root.join(".vulcan"))
                .expect(".vulcan dir should be created");
            copy_fixture_vault("dataview", &vault_root);
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");

            let result = evaluate_dataview_js_query(&paths, "help(vault)", Some("Dashboard.md"))
                .expect("help(vault) should succeed");
            let value = result.value.expect("help(vault) should return a value");
            let text = value.as_str().expect("help(vault) should return a string");
            assert!(
                text.contains("vault.note"),
                "help(vault) should describe vault.note, got: {text}"
            );
        }

        #[test]
        fn dataviewjs_help_bare_function_shows_tip() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            std::fs::create_dir_all(vault_root.join(".vulcan"))
                .expect(".vulcan dir should be created");
            copy_fixture_vault("dataview", &vault_root);
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");

            // vault.note is a function with no registered help — should get a hint.
            let result =
                evaluate_dataview_js_query(&paths, "help(vault.note)", Some("Dashboard.md"))
                    .expect("help(vault.note) should succeed");
            // vault.note _does_ have registered help, so verify it includes Parameters.
            let value = result.value.expect("should have a value");
            let text = value.as_str().expect("should be string");
            assert!(
                text.contains("Parameters"),
                "vault.note help should include Parameters, got: {text}"
            );
        }

        #[test]
        fn dataviewjs_special_variables_track_last_result_and_error() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            std::fs::create_dir_all(vault_root.join(".vulcan"))
                .expect(".vulcan dir should be created");
            copy_fixture_vault("dataview", &vault_root);
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");

            let session = DataviewJsSession::new(
                &paths,
                Some("Dashboard.md"),
                DataviewJsEvalOptions::default(),
            )
            .expect("session should open");

            // Evaluate a value, then manually inject _ like the REPL does.
            let r1 = session.evaluate("42").expect("should evaluate");
            let json = serde_json::to_string(&r1.value.as_ref().unwrap()).unwrap();
            let escaped = serde_json::to_string(&json).unwrap();
            session
                .evaluate(&format!("globalThis._ = JSON.parse({escaped});"))
                .expect("injection should succeed");

            let r2 = session.evaluate("_").expect("_ should be defined");
            assert_eq!(
                r2.value,
                Some(Value::Number(serde_json::Number::from(42))),
                "_ should hold last result"
            );
        }

        #[test]
        fn dataviewjs_app_stub_get_name_returns_string() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            std::fs::create_dir_all(vault_root.join(".vulcan"))
                .expect(".vulcan dir should be created");
            copy_fixture_vault("dataview", &vault_root);
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");

            let result =
                evaluate_dataview_js_query(&paths, "app.vault.getName()", Some("Dashboard.md"))
                    .expect("app.vault.getName() should succeed");
            let value = result.value.expect("should have a value");
            let name = value.as_str().expect("should be a string");
            assert!(!name.is_empty(), "vault name should be non-empty");
        }

        #[test]
        fn dataviewjs_app_stub_get_markdown_files_returns_array() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            std::fs::create_dir_all(vault_root.join(".vulcan"))
                .expect(".vulcan dir should be created");
            copy_fixture_vault("dataview", &vault_root);
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");

            let result = evaluate_dataview_js_query(
                &paths,
                "app.vault.getMarkdownFiles()",
                Some("Dashboard.md"),
            )
            .expect("app.vault.getMarkdownFiles() should succeed");
            let value = result.value.expect("should have a value");
            let files = value.as_array().expect("should be an array");
            assert!(
                !files.is_empty(),
                "vault should have at least one markdown file"
            );
            let first = &files[0];
            assert!(
                first.get("path").is_some(),
                "each file should have a path field"
            );
        }

        #[test]
        fn dataviewjs_app_stub_workspace_throws_descriptive_error() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            std::fs::create_dir_all(vault_root.join(".vulcan"))
                .expect(".vulcan dir should be created");
            copy_fixture_vault("dataview", &vault_root);
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");

            let err = evaluate_dataview_js_query(
                &paths,
                "app.workspace.activeLeaf",
                Some("Dashboard.md"),
            )
            .expect_err("app.workspace should throw");
            assert!(
                err.to_string().contains("not supported"),
                "error should explain why workspace is unavailable, got: {err}"
            );
        }

        #[test]
        fn dataviewjs_host_exec_requires_none_sandbox_and_explicit_profile() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            std::fs::create_dir_all(vault_root.join(".vulcan"))
                .expect(".vulcan dir should be created");
            copy_fixture_vault("dataview", &vault_root);
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");
            let source = r#"host.exec(["must-not-run"])"#;

            let strict_error = evaluate_dataview_js_with_options(
                &paths,
                source,
                Some("Dashboard.md"),
                DataviewJsEvalOptions {
                    sandbox: Some(JsRuntimeSandbox::Strict),
                    permission_profile: None,
                    ..DataviewJsEvalOptions::default()
                },
            )
            .expect_err("strict sandbox must reject host execution");
            assert!(strict_error.to_string().contains("requires --sandbox none"));

            let missing_profile_error = evaluate_dataview_js_with_options(
                &paths,
                source,
                Some("Dashboard.md"),
                DataviewJsEvalOptions {
                    sandbox: Some(JsRuntimeSandbox::None),
                    permission_profile: None,
                    ..DataviewJsEvalOptions::default()
                },
            )
            .expect_err("missing permission profile must reject host execution");
            assert!(missing_profile_error
                .to_string()
                .contains("requires an explicit profile with execute access"));
        }

        #[test]
        fn granted_host_commands_run_exactly_from_a_sandboxed_tier() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            std::fs::create_dir_all(vault_root.join(".vulcan"))
                .expect(".vulcan dir should be created");
            copy_fixture_vault("dataview", &vault_root);
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");
            let granted = test_host_exec_argv(&test_host_output_command("alpha"));
            let other = test_host_exec_argv(&test_host_output_command("beta"));
            let run = |argv: &[String], opts: &str| {
                evaluate_dataview_js_with_options(
                    &paths,
                    &format!(
                        "host.exec({}, {opts}).stdout",
                        serde_json::to_string(argv).expect("argv")
                    ),
                    Some("Dashboard.md"),
                    DataviewJsEvalOptions {
                        sandbox: Some(JsRuntimeSandbox::Strict),
                        permission_profile: Some("writer".to_string()),
                        granted_host_commands: vec![granted.clone()],
                        ..DataviewJsEvalOptions::default()
                    },
                )
            };

            let result = run(&granted, "{}").expect("the granted command runs");
            assert_eq!(result.value, Some(serde_json::json!("alpha")));
            let refused = run(&other, "{}").expect_err("other commands stay refused");
            assert!(
                refused.to_string().contains("granted host commands"),
                "{refused}"
            );
            let env = run(&granted, r#"{ env: { PATH: "" } }"#)
                .expect_err("a granted command keeps its environment");
            assert!(env.to_string().contains("environment"), "{env}");
        }

        #[test]
        fn sandboxed_javascript_runs_under_a_profile_without_execute() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            std::fs::create_dir_all(vault_root.join(".vulcan"))
                .expect(".vulcan dir should be created");
            copy_fixture_vault("dataview", &vault_root);
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");
            let run = |sandbox| {
                evaluate_dataview_js_with_options(
                    &paths,
                    "1 + 1",
                    Some("Dashboard.md"),
                    DataviewJsEvalOptions {
                        sandbox: Some(sandbox),
                        permission_profile: Some("writer".to_string()),
                        ..DataviewJsEvalOptions::default()
                    },
                )
            };

            for sandbox in [
                JsRuntimeSandbox::Strict,
                JsRuntimeSandbox::Fs,
                JsRuntimeSandbox::Net,
            ] {
                let result = run(sandbox).expect("sandboxed code needs no execute grant");
                assert_eq!(result.value, Some(serde_json::json!(2)));
            }
            let error = run(JsRuntimeSandbox::None).expect_err("none needs execute");
            assert!(error.to_string().contains("execute"), "{error}");
        }

        #[test]
        fn dataviewjs_host_exec_and_shell_respect_permissions() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            std::fs::create_dir_all(vault_root.join(".vulcan"))
                .expect(".vulcan dir should be created");
            copy_fixture_vault("dataview", &vault_root);
            write_host_permissions_config(&vault_root);
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");

            let exec_argv =
                serde_json::to_string(&test_host_exec_argv(&test_host_output_command("alpha")))
                    .expect("argv json should serialize");
            let exec_result = evaluate_dataview_js_with_options(
                &paths,
                &format!("host.exec({exec_argv})"),
                Some("Dashboard.md"),
                DataviewJsEvalOptions {
                    timeout: Some(HOST_SUCCESS_TIMEOUT),
                    sandbox: Some(JsRuntimeSandbox::None),
                    permission_profile: Some("exec_only".to_string()),
                    ..DataviewJsEvalOptions::default()
                },
            )
            .expect("host.exec should succeed under execute access");
            let exec_value = exec_result.value.expect("host.exec should return a value");
            assert_eq!(exec_value["success"], Value::Bool(true));
            assert_eq!(exec_value["stdout"], Value::String("alpha".to_string()));
            assert_eq!(exec_value["timed_out"], Value::Bool(false));
            assert_eq!(
                exec_value["invocation"]["kind"],
                Value::String("exec".to_string())
            );

            let shell_command =
                serde_json::to_string(&test_host_output_command("alpha")).expect("shell string");
            let shell_error = evaluate_dataview_js_with_options(
                &paths,
                &format!("host.shell({shell_command})"),
                Some("Dashboard.md"),
                DataviewJsEvalOptions {
                    timeout: Some(HOST_SUCCESS_TIMEOUT),
                    sandbox: Some(JsRuntimeSandbox::None),
                    permission_profile: Some("exec_only".to_string()),
                    ..DataviewJsEvalOptions::default()
                },
            )
            .expect_err("shell access should be denied without shell permission");
            assert!(shell_error
                .to_string()
                .contains("does not allow shell access"));

            let shell_result = evaluate_dataview_js_with_options(
                &paths,
                &format!("host.shell({shell_command})"),
                Some("Dashboard.md"),
                DataviewJsEvalOptions {
                    timeout: Some(HOST_SUCCESS_TIMEOUT),
                    sandbox: Some(JsRuntimeSandbox::None),
                    permission_profile: Some("shell_runner".to_string()),
                    ..DataviewJsEvalOptions::default()
                },
            )
            .expect("host.shell should succeed with shell access");
            let shell_value = shell_result
                .value
                .expect("host.shell should return a value");
            assert_eq!(shell_value["success"], Value::Bool(true));
            assert_eq!(shell_value["stdout"], Value::String("alpha".to_string()));
            assert_eq!(
                shell_value["invocation"]["kind"],
                Value::String("shell".to_string())
            );
        }

        #[test]
        fn dataviewjs_host_exec_inherits_runtime_timeout_and_truncates_output() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            std::fs::create_dir_all(vault_root.join(".vulcan"))
                .expect(".vulcan dir should be created");
            copy_fixture_vault("dataview", &vault_root);
            write_host_permissions_config(&vault_root);
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");

            let timeout_argv =
                serde_json::to_string(&test_host_exec_argv(&test_host_sleep_command(1_000)))
                    .expect("argv json should serialize");
            let started = Instant::now();
            let timeout_result = evaluate_dataview_js_with_options(
                &paths,
                &format!("host.exec({timeout_argv}, {{ timeout_ms: 120000 }})"),
                Some("Dashboard.md"),
                DataviewJsEvalOptions {
                    timeout: Some(Duration::from_millis(75)),
                    sandbox: Some(JsRuntimeSandbox::None),
                    permission_profile: Some("exec_only".to_string()),
                    ..DataviewJsEvalOptions::default()
                },
            )
            .expect("timed-out host.exec should still return a report");
            // The runtime's 75 ms limit wins over the call's own 120 s.
            assert!(started.elapsed() < vulcan_test_support::patient(Duration::from_secs(20)));
            let timeout_value = timeout_result
                .value
                .expect("timed-out host.exec should return a value");
            assert_eq!(timeout_value["success"], Value::Bool(false));
            assert_eq!(timeout_value["timed_out"], Value::Bool(true));

            let noisy_argv = serde_json::to_string(&test_host_exec_argv(
                &test_host_output_command(&"a".repeat(256)),
            ))
            .expect("argv json should serialize");
            let noisy_result = evaluate_dataview_js_with_options(
                &paths,
                &format!("host.exec({noisy_argv}, {{ max_output_bytes: 32 }})"),
                Some("Dashboard.md"),
                DataviewJsEvalOptions {
                    timeout: Some(HOST_SUCCESS_TIMEOUT),
                    sandbox: Some(JsRuntimeSandbox::None),
                    permission_profile: Some("exec_only".to_string()),
                    ..DataviewJsEvalOptions::default()
                },
            )
            .expect("host.exec should capture truncated output");
            let noisy_value = noisy_result
                .value
                .expect("host.exec should return a truncation report");
            assert_eq!(noisy_value["success"], Value::Bool(true));
            assert_eq!(noisy_value["truncated_stdout"], Value::Bool(true));
            assert_eq!(
                noisy_value["stdout"]
                    .as_str()
                    .expect("stdout should be a string")
                    .len(),
                32
            );
        }

        fn write_host_permissions_config(vault_root: &Path) {
            fs::write(
                vault_root.join(".vulcan/config.toml"),
                r#"
[permissions.profiles.exec_only]
read = "all"
write = "none"
refactor = "none"
git = "deny"
network = "deny"
index = "deny"
config = "read"
execute = "allow"
shell = "deny"

[permissions.profiles.shell_runner]
read = "all"
write = "none"
refactor = "none"
git = "deny"
network = "deny"
index = "deny"
config = "read"
execute = "allow"
shell = "allow"
"#,
            )
            .expect("host permission config should be written");
        }

        /// Room for a cold shell start on a loaded CI runner (`PowerShell` can
        /// take over a second); these runs check results, not timing.
        const HOST_SUCCESS_TIMEOUT: Duration = Duration::from_secs(30);

        fn test_host_exec_argv(command: &str) -> Vec<String> {
            #[cfg(target_os = "windows")]
            {
                vec![
                    default_system_shell().display().to_string(),
                    "-NoProfile".to_string(),
                    "-Command".to_string(),
                    command.to_string(),
                ]
            }
            #[cfg(not(target_os = "windows"))]
            {
                vec![
                    default_system_shell().display().to_string(),
                    "-lc".to_string(),
                    command.to_string(),
                ]
            }
        }

        fn test_host_output_command(text: &str) -> String {
            #[cfg(target_os = "windows")]
            {
                format!("[Console]::Out.Write('{text}')")
            }
            #[cfg(not(target_os = "windows"))]
            {
                format!("printf %s {text}")
            }
        }

        fn test_host_sleep_command(milliseconds: u64) -> String {
            #[cfg(target_os = "windows")]
            {
                format!("while ($true) {{ Start-Sleep -Milliseconds {milliseconds} }}")
            }
            #[cfg(not(target_os = "windows"))]
            {
                let _ = milliseconds;
                "while :; do :; done".to_string()
            }
        }

        /// Fields Vulcan adds to Dataview's objects on purpose.
        const PROBE_VULCAN_EXTENSIONS: &[&str] = &[".fileKeys.basename", ".fileKeys.properties"];

        /// Paths where Vulcan's run of the probe still differs from Obsidian's. Remove an
        /// entry once its fix lands: the test fails when a listed path no longer differs.
        const PROBE_KNOWN_DIVERGENCES: &[&str] = &[];

        #[test]
        fn dataviewjs_probe_matches_obsidian() {
            let temp_dir = tempdir().expect("temp dir should be created");
            let vault_root = temp_dir.path().join("vault");
            copy_fixture_vault("dataview-probe", &vault_root);
            let paths = VaultPaths::new(&vault_root);
            scan_vault(&paths, ScanMode::Full).expect("vault should scan");

            let note = fs::read_to_string(vault_root.join("Dataview Probe.md"))
                .expect("probe note should be readable");
            let source = note
                .split("```dataviewjs\n")
                .nth(1)
                .and_then(|rest| rest.split("\n```").next())
                .expect("probe note should hold a dataviewjs block");
            let result = evaluate_dataview_js_with_options(
                &paths,
                source,
                Some("Dataview Probe.md"),
                DataviewJsEvalOptions {
                    sandbox: Some(JsRuntimeSandbox::Fs),
                    ..DataviewJsEvalOptions::default()
                },
            )
            .expect("probe should evaluate");
            let [DataviewJsOutput::Paragraph { text }] = result.outputs.as_slice() else {
                panic!(
                    "probe should render one paragraph, got {:?}",
                    result.outputs
                );
            };
            let actual: Value = serde_json::from_str(
                text.trim_start_matches("```json\n")
                    .trim_end_matches("\n```"),
            )
            .expect("probe output should be JSON");
            let expected: Value = serde_json::from_str(
                &fs::read_to_string(
                    Path::new(env!("CARGO_MANIFEST_DIR"))
                        .join("../tests/fixtures/dataview-probe-obsidian.json"),
                )
                .expect("Obsidian probe output should be readable"),
            )
            .expect("Obsidian probe output should be JSON");

            let mut differences = Vec::new();
            probe_differences("", &expected, &actual, &mut differences);
            let covered = |path: &str, entry: &str| {
                path.strip_prefix(entry)
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with(['.', '[']))
            };
            let allowed = || {
                PROBE_VULCAN_EXTENSIONS
                    .iter()
                    .chain(PROBE_KNOWN_DIVERGENCES)
            };
            let unexpected = differences
                .iter()
                .filter(|(path, _)| !allowed().any(|entry| covered(path, entry)))
                .map(|(path, detail)| format!("{path}: {detail}"))
                .collect::<Vec<_>>();
            let fixed = allowed()
                .filter(|entry| !differences.iter().any(|(path, _)| covered(path, entry)))
                .collect::<Vec<_>>();
            assert!(
                unexpected.is_empty() && fixed.is_empty(),
                "unexpected differences from Obsidian:\n{}\nlisted paths that now match: {fixed:?}",
                unexpected.join("\n")
            );
        }

        /// Collects the leaf paths where `actual` differs from `expected`. Objects compare key by
        /// key and same-length arrays of objects or arrays element by element.
        fn probe_differences(
            path: &str,
            expected: &Value,
            actual: &Value,
            out: &mut Vec<(String, String)>,
        ) {
            match (expected, actual) {
                (Value::Object(expected), Value::Object(actual)) => {
                    let keys = expected
                        .keys()
                        .chain(actual.keys())
                        .collect::<std::collections::BTreeSet<_>>();
                    for key in keys {
                        let child = format!("{path}.{key}");
                        match (expected.get(key), actual.get(key)) {
                            (Some(expected), Some(actual)) => {
                                probe_differences(&child, expected, actual, out);
                            }
                            (expected, actual) => out
                                .push((child, format!("obsidian={expected:?} vulcan={actual:?}"))),
                        }
                    }
                }
                (Value::Array(expected), Value::Array(actual))
                    if expected.len() == actual.len()
                        && expected
                            .iter()
                            .any(|value| value.is_object() || value.is_array()) =>
                {
                    for (index, (expected, actual)) in expected.iter().zip(actual).enumerate() {
                        probe_differences(&format!("{path}[{index}]"), expected, actual, out);
                    }
                }
                _ if expected != actual => out.push((
                    path.to_string(),
                    format!("obsidian={expected} vulcan={actual}"),
                )),
                _ => {}
            }
        }

        fn copy_fixture_vault(name: &str, destination: &Path) {
            let source = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../tests/fixtures/vaults")
                .join(name);

            copy_dir_recursive(&source, destination);
            fs::create_dir_all(destination.join(".vulcan")).expect(".vulcan dir should be created");
        }

        fn copy_dir_recursive(source: &Path, destination: &Path) {
            fs::create_dir_all(destination).expect("destination directory should be created");

            for entry in fs::read_dir(source).expect("source directory should be readable") {
                let entry = entry.expect("directory entry should be readable");
                let file_type = entry.file_type().expect("file type should be readable");
                if entry.file_name() == ".vulcan" {
                    continue;
                }
                let target = destination.join(entry.file_name());

                if file_type.is_dir() {
                    copy_dir_recursive(&entry.path(), &target);
                } else if file_type.is_file() {
                    if let Some(parent) = target.parent() {
                        fs::create_dir_all(parent).expect("parent directory should exist");
                    }
                    fs::copy(entry.path(), target).expect("file should be copied");
                }
            }
        }
    }
}

pub use runtime::{
    evaluate_dataview_js, evaluate_dataview_js_query, evaluate_dataview_js_with_options,
    DataviewJsSession, DataviewJsUniverse,
};
