//! The device's log of MCP requests: who called what, with which arguments,
//! and how it went. Operational data about Vulcan, so it spans vaults and
//! lives in device state, never in a vault.
//!
//! Records go to a [`RequestLogSink`]; [`LocalRequestLog`] keeps daily JSONL
//! files under `<state dir>/request-log/` and answers queries. Arguments
//! larger than [`MAX_ARGUMENT_BYTES`] are replaced by their hash and size in
//! the record, and their bytes are kept beside the log (up to
//! [`MAX_KEPT_ARGUMENT_BYTES`], for as long as a record names them);
//! results are never kept, only their size.

use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Write as _};
use std::path::{Path, PathBuf};

use fs2::FileExt as _;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

/// Arguments above this many bytes (as compact JSON) are logged by hash.
pub const MAX_ARGUMENT_BYTES: usize = 64 * 1024;
/// Oversized arguments up to this size are kept beside the log; larger ones
/// keep only their hash.
pub const MAX_KEPT_ARGUMENT_BYTES: usize = crate::hub::blobs::MAX_BLOB_BYTES;
/// Daily files older than this many days are removed when a new day starts.
pub const RETENTION_DAYS: i64 = 90;

const DIRECTORY: &str = "request-log";
/// The content-addressed store of oversized arguments, inside the log's
/// private directory.
const ARGUMENTS_DIRECTORY: &str = "arguments";

/// One MCP request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RequestRecord {
    pub id: String,
    /// RFC 3339 UTC, milliseconds.
    pub time: String,
    /// The transport or named remote that served it (`stdio`, `http`,
    /// a remote id).
    pub server: String,
    /// The vault root it acted on.
    pub vault: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client: Option<String>,
    pub profile: String,
    pub method: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<String>,
    /// The request's arguments (`params.arguments` for a tool call, else
    /// `params`), or `{"sha256", "size"}` when too large.
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub arguments: Value,
    /// `ok`, a tool error code, `jsonrpc:<code>`, or `tool_error`.
    pub outcome: String,
    pub latency_ms: u64,
    pub result_bytes: u64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub paged: bool,
}

/// Where request records go. Recording never fails a request: a sink that
/// cannot write reports it and the request goes on.
pub trait RequestLogSink: Send + Sync {
    fn record(&self, record: &RequestRecord) -> Result<(), String>;

    /// Keeps the bytes of oversized arguments so the record can name them by
    /// hash; whether they were kept. Sinks without storage keep nothing.
    fn keep_arguments(&self, _bytes: &[u8]) -> bool {
        false
    }
}

/// `value`, or its hash and size when its compact JSON exceeds
/// [`MAX_ARGUMENT_BYTES`].
#[must_use]
pub fn cap_arguments(value: &Value) -> Value {
    cap_arguments_into(value, None)
}

/// [`cap_arguments`], handing oversized bytes to `sink` to keep; the
/// placeholder says `"kept": true` when it did.
#[must_use]
pub fn cap_arguments_into(value: &Value, sink: Option<&dyn RequestLogSink>) -> Value {
    let bytes = serde_json::to_vec(value).unwrap_or_default();
    if bytes.len() <= MAX_ARGUMENT_BYTES {
        return value.clone();
    }
    let digest = Sha256::digest(&bytes);
    let hex = digest.iter().fold(String::new(), |mut text, byte| {
        use std::fmt::Write as _;
        let _ = write!(text, "{byte:02x}");
        text
    });
    let mut placeholder = json!({ "sha256": hex, "size": bytes.len() });
    if sink.is_some_and(|sink| sink.keep_arguments(&bytes)) {
        placeholder["kept"] = Value::Bool(true);
    }
    placeholder
}

/// The hash of arguments a record kept beside the log.
fn kept_hash(arguments: &Value) -> Option<&str> {
    (arguments.get("kept").and_then(Value::as_bool) == Some(true))
        .then(|| arguments.get("sha256").and_then(Value::as_str))
        .flatten()
}

/// The outcome, size and flags of a JSON-RPC response (or of an error).
#[must_use]
pub fn summarize_response(response: Option<&Value>) -> (String, u64, bool, bool) {
    let Some(response) = response else {
        return ("ok".to_string(), 0, false, false);
    };
    let bytes = serde_json::to_vec(response).map_or(0, |bytes| bytes.len() as u64);
    if let Some(code) = response.pointer("/error/code").and_then(Value::as_i64) {
        return (format!("jsonrpc:{code}"), bytes, false, false);
    }
    let result = response.get("result").unwrap_or(response);
    let structured = result.get("structuredContent");
    let outcome = if result.get("isError").and_then(Value::as_bool) == Some(true) {
        structured
            .and_then(|structured| structured.pointer("/error/code"))
            .and_then(Value::as_str)
            .unwrap_or("tool_error")
            .to_string()
    } else {
        "ok".to_string()
    };
    let flag = |name: &str| {
        structured
            .and_then(|structured| structured.get(name))
            .is_some_and(|value| value.as_bool() == Some(true))
    };
    let paged = structured.is_some_and(|structured| {
        structured
            .pointer("/page/next_cursor")
            .is_some_and(|cursor| !cursor.is_null())
            || structured.get("has_more").and_then(Value::as_bool) == Some(true)
    }) || result
        .get("nextCursor")
        .is_some_and(|cursor| !cursor.is_null());
    (outcome, bytes, flag("truncated"), paged)
}

