//! Reads a CLI routes to the resident daemon (Roadmap 10.5, Part B of
//! `docs/specs/index-ownership-and-client-routing.md`).
//!
//! A vault is routable while the daemon's index consumer runs for it. Each
//! read first passes an index barrier, so every change made before the
//! request is indexed, then runs the shared operation from
//! `vulcan_app::routed` over the vault's retained note-store session, and
//! returns a full-fidelity wire report the client prints itself.

use std::collections::HashMap;
use std::fmt::{Display, Formatter};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use vulcan_app::routed::dql::{run_dql, DqlRequest};
use vulcan_app::routed::graph::{GraphAnswer, GraphRequest, RetainedGraph};
use vulcan_app::routed::ls::{run_ls, LsRequest, LsWire};
use vulcan_app::routed::query::{run_query, QueryRequest};
use vulcan_app::routed::render::{RenderCache, RetainedJsUniverses};
use vulcan_app::routed::search;
use vulcan_app::routed::tasks::{RetainedTasks, TasksQueryRequest};
use vulcan_app::routed::wire::QueryReportWire;
use vulcan_core::dql::DqlQueryResult;
use vulcan_core::note_session::NoteStoreSession;
use vulcan_core::search::{SearchQuery, SearchReport};
use vulcan_core::tasks::TasksQueryResult;
use vulcan_core::{
    resolve_device_permission_profile, resolve_permission_profile, PermissionFilter,
    PermissionGuard, ProfilePermissionGuard, VaultPaths,
};

use crate::scan_runtime::{request_index_barrier, CacheFreshnessState, VaultScanTracker};

/// How long a read waits for its index barrier before declining.
const BARRIER_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a REST read waits for its barrier. Unlike a routed CLI read it
/// has no direct fallback, so it waits longer, within the request deadline.
const REST_BARRIER_TIMEOUT: Duration = Duration::from_secs(20);

/// A vault the daemon can answer routed reads for.
pub struct RoutedVault {
    pub paths: VaultPaths,
    pub tracker: Arc<VaultScanTracker>,
    /// The registration's permission ceiling, if it narrows access.
    pub permissions_profile: Option<String>,
    session: NoteStoreSession,
    graph: RetainedGraph,
    tasks: RetainedTasks,
    js_universes: RetainedJsUniverses,
    renders: RenderCache,
}

impl RoutedVault {
    #[must_use]
    pub fn new(
        paths: VaultPaths,
        tracker: Arc<VaultScanTracker>,
        permissions_profile: Option<String>,
    ) -> Self {
        live_fields::prewarm(&paths);
        Self {
            session: NoteStoreSession::new(paths.clone()),
            graph: RetainedGraph::default(),
            tasks: RetainedTasks::default(),
            js_universes: RetainedJsUniverses::default(),
            renders: RenderCache::default(),
            paths,
            tracker,
            permissions_profile,
        }
    }
}

impl RoutedVault {
    /// The retained note-store session REST reads are served from.
    pub(crate) fn session(&self) -> &NoteStoreSession {
        &self.session
    }

    /// Rendered notes REST reads reuse, with the session whose clock keys
    /// them.
    pub(crate) fn render_cache(&self) -> (&RenderCache, &NoteStoreSession) {
        (&self.renders, &self.session)
    }

    /// The `DataviewJS` universe a REST render under `guard` shares, kept
    /// while the cache is unchanged.
    pub(crate) fn js_universe(
        &self,
        guard: &ProfilePermissionGuard,
    ) -> Option<vulcan_core::DataviewJsUniverse> {
        self.js_universes
            .universe(&self.session, &self.paths, Some(guard.profile_name()))
    }

    /// The retained graph REST graph reports are served from.
    pub(crate) fn graph(&self) -> &RetainedGraph {
        &self.graph
    }

