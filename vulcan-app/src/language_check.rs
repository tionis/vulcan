//! `vulcan lint language` and `vulcan lint apply`: language diagnostics
//! from a checker such as LanguageTool, and the explicit workflow that
//! applies accepted suggestions (OBS.8).
//!
//! Checking is an explicit, network-capable operation: the selected notes
//! are turned into annotated text by [`vulcan_core::language_check`], sent
//! to the configured [`LanguageChecker`] in bounded requests with bounded
//! concurrency, timeouts, and retries, and the answers are mapped back to
//! byte ranges of the notes. Nothing is stored: the report is the only
//! output, and it is not needed to rebuild anything.
//!
//! Applying suggestions never asks the checker. It takes a saved report,
//! the diagnostics the caller accepts, and checks each note still has the
//! content the report was made from and each edit still reads its original
//! text; overlapping edits are refused. The accepted edits of all notes are
//! written as one journaled change.

use crate::export::execute_export_query;
use crate::note_writes::{apply_planned_note_write, PlannedNoteWrite};
use crate::AppError;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Duration;
use vulcan_core::language_check::{
    checkable_note, chunk_note, content_hash, diagnostic_class, diagnostic_id, line_column,
    note_check_options, parse_dictionary_file, plan_suggestion_edits, CheckChunk, CheckableNote,
    DiagnosticClass, EditRejection, LanguageCheckConfig, NoteCheckOptions, SuggestionEdit,
};
use vulcan_core::ordinary_write::OrdinaryWriteChange;
use vulcan_core::{
    load_vault_config, resolve_permission_profile, PermissionGuard, ProfilePermissionGuard,
    VaultPaths, Verbosity,
};

/// One request to a language checker.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CheckRequest {
    /// The LanguageTool `data` value: the annotated text.
    pub data: String,
    pub language: String,
    pub mother_tongue: Option<String>,
    pub preferred_variants: Vec<String>,
    pub picky: bool,
    pub enabled_rules: Vec<String>,
    pub disabled_rules: Vec<String>,
    pub enabled_categories: Vec<String>,
    pub disabled_categories: Vec<String>,
}

/// One issue a checker found, with its offset and length in UTF-16 code
/// units over the request's original text.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct CheckMatch {
    pub offset: usize,
    pub length: usize,
    pub message: String,
    pub short_message: Option<String>,
    pub replacements: Vec<String>,
    pub rule_id: String,
    pub rule_description: Option<String>,
    pub category_id: String,
    pub issue_type: Option<String>,
}

/// A checker's answer to one request.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CheckResponse {
    /// The language checked, detected when the request asked for `auto`.
    pub language: Option<String>,
    pub matches: Vec<CheckMatch>,
}

/// Why a request failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckErrorKind {
    /// The permission profile refuses the endpoint.
    PermissionDenied,
    /// The server refused the credentials (HTTP 401 or 403).
    Authentication,
    /// HTTP 429.
    RateLimited,
    /// The request was too large for the server (HTTP 413).
    TooLarge,
    /// A timeout.
    Timeout,
    /// The server could not be reached, or answered with a server error.
    Unavailable,
    /// Another HTTP error, such as an unknown language.
    Rejected,
    /// The answer was not a LanguageTool response.
    Malformed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckError {
    pub kind: CheckErrorKind,
    pub message: String,
    /// How long the server asked to wait before retrying.
    pub retry_after: Option<Duration>,
}

impl CheckError {
    #[must_use]
    pub fn new(kind: CheckErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
            retry_after: None,
        }
    }

    /// Timeouts, unreachable servers, server errors, and rate limits are
    /// worth another attempt.
    #[must_use]
    pub fn retryable(&self) -> bool {
        matches!(
            self.kind,
            CheckErrorKind::Timeout | CheckErrorKind::Unavailable | CheckErrorKind::RateLimited
        )
    }
}

/// The provider boundary: something that checks annotated text. The
/// LanguageTool HTTP client in production, a stand-in in tests.
pub trait LanguageChecker: Sync {
    /// # Errors
    ///
    /// Returns the failed request.
    fn check(&self, request: &CheckRequest) -> Result<CheckResponse, CheckError>;
}

/// What `vulcan lint language` checks and how.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LanguageLintRequest {
    /// Native note query; every note when absent.
    pub query: Option<String>,
    pub query_json: Option<String>,
    /// A `[language_check.profiles]` entry.
    pub profile: Option<String>,
    /// Override the language for every note, per-note properties included.
    pub language: Option<String>,
    /// Override the picky level.
    pub picky: Option<bool>,
    /// More rules and categories to leave out, on top of the config.
    pub disabled_rules: Vec<String>,
    pub disabled_categories: Vec<String>,
    pub permission_profile: Option<String>,
}