/// Daily JSONL files in a directory.
#[derive(Debug, Clone)]
pub struct LocalRequestLog {
    directory: PathBuf,
}

/// What [`LocalRequestLog::query`] selects.
#[derive(Debug, Clone, Default)]
pub struct RequestQuery {
    /// A grant id or name.
    pub grant: Option<String>,
    pub tool: Option<String>,
    pub outcome: Option<String>,
    /// Records at or after this RFC 3339 time or date.
    pub since: Option<String>,
    /// Records before this RFC 3339 time or date.
    pub until: Option<String>,
    pub limit: usize,
}

/// Aggregates of the records a [`RequestQuery`] selects (its limit aside),
/// from [`LocalRequestLog::stats`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RequestStats {
    /// The oldest and newest matching record's time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last: Option<String>,
    pub total: CallStats,
    /// Per tool, or per method for requests that are not tool calls; most
    /// called first.
    pub tools: Vec<GroupStats>,
    /// Per connection grant; most calls first.
    pub grants: Vec<GroupStats>,
}

/// One tool's or grant's share of [`RequestStats`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GroupStats {
    /// The tool or method, or the grant's newest name (its id without one,
    /// `-` for requests without a grant).
    pub name: String,
    /// The grant id, for a grant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant: Option<String>,
    #[serde(flatten)]
    pub stats: CallStats,
}

/// Counts and latency over a set of requests.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CallStats {
    pub calls: u64,
    /// Calls whose outcome is not `ok`.
    pub errors: u64,
    /// The error calls by outcome code.
    pub outcomes: std::collections::BTreeMap<String, u64>,
    pub latency_ms: LatencyStats,
    /// Calls whose result was truncated, or came with a next-page cursor.
    pub truncated: u64,
    pub paged: u64,
}

/// Latency in milliseconds; percentiles by nearest rank.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LatencyStats {
    pub median: u64,
    pub p95: u64,
    pub max: u64,
}

/// Collects one group's records until [`Tally::finish`].
#[derive(Default)]
struct Tally {
    stats: CallStats,
    latencies: Vec<u64>,
}

impl Tally {
    fn add(&mut self, record: &RequestRecord) {
        self.stats.calls += 1;
        if record.outcome != "ok" {
            self.stats.errors += 1;
            *self
                .stats
                .outcomes
                .entry(record.outcome.clone())
                .or_default() += 1;
        }
        self.stats.truncated += u64::from(record.truncated);
        self.stats.paged += u64::from(record.paged);
        self.latencies.push(record.latency_ms);
    }

    fn finish(mut self) -> CallStats {
        self.latencies.sort_unstable();
        let rank = |percent: usize| {
            let count = self.latencies.len();
            // Nearest rank: the smallest value with `percent`% at or below it.
            let index = (count * percent).div_ceil(100).max(1) - 1;
            self.latencies.get(index).copied().unwrap_or_default()
        };
        self.stats.latency_ms = LatencyStats {
            median: rank(50),
            p95: rank(95),
            max: self.latencies.last().copied().unwrap_or_default(),
        };
        self.stats
    }
}

fn ranked(groups: Vec<(String, Option<String>, Tally)>) -> Vec<GroupStats> {
    let mut groups: Vec<GroupStats> = groups
        .into_iter()
        .map(|(name, grant, tally)| GroupStats {
            name,
            grant,
            stats: tally.finish(),
        })
        .collect();
    groups.sort_by(|left, right| {
        right
            .stats
            .calls
            .cmp(&left.stats.calls)
            .then_with(|| left.name.cmp(&right.name))
    });
    groups
}

/// A time bound as the log writes times (UTC, milliseconds), so that it
/// compares as a string; a date stays a date, which sorts before that day's
/// times. Anything else is left for the comparison to make what it can of.
fn normalized_bound(bound: &str) -> String {
    if let Ok(time) = bound.parse::<jiff::Timestamp>() {
        return crate::hub::format_time(time);
    }
    bound.to_string()
}

impl LocalRequestLog {
    #[must_use]
    pub fn at(directory: impl Into<PathBuf>) -> Self {
        Self {
            directory: directory.into(),
        }
    }