    /// The guard a REST read runs under: the registration's own profile
    /// (`unrestricted` when it sets none), after an index barrier so every
    /// change made before the request is indexed. Unlike a routed CLI read
    /// there is no direct fallback, so a narrowing registration is applied
    /// rather than declined.
    pub(crate) fn rest_read_guard(&self) -> Result<ProfilePermissionGuard, RoutedReadError> {
        let completion =
            request_index_barrier(self.paths.vault_root(), &self.tracker, REST_BARRIER_TIMEOUT)
                .map_err(|error| RoutedReadError::Unavailable(error.to_string()))?;
        if completion.state != CacheFreshnessState::Fresh {
            return Err(RoutedReadError::Unavailable(format!(
                "the daemon cannot vouch for the index ({:?})",
                completion.state
            )));
        }
        let profile = resolve_device_permission_profile(
            &self.paths,
            Some(
                self.permissions_profile
                    .as_deref()
                    .unwrap_or("unrestricted"),
            ),
        )
        .map_err(|error| RoutedReadError::Failed(error.to_string()))?;
        Ok(ProfilePermissionGuard::new(&self.paths, profile))
    }
}

impl RoutedVault {
    /// Run `read` over the retained session, or the cache directly while
    /// the session has no snapshot.
    fn with_store<T>(
        &self,
        read: impl FnOnce(&dyn vulcan_core::note_store::NoteStore) -> Result<T, vulcan_app::AppError>,
    ) -> Result<T, RoutedReadError> {
        match self.session.snapshot() {
            Some(store) => read(&store),
            None => read(&vulcan_core::note_store::DirectNoteStore::new(&self.paths)),
        }
        .map_err(|error| RoutedReadError::Failed(error.to_string()))
    }
}

/// The routable vaults, by wiki id: filled while index consumers run.
#[derive(Clone, Default)]
pub struct RoutedReadRegistry {
    vaults: Arc<Mutex<HashMap<String, Arc<RoutedVault>>>>,
}

impl RoutedReadRegistry {
    pub fn insert(&self, wiki_id: &str, vault: RoutedVault) {
        lock(&self.vaults).insert(wiki_id.to_string(), Arc::new(vault));
    }

    pub fn remove(&self, wiki_id: &str) {
        lock(&self.vaults).remove(wiki_id);
    }

    #[must_use]
    pub fn get(&self, wiki_id: &str) -> Option<Arc<RoutedVault>> {
        lock(&self.vaults).get(wiki_id).cloned()
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// A routed `query`: the shared request plus the caller's context.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoutedQuery {
    pub request: QueryRequest,
    /// The caller's `--permissions` profile, resolved by the vault's config.
    pub permissions: Option<String>,
    /// Whether the caller's refresh mode requires a fresh index.
    pub refresh: bool,
}

/// Why a routed read was not answered.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "code", content = "message", rename_all = "snake_case")]
pub enum RoutedReadError {
    /// The daemon cannot answer as the client would; run directly instead.
    Unavailable(String),
    /// The read failed as running it directly would (an invalid query or
    /// profile, a missing cache): report it rather than retry.
    Failed(String),
}

impl Display for RoutedReadError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unavailable(reason) => write!(formatter, "routed read unavailable: {reason}"),
            Self::Failed(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for RoutedReadError {}

/// A routed DQL query.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoutedDql {
    pub request: DqlRequest,
    /// The caller's `--permissions` profile, resolved by the vault's config.
    pub permissions: Option<String>,
    /// Whether the caller's refresh mode requires a fresh index.
    pub refresh: bool,
}

/// A routed `tasks query`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoutedTasksQuery {
    pub request: TasksQueryRequest,
    /// The caller's `--permissions` profile, resolved by the vault's config.
    pub permissions: Option<String>,
    /// Whether the caller's refresh mode requires a fresh index.
    pub refresh: bool,
}

