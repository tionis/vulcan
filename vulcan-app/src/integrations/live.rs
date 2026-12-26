//! Live documents: one vault note held in step with one remote document
//! over a realtime connection, for any connector that offers one.
//!
//! A connector implements [`LiveDocument`] (the remote side: its text, a
//! three-way merge that sends local edits, and its events). [`LiveText`]
//! keeps a local copy of the note (a file, or an editor buffer) and the
//! remote document converging: local edits are sent as a merge from the
//! text the copy was last known to share with the remote, so an edit is
//! never sent twice and a remote edit the copy has not taken yet is never
//! mistaken for a local deletion.
//!
//! Two hosts drive it: [`run_file_session`] edits the vault file itself (a
//! `vulcan hedgedoc share` in a terminal or the daemon), and `vulcan lsp`
//! edits the open buffer while a note is open in an editor. Both claim the
//! note in [`super::sessions`] first, so routes leave it alone and only one
//! host holds it.

use super::sessions::SessionClaim;
use crate::AppError;
use serde::Serialize;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use vulcan_core::paths::{secure_read, secure_write_atomic};
use vulcan_core::VaultPaths;

/// The error code a cancelled (aborted) session reports.
pub const CANCELLED: &str = "cancelled";

/// How often a file session looks at the file and its stop requests.
const TICK: Duration = Duration::from_millis(200);
/// The longest the index may lag behind remote edits a file session wrote.
const SCAN_EVERY: Duration = Duration::from_secs(2);
/// How long a stopping session waits for the remote to acknowledge edits.
pub const FLUSH_TIMEOUT: Duration = Duration::from_secs(5);

/// The result of sending local edits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveMerge {
    /// The remote text once the edits are applied.
    pub text: String,
    /// Whether others' edits since the base were kept beside them.
    pub merged_others: bool,
}

/// What a remote document reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteEvent {
    /// Others edited the document; read [`LiveDocument::text`].
    Changed,
    /// The connection dropped; the document reconnects on its own.
    Disconnected { message: String },
    /// Reconnected and caught up.
    Resynced,
}

/// The remote side of a live session, implemented per connector.
pub trait LiveDocument: Send {
    /// The connector's name, such as `hedgedoc`.
    fn connector(&self) -> &'static str;
    /// The remote document's URL.
    fn remote_url(&self) -> &str;
    /// The remote text as this session knows it.
    fn text(&self) -> &str;
    /// The remote revision, for reports.
    fn revision(&self) -> u64;
    /// Splits a note's Markdown into the part kept locally (such as
    /// frontmatter) and the part this document syncs.
    fn split<'a>(&self, markdown: &'a str) -> (&'a str, &'a str) {
        ("", markdown)
    }
    /// Sends the edits that turn `base` into `local`, applied on top of the
    /// remote text (which may have moved on since `base`).
    ///
    /// # Errors
    ///
    /// When the session has stopped or may not edit.
    fn merge(&mut self, base: &str, local: &str) -> Result<LiveMerge, AppError>;
    /// Replaces the remote text.
    ///
    /// # Errors
    ///
    /// When the session has stopped or may not edit.
    fn replace(&mut self, text: &str) -> Result<(), AppError>;
    /// The next event, or `None` when `deadline` passes first.
    ///
    /// # Errors
    ///
    /// When the session stopped: [`CANCELLED`] after an abort, else the
    /// connector's error.
    fn next_event(&mut self, deadline: Instant) -> Result<Option<RemoteEvent>, AppError>;
    /// Waits until the remote acknowledged every edit sent.
    ///
    /// # Errors
    ///
    /// As [`LiveDocument::next_event`], or on timeout.
    fn flush(&mut self, timeout: Duration) -> Result<(), AppError>;
    /// Records `text` as what the note at `path` and the remote agree on,
    /// so the connector's routes compare later changes against it.
    ///
    /// # Errors
    ///
    /// `state_locked` while a route run holds the state (try again later);
    /// I/O errors.
    fn record_agreed(&self, paths: &VaultPaths, path: &str, text: &str) -> Result<(), AppError>;
}

/// A connected document and the text its routes last agreed on for the
/// note, if any.
pub struct LiveOpen {
    pub document: Box<dyn LiveDocument>,
    pub agreed: Option<String>,
}

