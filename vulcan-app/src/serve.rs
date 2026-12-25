use crate::browse::{
    build_dataview_eval_report, build_dataview_inline_report, build_dataview_query_js_report,
    build_dataview_query_report_in, evaluate_base_file_in,
};
use crate::mdbase::{
    build_mdbase_contracts_report, build_mdbase_metadata_read_report, build_mdbase_query_report,
    build_mdbase_schema_report, build_mdbase_types_report, build_mdbase_view_list_report,
    build_mdbase_view_report, parse_mdbase_query, MdbaseChangeFeed, MdbaseQuerySession,
};
use crate::AppError;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use vulcan_core::mdbase::{MdbaseViewContextArg, MdbaseViewInvocation};
use vulcan_core::note_session::NoteStoreSession;
use vulcan_core::{
    query_graph_analytics_with_filter, resolve_permission_profile, search_vault_with_filter,
    NoteQuery, PermissionFilter, PermissionGuard, ProfilePermissionGuard, SearchQuery, SearchSort,
    VaultPaths, WatchReport,
};
#[cfg(feature = "vectors")]
use vulcan_core::{query_related_notes_with_filter, RelatedNotesQuery};

#[derive(Debug, Clone, Default, Serialize)]
pub struct ServeHealthState {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub watch_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_watch_report: Option<WatchReport>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServeRequest {
    pub method: String,
    pub path: String,
    pub query: HashMap<String, Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServeRouteOptions {
    pub permissions: Option<String>,
    pub watch_enabled: bool,
}

#[derive(Debug, Clone)]
pub struct ServeResponse {
    pub status: u16,
    pub body: Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ServeRouteId {
    Root,
    Health,
    Search,
    Notes,
    GraphStats,
    Related,
    DataviewInline,
    DataviewQuery,
    DataviewQueryJs,
    DataviewEval,
    MdbaseQuery,
    MdbaseRead,
    MdbaseTypes,
    MdbaseContracts,
    MdbaseSchema,
    MdbaseViews,
    MdbaseView,
    MdbaseChanges,
    Query,
    BasesEval,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ServeRouteDefinition {
    id: ServeRouteId,
    path: &'static str,
}

const SERVE_ROUTES: &[ServeRouteDefinition] = &[
    ServeRouteDefinition {
        id: ServeRouteId::Root,
        path: "/",
    },
    ServeRouteDefinition {
        id: ServeRouteId::Health,
        path: "/health",
    },
    ServeRouteDefinition {
        id: ServeRouteId::Search,
        path: "/search",
    },
    ServeRouteDefinition {
        id: ServeRouteId::Notes,
        path: "/notes",
    },
    ServeRouteDefinition {
        id: ServeRouteId::GraphStats,
        path: "/graph/stats",
    },
    ServeRouteDefinition {
        id: ServeRouteId::Related,
        path: "/related",
    },
    ServeRouteDefinition {
        id: ServeRouteId::DataviewInline,
        path: "/dataview/inline",
    },
    ServeRouteDefinition {
        id: ServeRouteId::DataviewQuery,
        path: "/dataview/query",
    },
    ServeRouteDefinition {
        id: ServeRouteId::DataviewQueryJs,
        path: "/dataview/query-js",
    },
    ServeRouteDefinition {
        id: ServeRouteId::DataviewEval,
        path: "/dataview/eval",
    },
    ServeRouteDefinition {
        id: ServeRouteId::MdbaseQuery,
        path: "/mdbase/query",
    },
    ServeRouteDefinition {
        id: ServeRouteId::MdbaseRead,
        path: "/mdbase/read",
    },
    ServeRouteDefinition {
        id: ServeRouteId::MdbaseTypes,
        path: "/mdbase/types",
    },
    ServeRouteDefinition {
        id: ServeRouteId::MdbaseContracts,
        path: "/mdbase/contracts",
    },
    ServeRouteDefinition {
        id: ServeRouteId::MdbaseSchema,
        path: "/mdbase/schema",
    },
    ServeRouteDefinition {
        id: ServeRouteId::MdbaseViews,
        path: "/mdbase/views",
    },
    ServeRouteDefinition {
        id: ServeRouteId::MdbaseView,
        path: "/mdbase/view",
    },
    ServeRouteDefinition {
        id: ServeRouteId::MdbaseChanges,
        path: "/mdbase/changes",
    },
    ServeRouteDefinition {
        id: ServeRouteId::Query,
        path: "/query",
    },
    ServeRouteDefinition {
        id: ServeRouteId::BasesEval,
        path: "/bases/eval",
    },
];

#[derive(Debug, Clone, Serialize)]
pub struct ServeRouteCapability {
    pub path: &'static str,
    pub methods: &'static [&'static str],
    pub installed: bool,
    pub available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unavailable_reason: Option<&'static str>,
    #[serde(skip_serializing_if = "slice_is_empty")]
    pub optional_features: &'static [&'static str],
    pub query_schema: Value,
    pub response_schema: Value,
}

fn slice_is_empty<T>(slice: &[T]) -> bool {
    slice.is_empty()
}

pub fn serve_route_paths() -> impl Iterator<Item = &'static str> {
    SERVE_ROUTES.iter().map(|route| route.path)
}

#[must_use]
pub fn serve_route_capabilities() -> Vec<ServeRouteCapability> {
    SERVE_ROUTES
        .iter()
        .map(|definition| route_capability(*definition))
        .collect()
}

fn route_capability(definition: ServeRouteDefinition) -> ServeRouteCapability {
    let (available, unavailable_reason, optional_features) = match definition.id {
        ServeRouteId::Related => (
            cfg!(feature = "vectors"),
            (!cfg!(feature = "vectors")).then_some("requires the `vectors` feature"),
            &["vectors"][..],
        ),
        ServeRouteId::Search => (true, None, &["vectors"][..]),
        _ => (true, None, &[][..]),
    };
    ServeRouteCapability {
        path: definition.path,
        methods: &["GET"],
        installed: true,
        available,
        unavailable_reason,
        optional_features,
        query_schema: route_query_schema(definition.id),
        response_schema: common_response_schema(),
    }
}

#[allow(clippy::too_many_lines)]
fn route_query_schema(route: ServeRouteId) -> Value {
    let (properties, required) = match route {
        ServeRouteId::Search => (
            json!({
                "q": { "type": "string", "minLength": 1 },
                "tag": { "type": "string" },
                "path_prefix": { "type": "string" },
                "has_property": { "type": "string" },
                "where": { "type": "array", "items": { "type": "string" } },
                "provider": { "type": "string" },
                "mode": { "enum": ["keyword", "hybrid"] },
                "sort": { "type": "string" },
                "limit": nonnegative_integer_query_schema(),
                "context_size": nonnegative_integer_query_schema(),
                "match_case": boolean_query_schema(),
                "raw_query": boolean_query_schema(),
                "fuzzy": boolean_query_schema(),
                "explain": boolean_query_schema()
            }),
            json!(["q"]),
        ),
        ServeRouteId::Notes => (
            json!({
                "where": { "type": "array", "items": { "type": "string" } },
                "sort": { "type": "string" },
                "desc": boolean_query_schema(),
                "offset": nonnegative_integer_query_schema(),
                "limit": nonnegative_integer_query_schema()
            }),
            json!([]),
        ),
        ServeRouteId::Related => (
            json!({
                "note": { "type": "string", "minLength": 1 },
                "provider": { "type": "string" },
                "limit": nonnegative_integer_query_schema()
            }),
            json!(["note"]),
        ),
        ServeRouteId::DataviewInline => (
            json!({ "file": { "type": "string", "minLength": 1 } }),
            json!(["file"]),
        ),
        ServeRouteId::DataviewQuery => (
            json!({
                "dql": { "type": "string", "minLength": 1 },
                "explain": boolean_query_schema()
            }),
            json!(["dql"]),
        ),
        ServeRouteId::Query => (
            json!({
                "dsl": { "type": "string", "minLength": 1,
                    "description": "query DSL; give exactly one of dsl or json" },
                "json": { "type": "string", "minLength": 1,
                    "description": "canonical QueryAst JSON" },
                "explain": boolean_query_schema()
            }),
            json!([]),
        ),
        ServeRouteId::BasesEval => (
            json!({
                "file": { "type": "string", "minLength": 1 },
                "explain": boolean_query_schema(),
                "at": { "type": "string", "minLength": 1,
                    "description": "worldbuilding: the time of the rows' wb answers, in the reference timeline's notation or as a number" },
                "timeline": { "type": "string", "minLength": 1,
                    "description": "worldbuilding: the reference timeline" },
                "players": boolean_query_schema()
            }),
            json!(["file"]),
        ),
        ServeRouteId::DataviewQueryJs => (
            json!({
                "js": { "type": "string", "minLength": 1 },
                "file": { "type": "string" }
            }),
            json!(["js"]),
        ),
        ServeRouteId::DataviewEval => (
            json!({
                "file": { "type": "string", "minLength": 1 },
                "block": nonnegative_integer_query_schema()
            }),
            json!(["file"]),
        ),
        ServeRouteId::MdbaseQuery => (
            json!({ "query": { "type": "string", "minLength": 1,
                "description": "canonical mdbase query as JSON or YAML" } }),
            json!(["query"]),
        ),
        ServeRouteId::MdbaseRead => (
            json!({ "path": { "type": "string", "minLength": 1,
                "description": "record path; returns its metadata without body, links, or tags" } }),
            json!(["path"]),
        ),
        ServeRouteId::MdbaseSchema => (
            json!({ "type": { "type": "string", "minLength": 1,
                "description": "matched type name; repeat for a composition" } }),
            json!(["type"]),
        ),
        ServeRouteId::MdbaseChanges => (
            json!({ "after": nonnegative_integer_query_schema() }),
            json!([]),
        ),
        ServeRouteId::MdbaseView => (
            json!({
                "source": { "type": "string", "minLength": 1,
                    "description": "view record path or stable view-record ID" },
                "view": { "type": "string", "minLength": 1, "description": "named-view ID" },
                "context": { "type": "string", "minLength": 1,
                    "description": "record path bound to `this`" },
                "no_context": boolean_query_schema(),
                "limit": nonnegative_integer_query_schema(),
                "offset": nonnegative_integer_query_schema(),
                "timezone": { "type": "string", "minLength": 1 }
            }),
            json!(["source", "view"]),
        ),
        ServeRouteId::Root
        | ServeRouteId::Health
        | ServeRouteId::GraphStats
        | ServeRouteId::MdbaseTypes
        | ServeRouteId::MdbaseContracts
        | ServeRouteId::MdbaseViews => (json!({}), json!([])),
    };
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": true
    })
}

