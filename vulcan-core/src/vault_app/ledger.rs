//! The Gate A method-to-gate implementation ledger
//! (`IMPLEMENTATION_CONTRACTS.md` §7): the closed App API v1 method registry
//! from SPEC §7 with typed discriminators, the roadmap gate that enables
//! each method, and its authorization mapping, plus the typed operation
//! discriminators of the plan/apply families. This is a planning artifact,
//! not permission to add methods: every method stays disabled
//! (`unsupported_feature`) until its gate ships its fixtures and
//! implementation. `docs/specs/vulcan-app/v1/METHOD_LEDGER.md` renders it.

use serde::Serialize;

/// The roadmap gate (Phase 19.19) that first enables a method.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
pub enum AppGate {
    /// Static read-only MVP: read-only bridge/App API.
    C,
    /// Reviewed mutation and durable data.
    D,
    /// `QuickJS` functions and CLI apps.
    E,
    /// Publication and distribution.
    G,
    /// Network and processing examples.
    H,
}

impl AppGate {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::C => "C",
            Self::D => "D",
            Self::E => "E",
            Self::G => "G",
            Self::H => "H",
        }
    }
}

macro_rules! app_api_methods {
    ($($variant:ident => $name:literal, $gate:ident, $authorization:literal;)+) => {
        /// Typed discriminator of one App API v1 method.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
        pub enum AppApiMethod {
            $($variant,)+
        }

        impl AppApiMethod {
            /// Every v1 method, in SPEC §7 order. The registry is closed.
            pub const ALL: &'static [Self] = &[$(Self::$variant,)+];

            /// The logical wire name, such as `stores.kv.get`.
            #[must_use]
            pub fn name(self) -> &'static str {
                match self {
                    $(Self::$variant => $name,)+
                }
            }

            /// The gate that first enables this method.
            #[must_use]
            pub fn gate(self) -> AppGate {
                match self {
                    $(Self::$variant => AppGate::$gate,)+
                }
            }

            /// Required grants beyond the common caller, installation,
            /// instance, entrypoint, runtime, and policy checks.
            #[must_use]
            pub fn authorization(self) -> &'static str {
                match self {
                    $(Self::$variant => $authorization,)+
                }
            }

            /// Resolve a wire name. Unknown names are not methods: the host
            /// answers them with `unsupported_feature`.
            #[must_use]
            pub fn parse(name: &str) -> Option<Self> {
                match name {
                    $($name => Some(Self::$variant),)+
                    _ => None,
                }
            }
        }
    };
}