/// Ends a session from another thread: `stop` lets it send its last edits
/// first, `abort` drops the connection at once.
#[derive(Clone, Default)]
pub struct LiveStop {
    stop: Arc<AtomicBool>,
    started: Arc<AtomicBool>,
    aborted: Arc<AtomicBool>,
    cancel: Arc<Mutex<Option<CancelFn>>>,
}

type CancelFn = Box<dyn Fn() + Send + Sync>;

impl std::fmt::Debug for LiveStop {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("LiveStop")
            .field("stop", &self.requested())
            .finish_non_exhaustive()
    }
}

impl LiveStop {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Stops after sending pending edits (or at once while still connecting).
    pub fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
        if !self.started.load(Ordering::SeqCst) {
            self.cancel();
        }
    }

    /// Drops the connection without waiting for acknowledgments.
    pub fn abort(&self) {
        self.stop.store(true, Ordering::SeqCst);
        self.cancel();
    }

    /// Whether `stop` or `abort` was called.
    #[must_use]
    pub fn requested(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }

    /// Called by a connector while it connects: `cancel` interrupts the
    /// connection. It runs at once when the session was already aborted.
    pub fn on_cancel(&self, cancel: impl Fn() + Send + Sync + 'static) {
        let mut slot = self.cancel.lock().unwrap_or_else(PoisonError::into_inner);
        if self.aborted.load(Ordering::SeqCst) {
            cancel();
        }
        *slot = Some(Box::new(cancel));
    }

    /// Marks the session connected: from now on `stop` waits for the last
    /// edits to be acknowledged.
    pub fn started(&self) {
        self.started.store(true, Ordering::SeqCst);
    }

    fn cancel(&self) {
        let slot = self.cancel.lock().unwrap_or_else(PoisonError::into_inner);
        self.aborted.store(true, Ordering::SeqCst);
        if let Some(cancel) = slot.as_ref() {
            cancel();
        }
    }
}

/// A change [`LiveText::sync`] made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveUpdate {
    /// The text the local copy should now hold.
    pub text: String,
    /// Local edits were sent.
    pub sent: bool,
    /// The local copy must change to `text` (others' edits arrived).
    pub received: bool,
}

/// Keeps a local copy and a remote document converging.
///
/// `base` is the text the local copy was last known to share with the
/// remote: either the copy as last sent (the remote has every edit in it)
/// or a remote text the copy confirmed it took ([`LiveText::applied`]).
///
/// It is generic over the document so a host that owns a concrete document
/// (co-editing's `CollabDoc`) can still reach it; connectors use the default
/// `dyn LiveDocument`.
pub struct LiveText<D: LiveDocument + ?Sized = dyn LiveDocument> {
    document: Box<D>,
    base: String,
}

impl<D: LiveDocument + ?Sized> LiveText<D> {
    /// Resumes from `base`, a text the local copy and the document are known
    /// to share, without [`Self::start`]'s empty-side rule: every difference
    /// is merged from `base`, so an emptied side never wins unmerged.
    pub fn with_base(document: Box<D>, base: impl Into<String>) -> Self {
        Self {
            document,
            base: base.into(),
        }
    }

    /// Starts from the local copy `local`: equal texts, or an empty side,
    /// take the other; two different texts merge from `agreed`; without it
    /// they are refused. Returns the text the local copy should hold.
    ///
    /// # Errors
    ///
    /// `conflict` for two different texts never synced; the document's
    /// errors.
    pub fn start(
        mut document: Box<D>,
        local: &str,
        agreed: Option<&str>,
        path: &str,
    ) -> Result<(Self, String), AppError> {
        let remote = document.text().to_string();
        let shared = if local == remote || local.is_empty() {
            remote
        } else if remote.is_empty() {
            document.replace(local)?;
            local.to_string()
        } else if let Some(agreed) = agreed {
            document.merge(agreed, local)?.text
        } else {
            return Err(AppError::operation_with_code(
                "conflict",
                format!(
                    "`{path}` and its remote document hold different texts and have never been synced; run the note's route first, or empty one side"
                ),
            ));
        };
        Ok((
            Self {
                document,
                base: local.to_string(),
            },
            shared,
        ))
    }

    /// The text the local copy shares with the remote.
    #[must_use]
    pub fn base(&self) -> &str {
        &self.base
    }

    #[must_use]
    pub fn document(&self) -> &D {
        self.document.as_ref()
    }

    pub fn document_mut(&mut self) -> &mut D {
        self.document.as_mut()
    }