fn boolean_query_schema() -> Value {
    json!({ "type": "string", "enum": ["1", "true", "yes", "0", "false", "no"] })
}

fn nonnegative_integer_query_schema() -> Value {
    json!({ "type": "string", "pattern": "^[0-9]+$" })
}

fn common_response_schema() -> Value {
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "required": ["ok"],
        "properties": {
            "ok": { "type": "boolean" },
            "result": {},
            "error": { "type": "string" },
            "code": { "type": "string" }
        },
        "additionalProperties": true
    })
}

impl ServeResponse {
    fn ok(body: Value) -> Self {
        Self { status: 200, body }
    }

    fn error(status: u16, message: impl Into<String>) -> Self {
        Self {
            status,
            body: json!({
                "ok": false,
                "error": message.into(),
            }),
        }
    }

    /// A failure with its canonical code, if any, and the matching status:
    /// coded failures are the caller's to correct, uncoded ones are faults.
    fn app_error(error: &AppError) -> Self {
        let Some(code) = error.code() else {
            return Self::error(500, error.to_string());
        };
        Self {
            status: error_status(code),
            body: json!({ "ok": false, "error": error.to_string(), "code": code }),
        }
    }
}

fn error_status(code: &str) -> u16 {
    match code {
        "permission_denied" => 403,
        "not_found" => 404,
        code if code.ends_with("_not_found") => 404,
        "concurrent_modification" | "conflict" | "path_conflict" | "stale_state" => 409,
        _ => 400,
    }
}

