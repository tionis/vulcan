//! A device-local log of synchronization failures.
//!
//! Alerts and retained job status are short-lived: a notification carries only
//! a summary, and the daemon keeps its jobs in memory. This log keeps the
//! error text of every failed, conflicted, or paused sync on disk, bounded to
//! the most recent [`MAX_RECORDS`], so `vulcan sync failures` can say what went
//! wrong after a restart or long after the notification arrived. Both the
//! daemon and direct `vulcan sync run` (and the Termux jobs that call it)
//! append to it.
//!
//! The file lives in the user state directory, never in a vault, and holds
//! error text with credentials redacted ([`redact_error_text`]).

use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use vulcan_sync::SyncErrorCategory;

/// Records kept after compaction.
pub const MAX_RECORDS: usize = 500;
/// Characters a [`summarize_error`] summary keeps.
pub const SUMMARY_LIMIT: usize = 240;
/// Characters of error text a [`CurrentSyncFailure`] carries: enough for the
/// classifier's hint after Git's message.
const CURRENT_ERROR_LIMIT: usize = 1200;
/// Size at which the log is compacted to its newest [`MAX_RECORDS`].
const COMPACT_BYTES: u64 = 1024 * 1024;
/// Characters of error text one record keeps.
const MESSAGE_LIMIT: usize = 8 * 1024;
const LOG_DIRECTORY: &str = "sync";
const LOG_FILE: &str = "failures.jsonl";

/// Which process ran the failing sync.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncFailureOrigin {
    /// A job the daemon ran.
    Daemon,
    /// `vulcan sync run` in a terminal, script, or Termux job.
    Direct,
}

/// One failed, conflicted, or paused synchronization.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncFailureRecord {
    /// When it was recorded, RFC 3339 in UTC.
    pub recorded_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wiki_id: Option<String>,
    pub vault: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_id: Option<String>,
    pub origin: SyncFailureOrigin,
    /// `failed`, `conflicted`, or `paused`.
    pub outcome: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<SyncErrorCategory>,
    pub retryable: bool,
    /// For a paused sync: the typed reason and its detail, so the log never
    /// shows a bare code.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pause: Option<vulcan_sync::SyncStatusPause>,
    /// The error text, redacted and bounded.
    pub message: String,
}

impl SyncFailureRecord {
    /// A record stamped now, with `message` redacted and bounded.
    #[must_use]
    pub fn new(
        origin: SyncFailureOrigin,
        outcome: impl Into<String>,
        vault: impl Into<PathBuf>,
        message: &str,
    ) -> Self {
        Self {
            recorded_at: jiff::Timestamp::now()
                .strftime("%Y-%m-%dT%H:%M:%SZ")
                .to_string(),
            wiki_id: None,
            vault: vault.into(),
            job_id: None,
            origin,
            outcome: outcome.into(),
            category: None,
            retryable: false,
            pause: None,
            message: truncate_chars(&redact_error_text(message), MESSAGE_LIMIT),
        }
    }

    #[must_use]
    pub fn with_wiki(mut self, wiki_id: Option<&str>) -> Self {
        self.wiki_id = wiki_id.map(str::to_string);
        self
    }

    #[must_use]
    pub fn with_job(mut self, job_id: Option<&str>) -> Self {
        self.job_id = job_id.map(str::to_string);
        self
    }

    #[must_use]
    pub fn with_category(mut self, category: Option<SyncErrorCategory>, retryable: bool) -> Self {
        self.category = category;
        self.retryable = retryable;
        self
    }

    #[must_use]
    pub fn with_pause(mut self, pause: Option<&vulcan_sync::SyncStatusPause>) -> Self {
        self.pause = pause.map(|pause| vulcan_sync::SyncStatusPause {
            detail: pause.detail.as_deref().map(redact_error_text),
            ..pause.clone()
        });
        self
    }

    /// The one-line summary notifications show.
    #[must_use]
    pub fn summary(&self) -> String {
        summarize_error(&self.message, Some(&self.vault))
    }
}

/// The append-only failure log file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncFailureLog {
    path: PathBuf,
}

impl SyncFailureLog {
    /// The log in this user's Vulcan state directory.
    #[must_use]
    pub fn user_default() -> Option<Self> {
        vulcan_core::vulcan_user_state_dir().map(|root| Self::in_state_root(&root))
    }

    /// The log under a Vulcan state directory (`<root>/sync/failures.jsonl`).
    #[must_use]
    pub fn in_state_root(root: &Path) -> Self {
        Self::at(root.join(LOG_DIRECTORY).join(LOG_FILE))
    }