/// A routed whole-graph report (`graph stats|hubs|path`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoutedGraph {
    pub request: GraphRequest,
    /// The caller's `--permissions` profile, resolved by the vault's config.
    pub permissions: Option<String>,
    /// Whether the caller's refresh mode requires a fresh index.
    pub refresh: bool,
}

/// A routed `ls`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoutedLs {
    pub request: LsRequest,
    /// The caller's `--permissions` profile, resolved by the vault's config.
    pub permissions: Option<String>,
    /// Whether the caller's refresh mode requires a fresh index.
    pub refresh: bool,
}

/// A routed keyword `search`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoutedSearch {
    pub query: SearchQuery,
    /// The caller's `--permissions` profile, resolved by the vault's config.
    pub permissions: Option<String>,
    /// Whether the caller's refresh mode requires a fresh index.
    pub refresh: bool,
}

/// A routed single-note read: `note info`, links, or backlinks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoutedNoteRead {
    pub request: vulcan_app::routed::note::NoteReadRequest,
    /// The caller's `--permissions` profile, resolved by the vault's config.
    pub permissions: Option<String>,
    /// Whether the caller's refresh mode requires a fresh index.
    pub refresh: bool,
}

/// Answer a routed single-note read from the vault's fresh cache. Live
/// fields (`numerals eval`, `metabind list`) are evaluated on the
/// [`live_fields`] thread, whose mathjs engines stay loaded between reads.
pub fn routed_note_read(
    vault: &RoutedVault,
    read: &RoutedNoteRead,
) -> Result<vulcan_app::routed::note::NoteReadAnswer, RoutedReadError> {
    use vulcan_app::routed::note::{run_note_read, NoteReadRequest};
    let guard = prepare_read(vault, read.permissions.as_deref(), read.refresh)?;
    let live = matches!(
        read.request,
        NoteReadRequest::Numerals { .. } | NoteReadRequest::Metabind { .. }
    );
    if !live {
        return run_note_read(
            &vault.paths,
            &read.request,
            &guard,
            read.permissions.as_deref(),
        )
        .map_err(|error| RoutedReadError::Failed(error.to_string()));
    }
    let paths = vault.paths.clone();
    let read = read.clone();
    live_fields::run(move || {
        run_note_read(&paths, &read.request, &guard, read.permissions.as_deref())
            .map_err(|error| RoutedReadError::Failed(error.to_string()))
    })?
}

/// The thread that evaluates live fields. Numerals and Meta Bind math keep
/// their loaded mathjs engines per thread, and loading one is most of the
/// cost of a read; tokio's blocking threads exit when idle, so these reads
/// run on one thread that lives as long as the daemon.
pub(crate) mod live_fields {
    use std::sync::mpsc::{channel, Sender};
    use std::sync::{Mutex, OnceLock};

    use super::RoutedReadError;

    type Job = Box<dyn FnOnce() + Send>;

    fn worker() -> &'static Mutex<Sender<Job>> {
        static WORKER: OnceLock<Mutex<Sender<Job>>> = OnceLock::new();
        WORKER.get_or_init(|| {
            let (sender, receiver) = channel::<Job>();
            std::thread::Builder::new()
                .name("vulcan-live-fields".to_string())
                // mathjs needs more stack than a default thread's 2 MB in
                // debug builds; renders get 16 MB elsewhere too.
                .stack_size(16 * 1024 * 1024)
                .spawn(move || {
                    for job in receiver {
                        job();
                    }
                })
                .expect("the live-fields thread should start");
            Mutex::new(sender)
        })
    }

    /// Runs `job` on the live-fields thread and waits for its result.
    pub(crate) fn run<T: Send + 'static>(
        job: impl FnOnce() -> T + Send + 'static,
    ) -> Result<T, RoutedReadError> {
        let (sender, receiver) = channel();
        let job: Job = Box::new(move || {
            // A panicking evaluation reports as a failure, and the thread
            // carries on with the next read.
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job));
            let _ = sender.send(result);
        });
        worker()
            .lock()
            .map_err(|_| RoutedReadError::Unavailable("the live-fields thread failed".to_string()))?
            .send(job)
            .map_err(|_| {
                RoutedReadError::Unavailable("the live-fields thread stopped".to_string())
            })?;
        match receiver.recv() {
            Ok(Ok(result)) => Ok(result),
            Ok(Err(_)) => Err(RoutedReadError::Failed(
                "evaluating the note's live fields panicked".to_string(),
            )),
            Err(_) => Err(RoutedReadError::Unavailable(
                "the live-fields thread stopped".to_string(),
            )),
        }
    }

    /// Loads a vault's Numerals engine ahead of its first read, when the
    /// vault enables Numerals.
    pub(crate) fn prewarm(paths: &vulcan_core::VaultPaths) {
        let paths = paths.clone();
        let job: Job = Box::new(move || {
            let config = vulcan_core::load_vault_config(&paths).config;
            vulcan_core::numerals::prewarm(&config);
        });
        if let Ok(worker) = worker().lock() {
            let _ = worker.send(job);
        }
    }
}