#[must_use]
pub fn route_request(
    paths: &VaultPaths,
    options: &ServeRouteOptions,
    state: &ServeHealthState,
    request: &ServeRequest,
) -> ServeResponse {
    route_request_with_sessions(paths, options, state, request, ServeSessions::default())
}

/// Retained query sessions a long-lived host attaches to requests.
#[derive(Clone, Copy, Default)]
pub struct ServeSessions<'a> {
    /// Serves `/mdbase/query`; without it the one-shot service runs.
    pub mdbase: Option<&'a MdbaseQuerySession>,
    /// Serves `/mdbase/changes`; only a watching host feeds one.
    pub mdbase_changes: Option<&'a MdbaseChangeFeed>,
    /// Serves `/notes`, `/query`, `/dataview/query`, and `/bases/eval` from
    /// retained snapshots (QRY.6); without it, or when no snapshot can be
    /// pinned, each request reads the cache directly with the same results.
    pub notes: Option<&'a NoteStoreSession>,
}

/// [`route_request`] with host-retained sessions.
#[allow(clippy::too_many_lines)]
pub fn route_request_with_sessions(
    paths: &VaultPaths,
    options: &ServeRouteOptions,
    state: &ServeHealthState,
    request: &ServeRequest,
    sessions: ServeSessions<'_>,
) -> ServeResponse {
    let mdbase = sessions.mdbase;
    if request.method != "GET" {
        return ServeResponse::error(405, "only GET requests are supported");
    }
    let permissions = match serve_permission_guard(paths, options) {
        Ok(permissions) => permissions,
        Err(error) => return ServeResponse::error(500, error),
    };
    // As the CLI does before each command: finish an interrupted mdbase
    // write this profile may touch; a failure leaves it for the route to
    // report.
    let _ = crate::mdbase::recover_interrupted_mdbase_write_with_guard(paths, &permissions);
    let read_filter = match serve_read_filter(paths, options) {
        Ok(filter) => filter,
        Err(error) => return ServeResponse::error(500, error),
    };

    let Some(route) = SERVE_ROUTES
        .iter()
        .find(|route| route.path == request.path)
        .map(|route| route.id)
    else {
        return ServeResponse::error(404, "unknown endpoint");
    };

    match route {
        ServeRouteId::Root => ServeResponse::ok(json!({
            "ok": true,
            "service": "vulcan",
            "endpoints": serve_route_paths().filter(|path| *path != "/").collect::<Vec<_>>(),
            "routes": serve_route_capabilities(),
        })),
        ServeRouteId::Health => ServeResponse::ok(json!({
            "ok": true,
            "watch_enabled": options.watch_enabled,
            "watch_error": state.watch_error,
            "last_watch_report": state.last_watch_report,
        })),
        ServeRouteId::Search => {
            let Some(query) = first_param(&request.query, "q") else {
                return ServeResponse::error(400, "missing required query parameter: q");
            };
            let sort = match parse_optional_search_sort(&request.query, "sort") {
                Ok(sort) => sort,
                Err(error) => return ServeResponse::error(400, error),
            };
            let search_query = SearchQuery {
                text: query.to_string(),
                tag: first_param(&request.query, "tag").map(ToOwned::to_owned),
                path_prefix: first_param(&request.query, "path_prefix").map(ToOwned::to_owned),
                has_property: first_param(&request.query, "has_property").map(ToOwned::to_owned),
                filters: request.query.get("where").cloned().unwrap_or_default(),
                provider: first_param(&request.query, "provider").map(ToOwned::to_owned),
                mode: match first_param(&request.query, "mode") {
                    Some("hybrid") => vulcan_core::search::SearchMode::Hybrid,
                    _ => vulcan_core::search::SearchMode::Keyword,
                },
                sort,
                match_case: parse_optional_bool(&request.query, "match_case"),
                limit: parse_optional_usize(&request.query, "limit"),
                context_size: parse_optional_usize(&request.query, "context_size").unwrap_or(18),
                raw_query: parse_optional_bool(&request.query, "raw_query").unwrap_or(false),
                fuzzy: parse_optional_bool(&request.query, "fuzzy").unwrap_or(false),
                explain: parse_optional_bool(&request.query, "explain").unwrap_or(false),
            };
            match search_vault_with_filter(paths, &search_query, read_filter.as_ref()) {
                Ok(report) => ServeResponse::ok(json!({ "ok": true, "result": report })),
                Err(error) => ServeResponse::error(500, error.to_string()),
            }
        }
        ServeRouteId::Notes => {
            let filters = request.query.get("where").cloned().unwrap_or_default();
            let query = NoteQuery {
                filters,
                sort_by: first_param(&request.query, "sort").map(ToOwned::to_owned),
                sort_descending: parse_optional_bool(&request.query, "desc").unwrap_or(false),
            };
            let page = Some(vulcan_core::NotePage {
                offset: parse_optional_usize(&request.query, "offset").unwrap_or(0),
                limit: parse_optional_usize(&request.query, "limit"),
            });
            let report = match sessions.notes.and_then(NoteStoreSession::snapshot) {
                Some(store) => vulcan_core::properties::query_notes_page_in(
                    &store,
                    paths,
                    &query,
                    read_filter.as_ref(),
                    page,
                ),
                None => vulcan_core::properties::query_notes_page_in(
                    &vulcan_core::note_store::DirectNoteStore::new(paths),
                    paths,
                    &query,
                    read_filter.as_ref(),
                    page,
                ),
            };
            match report {
                Ok(report) => ServeResponse::ok(json!({ "ok": true, "result": report })),
                Err(error) => ServeResponse::error(500, error.to_string()),
            }
        }
        ServeRouteId::GraphStats => {
            match query_graph_analytics_with_filter(paths, read_filter.as_ref()) {
                Ok(report) => ServeResponse::ok(json!({ "ok": true, "result": report })),
                Err(error) => ServeResponse::error(500, error.to_string()),
            }
        }
        #[cfg(feature = "vectors")]
        ServeRouteId::Related => {
            let Some(note) = first_param(&request.query, "note") else {
                return ServeResponse::error(400, "missing required query parameter: note");
            };
            let query = RelatedNotesQuery {
                provider: first_param(&request.query, "provider").map(ToOwned::to_owned),
                note: note.to_string(),
                limit: parse_optional_usize(&request.query, "limit").unwrap_or(10),
            };
            match query_related_notes_with_filter(paths, &query, read_filter.as_ref()) {
                Ok(report) => ServeResponse::ok(json!({ "ok": true, "result": report })),
                Err(error) => ServeResponse::error(500, error.to_string()),
            }
        }
        #[cfg(not(feature = "vectors"))]
        ServeRouteId::Related => {
            ServeResponse::error(501, "related-note endpoint requires the `vectors` feature")
        }
        ServeRouteId::DataviewInline => {
            let Some(file) = first_param(&request.query, "file") else {
                return ServeResponse::error(400, "missing required query parameter: file");
            };
            match build_dataview_inline_report(paths, file, None, Some(&permissions)) {
                Ok(report) => ServeResponse::ok(json!({ "ok": true, "result": report })),
                Err(error) => ServeResponse::error(500, error.to_string()),
            }
        }
        ServeRouteId::MdbaseQuery => {
            let Some(source) = first_param(&request.query, "query") else {
                return ServeResponse::error(400, "missing required query parameter: query");
            };
            let query = match parse_mdbase_query(source) {
                Ok(query) => query,
                Err(error) => return ServeResponse::app_error(&error),
            };
            let result = match mdbase {
                Some(session) => session.query(&query, read_filter.as_ref()),
                None => build_mdbase_query_report(paths, &query, read_filter.as_ref()),
            };
            match result {
                Ok(result) => ServeResponse::ok(json!({ "ok": true, "result": result })),
                Err(error) => ServeResponse::app_error(&error),
            }
        }
        ServeRouteId::MdbaseRead => {
            let Some(path) = first_param(&request.query, "path") else {
                return ServeResponse::error(400, "missing required query parameter: path");
            };
            let result = match mdbase {
                Some(session) => session.read_metadata(path, read_filter.as_ref()),
                None => build_mdbase_metadata_read_report(paths, path, read_filter.as_ref()),
            };
            match result {
                Ok(result) => ServeResponse::ok(json!({ "ok": true, "result": result })),
                Err(error) => ServeResponse::app_error(&error),
            }
        }
        ServeRouteId::MdbaseTypes => match build_mdbase_types_report(paths, read_filter.as_ref()) {
            Ok(result) => ServeResponse::ok(json!({ "ok": true, "result": result })),
            Err(error) => ServeResponse::app_error(&error),
        },
        ServeRouteId::MdbaseContracts => {
            match build_mdbase_contracts_report(paths, read_filter.as_ref()) {
                Ok(result) => ServeResponse::ok(json!({ "ok": true, "result": result })),
                Err(error) => ServeResponse::app_error(&error),
            }
        }
        ServeRouteId::MdbaseSchema => {
            let types = request.query.get("type").cloned().unwrap_or_default();
            if types.is_empty() {
                return ServeResponse::error(400, "missing required query parameter: type");
            }
            match build_mdbase_schema_report(paths, &types, read_filter.as_ref()) {
                Ok(result) => ServeResponse::ok(json!({ "ok": true, "result": result })),
                Err(error) => ServeResponse::app_error(&error),
            }
        }
        ServeRouteId::MdbaseChanges => {
            let Some(feed) = sessions.mdbase_changes else {
                return ServeResponse::error(
                    501,
                    "mdbase change notifications require a watching host",
                );
            };
            let after = parse_optional_usize(&request.query, "after").unwrap_or(0);
            match feed.changes_since(paths, after as u64, read_filter.as_ref()) {
                Ok(result) => ServeResponse::ok(json!({ "ok": true, "result": result })),
                Err(error) => ServeResponse::app_error(&error),
            }
        }
        ServeRouteId::MdbaseViews => {
            match build_mdbase_view_list_report(paths, read_filter.as_ref()) {
                Ok(result) => ServeResponse::ok(json!({ "ok": true, "result": result })),
                Err(error) => ServeResponse::app_error(&error),
            }
        }
        ServeRouteId::MdbaseView => {
            let (Some(source), Some(view)) = (
                first_param(&request.query, "source"),
                first_param(&request.query, "view"),
            ) else {
                return ServeResponse::error(
                    400,
                    "missing required query parameters: source, view",
                );
            };
            let context = match (
                first_param(&request.query, "context"),
                parse_optional_bool(&request.query, "no_context").unwrap_or(false),
            ) {
                (Some(_), true) => {
                    return ServeResponse::error(400, "context and no_context are exclusive")
                }
                (Some(path), false) => MdbaseViewContextArg::Path(path.to_string()),
                (None, true) => MdbaseViewContextArg::Null,
                (None, false) => MdbaseViewContextArg::Absent,
            };
            let invocation = MdbaseViewInvocation {
                source: source.to_string(),
                view: view.to_string(),
                context,
                limit: parse_optional_usize(&request.query, "limit"),
                offset: parse_optional_usize(&request.query, "offset"),
                timezone: first_param(&request.query, "timezone").map(ToString::to_string),
                render: false,
            };
            match build_mdbase_view_report(paths, &invocation, read_filter.as_ref()) {
                Ok(result) => ServeResponse::ok(json!({ "ok": true, "result": result })),
                Err(error) => ServeResponse::app_error(&error),
            }
        }
        ServeRouteId::DataviewQuery => {
            let Some(dql) = first_param(&request.query, "dql") else {
                return ServeResponse::error(400, "missing required query parameter: dql");
            };
            let explain = parse_optional_bool(&request.query, "explain").unwrap_or(false);
            match build_dataview_query_report_in(
                sessions.notes,
                paths,
                dql,
                None,
                &permissions,
                explain,
            ) {
                Ok(result) => ServeResponse::ok(json!({ "ok": true, "result": result })),
                Err(error) => ServeResponse::error(500, error.to_string()),
            }
        }
        ServeRouteId::Query => query_route(paths, request, read_filter.as_ref(), sessions.notes),
        ServeRouteId::BasesEval => {
            let Some(file) = first_param(&request.query, "file") else {
                return ServeResponse::error(400, "missing required query parameter: file");
            };
            let explain = parse_optional_bool(&request.query, "explain").unwrap_or(false);
            let wb = crate::worldbuilding::WbBasesOptions {
                at: first_param(&request.query, "at").map(str::to_string),
                timeline: first_param(&request.query, "timeline").map(str::to_string),
                players: parse_optional_bool(&request.query, "players").unwrap_or(false),
            };
            let asked = wb != crate::worldbuilding::WbBasesOptions::default();
            // In a worldbuilding collection rows carry their `wb` answers
            // (spec 11.2), as `vulcan bases eval` gives them.
            let result = if asked || crate::worldbuilding::is_worldbuilding_vault(paths) {
                crate::worldbuilding::evaluate_base_file_with_wb(
                    paths,
                    file,
                    &permissions,
                    explain,
                    &wb,
                )
            } else {
                evaluate_base_file_in(sessions.notes, paths, file, &permissions, explain)
            };
            match result {
                Ok(report) => ServeResponse::ok(json!({ "ok": true, "result": report })),
                Err(error) if asked => ServeResponse::error(400, error.to_string()),
                Err(error) => ServeResponse::error(500, error.to_string()),
            }
        }
        ServeRouteId::DataviewQueryJs => {
            let Some(js) = first_param(&request.query, "js") else {
                return ServeResponse::error(400, "missing required query parameter: js");
            };
            match build_dataview_query_js_report(
                paths,
                js,
                first_param(&request.query, "file"),
                options.permissions.as_deref(),
            ) {
                Ok(result) => ServeResponse::ok(json!({ "ok": true, "result": result })),
                Err(error) => ServeResponse::error(500, error.to_string()),
            }
        }
        ServeRouteId::DataviewEval => {
            let Some(file) = first_param(&request.query, "file") else {
                return ServeResponse::error(400, "missing required query parameter: file");
            };
            match build_dataview_eval_report(
                paths,
                file,
                parse_optional_usize(&request.query, "block"),
                options.permissions.as_deref(),
                Some(&permissions),
            ) {
                Ok(report) => ServeResponse::ok(json!({ "ok": true, "result": report })),
                Err(error) => ServeResponse::error(500, error.to_string()),
            }
        }
    }
}