    #[must_use]
    pub fn at(path: PathBuf) -> Self {
        Self { path }
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Appends one record, compacting the log once it grows past its bound.
    ///
    /// # Errors
    ///
    /// Returns an I/O error when the state directory or file cannot be written.
    pub fn record(&self, record: &SyncFailureRecord) -> io::Result<()> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut line = serde_json::to_string(record).map_err(io::Error::other)?;
        line.push('\n');
        let mut options = OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        // One write per record keeps concurrent appends from the daemon and a
        // direct run from interleaving.
        options.open(&self.path)?.write_all(line.as_bytes())?;
        if fs::metadata(&self.path)?.len() > COMPACT_BYTES {
            self.compact()?;
        }
        Ok(())
    }

    /// Every readable record, oldest first. A missing log is empty; lines
    /// that do not parse are skipped.
    ///
    /// # Errors
    ///
    /// Returns an I/O error when the log exists but cannot be read.
    pub fn read(&self) -> io::Result<Vec<SyncFailureRecord>> {
        let file = match fs::File::open(&self.path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error),
        };
        let mut records = Vec::new();
        for line in BufReader::new(file).lines() {
            if let Ok(record) = serde_json::from_str(&line?) {
                records.push(record);
            }
        }
        Ok(records)
    }

    fn compact(&self) -> io::Result<()> {
        let records = self.read()?;
        let keep = &records[records.len().saturating_sub(MAX_RECORDS)..];
        let mut contents = String::new();
        for record in keep {
            contents.push_str(&serde_json::to_string(record).map_err(io::Error::other)?);
            contents.push('\n');
        }
        let temporary = self.path.with_extension("jsonl.tmp");
        fs::write(&temporary, contents)?;
        fs::rename(temporary, &self.path)
    }
}

/// A vault whose most recent synchronization on this device failed: what
/// agents see in `status`, `sync_status` and write results, so a failing sync
/// is reported instead of discovered through stale notes or timeouts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CurrentSyncFailure {
    /// Always `failing`.
    pub state: &'static str,
    /// The first of the latest run of failures with this same error.
    pub since: String,
    /// The most recent failure.
    pub last_failure_at: String,
    /// How many failures with this error were recorded in a row.
    pub failures: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub category: Option<SyncErrorCategory>,
    /// Whether waiting may fix it; false means a configuration, credential
    /// or repository change is needed.
    pub retryable: bool,
    /// The error, with any hint the classifier added.
    pub error: String,
    /// What follows for writes on this vault.
    pub consequence: &'static str,
}

impl CurrentSyncFailure {
    /// One line for a tool result.
    #[must_use]
    pub fn warning(&self) -> String {
        format!(
            "synchronization of this vault has been failing since {} ({} time{}): {}. {}",
            self.since,
            self.failures,
            if self.failures == 1 { "" } else { "s" },
            self.error,
            self.consequence
        )
    }
}

/// The current failure of the vault at `vault_root`, if its latest sync on
/// this device failed; `None` when it succeeded or never ran. Reads this
/// user's attempt records and failure log.
#[must_use]
pub fn current_sync_failure(vault_root: &Path) -> Option<CurrentSyncFailure> {
    let store = crate::sync_state::SyncStateStore::user_default().ok()?;
    let canonical = vault_root.canonicalize().ok();
    let attempt = [Some(vault_root.to_path_buf()), canonical.clone()]
        .into_iter()
        .flatten()
        .find_map(|root| {
            store
                .last_attempt(&crate::sync_state::repository_state_key(&root))
                .ok()
                .flatten()
        })?;
    if attempt.succeeded {
        return None;
    }
    let records = SyncFailureLog::user_default()?.read().ok()?;
    current_failure_in(&records, vault_root, canonical.as_deref())
}

/// [`current_sync_failure`] over `records` (oldest first), once the latest
/// attempt is known to have failed.
#[must_use]
pub fn current_failure_in(
    records: &[SyncFailureRecord],
    vault_root: &Path,
    canonical: Option<&Path>,
) -> Option<CurrentSyncFailure> {
    let matches = |record: &&SyncFailureRecord| {
        record.vault == vault_root
            || canonical.is_some_and(|canonical| {
                record.vault == canonical
                    || record
                        .vault
                        .canonicalize()
                        .is_ok_and(|recorded| recorded == canonical)
            })
    };
    let mut ours = records.iter().rev().filter(matches);
    let latest = ours.next()?;
    let summary = latest.summary();
    let mut since = latest;
    let mut failures = 1;
    for record in ours {
        if record.summary() != summary {
            break;
        }
        since = record;
        failures += 1;
    }
    Some(CurrentSyncFailure {
        state: "failing",
        since: since.recorded_at.clone(),
        last_failure_at: latest.recorded_at.clone(),
        failures,
        category: latest.category,
        retryable: latest.retryable,
        error: truncate_chars(
            &latest
                .message
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" "),
            CURRENT_ERROR_LIMIT,
        ),
        consequence: "Notes here are readable, but changes made on other devices are not \
                      arriving and writes made here stay on this device until it works again",
    })
}