/// The checks every routed read passes before it runs: the registration's
/// permission ceiling, the index barrier, and the caller's profile. Returns
/// the caller's permission guard.
fn prepare_read(
    vault: &RoutedVault,
    permissions: Option<&str>,
    refresh: bool,
) -> Result<ProfilePermissionGuard, RoutedReadError> {
    if vault.permissions_profile.is_some() {
        // Intersecting a registration's ceiling with the caller's profile
        // could narrow the result below the direct one; decline instead.
        return Err(RoutedReadError::Unavailable(
            "the registration narrows permissions".to_string(),
        ));
    }
    if refresh {
        let completion =
            request_index_barrier(vault.paths.vault_root(), &vault.tracker, BARRIER_TIMEOUT)
                .map_err(|error| RoutedReadError::Unavailable(error.to_string()))?;
        if completion.state != CacheFreshnessState::Fresh {
            return Err(RoutedReadError::Unavailable(format!(
                "the daemon cannot vouch for the index ({:?})",
                completion.state
            )));
        }
    }
    let profile = resolve_permission_profile(&vault.paths, permissions)
        .map_err(|error| RoutedReadError::Failed(error.to_string()))?;
    Ok(ProfilePermissionGuard::new(&vault.paths, profile))
}

/// The read filter `guard` imposes, if it restricts anything.
fn read_filter(guard: &ProfilePermissionGuard) -> Option<PermissionFilter> {
    let filter = guard.read_filter();
    (!filter.path_permission().is_unrestricted()).then_some(filter)
}

/// Answer a routed `query` from the vault's retained session.
pub fn routed_query(
    vault: &RoutedVault,
    query: &RoutedQuery,
) -> Result<QueryReportWire, RoutedReadError> {
    let filter = read_filter(&prepare_read(
        vault,
        query.permissions.as_deref(),
        query.refresh,
    )?);
    let report = vault
        .with_store(|store| run_query(store, &vault.paths, &query.request, filter.as_ref()))?;
    QueryReportWire::from_report(report).ok_or_else(|| {
        RoutedReadError::Unavailable("the report carries a publication selection".to_string())
    })
}

/// Answer a routed DQL query from the vault's retained session.
pub fn routed_dql(vault: &RoutedVault, dql: &RoutedDql) -> Result<DqlQueryResult, RoutedReadError> {
    let guard = prepare_read(vault, dql.permissions.as_deref(), dql.refresh)?;
    run_dql(Some(&vault.session), &vault.paths, &dql.request, &guard)
        .map_err(|error| RoutedReadError::Failed(error.to_string()))
}