    /// Brings the remote and the local copy (holding `local`) together:
    /// sends local edits since the base, and reports the text the copy
    /// should hold when others' edits arrived. `None` when both sides
    /// already hold the base.
    ///
    /// # Errors
    ///
    /// The document's errors.
    pub fn sync(&mut self, local: &str) -> Result<Option<LiveUpdate>, AppError> {
        let (text, sent) = if local == self.base {
            if self.document.text() == self.base {
                return Ok(None);
            }
            (self.document.text().to_string(), false)
        } else {
            let merge = self.document.merge(&self.base, local)?;
            self.base = local.to_string();
            (merge.text, true)
        };
        let received = text != local;
        Ok(Some(LiveUpdate {
            text,
            sent,
            received,
        }))
    }

    /// The local copy now holds `text`, a remote text from [`Self::sync`]
    /// or [`Self::start`].
    pub fn applied(&mut self, text: &str) {
        self.base = text.to_string();
    }
}

/// What a file session reports as it runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum ShareEvent {
    /// Connected and reconciled; both sides hold the same text.
    Started {
        path: String,
        note_url: String,
        revision: u64,
    },
    /// Remote edits were written into the note (merged with local edits
    /// made meanwhile when `merged` is set).
    Pulled { revision: u64, merged: bool },
    /// A save of the note was sent (and others' concurrent edits written
    /// back into it when `merged` is set).
    Pushed { revision: u64, merged: bool },
    /// The connection dropped; the session reconnects on its own.
    Disconnected { message: String },
    /// Reconnected and caught up.
    Resynced { revision: u64 },
}

/// How a file session ended.
#[derive(Debug, Clone, Serialize)]
pub struct ShareSummary {
    pub path: String,
    pub note_url: String,
    pub pulled: usize,
    pub pushed: usize,
    /// `stopped` (asked to), or `aborted`.
    pub ended: String,
}

#[must_use]
pub fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
        })
}

/// Holds a live session on the vault file `path` until `stop` is used, a
/// stop request arrives, or the session fails. The file stays Vulcan's to
/// write: remote edits are written under the vault write lock, and only
/// while the file still holds what the session last wrote; a local change
/// made meanwhile is merged first, keeping both. A save of the file becomes
/// one merge from the last synced text.
///
/// # Errors
///
/// `conflict` when the file and the remote hold different texts with no
/// agreed text to merge from; `local_changed` when the note is moved or
/// deleted; the document's errors.
pub fn run_file_session(
    paths: &VaultPaths,
    path: &str,
    open: LiveOpen,
    claim: &SessionClaim,
    stop: &LiveStop,
    on_event: &mut dyn FnMut(&ShareEvent),
) -> Result<ShareSummary, AppError> {
    let summary = ShareSummary {
        path: path.to_string(),
        note_url: open.document.remote_url().to_string(),
        pulled: 0,
        pushed: 0,
        ended: "stopped".into(),
    };
    let mut file = LiveFile {
        paths,
        path: path.to_string(),
        last_hash: String::new(),
        dirty: false,
        last_scan: Instant::now(),
        summary,
    };
    let result = file.run(open, stop, claim, on_event);
    file.scan_now();
    result.map(|()| file.summary)
}

struct LiveFile<'a> {
    paths: &'a VaultPaths,
    path: String,
    /// The file's hash when the session last read or wrote it.
    last_hash: String,
    /// Written since the last index refresh.
    dirty: bool,
    last_scan: Instant,
    summary: ShareSummary,
}