    /// The device's log, under its state directory.
    #[must_use]
    pub fn for_device() -> Option<Self> {
        vulcan_core::vulcan_user_state_dir().map(|state| Self::at(state.join(DIRECTORY)))
    }

    #[must_use]
    pub fn directory(&self) -> &Path {
        &self.directory
    }

    /// What the forwarder last reported, when this device forwards its log
    /// to a stream.
    pub fn forward_status(&self) -> Result<Option<ForwardStatus>, String> {
        match fs::read(self.directory.join(FORWARD_STATUS_FILE)) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map(Some)
                .map_err(|error| error.to_string()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.to_string()),
        }
    }

    fn arguments_store(&self) -> crate::hub::blobs::LocalBlobStore {
        crate::hub::blobs::LocalBlobStore::at(self.directory.join(ARGUMENTS_DIRECTORY))
    }

    /// The arguments a record kept beside the log, when they are still there.
    #[must_use]
    pub fn kept_arguments(&self, record: &RequestRecord) -> Option<Value> {
        use crate::hub::blobs::BlobStore as _;
        let hash = kept_hash(&record.arguments)?;
        let bytes = self.arguments_store().get(hash).ok().flatten()?;
        serde_json::from_slice(&bytes).ok()
    }

    /// Removes kept arguments no remaining record names.
    fn prune_arguments(&self) {
        let root = self.directory.join(ARGUMENTS_DIRECTORY).join("sha256");
        let Ok(shards) = fs::read_dir(&root) else {
            return;
        };
        let mut named = std::collections::BTreeSet::new();
        for file in self.day_files() {
            let Ok(records) = read_records(&file) else {
                // An unreadable day may still name kept arguments.
                return;
            };
            named.extend(
                records
                    .iter()
                    .filter_map(|record| kept_hash(&record.arguments).map(str::to_string)),
            );
        }
        for shard in shards.filter_map(Result::ok) {
            let Ok(entries) = fs::read_dir(shard.path()) else {
                continue;
            };
            for entry in entries.filter_map(Result::ok) {
                let path = entry.path();
                let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
                    continue;
                };
                if crate::hub::blobs::valid_sha256(stem) && !named.contains(stem) {
                    let _ = fs::remove_file(&path);
                }
            }
        }
    }

    fn day_file(&self, time: &str) -> PathBuf {
        let day = time.get(..10).unwrap_or("unknown");
        self.directory.join(format!("{day}.jsonl"))
    }

    fn day_files(&self) -> Vec<PathBuf> {
        let Ok(entries) = fs::read_dir(&self.directory) else {
            return Vec::new();
        };
        let mut files: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| {
                path.extension()
                    .is_some_and(|extension| extension == "jsonl")
            })
            .collect();
        files.sort();
        files
    }

    fn prune(&self, today: &str) {
        let Ok(today) = today
            .get(..10)
            .unwrap_or_default()
            .parse::<jiff::civil::Date>()
        else {
            return;
        };
        let Ok(cutoff) = today.checked_sub(jiff::Span::new().days(RETENTION_DAYS)) else {
            return;
        };
        let mut removed = false;
        for file in self.day_files() {
            let old = file
                .file_stem()
                .and_then(|stem| stem.to_str())
                .and_then(|stem| stem.parse::<jiff::civil::Date>().ok())
                .is_some_and(|day| day < cutoff);
            if old {
                removed |= fs::remove_file(file).is_ok();
            }
        }
        if removed {
            self.prune_arguments();
        }
    }

    /// Records matching `query`, newest first.
    pub fn query(&self, query: &RequestQuery) -> Result<Vec<RequestRecord>, String> {
        let limit = query.limit.max(1);
        let mut found = Vec::new();
        self.scan(query, |record| {
            found.push(record);
            found.len() < limit
        })?;
        Ok(found)
    }

    /// Calls, errors and latency of the records matching `query` (all of
    /// them: its limit does not apply), overall, per tool and per grant.
    pub fn stats(&self, query: &RequestQuery) -> Result<RequestStats, String> {
        let mut total = Tally::default();
        let mut first = None;
        let mut last = None;
        let mut tools = std::collections::BTreeMap::<String, Tally>::new();
        // By grant id (else name); newest first, so the first name seen is
        // the grant's current one.
        let mut grants =
            std::collections::BTreeMap::<String, (String, Option<String>, Tally)>::new();
        self.scan(query, |record| {
            if last.is_none() {
                last = Some(record.time.clone());
            }
            first = Some(record.time.clone());
            total.add(&record);
            tools
                .entry(record.tool.clone().unwrap_or_else(|| record.method.clone()))
                .or_default()
                .add(&record);
            let name = record
                .grant_name
                .clone()
                .or_else(|| record.grant.clone())
                .unwrap_or_else(|| "-".to_string());
            let key = record.grant.clone().unwrap_or_else(|| name.clone());
            grants
                .entry(key)
                .or_insert_with(|| (name, record.grant.clone(), Tally::default()))
                .2
                .add(&record);
            true
        })?;
        Ok(RequestStats {
            first,
            last,
            total: total.finish(),
            tools: ranked(
                tools
                    .into_iter()
                    .map(|(name, tally)| (name, None, tally))
                    .collect(),
            ),
            grants: ranked(grants.into_values().collect()),
        })
    }

    /// Hands the records matching `query` to `visit`, newest first, until it
    /// returns false.
    fn scan(
        &self,
        query: &RequestQuery,
        mut visit: impl FnMut(RequestRecord) -> bool,
    ) -> Result<(), String> {
        let query = RequestQuery {
            since: query.since.as_deref().map(normalized_bound),
            until: query.until.as_deref().map(normalized_bound),
            ..query.clone()
        };
        let since_day = query.since.as_deref().and_then(|since| since.get(..10));
        let until_day = query.until.as_deref().and_then(|until| until.get(..10));
        for file in self.day_files().into_iter().rev() {
            let day = file
                .file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or_default();
            if since_day.is_some_and(|since| day < since) {
                break;
            }
            if until_day.is_some_and(|until| day > until) {
                continue;
            }
            let mut records = read_records(&file)?;
            records.reverse();
            for record in records {
                if query.matches(&record) && !visit(record) {
                    return Ok(());
                }
            }
        }
        Ok(())
    }

    /// The record with `id`, with its kept arguments in place of their
    /// placeholder when they are still there.
    pub fn show(&self, id: &str) -> Result<Option<RequestRecord>, String> {
        Ok(self.find(id)?.map(|mut record| {
            if let Some(arguments) = self.kept_arguments(&record) {
                record.arguments = arguments;
            }
            record
        }))
    }

    fn find(&self, id: &str) -> Result<Option<RequestRecord>, String> {
        // A ULID starts with its time, so its day file is the place to look;
        // fall back to every file for ids from elsewhere.
        let day = ulid::Ulid::from_string(id)
            .ok()
            .and_then(|ulid| {
                let millis = i64::try_from(ulid.timestamp_ms()).ok()?;
                jiff::Timestamp::from_millisecond(millis).ok()
            })
            .map(|time| self.day_file(&time.to_string()));
        let mut files = self.day_files();
        if let Some(day) = day {
            files.retain(|file| *file != day);
            files.insert(0, day);
        }
        for file in files {
            if let Some(record) = read_records(&file)?
                .into_iter()
                .find(|record| record.id == id)
            {
                return Ok(Some(record));
            }
        }
        Ok(None)
    }
}