/// Appends to the user's failure log, returning a warning to report instead
/// of failing the sync whose outcome is being recorded.
#[must_use]
pub fn record_sync_failure(record: &SyncFailureRecord) -> Option<String> {
    let log = SyncFailureLog::user_default()?;
    log.record(record).err().map(|error| {
        format!(
            "could not record the sync failure in {}: {error}",
            log.path().display()
        )
    })
}

static URL_USERINFO: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b([a-z][a-z0-9+.-]*://)([^/\s@:]+)(:[^/\s@]*)?@").expect("valid regex")
});
static URL_QUERY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\b(https?://[^\s?#]+)[?#][^\s]*").expect("valid regex"));
static KNOWN_TOKENS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"\b(?:gh[pousr]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}|glpat-[A-Za-z0-9_-]{20,}|xox[abprs]-[A-Za-z0-9-]{10,}|sk-[A-Za-z0-9_-]{20,})",
    )
    .expect("valid regex")
});
static ASSIGNED_SECRETS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?i)\b(bearer\s+|(?:access[_-]?token|token|password|passwd|secret|api[_-]?key)\s*[=:]\s*)[^\s'",;]+"#,
    )
    .expect("valid regex")
});

/// Removes credentials error text can carry: URL user info (the whole of it
/// for HTTP, which is where tokens go, and the password elsewhere), URL query
/// strings and fragments, well-known token formats, and `token=…`-style or
/// `Bearer …` values.
#[must_use]
pub fn redact_error_text(text: &str) -> String {
    let text = URL_USERINFO.replace_all(text, |captures: &regex::Captures<'_>| {
        let scheme = &captures[1];
        if scheme.to_ascii_lowercase().starts_with("http") {
            format!("{scheme}***@")
        } else if captures.get(3).is_some() {
            format!("{scheme}{}:***@", &captures[2])
        } else {
            captures[0].to_string()
        }
    });
    let text = URL_QUERY.replace_all(&text, "$1?***");
    let text = KNOWN_TOKENS.replace_all(&text, "***");
    ASSIGNED_SECRETS.replace_all(&text, "$1***").into_owned()
}

/// One line for a notification: the redacted error with the vault path
/// shortened, source-snippet lines (`131 | key = …`, carets) dropped,
/// whitespace collapsed, and at most [`SUMMARY_LIMIT`] characters.
#[must_use]
pub fn summarize_error(text: &str, vault: Option<&Path>) -> String {
    let mut text = redact_error_text(text);
    if let Some(vault) = vault
        .and_then(Path::to_str)
        .filter(|vault| !vault.is_empty())
    {
        text = text.replace(&format!("{vault}/"), "");
    }
    if let Some(home) = std::env::var_os("HOME").and_then(|home| home.into_string().ok()) {
        if !home.is_empty() {
            text = text.replace(&home, "~");
        }
    }
    let joined = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !is_snippet_line(line))
        .collect::<Vec<_>>()
        .join(" ");
    let collapsed = joined.split_whitespace().collect::<Vec<_>>().join(" ");
    truncate_chars(&collapsed, SUMMARY_LIMIT)
}

/// A line of a quoted source snippet, as TOML and YAML parse errors print.
fn is_snippet_line(line: &str) -> bool {
    let rest = line.trim_start_matches(|character: char| character.is_ascii_digit());
    rest.trim_start().starts_with('|')
        || line
            .chars()
            .all(|character| matches!(character, '^' | '~' | '-' | ' '))
}