impl LiveFile<'_> {
    fn run(
        &mut self,
        open: LiveOpen,
        stop: &LiveStop,
        claim: &SessionClaim,
        on_event: &mut dyn FnMut(&ShareEvent),
    ) -> Result<(), AppError> {
        let mut live = self.start(open)?;
        on_event(&ShareEvent::Started {
            path: self.summary.path.clone(),
            note_url: self.summary.note_url.clone(),
            revision: live.document().revision(),
        });
        loop {
            if stop.requested() || claim.stop_requested() {
                // A save made just before the stop is the last edit: send
                // it (merged from the base, as at any tick) before letting
                // go, rather than leave it for the next session to merge.
                let flushed = self.sync(&mut live, true).and_then(|update| {
                    if let Some(update) = update.filter(|update| update.sent) {
                        on_event(&ShareEvent::Pushed {
                            revision: live.document().revision(),
                            merged: update.received,
                        });
                    }
                    live.document_mut().flush(FLUSH_TIMEOUT)
                });
                return match flushed {
                    Err(error) if error.code() == Some(CANCELLED) => {
                        self.summary.ended = "aborted".into();
                        Ok(())
                    }
                    Err(error) => Err(error),
                    Ok(()) => {
                        let base = live.base().to_string();
                        let _ = live.document().record_agreed(self.paths, &self.path, &base);
                        Ok(())
                    }
                };
            }
            match live.document_mut().next_event(Instant::now() + TICK) {
                Ok(Some(RemoteEvent::Changed)) => {
                    if let Some(update) = self.sync(&mut live, false)? {
                        on_event(&ShareEvent::Pulled {
                            revision: live.document().revision(),
                            merged: update.sent,
                        });
                    }
                }
                Ok(Some(RemoteEvent::Resynced)) => {
                    self.sync(&mut live, false)?;
                    on_event(&ShareEvent::Resynced {
                        revision: live.document().revision(),
                    });
                }
                Ok(Some(RemoteEvent::Disconnected { message })) => {
                    on_event(&ShareEvent::Disconnected { message });
                }
                Ok(None) => {
                    if let Some(update) = self.sync(&mut live, true)? {
                        on_event(&ShareEvent::Pushed {
                            revision: live.document().revision(),
                            merged: update.received,
                        });
                    }
                    self.scan_if_due();
                }
                Err(error) if error.code() == Some(CANCELLED) => {
                    self.summary.ended = "aborted".into();
                    return Ok(());
                }
                Err(error) => return Err(error),
            }
        }
    }

    /// Reconciles the file with the remote and records the result as
    /// agreed.
    fn start(&mut self, open: LiveOpen) -> Result<LiveText, AppError> {
        let _lock = self.write_lock()?;
        let markdown = self.read()?;
        let (head, body) = open.document.split(&markdown);
        let (head, body) = (head.to_string(), body.to_string());
        let (mut live, shared) =
            LiveText::start(open.document, &body, open.agreed.as_deref(), &self.path)?;
        self.write(&head, &body, &shared)?;
        live.applied(&shared);
        let _ = live
            .document()
            .record_agreed(self.paths, &self.path, &shared);
        Ok(live)
    }

    /// Brings the file and the remote together. With `only_if_saved`, does
    /// nothing unless the file changed since the session last read it.
    fn sync(
        &mut self,
        live: &mut LiveText,
        only_if_saved: bool,
    ) -> Result<Option<LiveUpdate>, AppError> {
        if only_if_saved && self.read_hash()? == self.last_hash {
            return Ok(None);
        }
        let _lock = self.write_lock()?;
        let markdown = self.read()?;
        let (head, body) = live.document().split(&markdown);
        let (head, body) = (head.to_string(), body.to_string());
        let Some(update) = live.sync(&body)? else {
            return Ok(None);
        };
        if update.received {
            self.write(&head, &body, &update.text)?;
            live.applied(&update.text);
            self.summary.pulled += 1;
        }
        if update.sent {
            self.summary.pushed += 1;
        }
        Ok(Some(update))
    }

    fn write_lock(&self) -> Result<vulcan_core::write_lock::WriteLockGuard, AppError> {
        vulcan_core::write_lock::acquire_write_lock(self.paths).map_err(AppError::operation)
    }

    fn read_bytes(&self) -> Result<Vec<u8>, AppError> {
        secure_read(self.paths.vault_root(), Path::new(&self.path)).map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                AppError::operation_with_code(
                    "local_changed",
                    format!(
                        "`{}` was moved or deleted; the live session stopped",
                        self.path
                    ),
                )
            } else {
                AppError::operation(format!("failed to read `{}`: {error}", self.path))
            }
        })
    }

    fn read_hash(&self) -> Result<String, AppError> {
        Ok(blake3::hash(&self.read_bytes()?).to_hex().to_string())
    }

    /// The file's Markdown, recording its hash.
    fn read(&mut self) -> Result<String, AppError> {
        let bytes = self.read_bytes()?;
        self.last_hash = blake3::hash(&bytes).to_hex().to_string();
        String::from_utf8(bytes)
            .map_err(|_| AppError::operation(format!("`{}` is not UTF-8", self.path)))
    }

    /// Replaces the synced part `old` with `new` (keeping `head`), under the
    /// write lock the caller holds.
    fn write(&mut self, head: &str, old: &str, new: &str) -> Result<(), AppError> {
        if old == new {
            return Ok(());
        }
        let file = format!("{head}{new}");
        secure_write_atomic(
            self.paths.vault_root(),
            Path::new(&self.path),
            file.as_bytes(),
        )
        .map_err(|error| {
            AppError::operation(format!("failed to write `{}`: {error}", self.path))
        })?;
        self.last_hash = blake3::hash(file.as_bytes()).to_hex().to_string();
        self.dirty = true;
        Ok(())
    }

    fn scan_if_due(&mut self) {
        if self.dirty && self.last_scan.elapsed() >= SCAN_EVERY {
            self.scan_now();
        }
    }

    fn scan_now(&mut self) {
        if self.dirty {
            // The index is rebuildable; a failed refresh only delays it.
            let _ = vulcan_core::scan_vault(self.paths, vulcan_core::ScanMode::Incremental);
            self.dirty = false;
            self.last_scan = Instant::now();
        }
    }
}