/// `GET /query`: a canonical `QueryAst` from `dsl` or `json`, with its
/// `offset` and `limit` applied to the matching notes.
fn query_route(
    paths: &VaultPaths,
    request: &ServeRequest,
    read_filter: Option<&PermissionFilter>,
    session: Option<&NoteStoreSession>,
) -> ServeResponse {
    let ast = match (
        first_param(&request.query, "dsl"),
        first_param(&request.query, "json"),
    ) {
        (Some(dsl), None) => vulcan_core::QueryAst::from_dsl(dsl),
        (None, Some(json)) => vulcan_core::QueryAst::from_json(json),
        _ => {
            return ServeResponse::error(400, "give exactly one query parameter: dsl or json");
        }
    };
    let ast = match ast {
        Ok(ast) => ast,
        Err(error) => return ServeResponse::error(400, error.to_string()),
    };
    let page = Some(vulcan_core::NotePage {
        offset: ast.offset,
        limit: ast.limit,
    });
    let report = match session.and_then(NoteStoreSession::snapshot) {
        Some(store) => {
            vulcan_core::execute_query_report_page_in(&store, paths, ast, read_filter, page)
        }
        None => vulcan_core::execute_query_report_page_in(
            &vulcan_core::note_store::DirectNoteStore::new(paths),
            paths,
            ast,
            read_filter,
            page,
        ),
    };
    match report {
        Ok(mut report) => {
            if !parse_optional_bool(&request.query, "explain").unwrap_or(false) {
                report.plan = None;
            }
            ServeResponse::ok(json!({ "ok": true, "result": report }))
        }
        Err(error) => ServeResponse::error(500, error.to_string()),
    }
}