fn truncate_chars(text: &str, limit: usize) -> String {
    match text.char_indices().nth(limit) {
        Some((cut, _)) => format!("{}…", text[..cut].trim_end()),
        None => text.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redaction_removes_url_credentials_queries_and_tokens() {
        let text = "fatal: unable to access 'https://x-access-token:ghs_abcdefghijklmnopqrstuvwxyz0123@github.com/o/r.git/?token=1': \
                    ssh://git:hunter2@host/r.git ssh://git@host/r.git Authorization: Bearer abc.def \
                    password=swordfish glpat-ABCDEFGHIJKLMNOPQRSTUV";
        let redacted = redact_error_text(text);
        for secret in [
            "ghs_",
            "hunter2",
            "abc.def",
            "swordfish",
            "glpat-",
            "token=1",
        ] {
            assert!(!redacted.contains(secret), "{secret} leaked: {redacted}");
        }
        assert!(redacted.contains("https://***@github.com/o/r.git/?***"));
        assert!(redacted.contains("ssh://git:***@host"));
        assert!(redacted.contains("ssh://git@host/r.git"), "{redacted}");
        assert!(redact_error_text("the token expired").contains("token expired"));
    }

    #[test]
    fn summaries_drop_snippets_and_shorten_the_vault_path() {
        let vault = Path::new("/srv/wikis/saga");
        let message = "cannot synchronize with malformed configuration at /srv/wikis/saga/.vulcan/config.toml: \
                       failed to parse Vulcan config: TOML parse error at line 131, column 1\n    |\n131 | shared_bindings = true\n    | ^^^^^^^^^^^^^^^\nunknown field `shared_bindings`, expected one of `base_url`";
        let summary = summarize_error(message, Some(vault));
        assert_eq!(
            summary,
            "cannot synchronize with malformed configuration at .vulcan/config.toml: failed to parse Vulcan config: TOML parse error at line 131, column 1 unknown field `shared_bindings`, expected one of `base_url`"
        );
        let long = "x".repeat(SUMMARY_LIMIT + 10);
        let summary = summarize_error(&long, None);
        assert_eq!(summary.chars().count(), SUMMARY_LIMIT + 1);
        assert!(summary.ends_with('…'));
    }

    #[test]
    fn the_log_appends_reads_and_compacts() {
        let temporary = tempfile::tempdir().expect("temporary directory");
        let log = SyncFailureLog::in_state_root(temporary.path());
        assert!(log.read().expect("empty log").is_empty());
        let record = SyncFailureRecord::new(
            SyncFailureOrigin::Daemon,
            "failed",
            "/srv/wikis/saga",
            "push to https://user:pw@example.com/r.git failed",
        )
        .with_wiki(Some("saga"))
        .with_job(Some("job-1"))
        .with_category(Some(SyncErrorCategory::Network), true);
        log.record(&record).expect("record");
        let records = log.read().expect("records");
        assert_eq!(records, vec![record.clone()]);
        assert!(!records[0].message.contains("pw@"));
        assert!(log.path().ends_with("sync/failures.jsonl"));

        fs::write(log.path(), "not json\n").expect("corrupt line");
        log.record(&record).expect("record after a corrupt line");
        assert_eq!(log.read().expect("records").len(), 1);

        let line = serde_json::to_string(&record).expect("json") + "\n";
        let copies = usize::try_from(COMPACT_BYTES).expect("small") / line.len() + 2;
        fs::write(log.path(), line.repeat(copies)).expect("large log");
        log.record(&record).expect("compacting record");
        assert_eq!(log.read().expect("records").len(), MAX_RECORDS);
    }

    #[test]
    fn the_current_failure_is_the_latest_run_of_one_error() {
        let record = |at: &str, vault: &str, message: &str| SyncFailureRecord {
            recorded_at: at.to_string(),
            ..SyncFailureRecord::new(SyncFailureOrigin::Daemon, "failed", vault, message)
                .with_category(Some(SyncErrorCategory::Configuration), false)
        };
        let missing = "Git failed to fetch the live sync ref (exit code 128): Forgejo: Cannot \
                       find repository: eric/grim; the remote repository was not found";
        let records = vec![
            record("2026-12-05T22:00:00Z", "/srv/vaults/grimoire", "offline"),
            record("2026-12-05T23:44:49Z", "/srv/vaults/grimoire", missing),
            record("2026-12-05T23:45:00Z", "/srv/vaults/mimir", "other"),
            record("2026-12-05T23:46:49Z", "/srv/vaults/grimoire", missing),
        ];
        let failure =
            current_failure_in(&records, Path::new("/srv/vaults/grimoire"), None).expect("failing");
        assert_eq!(failure.since, "2026-12-05T23:44:49Z");
        assert_eq!(failure.last_failure_at, "2026-12-05T23:46:49Z");
        assert_eq!(failure.failures, 2);
        assert!(!failure.retryable);
        assert!(failure.error.contains("Cannot find repository: eric/grim"));
        assert!(failure.error.contains("was not found"));
        let warning = failure.warning();
        assert!(
            warning.contains("failing since 2026-12-05T23:44:49Z (2 times)"),
            "{warning}"
        );
        assert!(warning.contains("stay on this device"), "{warning}");

        assert!(current_failure_in(&records, Path::new("/srv/vaults/saga"), None).is_none());
    }
}