app_api_methods! {
    AppContext => "app.context", C, "own instance's non-secret metadata";
    AppFeatures => "app.features", C, "own instance's declared and available features";
    AppInstanceGet => "app.instance.get", C, "own instance's non-secret metadata";
    AppLog => "app.log", C, "none; redacted, bounded, invocation-local";
    SettingsDescribe => "settings.describe", D, "app.settings.read (keys, targets)";
    SettingsGet => "settings.get", D, "app.settings.read (keys, targets)";
    SettingsPlan => "settings.plan", D, "app.settings.read + app.settings.write (keys, targets)";
    SettingsApply => "settings.apply", D, "app.settings.read + app.settings.write (keys, targets)";
    FunctionsInvoke => "functions.invoke", E, "app.functions.invoke (same instance; callee requests intersected)";
    RuntimeClock => "runtime.clock", E, "runtime.clock";
    RuntimeRandom => "runtime.random", E, "runtime.random";
    NotesList => "notes.list", C, "vault.notes.read (paths, tags, types)";
    NotesGet => "notes.get", C, "vault.notes.read (paths, tags, types)";
    NotesRender => "notes.render", C, "vault.notes.read (paths, tags, types)";
    ContentRender => "content.render", C, "none for supplied content; an authorized blob handle otherwise";
    QueryRun => "query.run", C, "vault.query + path-read filtering";
    QuerySearch => "query.search", C, "vault.search + path-read filtering";
    QueryGraph => "query.graph", C, "vault.graph + path-read filtering";
    TasksList => "tasks.list", C, "vault.tasks.read (paths, tags, types)";
    TasksGet => "tasks.get", C, "vault.tasks.read (paths, tags, types)";
    MutationsPlan => "mutations.plan", D, "operation-specific vault.{notes,tasks,artifacts}.{write,delete}; store write for canonical SQL and MDB";
    MutationsApply => "mutations.apply", D, "the plan's grants, rechecked before commit";
    MutationsStatus => "mutations.status", D, "plan ownership";
    StoresGet => "stores.get", D, "app.stores.read (stores)";
    StoresKvGet => "stores.kv.get", D, "app.stores.read (stores)";
    StoresKvScan => "stores.kv.scan", D, "app.stores.read (stores)";
    StoresKvTransact => "stores.kv.transact", D, "app.stores.write (stores); private stores only";
    StoresSqlQuery => "stores.sql.query", D, "app.stores.read (stores)";
    StoresSqlTransact => "stores.sql.transact", D, "app.stores.write (stores); private stores only";
    StoresMdbaseCollections => "stores.mdbase.collections", D, "app.stores.read + visible collection reads";
    StoresMdbaseTypes => "stores.mdbase.types", D, "app.stores.read + visible collection reads";
    StoresMdbaseContracts => "stores.mdbase.contracts", D, "app.stores.read + visible collection reads";
    StoresMdbaseSchema => "stores.mdbase.schema", D, "app.stores.read + visible collection reads";
    StoresMdbaseViews => "stores.mdbase.views", D, "app.stores.read + visible collection reads";
    StoresMdbaseRead => "stores.mdbase.read", D, "app.stores.read + visible record reads";
    StoresMdbaseQuery => "stores.mdbase.query", D, "app.stores.read + vault.query + visible record reads";
    StoresMdbasePlan => "stores.mdbase.plan", D, "app.stores.read + app.stores.write + affected note writes/deletes";
    StoresBlobPut => "stores.blob.put", D, "app.stores.write (stores)";
    StoresBlobGet => "stores.blob.get", D, "app.stores.read (stores)";
    StoresBlobList => "stores.blob.list", D, "app.stores.read (stores)";
    StoresAdminPlan => "stores.admin.plan", D, "app.stores.admin (stores) + applicable vault authority";
    StoresAdminApply => "stores.admin.apply", D, "app.stores.admin (stores) + applicable vault authority";
    ArtifactsGet => "artifacts.get", C, "vault.artifacts.read (paths, media_types)";
    ArtifactsList => "artifacts.list", C, "vault.artifacts.read (paths, media_types)";
    ArtifactsRead => "artifacts.read", C, "vault.artifacts.read (paths, media_types)";
    ProcessorsCapabilities => "processors.capabilities", H, "processors.use (processors, operations)";
    ProcessorsPlan => "processors.plan", H, "processors.use (processors, operations)";
    ProcessorsSubmit => "processors.submit", H, "processors.use + network or named adapter authority; a plan and idempotency key";
    ProcessorsStatus => "processors.status", H, "processors.use + ownership";
    ProcessorsCancel => "processors.cancel", H, "processors.use + ownership";
    ProcessorsFetch => "processors.fetch", H, "processors.use + ownership";
    ProcessorsValidate => "processors.validate", H, "processors.use; canonical import also needs mutation grants";
    SessionsCreate => "sessions.create", D, "app.sessions.manage (stores)";
    SessionsJoin => "sessions.join", D, "app.sessions.join (stores)";
    SessionsHeartbeat => "sessions.heartbeat", D, "app.sessions.join (stores)";
    SessionsSnapshot => "sessions.snapshot", D, "app.sessions.join (stores)";
    SessionsCommand => "sessions.command", E, "app.sessions.join for participant commands; app.sessions.manage for manager transitions";
    SessionsLeave => "sessions.leave", D, "app.sessions.join (stores)";
    JobsEnqueue => "jobs.enqueue", E, "jobs.enqueue (functions)";
    JobsGet => "jobs.get", E, "owned jobs";
    JobsCancel => "jobs.cancel", E, "owned jobs";
    JobsProgress => "jobs.progress", E, "the currently executing host-bound job";
    JobsSchedulePlan => "jobs.schedule.plan", E, "jobs.schedule (functions)";
    JobsScheduleApply => "jobs.schedule.apply", E, "jobs.schedule (functions)";
    EventsSubscribe => "events.subscribe", D, "events.subscribe (events, paths, media_types)";
    EventsUnsubscribe => "events.unsubscribe", D, "owned subscription";
    NetworkFetch => "network.fetch", H, "network.fetch (domains)";
    SecretsInvoke => "secrets.invoke", H, "secrets.use (secrets, domains, operations) + host-owned origin-bound adapter";
    ToolsList => "tools.list", E, "tools.call (tools); visible registry only";
    ToolsCall => "tools.call", E, "tools.call (tools)";
    PublicationPlan => "publication.plan", G, "publication.write (paths) + source reads";
    PublicationApply => "publication.apply", G, "publication.write (paths) + source reads";
}

macro_rules! operation_kinds {
    ($(#[$doc:meta])* $enum:ident { $($variant:ident => $name:literal,)+ }) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
        pub enum $enum {
            $($variant,)+
        }

        impl $enum {
            pub const ALL: &'static [Self] = &[$(Self::$variant,)+];

            /// The typed operation discriminator.
            #[must_use]
            pub fn discriminator(self) -> &'static str {
                match self {
                    $(Self::$variant => $name,)+
                }
            }
        }
    };
}

operation_kinds!(
    /// Operation families `mutations.plan` accepts (`IMPLEMENTATION_CONTRACTS.md`
    /// §4): versioned typed note/task/artifact/MDB operations and
    /// canonical SQL requests, never raw CLI strings. Gate D.
    MutationOperationKind {
        Note => "note",
        Task => "task",
        Artifact => "artifact",
        Mdbase => "mdbase",
        CanonicalSql => "canonical_sql",
    }
);