fn serve_read_filter(
    paths: &VaultPaths,
    options: &ServeRouteOptions,
) -> Result<Option<PermissionFilter>, String> {
    let filter = serve_permission_guard(paths, options)?.read_filter();
    Ok((!filter.path_permission().is_unrestricted()).then_some(filter))
}

fn serve_permission_guard(
    paths: &VaultPaths,
    options: &ServeRouteOptions,
) -> Result<ProfilePermissionGuard, String> {
    let selection = resolve_permission_profile(paths, options.permissions.as_deref())
        .map_err(|error| error.to_string())?;
    Ok(ProfilePermissionGuard::new(paths, selection))
}

fn first_param<'a>(params: &'a HashMap<String, Vec<String>>, key: &str) -> Option<&'a str> {
    params
        .get(key)
        .and_then(|values| values.first())
        .map(String::as_str)
}

fn parse_optional_usize(params: &HashMap<String, Vec<String>>, key: &str) -> Option<usize> {
    first_param(params, key).and_then(|value| value.parse::<usize>().ok())
}

fn parse_optional_bool(params: &HashMap<String, Vec<String>>, key: &str) -> Option<bool> {
    first_param(params, key).and_then(|value| match value {
        "1" | "true" | "yes" => Some(true),
        "0" | "false" | "no" => Some(false),
        _ => None,
    })
}