/// One diagnostic, tied to a byte range of the note.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LanguageDiagnostic {
    /// Stable over runs on the same text; what `lint apply --accept` takes.
    pub id: String,
    pub line: usize,
    pub column: usize,
    /// Byte offsets into the note.
    pub start: usize,
    pub end: usize,
    /// The text the range reads.
    pub text: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub short_message: Option<String>,
    pub rule_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule_description: Option<String>,
    pub category_id: String,
    pub class: DiagnosticClass,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    pub replacements: Vec<String>,
    /// Whether the range lies wholly in prose, so a replacement cannot
    /// touch Markdown syntax. Only fixable diagnostics can be applied.
    pub fixable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LanguageLintFile {
    pub path: String,
    /// The content the diagnostics were found in; `lint apply` refuses a
    /// note whose content changed since.
    pub content_hash: String,
    /// Languages the checker used for this note.
    pub languages: Vec<String>,
    #[serde(default, skip_serializing_if = "NoteCheckOptionsReport::is_empty")]
    pub note_options: NoteCheckOptionsReport,
    pub diagnostics: Vec<LanguageDiagnostic>,
}

/// The per-note options a note set, as reported.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteCheckOptionsReport {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub picky: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dictionary: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disabled_rules: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub disabled_categories: Vec<String>,
}

impl NoteCheckOptionsReport {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }
}

impl From<&NoteCheckOptions> for NoteCheckOptionsReport {
    fn from(options: &NoteCheckOptions) -> Self {
        Self {
            language: options.language.clone(),
            picky: options.picky,
            dictionary: options.dictionary.clone(),
            disabled_rules: options.disabled_rules.clone(),
            disabled_categories: options.disabled_categories.clone(),
        }
    }
}