operation_kinds!(
    /// Operations `stores.admin.plan` accepts: schema installation and
    /// migration, reset, archive, and deletion. Gate D.
    StoreAdminOperationKind {
        Install => "install",
        Migrate => "migrate",
        Reset => "reset",
        Archive => "archive",
        Delete => "delete",
    }
);

/// Status of one Gate A evidence artifact.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceStatus {
    /// Passes where it runs: the test suite, or the opt-in hardening workflow
    /// for the fuzz targets.
    Passing,
    /// Builds, but has not run yet.
    CompiledNotRun,
}

impl EvidenceStatus {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Passing => "passing",
            Self::CompiledNotRun => "compiled, not yet run",
        }
    }
}

/// One piece of Gate A evidence and its status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct GateAEvidence {
    pub artifact: &'static str,
    pub status: EvidenceStatus,
}

/// The Gate A evidence behind this ledger. The fuzz targets `app_package` and
/// `app_manifest` passed in Hardening run 53263870619 (2027-01-02, 20 seconds
/// per target).
pub const GATE_A_EVIDENCE: &[GateAEvidence] = &[
    GateAEvidence {
        artifact: "Package format and validator unit tests (`vulcan-app-package`)",
        status: EvidenceStatus::Passing,
    },
    GateAEvidence {
        artifact: "Strict ZIP reader vectors (`examples/zip-profile/`)",
        status: EvidenceStatus::Passing,
    },
    GateAEvidence {
        artifact: "Fuzz targets `app_package` and `app_manifest`",
        status: EvidenceStatus::Passing,
    },
    GateAEvidence {
        artifact: "Method registry checked against the `SPEC.md` §7 table",
        status: EvidenceStatus::Passing,
    },
];

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    fn spec(path: &str) -> String {
        std::fs::read_to_string(format!(
            "{}/../docs/specs/vulcan-app/v1/{path}",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap()
    }

    /// Method names from the SPEC §7 table (`| ns | a, b, ... |`).
    fn spec_methods() -> Vec<String> {
        let spec = spec("SPEC.md");
        let start = spec.find("## 7. App API v1").unwrap();
        let end = start + spec[start..].find("\n## 8.").unwrap();
        let mut methods = Vec::new();
        for line in spec[start..end].lines() {
            let cells: Vec<&str> = line.split('|').map(str::trim).collect();
            if cells.len() != 4 || !cells[1].starts_with('`') {
                continue;
            }
            let namespace = cells[1].trim_matches('`');
            for method in cells[2].split(',') {
                methods.push(format!("{namespace}.{}", method.trim().trim_matches('`')));
            }
        }
        methods
    }

    #[test]
    fn the_registry_is_exactly_the_spec_method_table() {
        let registry: Vec<&str> = AppApiMethod::ALL
            .iter()
            .map(|method| method.name())
            .collect();
        assert_eq!(registry, spec_methods());
        for method in AppApiMethod::ALL {
            assert_eq!(AppApiMethod::parse(method.name()), Some(*method));
        }
        assert_eq!(AppApiMethod::parse("notes.delete"), None);
    }

    #[test]
    fn the_markdown_ledger_renders_the_registry() {
        let ledger = spec("METHOD_LEDGER.md");
        let rows: BTreeSet<String> = ledger
            .lines()
            .filter(|line| line.starts_with("| `"))
            .map(str::to_owned)
            .collect();
        for method in AppApiMethod::ALL {
            let row = format!(
                "| `{}` | {} | {} |",
                method.name(),
                method.gate().as_str(),
                method.authorization()
            );
            assert!(rows.contains(&row), "missing or stale ledger row: {row}");
        }
        for kind in MutationOperationKind::ALL {
            assert!(ledger.contains(&format!("`{}`", kind.discriminator())));
        }
        for kind in StoreAdminOperationKind::ALL {
            assert!(ledger.contains(&format!("`{}`", kind.discriminator())));
        }
        for evidence in GATE_A_EVIDENCE {
            let row = format!("| {} | {} |", evidence.artifact, evidence.status.as_str());
            assert!(
                ledger.lines().any(|line| line == row),
                "missing or stale evidence row: {row}"
            );
        }
        let method_rows = rows
            .iter()
            .filter(|row| row.matches('|').count() == 4)
            .count();
        assert_eq!(method_rows, AppApiMethod::ALL.len(), "extra ledger rows");
    }

    #[test]
    fn gate_c_enables_only_read_and_render_methods() {
        for method in AppApiMethod::ALL
            .iter()
            .filter(|method| method.gate() == AppGate::C)
        {
            let verb = method.name().rsplit('.').next().unwrap();
            assert!(
                matches!(
                    verb,
                    "context"
                        | "features"
                        | "get"
                        | "log"
                        | "list"
                        | "render"
                        | "run"
                        | "search"
                        | "graph"
                        | "read"
                ),
                "{} is not read-only",
                method.name()
            );
        }
    }
}