fn parse_optional_search_sort(
    params: &HashMap<String, Vec<String>>,
    key: &str,
) -> Result<Option<SearchSort>, String> {
    let Some(value) = first_param(params, key) else {
        return Ok(None);
    };

    let sort = match value {
        "relevance" => SearchSort::Relevance,
        "path-asc" => SearchSort::PathAsc,
        "path-desc" => SearchSort::PathDesc,
        "modified-newest" => SearchSort::ModifiedNewest,
        "modified-oldest" => SearchSort::ModifiedOldest,
        "created-newest" => SearchSort::CreatedNewest,
        "created-oldest" => SearchSort::CreatedOldest,
        _ => {
            return Err(format!(
                "invalid search sort `{value}`; expected relevance, path-asc, path-desc, modified-newest, modified-oldest, created-newest, or created-oldest"
            ))
        }
    };

    Ok(Some(sort))
}

#[cfg(test)]
mod tests {
    use super::{
        route_request, route_request_with_sessions, serve_route_capabilities, serve_route_paths,
        ServeHealthState, ServeRequest, ServeResponse, ServeRouteOptions, ServeSessions,
    };
    use crate::AppError;
    use serde_json::Value;
    use std::collections::HashMap;
    use std::fs;
    use tempfile::TempDir;
    use vulcan_core::{scan_vault, ScanMode, VaultPaths};

    fn get(path: &str, params: &[(&str, &str)]) -> ServeRequest {
        ServeRequest {
            method: "GET".to_string(),
            path: path.to_string(),
            query: params
                .iter()
                .map(|(key, value)| ((*key).to_string(), vec![(*value).to_string()]))
                .collect(),
        }
    }