/// A request that failed after its retries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LanguageLintFailure {
    pub path: String,
    /// The lines the failed request covered.
    pub start_line: usize,
    pub end_line: usize,
    pub kind: CheckErrorKind,
    pub message: String,
    pub attempts: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LanguageLintSkipReason {
    /// Matched `ignore_paths`.
    Ignored,
    /// Larger than `max_note_bytes`.
    Oversized,
    /// No prose left after the exclusions.
    NoText,
    /// Beyond the run's `max_requests`.
    RequestBudget,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LanguageLintSkipped {
    pub path: String,
    pub reason: LanguageLintSkipReason,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LanguageLintSummary {
    /// Notes selected.
    pub notes: usize,
    /// Notes sent to the checker.
    pub checked: usize,
    pub requests: usize,
    pub diagnostics: usize,
    pub fixable: usize,
    /// Requests that failed.
    pub failed: usize,
    pub skipped: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LanguageLintReport {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// The checker asked, without credentials or query.
    pub endpoint: String,
    pub summary: LanguageLintSummary,
    /// Notes with diagnostics, sorted by path.
    pub files: Vec<LanguageLintFile>,
    pub failures: Vec<LanguageLintFailure>,
    pub skipped: Vec<LanguageLintSkipped>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// The effective configuration of a run: the config with the profile and
/// request overrides applied.
///
/// # Errors
///
/// Fails on an unknown profile or an invalid setting.
pub fn effective_config(
    paths: &VaultPaths,
    request: &LanguageLintRequest,
) -> Result<LanguageCheckConfig, AppError> {
    let base = load_vault_config(paths).config.language_check;
    let mut config = base
        .with_profile(request.profile.as_deref())
        .map_err(AppError::operation)?;
    if let Some(language) = &request.language {
        config.language.clone_from(language);
    }
    if let Some(picky) = request.picky {
        config.picky = picky;
    }
    extend_unique(&mut config.disabled_rules, &request.disabled_rules);
    extend_unique(
        &mut config.disabled_categories,
        &request.disabled_categories,
    );
    config.validate().map_err(AppError::operation)?;
    Ok(config)
}

fn extend_unique(target: &mut Vec<String>, more: &[String]) {
    for item in more {
        if !target.contains(item) {
            target.push(item.clone());
        }
    }
}

/// The endpoint without credentials, query, or fragment.
#[must_use]
pub fn shown_endpoint(endpoint: &str) -> String {
    match url::Url::parse(endpoint) {
        Ok(parsed) => {
            let mut text = format!("{}://{}", parsed.scheme(), parsed.host_str().unwrap_or("?"));
            if let Some(port) = parsed.port() {
                use std::fmt::Write as _;
                let _ = write!(text, ":{port}");
            }
            text.push_str(parsed.path().trim_end_matches('/'));
            text
        }
        Err(_) => "(invalid URL)".to_string(),
    }
}

fn permission_guard(
    paths: &VaultPaths,
    permission_profile: Option<&str>,
) -> Result<ProfilePermissionGuard, AppError> {
    let selection =
        resolve_permission_profile(paths, permission_profile).map_err(AppError::operation)?;
    Ok(ProfilePermissionGuard::new(paths, selection))
}

/// Check the selected notes with the configured LanguageTool server.
///
/// # Errors
///
/// Fails without a configured endpoint, on an invalid config or profile, a
/// query error, a permission profile that refuses the endpoint, or a
/// missing API key variable. Failed requests are reported, not errors.
#[cfg(feature = "web")]
pub fn lint_language(
    paths: &VaultPaths,
    request: &LanguageLintRequest,
) -> Result<LanguageLintReport, AppError> {
    let guard = permission_guard(paths, request.permission_profile.as_deref())?;
    lint_language_with_guard(paths, request, &guard)
}

/// [`lint_language`] under a caller's guard, such as an MCP connection's,
/// which a grant may narrow below its profile.
///
/// # Errors
///
/// As [`lint_language`].
#[cfg(feature = "web")]
pub fn lint_language_with_guard(
    paths: &VaultPaths,
    request: &LanguageLintRequest,
    guard: &ProfilePermissionGuard,
) -> Result<LanguageLintReport, AppError> {
    let config = effective_config(paths, request)?;
    let endpoint = required_endpoint(&config)?;
    guard
        .check_network(endpoint)
        .map_err(|error| AppError::operation(error.to_string()))?;
    let api_key = match &config.api_key_env {
        Some(variable) => Some(std::env::var(variable).map_err(|_| {
            AppError::operation(format!(
                "language_check.api_key_env names `{variable}`, which is not set"
            ))
        })?),
        None => None,
    };
    let client = LanguageToolClient {
        endpoint: endpoint.to_string(),
        username: config.username.clone(),
        api_key,
        timeout: Duration::from_secs(config.timeout_seconds),
        user_agent: load_vault_config(paths).config.web.user_agent,
        guard: guard.clone(),
    };
    lint_language_checked(paths, request, &config, &client, guard)
}

fn required_endpoint(config: &LanguageCheckConfig) -> Result<&str, AppError> {
    config.endpoint.as_deref().ok_or_else(|| {
        AppError::operation(
            "no language checker is configured; set language_check.endpoint to a LanguageTool server, for example `vulcan config set language_check.endpoint '\"http://localhost:8081\"'`",
        )
    })
}

/// A note ready to check.
struct PreparedNote {
    path: String,
    text: String,
    note: CheckableNote,
    options: NoteCheckOptions,
    chunks: Vec<CheckChunk>,
}

/// One request: a chunk of a note.
struct Job {
    note: usize,
    chunk: usize,
}

type JobResult = (Result<CheckResponse, CheckError>, usize);

/// [`lint_language`] with an explicit config and checker.
///
/// # Errors
///
/// As [`lint_language`].
pub fn lint_language_with(
    paths: &VaultPaths,
    request: &LanguageLintRequest,
    config: &LanguageCheckConfig,
    checker: &dyn LanguageChecker,
) -> Result<LanguageLintReport, AppError> {
    let guard = permission_guard(paths, request.permission_profile.as_deref())?;
    lint_language_checked(paths, request, config, checker, &guard)
}

/// [`lint_language_with`] under a caller's guard.
///
/// # Errors
///
/// As [`lint_language`].
#[allow(clippy::too_many_lines)]
pub fn lint_language_checked(
    paths: &VaultPaths,
    request: &LanguageLintRequest,
    config: &LanguageCheckConfig,
    checker: &dyn LanguageChecker,
    guard: &ProfilePermissionGuard,
) -> Result<LanguageLintReport, AppError> {
    let endpoint = required_endpoint(config)?;
    guard
        .check_network(endpoint)
        .map_err(|error| AppError::operation(error.to_string()))?;
    let navigation = load_vault_config(paths).config.navigation;
    let notes = selected_notes(paths, request, guard)?;
    let mut warnings = Vec::new();
    let dictionary = load_dictionary(paths, config, guard, &mut warnings);

    let mut skipped = Vec::new();
    let mut prepared = Vec::new();
    for path in &notes {
        if config.ignores_path(path).map_err(AppError::operation)? {
            skipped.push(skip(path, LanguageLintSkipReason::Ignored));
            continue;
        }
        let text = std::fs::read_to_string(paths.vault_root().join(path))
            .map_err(|error| AppError::operation(format!("failed to read {path}: {error}")))?;
        if text.len() > config.max_note_bytes {
            skipped.push(skip(path, LanguageLintSkipReason::Oversized));
            continue;
        }
        let note = checkable_note(&text, config, &navigation).map_err(AppError::operation)?;
        let options = note_check_options(note.frontmatter.as_ref(), config);
        let chunks = chunk_note(&text, &note, config.max_request_chars);
        if chunks.is_empty() {
            skipped.push(skip(path, LanguageLintSkipReason::NoText));
            continue;
        }
        prepared.push(PreparedNote {
            path: path.clone(),
            text,
            note,
            options,
            chunks,
        });
    }

    // Keep whole notes within the request budget.
    let mut jobs = Vec::new();
    let mut kept = Vec::new();
    for note in prepared {
        if config.max_requests > 0 && jobs.len() + note.chunks.len() > config.max_requests {
            skipped.push(skip(&note.path, LanguageLintSkipReason::RequestBudget));
            continue;
        }
        let index = kept.len();
        jobs.extend((0..note.chunks.len()).map(|chunk| Job { note: index, chunk }));
        kept.push(note);
    }
    let requests = jobs
        .iter()
        .map(|job| check_request(config, &kept[job.note], job.chunk))
        .collect::<Vec<_>>();
    let results = run_requests(&requests, config, checker);

    let mut files: BTreeMap<usize, LanguageLintFile> = BTreeMap::new();
    let mut failures = Vec::new();
    for (job, (result, attempts)) in jobs.iter().zip(results) {
        let note = &kept[job.note];
        let chunk = &note.chunks[job.chunk];
        let file = files.entry(job.note).or_insert_with(|| LanguageLintFile {
            path: note.path.clone(),
            content_hash: content_hash(&note.text),
            languages: Vec::new(),
            note_options: NoteCheckOptionsReport::from(&note.options),
            diagnostics: Vec::new(),
        });
        match result {
            Ok(response) => {
                if let Some(language) = &response.language {
                    if !file.languages.contains(language) {
                        file.languages.push(language.clone());
                    }
                }
                file.diagnostics
                    .extend(diagnostics(note, chunk, &response, config, &dictionary));
            }
            Err(error) => failures.push(LanguageLintFailure {
                path: note.path.clone(),
                start_line: line_column(&note.text, chunk.range.start).0,
                end_line: line_column(&note.text, chunk.range.end).0,
                kind: error.kind,
                message: error.message,
                attempts,
            }),
        }
    }
    let mut files = files
        .into_values()
        .filter(|file| !file.diagnostics.is_empty())
        .collect::<Vec<_>>();
    for file in &mut files {
        file.diagnostics
            .sort_by(|a, b| (a.start, a.end, &a.rule_id).cmp(&(b.start, b.end, &b.rule_id)));
        file.diagnostics.dedup_by(|a, b| a.id == b.id);
        file.languages.sort();
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    skipped.sort_by(|a, b| a.path.cmp(&b.path));
    let diagnostics_count = files.iter().map(|file| file.diagnostics.len()).sum();
    let fixable = files
        .iter()
        .flat_map(|file| &file.diagnostics)
        .filter(|diagnostic| diagnostic.fixable)
        .count();
    Ok(LanguageLintReport {
        profile: request.profile.clone(),
        endpoint: shown_endpoint(endpoint),
        summary: LanguageLintSummary {
            notes: notes.len(),
            checked: kept.len(),
            requests: requests.len(),
            diagnostics: diagnostics_count,
            fixable,
            failed: failures.len(),
            skipped: skipped.len(),
        },
        files,
        failures,
        skipped,
        warnings,
    })
}

fn skip(path: &str, reason: LanguageLintSkipReason) -> LanguageLintSkipped {
    LanguageLintSkipped {
        path: path.to_string(),
        reason,
    }
}

/// The Markdown notes the query selects among those the profile may read,
/// sorted.
fn selected_notes(
    paths: &VaultPaths,
    request: &LanguageLintRequest,
    guard: &ProfilePermissionGuard,
) -> Result<Vec<String>, AppError> {
    let filter = guard.read_filter();
    let mut notes = execute_export_query(
        paths,
        request.query.as_deref(),
        request.query_json.as_deref(),
        Some(&filter),
    )?
    .notes
    .into_iter()
    .map(|note| note.document_path)
    .filter(|path| {
        std::path::Path::new(path)
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
    })
    .collect::<Vec<_>>();
    notes.sort();
    notes.dedup();
    Ok(notes)
}

/// The configured words and those of the dictionary files the profile may
/// read; a missing or unreadable file is a warning.
fn load_dictionary(
    paths: &VaultPaths,
    config: &LanguageCheckConfig,
    guard: &ProfilePermissionGuard,
    warnings: &mut Vec<String>,
) -> BTreeSet<String> {
    let mut words = config
        .dictionary
        .iter()
        .map(|word| word.trim().to_string())
        .filter(|word| !word.is_empty())
        .collect::<BTreeSet<_>>();
    for file in &config.dictionary_files {
        if let Err(error) = guard.check_read_path(file) {
            warnings.push(format!("dictionary file {file} was not read: {error}"));
            continue;
        }
        match std::fs::read_to_string(paths.vault_root().join(file)) {
            Ok(text) => words.extend(parse_dictionary_file(&text)),
            Err(error) => warnings.push(format!("dictionary file {file} was not read: {error}")),
        }
    }
    words
}

fn check_request(config: &LanguageCheckConfig, note: &PreparedNote, chunk: usize) -> CheckRequest {
    let mut disabled_rules = config.disabled_rules.clone();
    extend_unique(&mut disabled_rules, &note.options.disabled_rules);
    let mut disabled_categories = config.disabled_categories.clone();
    extend_unique(&mut disabled_categories, &note.options.disabled_categories);
    CheckRequest {
        data: note.chunks[chunk].data(&note.text),
        language: note
            .options
            .language
            .clone()
            .unwrap_or_else(|| config.language.clone()),
        mother_tongue: config.mother_tongue.clone(),
        preferred_variants: config.preferred_variants.clone(),
        picky: note.options.picky.unwrap_or(config.picky),
        enabled_rules: config.enabled_rules.clone(),
        disabled_rules,
        enabled_categories: config.enabled_categories.clone(),
        disabled_categories,
    }
}

/// Send every request with at most `config.concurrency` in flight,
/// retrying retryable failures `config.retries` times, after the server's
/// `Retry-After` when it sent one and with backoff otherwise. Results come
/// back in request order.
fn run_requests(
    requests: &[CheckRequest],
    config: &LanguageCheckConfig,
    checker: &dyn LanguageChecker,
) -> Vec<JobResult> {
    let results: Vec<Mutex<Option<JobResult>>> =
        requests.iter().map(|_| Mutex::new(None)).collect();
    let next = AtomicUsize::new(0);
    let workers = config.concurrency.clamp(1, requests.len().max(1));
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| loop {
                let index = next.fetch_add(1, Ordering::SeqCst);
                let Some(request) = requests.get(index) else {
                    break;
                };
                let mut attempts = 0;
                let result = loop {
                    attempts += 1;
                    match checker.check(request) {
                        Err(error) if error.retryable() && attempts <= config.retries => {
                            std::thread::sleep(error.retry_after.unwrap_or_else(|| {
                                backoff(u32::try_from(attempts).unwrap_or(u32::MAX))
                            }));
                        }
                        result => break result,
                    }
                };
                *results[index].lock().expect("result slot") = Some((result, attempts));
            });
        }
    });
    results
        .into_iter()
        .map(|slot| {
            slot.into_inner()
                .expect("result slot")
                .expect("every request is sent")
        })
        .collect()
}

#[cfg(feature = "web")]
fn backoff(attempt: u32) -> Duration {
    crate::http_retry::exponential_backoff(attempt)
}

#[cfg(not(feature = "web"))]
fn backoff(attempt: u32) -> Duration {
    Duration::from_millis(100_u64.saturating_mul(1_u64 << attempt.min(4)))
}

/// The diagnostics of one answer: matches mapped to byte ranges, those
/// outside prose, of disabled rules, or of dictionary words dropped.
fn diagnostics(
    note: &PreparedNote,
    chunk: &CheckChunk,
    response: &CheckResponse,
    config: &LanguageCheckConfig,
    dictionary: &BTreeSet<String>,
) -> Vec<LanguageDiagnostic> {
    let disabled_rules = config
        .disabled_rules
        .iter()
        .chain(&note.options.disabled_rules)
        .collect::<BTreeSet<_>>();
    let disabled_categories = config
        .disabled_categories
        .iter()
        .chain(&note.options.disabled_categories)
        .collect::<BTreeSet<_>>();
    let mut found = Vec::new();
    for found_match in &response.matches {
        let Some(range) = chunk.byte_range(&note.text, found_match.offset, found_match.length)
        else {
            continue;
        };
        if range.is_empty()
            || !note.note.is_text_at(range.start)
            || !note.note.is_text_at(range.end - 1)
            || disabled_rules.contains(&found_match.rule_id)
            || disabled_categories.contains(&found_match.category_id)
        {
            continue;
        }
        let text = note.text[range.clone()].to_string();
        let class = diagnostic_class(
            &found_match.category_id,
            &found_match.rule_id,
            found_match.issue_type.as_deref().unwrap_or(""),
        );
        if class == DiagnosticClass::Spelling
            && (dictionary.contains(text.trim())
                || note
                    .options
                    .dictionary
                    .iter()
                    .any(|word| word == text.trim()))
        {
            continue;
        }
        found.push(diagnostic(
            note,
            range,
            text,
            class,
            found_match,
            response,
            config,
        ));
    }
    found
}

fn diagnostic(
    note: &PreparedNote,
    range: Range<usize>,
    text: String,
    class: DiagnosticClass,
    found: &CheckMatch,
    response: &CheckResponse,
    config: &LanguageCheckConfig,
) -> LanguageDiagnostic {
    let (line, column) = line_column(&note.text, range.start);
    LanguageDiagnostic {
        id: diagnostic_id(&note.path, &range, &found.rule_id, &text),
        line,
        column,
        start: range.start,
        end: range.end,
        fixable: note.note.is_text_range(&range),
        text,
        message: found.message.clone(),
        short_message: found
            .short_message
            .clone()
            .filter(|message| !message.is_empty()),
        rule_id: found.rule_id.clone(),
        rule_description: found.rule_description.clone(),
        category_id: found.category_id.clone(),
        class,
        language: response.language.clone(),
        replacements: found
            .replacements
            .iter()
            .take(config.max_replacements)
            .cloned()
            .collect(),
    }
}

/// The LanguageTool `/v2/check` client. Each request is checked against
/// the permission profile's network rules first.
#[cfg(feature = "web")]
pub struct LanguageToolClient {
    pub endpoint: String,
    pub username: Option<String>,
    pub api_key: Option<String>,
    pub timeout: Duration,
    pub user_agent: String,
    pub guard: ProfilePermissionGuard,
}

#[cfg(feature = "web")]
impl LanguageChecker for LanguageToolClient {
    fn check(&self, request: &CheckRequest) -> Result<CheckResponse, CheckError> {
        let url = format!("{}/v2/check", self.endpoint.trim_end_matches('/'));
        self.guard.check_network(&url).map_err(|error| {
            CheckError::new(CheckErrorKind::PermissionDenied, error.to_string())
        })?;
        let mut form: Vec<(&str, String)> = vec![
            ("data", request.data.clone()),
            ("language", request.language.clone()),
            ("enabledOnly", "false".to_string()),
            (
                "level",
                if request.picky { "picky" } else { "default" }.to_string(),
            ),
        ];
        let mut list = |key: &'static str, values: &[String]| {
            if !values.is_empty() {
                form.push((key, values.join(",")));
            }
        };
        list("enabledRules", &request.enabled_rules);
        list("disabledRules", &request.disabled_rules);
        list("enabledCategories", &request.enabled_categories);
        list("disabledCategories", &request.disabled_categories);
        if request.language == "auto" {
            list("preferredVariants", &request.preferred_variants);
        }
        if let Some(mother_tongue) = &request.mother_tongue {
            form.push(("motherTongue", mother_tongue.clone()));
        }
        if let (Some(username), Some(api_key)) = (&self.username, &self.api_key) {
            form.push(("username", username.clone()));
            form.push(("apiKey", api_key.clone()));
        }
        let shown = shown_endpoint(&self.endpoint);
        let client = reqwest::blocking::Client::builder()
            .timeout(self.timeout)
            .connect_timeout(self.timeout)
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(self.user_agent.clone())
            .build()
            .map_err(|_| {
                CheckError::new(
                    CheckErrorKind::Unavailable,
                    "could not build the HTTP client",
                )
            })?;
        let response = client
            .post(&url)
            .header(reqwest::header::ACCEPT, "application/json")
            .form(&form)
            .send()
            .map_err(|error| {
                if error.is_timeout() {
                    CheckError::new(CheckErrorKind::Timeout, format!("{shown} timed out"))
                } else {
                    CheckError::new(
                        CheckErrorKind::Unavailable,
                        format!("{shown} could not be reached"),
                    )
                }
            })?;
        let status = response.status();
        if !status.is_success() {
            let retry_after = crate::http_retry::retry_after_delay(response.headers());
            let body = response.text().unwrap_or_default();
            let detail = body.trim().chars().take(200).collect::<String>();
            let kind = match status.as_u16() {
                401 | 403 => CheckErrorKind::Authentication,
                429 => CheckErrorKind::RateLimited,
                413 => CheckErrorKind::TooLarge,
                500..=599 => CheckErrorKind::Unavailable,
                _ => CheckErrorKind::Rejected,
            };
            let mut error = CheckError::new(
                kind,
                if detail.is_empty() {
                    format!("{shown} answered HTTP {}", status.as_u16())
                } else {
                    format!("{shown} answered HTTP {}: {detail}", status.as_u16())
                },
            );
            error.retry_after = retry_after;
            return Err(error);
        }
        let body = response.text().map_err(|_| {
            CheckError::new(
                CheckErrorKind::Unavailable,
                format!("{shown}: the answer could not be read"),
            )
        })?;
        parse_check_response(&body).map_err(|message| {
            CheckError::new(CheckErrorKind::Malformed, format!("{shown}: {message}"))
        })
    }
}