/// A connected document and the claim on its note.
pub struct BoundSession {
    pub open: LiveOpen,
    pub claim: SessionClaim,
}

/// Connects the live document the note `path` is bound to, claiming the
/// note for `holder` (an editor passes `editor`): `markdown` is the note's
/// current text, which may be newer than the file. `None` when no connector
/// offers a live document for it (no binding, no profile serving its
/// server, a build without network support), or when `stop` was used while
/// connecting.
///
/// # Errors
///
/// When the binding is unusable (malformed, two remote documents), the
/// permissions do not allow writing the note, another session holds it
/// (`state_locked`), or connecting fails.
#[cfg_attr(not(feature = "web"), allow(unused_variables))]
pub fn open_bound(
    paths: &VaultPaths,
    path: &str,
    markdown: &str,
    permissions: Option<&str>,
    holder: &str,
    stop: &LiveStop,
) -> Result<Option<BoundSession>, AppError> {
    #[cfg(feature = "web")]
    {
        crate::hedgedoc::live::open_bound(paths, path, markdown, permissions, holder, stop)
    }
    #[cfg(not(feature = "web"))]
    {
        Ok(None)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A remote document in memory: `remote_edit` plays another writer,
    /// seen once `next_event` reports it.
    #[derive(Clone, Default)]
    pub(crate) struct MemoryDocument {
        pub(crate) state: Arc<Mutex<MemoryState>>,
        view: String,
    }

    #[derive(Default)]
    pub(crate) struct MemoryState {
        pub(crate) text: String,
        pub(crate) changed: bool,
        pub(crate) sent: usize,
        pub(crate) agreed: Option<String>,
    }

    impl MemoryDocument {
        pub(crate) fn new(text: &str) -> Self {
            let document = Self {
                view: text.to_string(),
                ..Self::default()
            };
            document.state.lock().unwrap().text = text.to_string();
            document
        }

        pub(crate) fn remote_edit(&self, text: &str) {
            let mut state = self.state.lock().unwrap();
            state.text = text.to_string();
            state.changed = true;
        }

        pub(crate) fn text_now(&self) -> String {
            self.state.lock().unwrap().text.clone()
        }
    }

    impl LiveDocument for MemoryDocument {
        fn connector(&self) -> &'static str {
            "memory"
        }
        fn remote_url(&self) -> &'static str {
            "memory://doc"
        }
        fn text(&self) -> &str {
            &self.view
        }
        fn revision(&self) -> u64 {
            0
        }
        fn merge(&mut self, base: &str, local: &str) -> Result<LiveMerge, AppError> {
            let mut state = self.state.lock().unwrap();
            let merge = hedgesync_core::merge::merge(base, local, &state.text)
                .map_err(|error| AppError::operation(error.to_string()))?;
            state.text.clone_from(&merge.text);
            state.sent += 1;
            self.view.clone_from(&merge.text);
            Ok(LiveMerge {
                text: merge.text,
                merged_others: merge.merged_others,
            })
        }
        fn replace(&mut self, text: &str) -> Result<(), AppError> {
            let mut state = self.state.lock().unwrap();
            state.text = text.to_string();
            state.sent += 1;
            self.view = text.to_string();
            Ok(())
        }
        fn next_event(&mut self, deadline: Instant) -> Result<Option<RemoteEvent>, AppError> {
            loop {
                {
                    let mut state = self.state.lock().unwrap();
                    if std::mem::take(&mut state.changed) {
                        self.view.clone_from(&state.text);
                        return Ok(Some(RemoteEvent::Changed));
                    }
                }
                if Instant::now() >= deadline {
                    return Ok(None);
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        fn flush(&mut self, _timeout: Duration) -> Result<(), AppError> {
            Ok(())
        }
        fn record_agreed(
            &self,
            _paths: &VaultPaths,
            _path: &str,
            text: &str,
        ) -> Result<(), AppError> {
            self.state.lock().unwrap().agreed = Some(text.to_string());
            Ok(())
        }
    }

    #[test]
    fn start_takes_the_non_empty_side_merges_from_agreed_text_and_refuses_otherwise() {
        let remote = MemoryDocument::new("theirs\n");
        let (_, shared) = LiveText::start(Box::new(remote.clone()), "", None, "a.md").unwrap();
        assert_eq!(shared, "theirs\n");

        let empty = MemoryDocument::new("");
        let (_, shared) = LiveText::start(Box::new(empty.clone()), "mine\n", None, "a.md").unwrap();
        assert_eq!(
            (shared.as_str(), empty.text_now().as_str()),
            ("mine\n", "mine\n")
        );

        let refused = LiveText::start(Box::new(remote.clone()), "mine\n", None, "a.md")
            .err()
            .unwrap();
        assert_eq!(refused.code(), Some("conflict"));

        let both = MemoryDocument::new("one\ntwo\nTHREE\n");
        let (_, shared) = LiveText::start(
            Box::new(both.clone()),
            "ONE\ntwo\nthree\n",
            Some("one\ntwo\nthree\n"),
            "a.md",
        )
        .unwrap();
        assert_eq!(shared, "ONE\ntwo\nTHREE\n");
        assert_eq!(both.text_now(), "ONE\ntwo\nTHREE\n");
    }

    #[test]
    fn edits_are_sent_once_and_remote_edits_a_copy_has_not_taken_are_not_undone() {
        let remote = MemoryDocument::new("a\nb\nc\n");
        let (mut live, shared) =
            LiveText::start(Box::new(remote.clone()), "a\nb\nc\n", None, "a.md").unwrap();
        live.applied(&shared);
        assert_eq!(live.sync("a\nb\nc\n").unwrap(), None);

        // Another writer edits; the copy has not changed: take theirs.
        remote.remote_edit("a\nb\nc\nd\n");
        let event = live.document_mut().next_event(Instant::now()).unwrap();
        assert_eq!(event, Some(RemoteEvent::Changed));
        let update = live.sync("a\nb\nc\n").unwrap().unwrap();
        assert_eq!(
            (update.text.as_str(), update.sent, update.received),
            ("a\nb\nc\nd\n", false, true)
        );
        // The copy could not take it (an editor typed meanwhile) and has a
        // local edit: only that edit is sent, and their line survives.
        let update = live.sync("A\nb\nc\n").unwrap().unwrap();
        assert_eq!(
            (update.text.as_str(), update.sent, update.received),
            ("A\nb\nc\nd\n", true, true)
        );
        assert_eq!(remote.text_now(), "A\nb\nc\nd\n");
        // Asking again before the copy took it sends nothing twice.
        let sent = remote.state.lock().unwrap().sent;
        let update = live.sync("A\nb\nc\n").unwrap().unwrap();
        assert_eq!((update.sent, update.received), (false, true));
        assert_eq!(remote.state.lock().unwrap().sent, sent);
        live.applied(&update.text);
        assert_eq!(live.sync("A\nb\nc\nd\n").unwrap(), None);
        assert_eq!(remote.text_now(), "A\nb\nc\nd\n");
    }

    #[test]
    fn stop_runs_the_cancel_hook_while_connecting_and_abort_always() {
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let stop = LiveStop::new();
        let counter = Arc::clone(&calls);
        stop.on_cancel(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        });
        stop.stop();
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        let started = LiveStop::new();
        let counter = Arc::clone(&calls);
        started.on_cancel(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        });
        started.started();
        started.stop();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        started.abort();
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        // A hook registered after an abort runs at once.
        let aborted = LiveStop::new();
        aborted.abort();
        let counter = Arc::clone(&calls);
        aborted.on_cancel(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        });
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }
}