impl RequestQuery {
    fn matches(&self, record: &RequestRecord) -> bool {
        self.grant.as_ref().is_none_or(|grant| {
            record.grant.as_ref() == Some(grant) || record.grant_name.as_ref() == Some(grant)
        }) && self
            .tool
            .as_ref()
            .is_none_or(|tool| record.tool.as_ref() == Some(tool))
            && self
                .outcome
                .as_ref()
                .is_none_or(|outcome| &record.outcome == outcome)
            && self
                .since
                .as_ref()
                .is_none_or(|since| record.time.as_str() >= since.as_str())
            && self
                .until
                .as_ref()
                .is_none_or(|until| record.time.as_str() < until.as_str())
    }
}

fn read_records(file: &Path) -> Result<Vec<RequestRecord>, String> {
    let handle = match File::open(file) {
        Ok(handle) => handle,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(format!("{}: {error}", file.display())),
    };
    // A torn last line (a crash mid-write) is skipped, as is anything else
    // that does not parse.
    Ok(BufReader::new(handle)
        .lines()
        .map_while(Result::ok)
        .filter_map(|line| serde_json::from_str(&line).ok())
        .collect())
}

impl RequestLogSink for LocalRequestLog {
    fn keep_arguments(&self, bytes: &[u8]) -> bool {
        use crate::hub::blobs::BlobStore as _;
        bytes.len() <= MAX_KEPT_ARGUMENT_BYTES
            && create_private_dir(&self.directory).is_ok()
            && self
                .arguments_store()
                .put(bytes, "application/json", None, jiff::Timestamp::now())
                .is_ok()
    }