/// Answer a routed `tasks query` from the vault's retained session and,
/// for an unrestricted reader, its retained task rows.
pub fn routed_tasks_query(
    vault: &RoutedVault,
    query: &RoutedTasksQuery,
) -> Result<TasksQueryResult, RoutedReadError> {
    let guard = prepare_read(vault, query.permissions.as_deref(), query.refresh)?;
    vault
        .tasks
        .run(&vault.session, &vault.paths, &query.request, &guard)
        .map_err(|error| RoutedReadError::Failed(error.to_string()))
}

/// Answer a routed graph report from the vault's retained graph.
pub fn routed_graph(
    vault: &RoutedVault,
    graph: &RoutedGraph,
) -> Result<GraphAnswer, RoutedReadError> {
    let filter = read_filter(&prepare_read(
        vault,
        graph.permissions.as_deref(),
        graph.refresh,
    )?);
    vault
        .graph
        .run(
            &vault.session,
            &vault.paths,
            &graph.request,
            filter.as_ref(),
        )
        .map_err(|error| RoutedReadError::Failed(error.to_string()))
}

/// Answer a routed `ls` from the vault's retained session.
pub fn routed_ls(vault: &RoutedVault, ls: &RoutedLs) -> Result<LsWire, RoutedReadError> {
    let filter = read_filter(&prepare_read(vault, ls.permissions.as_deref(), ls.refresh)?);
    let report =
        vault.with_store(|store| run_ls(store, &vault.paths, &ls.request, filter.as_ref()))?;
    LsWire::from_report(report, &ls.request).ok_or_else(|| {
        RoutedReadError::Unavailable("the report carries a publication selection".to_string())
    })
}

/// Answer a routed keyword `search` from the vault's fresh cache.
pub fn routed_search(
    vault: &RoutedVault,
    search: &RoutedSearch,
) -> Result<SearchReport, RoutedReadError> {
    if !search::routable(&search.query) {
        return Err(RoutedReadError::Unavailable(
            "hybrid search embeds the query with the client's provider".to_string(),
        ));
    }
    let filter = read_filter(&prepare_read(
        vault,
        search.permissions.as_deref(),
        search.refresh,
    )?);
    search::run_search(&vault.paths, &search.query, filter.as_ref())
        .map_err(|error| RoutedReadError::Failed(error.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use vulcan_app::routed::note::{NoteReadAnswer, NoteReadRequest};

    #[test]
    fn live_field_reads_reuse_the_engine_the_daemon_loaded() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().join("vault");
        std::fs::create_dir_all(root.join(".vulcan")).unwrap();
        std::fs::write(
            root.join(".vulcan/config.toml"),
            "[numerals]\nenabled = true\n",
        )
        .unwrap();
        std::fs::write(
            root.join("Live.md"),
            "---\nlevel: 2\n---\n`VIEW[{level} * 3]`\n\n```math\n2 + 3\n```\n",
        )
        .unwrap();
        let paths = VaultPaths::new(&root);
        vulcan_core::scan_vault(&paths, vulcan_core::ScanMode::Full).unwrap();
        let vault = RoutedVault::new(paths, Arc::new(VaultScanTracker::default()), None);
        // Runs after the prewarm the registration queued.
        let before = live_fields::run(vulcan_core::numerals::engine_loads_on_this_thread).unwrap();
        assert!(before >= 1, "registering a Numerals vault loads its engine");
        for _ in 0..3 {
            for request in [
                NoteReadRequest::Numerals {
                    path: "Live.md".to_string(),
                },
                NoteReadRequest::Metabind {
                    path: "Live.md".to_string(),
                },
            ] {
                let answer = routed_note_read(
                    &vault,
                    &RoutedNoteRead {
                        request,
                        permissions: None,
                        refresh: false,
                    },
                )
                .unwrap();
                assert!(matches!(
                    answer,
                    NoteReadAnswer::Numerals(_) | NoteReadAnswer::Metabind(_)
                ));
            }
        }
        let after = live_fields::run(vulcan_core::numerals::engine_loads_on_this_thread).unwrap();
        assert_eq!(after, before, "every read reused the loaded engine");
    }
}