/// Parse a LanguageTool `/v2/check` answer.
///
/// # Errors
///
/// Describes what is missing or wrong.
pub fn parse_check_response(body: &str) -> Result<CheckResponse, String> {
    #[derive(Deserialize)]
    struct Body {
        language: Option<Language>,
        matches: Vec<Match>,
    }
    /// `code` is the language checked: the detected one for `auto`.
    #[derive(Deserialize)]
    struct Language {
        code: Option<String>,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Match {
        offset: usize,
        length: usize,
        #[serde(default)]
        message: String,
        short_message: Option<String>,
        #[serde(default)]
        replacements: Vec<Replacement>,
        rule: Option<Rule>,
    }
    #[derive(Deserialize)]
    struct Replacement {
        value: Option<String>,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Rule {
        id: Option<String>,
        description: Option<String>,
        issue_type: Option<String>,
        category: Option<Category>,
    }
    #[derive(Deserialize)]
    struct Category {
        id: Option<String>,
    }
    let parsed: Body = serde_json::from_str(body)
        .map_err(|error| format!("the answer is not a LanguageTool response ({error})"))?;
    let language = parsed.language.and_then(|language| language.code);
    Ok(CheckResponse {
        language,
        matches: parsed
            .matches
            .into_iter()
            .map(|found| {
                let rule = found.rule;
                CheckMatch {
                    offset: found.offset,
                    length: found.length,
                    message: found.message,
                    short_message: found.short_message,
                    replacements: found
                        .replacements
                        .into_iter()
                        .filter_map(|replacement| replacement.value)
                        .collect(),
                    rule_id: rule
                        .as_ref()
                        .and_then(|rule| rule.id.clone())
                        .unwrap_or_default(),
                    rule_description: rule.as_ref().and_then(|rule| rule.description.clone()),
                    category_id: rule
                        .as_ref()
                        .and_then(|rule| rule.category.as_ref()?.id.clone())
                        .unwrap_or_default(),
                    issue_type: rule.and_then(|rule| rule.issue_type),
                }
            })
            .collect(),
    })
}

/// One diagnostic to apply, and which replacement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcceptedSuggestion {
    pub id: String,
    /// 1-based index into the diagnostic's replacements; the first when
    /// absent.
    pub replacement: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplySuggestionsRequest {
    /// A report from `vulcan lint language`.
    pub report: LanguageLintReport,
    pub accept: Vec<AcceptedSuggestion>,
    /// Accept every fixable diagnostic's first replacement.
    pub all: bool,
    pub dry_run: bool,
    pub permission_profile: Option<String>,
}

/// An edit that applies (or would, on a dry run).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SuggestionPatch {
    pub id: String,
    pub line: usize,
    pub before: String,
    pub after: String,
    /// The whole line before and after the edit.
    pub line_before: String,
    pub line_after: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SuggestionRejection {
    /// The range no longer reads the diagnostic's text.
    Stale,
    /// The note changed since the report was made.
    Changed,
    /// The note no longer exists.
    Missing,
    /// It overlaps another accepted edit.
    Overlap,
    /// The range touches Markdown syntax.
    NotFixable,
    /// The diagnostic has no such replacement.
    NoReplacement,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RejectedSuggestion {
    pub path: String,
    pub id: String,
    pub line: usize,
    pub reason: SuggestionRejection,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SuggestionFile {
    pub path: String,
    pub patches: Vec<SuggestionPatch>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ApplySuggestionsReport {
    pub dry_run: bool,
    pub applied: usize,
    pub rejected: Vec<RejectedSuggestion>,
    pub files: Vec<SuggestionFile>,
    /// Notes written, or that would be on a dry run.
    pub changed_paths: Vec<String>,
}

/// Apply accepted suggestions from a saved report. Never asks a checker.
///
/// # Errors
///
/// Fails when nothing is accepted, for an id the report does not have, a
/// note the profile may not write, or a note that changed between reading
/// and writing. Stale, changed, overlapping, and unfixable suggestions are
/// reported as rejected and the rest still apply.
pub fn apply_language_suggestions(
    paths: &VaultPaths,
    request: &ApplySuggestionsRequest,
) -> Result<ApplySuggestionsReport, AppError> {
    let guard = permission_guard(paths, request.permission_profile.as_deref())?;
    apply_language_suggestions_with_guard(paths, request, &guard)
}

/// [`apply_language_suggestions`] under a caller's guard.
///
/// # Errors
///
/// As [`apply_language_suggestions`].
#[allow(clippy::too_many_lines)]
pub fn apply_language_suggestions_with_guard(
    paths: &VaultPaths,
    request: &ApplySuggestionsRequest,
    guard: &ProfilePermissionGuard,
) -> Result<ApplySuggestionsReport, AppError> {
    let accepted = accepted_by_file(request)?;
    let mut rejected = Vec::new();
    let mut files = Vec::new();
    let mut changes = Vec::new();
    for (file, picks) in accepted {
        let reject =
            |rejected: &mut Vec<RejectedSuggestion>, diagnostic: &LanguageDiagnostic, reason| {
                rejected.push(RejectedSuggestion {
                    path: file.path.clone(),
                    id: diagnostic.id.clone(),
                    line: diagnostic.line,
                    reason,
                });
            };
        // A report is caller input: never read a note the caller may not.
        guard
            .check_read_path(&file.path)
            .map_err(AppError::operation)?;
        let Ok(text) = std::fs::read_to_string(paths.vault_root().join(&file.path)) else {
            for (diagnostic, _) in &picks {
                reject(&mut rejected, diagnostic, SuggestionRejection::Missing);
            }
            continue;
        };
        if content_hash(&text) != file.content_hash {
            for (diagnostic, _) in &picks {
                reject(&mut rejected, diagnostic, SuggestionRejection::Changed);
            }
            continue;
        }
        let mut edits = Vec::new();
        for (diagnostic, replacement) in &picks {
            if !diagnostic.fixable {
                reject(&mut rejected, diagnostic, SuggestionRejection::NotFixable);
                continue;
            }
            let Some(replacement) = diagnostic.replacements.get(replacement - 1) else {
                reject(
                    &mut rejected,
                    diagnostic,
                    SuggestionRejection::NoReplacement,
                );
                continue;
            };
            edits.push(SuggestionEdit {
                id: diagnostic.id.clone(),
                start: diagnostic.start,
                end: diagnostic.end,
                expected: diagnostic.text.clone(),
                replacement: replacement.clone(),
            });
        }
        let plan = plan_suggestion_edits(&text, &edits);
        let by_id = picks
            .iter()
            .map(|(diagnostic, _)| (diagnostic.id.as_str(), *diagnostic))
            .collect::<BTreeMap<_, _>>();
        for (edit, why) in &plan.rejected {
            reject(
                &mut rejected,
                by_id[edit.id.as_str()],
                match why {
                    EditRejection::Stale => SuggestionRejection::Stale,
                    EditRejection::Overlap => SuggestionRejection::Overlap,
                },
            );
        }
        if plan.applied.is_empty() {
            continue;
        }
        guard
            .check_write_path(&file.path)
            .map_err(AppError::operation)?;
        files.push(SuggestionFile {
            path: file.path.clone(),
            patches: plan
                .applied
                .iter()
                .map(|edit| patch(&text, edit, by_id[edit.id.as_str()].line))
                .collect(),
        });
        changes.push(OrdinaryWriteChange {
            path: file.path.clone(),
            before: Some(text.clone()),
            after: Some(plan.text),
        });
    }
    if !changes.is_empty() {
        apply_planned_note_write(
            paths,
            &PlannedNoteWrite::new(&changes, request.permission_profile.as_deref())
                .dry_run(request.dry_run)
                .verbosity(Verbosity::Quiet)
                .rewrite_journal(),
        )?;
    }
    rejected.sort_by(|a, b| (&a.path, a.line, &a.id).cmp(&(&b.path, b.line, &b.id)));
    Ok(ApplySuggestionsReport {
        dry_run: request.dry_run,
        applied: files.iter().map(|file| file.patches.len()).sum(),
        rejected,
        changed_paths: files.iter().map(|file| file.path.clone()).collect(),
        files,
    })
}

type AcceptedFile<'a> = (&'a LanguageLintFile, Vec<(&'a LanguageDiagnostic, usize)>);

/// The accepted diagnostics grouped by note, in report order.
fn accepted_by_file(request: &ApplySuggestionsRequest) -> Result<Vec<AcceptedFile<'_>>, AppError> {
    if request.accept.is_empty() && !request.all {
        return Err(AppError::operation(
            "accept suggestions with --accept <id>[=<n>] or --all",
        ));
    }
    let mut wanted: BTreeMap<&str, usize> = BTreeMap::new();
    for accepted in &request.accept {
        if accepted.replacement == Some(0) {
            return Err(AppError::operation(format!(
                "replacement numbers start at 1 (in `{}=0`)",
                accepted.id
            )));
        }
        wanted.insert(accepted.id.as_str(), accepted.replacement.unwrap_or(1));
    }
    let known = request
        .report
        .files
        .iter()
        .flat_map(|file| &file.diagnostics)
        .map(|diagnostic| diagnostic.id.as_str())
        .collect::<BTreeSet<_>>();
    if let Some(unknown) = wanted.keys().find(|id| !known.contains(*id)) {
        return Err(AppError::operation(format!(
            "the report has no diagnostic `{unknown}`"
        )));
    }
    Ok(request
        .report
        .files
        .iter()
        .filter_map(|file| {
            let picks = file
                .diagnostics
                .iter()
                .filter_map(|diagnostic| match wanted.get(diagnostic.id.as_str()) {
                    Some(replacement) => Some((diagnostic, *replacement)),
                    None if request.all && diagnostic.fixable => Some((diagnostic, 1)),
                    None => None,
                })
                .collect::<Vec<_>>();
            (!picks.is_empty()).then_some((file, picks))
        })
        .collect())
}

fn patch(source: &str, edit: &SuggestionEdit, line: usize) -> SuggestionPatch {
    let line_start = source[..edit.start]
        .rfind('\n')
        .map_or(0, |index| index + 1);
    let line_end = source[edit.end..]
        .find('\n')
        .map_or(source.len(), |index| edit.end + index);
    let line_before = &source[line_start..line_end];
    let line_after = format!(
        "{}{}{}",
        &source[line_start..edit.start],
        edit.replacement,
        &source[edit.end..line_end]
    );
    SuggestionPatch {
        id: edit.id.clone(),
        line,
        before: edit.expected.clone(),
        after: edit.replacement.clone(),
        line_before: line_before.trim_end_matches('\r').to_string(),
        line_after: line_after.trim_end_matches('\r').to_string(),
    }
}

#[cfg(test)]
mod tests;