    fn note_route_requests() -> Vec<ServeRequest> {
        vec![
            get("/notes", &[("where", "status = active")]),
            get(
                "/query",
                &[("dsl", "from notes where status = active order by file.path")],
            ),
            get(
                "/query",
                &[("json", r#"{"source":"notes","limit":1,"offset":1}"#)],
            ),
            get(
                "/dataview/query",
                &[(
                    "dql",
                    "TABLE status, file.tags FROM \"Projects\" SORT file.name",
                )],
            ),
            get("/bases/eval", &[("file", "Projects/view.base")]),
        ]
    }

    #[test]
    fn note_routes_answer_alike_with_and_without_a_retained_session() {
        let temp_dir = TempDir::new().expect("temp dir");
        let vault_root = temp_dir.path().join("vault");
        copy_fixture_vault("basic", &vault_root);
        fs::write(
            vault_root.join("Projects/view.base"),
            "filters:\n  and:\n    - 'status == \"active\"'\nviews:\n  - type: table\n    name: all\n    order:\n      - file.name\n      - file.inlinks\n",
        )
        .expect("base");
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let options = ServeRouteOptions {
            permissions: None,
            watch_enabled: false,
        };
        let state = ServeHealthState::default();
        let session = vulcan_core::note_session::NoteStoreSession::new(paths.clone());
        let sessions = ServeSessions {
            mdbase: None,
            mdbase_changes: None,
            notes: Some(&session),
        };
        for round in 0..3 {
            if round == 2 {
                let note = vault_root.join("Projects/Alpha.md");
                let text = fs::read_to_string(&note).expect("note");
                fs::write(&note, text.replace("status: active", "status: done")).expect("edit");
                scan_vault(&paths, ScanMode::Incremental).expect("scan");
            }
            for request in note_route_requests() {
                let direct = route_request(&paths, &options, &state, &request);
                let retained =
                    route_request_with_sessions(&paths, &options, &state, &request, sessions);
                assert_eq!(direct.status, 200, "{}: {}", request.path, direct.body);
                assert_eq!(
                    retained.body, direct.body,
                    "round {round}: {}",
                    request.path
                );
            }
        }
        let counters = session.counters();
        assert!(
            counters
                .snapshots
                .load(std::sync::atomic::Ordering::Relaxed)
                > 0
        );
        // Later requests reuse the scope; the edit refreshes it.
        for reused in [&counters.identity_reuses, &counters.identity_refreshes] {
            assert!(reused.load(std::sync::atomic::Ordering::Relaxed) > 0);
        }
    }

    #[test]
    fn bases_route_answers_with_the_worldbuilding_model() {
        let temp_dir = TempDir::new().expect("temp dir");
        let root = temp_dir.path();
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../vulcan-core/tests/fixtures/wb_pack");
        for folder in ["_types", "_schema", "_worldbuilding"] {
            copy_dir_recursive(&fixture.join(folder), &root.join(folder));
        }
        copy_dir_recursive(&fixture.join("notes/pilot"), &root.join("pilot"));
        fs::create_dir_all(root.join(".vulcan")).expect(".vulcan dir");
        fs::write(
            root.join("mdbase.yaml"),
            "spec_version: \"0.3.0\"\nsettings:\n  types_folder: _types\n  explicit_type_keys: [type]\n  validation: error\n",
        )
        .expect("collection");
        fs::write(
            root.join("Leute.base"),
            "filters:\n  and:\n    - file.inFolder(\"pilot\")\nviews:\n  - type: table\n    name: Personen\n    filters:\n      and:\n        - 'type == \"npc\"'\n    order:\n      - file.name\n",
        )
        .expect("base");
        fs::write(
            root.join("pilot/Verborgen.md"),
            "---\ntype: npc\nschema: 1\ncanon: table\nuniverse: Chronicles\ntags:\n  - audience/gm\nworld: \"[[Yggdrasil]]\"\nstatus: active\n---\n",
        )
        .expect("gm note");
        let paths = VaultPaths::new(root);
        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let options = ServeRouteOptions {
            permissions: None,
            watch_enabled: false,
        };
        let state = ServeHealthState::default();
        let rows = |body: &Value| -> Vec<String> {
            body["result"]["views"][0]["rows"]
                .as_array()
                .expect("rows")
                .iter()
                .filter_map(|row| row["document_path"].as_str().map(str::to_string))
                .collect()
        };
        let timeline = ("timeline", "Yggdrasil – Zeitlinie");
        let gm = route_request(
            &paths,
            &options,
            &state,
            &get("/bases/eval", &[("file", "Leute.base"), timeline]),
        );
        assert_eq!(gm.status, 200, "{}", gm.body);
        let body = gm.body.clone();
        assert_eq!(body["result"]["wb"]["timeline"], "Yggdrasil – Zeitlinie");
        assert_eq!(body["result"]["wb"]["view"]["audience"], "gm");
        assert!(rows(&body).contains(&"pilot/Verborgen.md".to_string()));
        let players = route_request(
            &paths,
            &options,
            &state,
            &get(
                "/bases/eval",
                &[("file", "Leute.base"), timeline, ("players", "true")],
            ),
        );
        assert_eq!(players.status, 200, "{}", players.body);
        let body = players.body.clone();
        assert_eq!(body["result"]["wb"]["view"]["audience"], "players");
        assert!(!rows(&body).contains(&"pilot/Verborgen.md".to_string()));
        let unreadable = route_request(
            &paths,
            &options,
            &state,
            &get(
                "/bases/eval",
                &[("file", "Leute.base"), ("at", "not a time")],
            ),
        );
        assert_eq!(unreadable.status, 400, "{}", unreadable.body);
    }

    #[test]
    fn query_and_bases_routes_validate_their_parameters() {
        let temp_dir = TempDir::new().expect("temp dir");
        let vault_root = temp_dir.path().join("vault");
        copy_fixture_vault("basic", &vault_root);
        let paths = VaultPaths::new(&vault_root);
        scan_vault(&paths, ScanMode::Full).expect("scan should succeed");
        let options = ServeRouteOptions {
            permissions: None,
            watch_enabled: false,
        };
        let state = ServeHealthState::default();
        for (request, status) in [
            (get("/query", &[]), 400),
            (get("/query", &[("dsl", "from notes"), ("json", "{}")]), 400),
            (get("/query", &[("dsl", "from nowhere at all")]), 400),
            (get("/bases/eval", &[]), 400),
            (get("/bases/eval", &[("file", "missing.base")]), 500),
            // Worldbuilding options outside a worldbuilding collection.
            (
                get("/bases/eval", &[("file", "x.base"), ("players", "true")]),
                400,
            ),
        ] {
            let response = route_request(&paths, &options, &state, &request);
            assert_eq!(
                response.status, status,
                "{:?}: {}",
                request.query, response.body
            );
        }
        let explained = route_request(
            &paths,
            &options,
            &state,
            &get("/query", &[("dsl", "from notes"), ("explain", "true")]),
        );
        assert_eq!(explained.body["result"]["plan"]["frontend"], "notes");
        let plain = route_request(
            &paths,
            &options,
            &state,
            &get("/query", &[("dsl", "from notes")]),
        );
        assert!(plain.body["result"].get("plan").is_none());
    }

    #[test]
    fn mdbase_failures_carry_their_code_and_a_matching_status() {
        let temp_dir = TempDir::new().expect("temp dir");
        let vault_root = temp_dir.path().join("vault");
        copy_fixture_vault("mdbase/minimal", &vault_root);
        let paths = VaultPaths::new(&vault_root);
        let options = ServeRouteOptions {
            permissions: None,
            watch_enabled: false,
        };
        let state = ServeHealthState::default();
        for (request, status, code) in [
            (
                get("/mdbase/query", &[("query", "{")]),
                400,
                "invalid_query",
            ),
            (
                get("/mdbase/query", &[("query", r#"{"where": "status =="}"#)]),
                400,
                "invalid_query",
            ),
            (
                get(
                    "/mdbase/view",
                    &[("source", "missing.base"), ("view", "all")],
                ),
                404,
                "view_not_found",
            ),
        ] {
            let response = route_request(&paths, &options, &state, &request);
            assert_eq!(
                response.status, status,
                "{:?}: {}",
                request.query, response.body
            );
            assert_eq!(response.body["ok"], false);
            assert_eq!(response.body["code"], code, "{}", response.body);
        }
        for (code, status) in [
            ("permission_denied", 403),
            ("record_not_found", 404),
            ("stale_state", 409),
            ("concurrent_modification", 409),
            ("context_required", 400),
        ] {
            let response = ServeResponse::app_error(&AppError::operation_with_code(code, "x"));
            assert_eq!(response.status, status, "{code}");
            assert_eq!(response.body["code"], code);
        }
        // Uncoded failures stay internal errors without a code.
        let fault = ServeResponse::app_error(&AppError::operation("disk on fire"));
        assert_eq!(fault.status, 500);
        assert!(fault.body.get("code").is_none());
    }

    #[test]
    fn route_request_reports_missing_search_query() {
        let temp_dir = TempDir::new().expect("temp dir");
        let vault_root = temp_dir.path().join("vault");
        fs::create_dir_all(&vault_root).expect("vault root should exist");
        fs::create_dir_all(vault_root.join(".vulcan")).expect(".vulcan dir should exist");
        let paths = VaultPaths::new(&vault_root);

        let response = route_request(
            &paths,
            &ServeRouteOptions {
                permissions: None,
                watch_enabled: false,
            },
            &ServeHealthState::default(),
            &ServeRequest {
                method: "GET".to_string(),
                path: "/search".to_string(),
                query: HashMap::new(),
            },
        );

        assert_eq!(response.status, 400);
        assert_eq!(response.body["ok"], false);
    }

    #[test]
    fn route_request_search_returns_shared_json_shape() {
        let temp_dir = TempDir::new().expect("temp dir");
        let vault_root = temp_dir.path().join("vault");
        copy_fixture_vault("basic", &vault_root);
        scan_vault(&VaultPaths::new(&vault_root), ScanMode::Full).expect("scan should succeed");
        let paths = VaultPaths::new(&vault_root);

        let response = route_request(
            &paths,
            &ServeRouteOptions {
                permissions: None,
                watch_enabled: false,
            },
            &ServeHealthState::default(),
            &ServeRequest {
                method: "GET".to_string(),
                path: "/search".to_string(),
                query: HashMap::from([("q".to_string(), vec!["dashboard".to_string()])]),
            },
        );

        assert_eq!(response.status, 200);
        assert_eq!(response.body["ok"], true);
        assert_eq!(
            response.body["result"]["hits"][0]["document_path"],
            "Home.md"
        );
    }

    #[test]
    fn root_capabilities_derive_from_the_closed_route_catalog() {
        let temp_dir = TempDir::new().expect("temp dir");
        let vault_root = temp_dir.path().join("vault");
        fs::create_dir_all(vault_root.join(".vulcan")).expect("vault root");
        let response = route_request(
            &VaultPaths::new(&vault_root),
            &ServeRouteOptions {
                permissions: None,
                watch_enabled: false,
            },
            &ServeHealthState::default(),
            &ServeRequest {
                method: "GET".to_string(),
                path: "/".to_string(),
                query: HashMap::new(),
            },
        );

        let paths = serve_route_paths().collect::<Vec<_>>();
        let capabilities = serve_route_capabilities();
        assert_eq!(capabilities.len(), paths.len());
        assert!(capabilities.iter().all(|route| route.installed));
        assert_eq!(
            response.body["endpoints"],
            serde_json::json!([
                "/health",
                "/search",
                "/notes",
                "/graph/stats",
                "/related",
                "/dataview/inline",
                "/dataview/query",
                "/dataview/query-js",
                "/dataview/eval",
                "/mdbase/query",
                "/mdbase/read",
                "/mdbase/types",
                "/mdbase/contracts",
                "/mdbase/schema",
                "/mdbase/views",
                "/mdbase/view",
                "/mdbase/changes",
                "/query",
                "/bases/eval"
            ])
        );
        assert_eq!(
            response.body["routes"]
                .as_array()
                .expect("route capabilities")
                .iter()
                .map(|route| route["path"].as_str().expect("route path"))
                .collect::<Vec<_>>(),
            paths
        );
        let search = response.body["routes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|route| route["path"] == "/search")
            .unwrap();
        assert_eq!(search["query_schema"]["required"], serde_json::json!(["q"]));
        let related = response.body["routes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|route| route["path"] == "/related")
            .unwrap();
        assert_eq!(related["available"], cfg!(feature = "vectors"));
        let query_js = response.body["routes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|route| route["path"] == "/dataview/query-js")
            .unwrap();
        assert_eq!(query_js["available"], true);
    }

    fn copy_fixture_vault(name: &str, destination: &std::path::Path) {
        let source = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/fixtures/vaults")
            .join(name);
        copy_dir_recursive(&source, destination);
        fs::create_dir_all(destination.join(".vulcan")).expect(".vulcan dir should be created");
    }

    fn copy_dir_recursive(source: &std::path::Path, destination: &std::path::Path) {
        fs::create_dir_all(destination).expect("destination directory should be created");

        for entry in fs::read_dir(source).expect("source directory should be readable") {
            let entry = entry.expect("directory entry should be readable");
            let file_type = entry.file_type().expect("file type should be readable");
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