    fn record(&self, record: &RequestRecord) -> Result<(), String> {
        let error = |error: std::io::Error| format!("{}: {error}", self.directory.display());
        let path = self.day_file(&record.time);
        let new_day = !path.exists();
        create_private_dir(&self.directory).map_err(error)?;
        let mut line = serde_json::to_vec(record).map_err(|error| error.to_string())?;
        line.push(b'\n');
        let mut options = OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        // One whole line per writer, even across processes. The lock is a
        // file of its own: Windows cannot lock a file opened only to append.
        let mut lock_options = OpenOptions::new();
        lock_options
            .create(true)
            .truncate(false)
            .read(true)
            .write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            lock_options.mode(0o600);
        }
        let lock = lock_options
            .open(self.directory.join(".lock"))
            .map_err(error)?;
        lock.lock_exclusive().map_err(error)?;
        let written = options
            .open(&path)
            .and_then(|mut file| file.write_all(&line));
        let _ = fs2::FileExt::unlock(&lock);
        written.map_err(error)?;
        if new_day {
            self.prune(&record.time);
        }
        Ok(())
    }
}

fn create_private_dir(directory: &Path) -> std::io::Result<()> {
    if directory.is_dir() {
        return Ok(());
    }
    fs::create_dir_all(directory)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(directory, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// The `CloudEvents` type of request records on a stream.
pub const TYPE_REQUEST_LOGGED: &str = "dev.tionis.vulcan.request.logged.v1";

/// Most records waiting to be forwarded; more are dropped from the stream
/// (the local log still has them).
#[cfg(feature = "web")]
const FORWARD_QUEUE: usize = 1024;

/// Where the forwarder keeps its status, beside the day files.
const FORWARD_STATUS_FILE: &str = "forward.json";

/// How forwarding the log to a stream is going, as the forwarder last
/// wrote it (`vulcan mcp requests status`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForwardStatus {
    /// The stream's URL.
    pub stream: String,
    /// When the forwarder started.
    pub started: String,
    /// Records appended to the stream since it started.
    pub appended: u64,
    /// Records the stream refused or could not be reached for.
    pub failed: u64,
    /// Records left out because the queue was full.
    pub dropped: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_appended: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error_time: Option<String>,
}

#[cfg(feature = "web")]
fn write_forward_status(directory: &Path, status: &ForwardStatus) {
    // Best effort: the status is a convenience, the local log is the record.
    let _ = fs::create_dir_all(directory);
    let path = directory.join(FORWARD_STATUS_FILE);
    let temporary = directory.join(format!("{FORWARD_STATUS_FILE}.tmp"));
    if let Ok(bytes) = serde_json::to_vec_pretty(status) {
        if fs::write(&temporary, bytes).is_ok() {
            let _ = fs::rename(&temporary, &path);
        }
    }
}

/// The local log plus a stream it forwards every record to, from a
/// background thread so a slow or unreachable stream never delays a
/// request. The local file stays the record of what this device served:
/// what a crash or a full queue keeps from the stream is still there.
#[cfg(feature = "web")]
pub struct ForwardingRequestLog {
    local: LocalRequestLog,
    queue: std::sync::mpsc::SyncSender<RequestRecord>,
    dropped: std::sync::Arc<std::sync::atomic::AtomicU64>,
}

#[cfg(feature = "web")]
impl ForwardingRequestLog {
    #[must_use]
    pub fn start(local: LocalRequestLog, store: crate::hub::picomq::PicoMqStore) -> Self {
        use crate::hub::HubStreamStore as _;
        let (queue, records) = std::sync::mpsc::sync_channel::<RequestRecord>(FORWARD_QUEUE);
        let dropped = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let dropped_count = std::sync::Arc::clone(&dropped);
        let directory = local.directory().to_path_buf();
        let now = || crate::hub::format_time(jiff::Timestamp::now());
        let mut status = ForwardStatus {
            stream: store.url().to_string(),
            started: now(),
            ..ForwardStatus::default()
        };
        write_forward_status(&directory, &status);
        std::thread::spawn(move || {
            for record in records {
                let Ok(mut event) = crate::hub::record::HubRecord::new(
                    TYPE_REQUEST_LOGGED,
                    None,
                    &record,
                    jiff::Timestamp::now(),
                ) else {
                    continue;
                };
                // The request's id, so a retried append is dropped on read.
                event.id.clone_from(&record.id);
                event.source = "vulcan:request-log".to_string();
                event.time.clone_from(&record.time);
                match store.append(&[event]) {
                    Ok(_) => {
                        status.appended += 1;
                        status.last_appended = Some(now());
                    }
                    Err(error) => {
                        status.failed += 1;
                        status.last_error = Some(error.to_string());
                        status.last_error_time = Some(now());
                    }
                }
                status.dropped = dropped_count.load(std::sync::atomic::Ordering::Relaxed);
                write_forward_status(&directory, &status);
            }
        });
        Self {
            local,
            queue,
            dropped,
        }
    }
}

#[cfg(feature = "web")]
impl RequestLogSink for ForwardingRequestLog {
    fn keep_arguments(&self, bytes: &[u8]) -> bool {
        self.local.keep_arguments(bytes)
    }

    fn record(&self, record: &RequestRecord) -> Result<(), String> {
        self.local.record(record)?;
        if self.queue.try_send(record.clone()).is_err() {
            self.dropped
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        Ok(())
    }
}

/// The device's request log as `daemon.toml`'s `[request_log]` configures
/// it: the local files alone (the default), or those plus a `PicoMQ`
/// stream.
pub fn device_request_log(
    config: Option<&vulcan_core::HubStoreConfig>,
) -> Result<Option<std::sync::Arc<dyn RequestLogSink>>, String> {
    let Some(local) = LocalRequestLog::for_device() else {
        return Ok(None);
    };
    match config.map(|config| config.backend) {
        None | Some(vulcan_core::HubStoreBackend::Local) => Ok(Some(std::sync::Arc::new(local))),
        #[cfg(feature = "web")]
        Some(vulcan_core::HubStoreBackend::Picomq) => {
            let config = config.expect("matched a configured backend");
            let store = crate::hub::picomq::PicoMqStore::from_config(config)
                .map_err(|error| format!("request_log: {error}"))?;
            Ok(Some(std::sync::Arc::new(ForwardingRequestLog::start(
                local, store,
            ))))
        }
        #[cfg(not(feature = "web"))]
        Some(vulcan_core::HubStoreBackend::Picomq) => {
            Err("request_log: the picomq sink needs a build with the `web` feature".to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(id: &str, time: &str, tool: &str, outcome: &str) -> RequestRecord {
        RequestRecord {
            id: id.to_string(),
            time: time.to_string(),
            server: "stdio".to_string(),
            vault: "/vault".to_string(),
            grant: Some("01G".to_string()),
            grant_name: Some("claude.ai".to_string()),
            session: None,
            client: None,
            profile: "writer".to_string(),
            method: "tools/call".to_string(),
            tool: Some(tool.to_string()),
            arguments: json!({"note": "A"}),
            outcome: outcome.to_string(),
            latency_ms: 3,
            result_bytes: 10,
            truncated: false,
            paged: false,
        }
    }

    #[test]
    fn records_are_kept_by_day_queried_newest_first_and_pruned() {
        let temporary = tempfile::tempdir().unwrap();
        let log = LocalRequestLog::at(temporary.path().join("request-log"));
        log.record(&record("a", "2026-08-01T10:00:00.000Z", "note_get", "ok"))
            .unwrap();
        log.record(&record("b", "2026-12-05T10:00:00.000Z", "search", "ok"))
            .unwrap();
        log.record(&record(
            "c",
            "2026-12-05T11:00:00.000Z",
            "note_get",
            "not_found",
        ))
        .unwrap();
        // The day file from August is past retention once December starts.
        assert!(!log.directory().join("2026-08-01.jsonl").exists());
        log.record(&record("d", "2026-12-06T09:00:00.000Z", "note_get", "ok"))
            .unwrap();

        let all = log
            .query(&RequestQuery {
                limit: 10,
                ..RequestQuery::default()
            })
            .unwrap();
        let ids: Vec<&str> = all.iter().map(|record| record.id.as_str()).collect();
        assert_eq!(ids, ["d", "c", "b"]);
        let failures = log
            .query(&RequestQuery {
                outcome: Some("not_found".to_string()),
                limit: 10,
                ..RequestQuery::default()
            })
            .unwrap();
        assert_eq!(failures[0].id, "c");
        let recent = log
            .query(&RequestQuery {
                since: Some("2026-12-06T00:00:00Z".to_string()),
                tool: Some("note_get".to_string()),
                grant: Some("claude.ai".to_string()),
                limit: 10,
                ..RequestQuery::default()
            })
            .unwrap();
        assert_eq!(recent.len(), 1);
        assert_eq!(
            log.show("b").unwrap().unwrap().tool.as_deref(),
            Some("search")
        );
        assert!(log.show("zzz").unwrap().is_none());

        // A torn line is skipped.
        let file = log.directory().join("2026-12-06.jsonl");
        let mut handle = OpenOptions::new().append(true).open(&file).unwrap();
        handle.write_all(b"{\"id\":\"torn").unwrap();
        assert_eq!(
            log.query(&RequestQuery {
                limit: 10,
                ..RequestQuery::default()
            })
            .unwrap()
            .len(),
            3
        );
    }

    /// Ten `note_get` calls by `claude.ai`, two `search` calls by a renamed
    /// grant, and one `tools/list` without a grant, over three days.
    fn stats_fixture(log: &LocalRequestLog) {
        let latencies = [5, 1, 9, 3, 7, 2, 8, 4, 10, 6];
        for (index, latency) in latencies.into_iter().enumerate() {
            let mut call = record(
                &format!("g{index}"),
                &format!("2026-12-05T10:00:{index:02}.000Z"),
                "note_get",
                if index % 4 == 0 { "not_found" } else { "ok" },
            );
            call.latency_ms = latency;
            call.paged = index == 1;
            log.record(&call).unwrap();
        }
        let mut search = record("s1", "2026-12-06T09:00:00.000Z", "search", "invalid");
        search.grant = Some("01H".to_string());
        search.grant_name = Some("old name".to_string());
        search.latency_ms = 40;
        search.truncated = true;
        log.record(&search).unwrap();
        let mut renamed = record("s2", "2026-12-06T10:00:00.000Z", "search", "ok");
        renamed.grant = Some("01H".to_string());
        renamed.grant_name = Some("citadel".to_string());
        renamed.latency_ms = 20;
        log.record(&renamed).unwrap();
        let mut listing = record("l1", "2026-12-07T08:00:00.000Z", "", "ok");
        listing.method = "tools/list".to_string();
        listing.tool = None;
        listing.grant = None;
        listing.grant_name = None;
        log.record(&listing).unwrap();
    }

    #[test]
    fn stats_count_calls_errors_and_latency_per_tool_and_grant() {
        let temporary = tempfile::tempdir().unwrap();
        let log = LocalRequestLog::at(temporary.path().join("request-log"));
        stats_fixture(&log);
        let stats = log.stats(&RequestQuery::default()).unwrap();
        assert_eq!(stats.first.as_deref(), Some("2026-12-05T10:00:00.000Z"));
        assert_eq!(stats.last.as_deref(), Some("2026-12-07T08:00:00.000Z"));
        assert_eq!(stats.total.calls, 13);
        assert_eq!(stats.total.errors, 4);
        assert_eq!(stats.total.truncated, 1);
        assert_eq!(stats.total.paged, 1);
        let tools: Vec<(&str, u64)> = stats
            .tools
            .iter()
            .map(|group| (group.name.as_str(), group.stats.calls))
            .collect();
        assert_eq!(tools, [("note_get", 10), ("search", 2), ("tools/list", 1)]);
        let note_get = &stats.tools[0].stats;
        assert_eq!(note_get.errors, 3);
        assert_eq!(note_get.outcomes.get("not_found"), Some(&3));
        assert!(!note_get.outcomes.contains_key("ok"));
        assert_eq!(
            note_get.latency_ms,
            LatencyStats {
                median: 5,
                p95: 10,
                max: 10
            }
        );
        // The grant is counted under its id, named by its newest name.
        let grants: Vec<(&str, Option<&str>, u64)> = stats
            .grants
            .iter()
            .map(|group| {
                (
                    group.name.as_str(),
                    group.grant.as_deref(),
                    group.stats.calls,
                )
            })
            .collect();
        assert_eq!(
            grants,
            [
                ("claude.ai", Some("01G"), 10),
                ("citadel", Some("01H"), 2),
                ("-", None, 1)
            ]
        );
        assert_eq!(stats.grants[1].stats.outcomes.get("invalid"), Some(&1));
        assert_eq!(stats.grants[1].stats.latency_ms.median, 20);
    }

    #[test]
    fn stats_and_queries_apply_filters_and_time_bounds() {
        let temporary = tempfile::tempdir().unwrap();
        let log = LocalRequestLog::at(temporary.path().join("request-log"));
        stats_fixture(&log);
        // The query's filters apply, its limit does not; `until` is
        // exclusive and bounds compare as UTC whatever their offset.
        let filtered = log
            .stats(&RequestQuery {
                tool: Some("note_get".to_string()),
                since: Some("2026-12-05T11:00:05+01:00".to_string()),
                until: Some("2026-12-05T10:00:08.000Z".to_string()),
                limit: 1,
                ..RequestQuery::default()
            })
            .unwrap();
        assert_eq!(filtered.total.calls, 3);
        assert_eq!(filtered.grants.len(), 1);
        let by_day = log
            .query(&RequestQuery {
                since: Some("2026-12-06".to_string()),
                until: Some("2026-12-07".to_string()),
                limit: 10,
                ..RequestQuery::default()
            })
            .unwrap();
        let ids: Vec<&str> = by_day.iter().map(|record| record.id.as_str()).collect();
        assert_eq!(ids, ["s2", "s1"]);
        let empty = log
            .stats(&RequestQuery {
                outcome: Some("nothing".to_string()),
                ..RequestQuery::default()
            })
            .unwrap();
        assert_eq!(empty, RequestStats::default());
    }

    #[test]
    fn large_arguments_are_logged_by_hash_and_responses_summarized() {
        let small = json!({"text": "short"});
        assert_eq!(cap_arguments(&small), small);
        let large = json!({"text": "x".repeat(MAX_ARGUMENT_BYTES)});
        let capped = cap_arguments(&large);
        assert_eq!(capped["sha256"].as_str().unwrap().len(), 64);
        assert!(capped["size"].as_u64().unwrap() > MAX_ARGUMENT_BYTES as u64);

        let ok = json!({"jsonrpc": "2.0", "id": 1, "result": {"isError": false,
            "structuredContent": {"truncated": true, "page": {"next_cursor": "c"}}}});
        let (outcome, bytes, truncated, paged) = summarize_response(Some(&ok));
        assert_eq!(outcome, "ok");
        assert!(bytes > 0 && truncated && paged);
        let failed = json!({"result": {"isError": true,
            "structuredContent": {"error": {"code": "not_found"}}}});
        assert_eq!(summarize_response(Some(&failed)).0, "not_found");
        let protocol = json!({"error": {"code": -32602, "message": "bad"}});
        assert_eq!(summarize_response(Some(&protocol)).0, "jsonrpc:-32602");
    }

    #[test]
    fn large_arguments_are_kept_beside_the_log_until_no_record_names_them() {
        let temporary = tempfile::tempdir().unwrap();
        let log = LocalRequestLog::at(temporary.path());
        let large = json!({"text": "x".repeat(MAX_ARGUMENT_BYTES)});
        let capped = cap_arguments_into(&large, Some(&log));
        assert_eq!(capped["kept"], json!(true));
        let mut old = record("old", "2026-08-01T10:00:00.000Z", "note_set", "ok");
        old.arguments = capped.clone();
        log.record(&old).unwrap();

        // The record keeps the placeholder; showing it brings the bytes back.
        let day = fs::read_to_string(log.directory().join("2026-08-01.jsonl")).unwrap();
        assert!(!day.contains("xxxx"), "the day file holds only the hash");
        assert_eq!(log.show("old").unwrap().unwrap().arguments, large);
        assert!(log
            .query(&RequestQuery {
                limit: 5,
                ..RequestQuery::default()
            })
            .unwrap()[0]
            .arguments
            .get("sha256")
            .is_some());

        // Too large to keep: the hash alone, and nothing is stored.
        let huge = json!({"text": "y".repeat(MAX_KEPT_ARGUMENT_BYTES)});
        assert!(cap_arguments_into(&huge, Some(&log)).get("kept").is_none());

        // Once the day that named them is past retention, they go with it.
        log.record(&record("new", "2026-12-06T10:00:00.000Z", "note_get", "ok"))
            .unwrap();
        assert!(log.show("old").unwrap().is_none());
        let hash = capped["sha256"].as_str().unwrap();
        let kept = log
            .directory()
            .join(ARGUMENTS_DIRECTORY)
            .join("sha256")
            .join(&hash[..2])
            .join(hash);
        assert!(!kept.exists(), "unnamed arguments are removed");
    }

    #[cfg(feature = "web")]
    #[test]
    fn records_are_forwarded_to_a_stream_and_kept_locally() {
        let fake = crate::hub::picomq::fake::FakePicoMq::start("secret");
        let temporary = tempfile::tempdir().unwrap();
        let local = LocalRequestLog::at(temporary.path());
        let store = crate::hub::picomq::PicoMqStore::new(
            &fake.url,
            "/vulcan/daemons/box/requests",
            "secret",
        )
        .unwrap();
        let log = ForwardingRequestLog::start(local.clone(), store);
        log.record(&record(
            "01KBX6Z9Y8X7W6V5T4S3R2Q1P0",
            "2026-12-06T10:00:00.000Z",
            "note_get",
            "ok",
        ))
        .unwrap();
        // Local at once, the stream shortly after.
        assert_eq!(
            local
                .query(&RequestQuery {
                    limit: 5,
                    ..RequestQuery::default()
                })
                .unwrap()
                .len(),
            1
        );
        let deadline = std::time::Instant::now()
            + vulcan_test_support::patient(std::time::Duration::from_secs(10));
        loop {
            let records = fake.state.lock().unwrap().records.clone();
            if let Some(event) = records.first() {
                let event: Value = serde_json::from_str(event).unwrap();
                assert_eq!(event["type"], TYPE_REQUEST_LOGGED);
                assert_eq!(event["id"], "01KBX6Z9Y8X7W6V5T4S3R2Q1P0");
                assert_eq!(event["data"]["tool"], "note_get");
                break;
            }
            assert!(std::time::Instant::now() < deadline, "never forwarded");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        // The forwarder reports how it went.
        loop {
            let status = local.forward_status().unwrap().unwrap();
            assert!(
                status.stream.ends_with("/vulcan/daemons/box/requests"),
                "{status:?}"
            );
            if status.appended == 1 {
                assert_eq!(status.failed, 0);
                assert!(status.last_appended.is_some());
                break;
            }
            assert!(std::time::Instant::now() < deadline, "never forwarded");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
}
