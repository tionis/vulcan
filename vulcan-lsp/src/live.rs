//! Live sessions on open buffers (`docs/specs/editor-integration.md`,
//! "Live sessions").
//!
//! When a note bound to a live remote document (a HedgeDoc note a profile
//! serves) is opened, a session thread connects it and holds the note:
//! buffer edits are sent as they arrive, and others' edits are merged into
//! the buffer through versioned `workspace/applyEdit` requests, never
//! written to disk. Saving stays the user's: each save records the saved
//! text as what the note's routes compare against. Closing the buffer sends
//! the last edits and lets go of the note.
//!
//! A buffer edit and a remote edit can cross: the server asks for an edit
//! against version `v` while the user's next keystroke makes `v + 1`. An
//! edit counts as taken only when the client said so and (for clients not
//! known to refuse stale edits) the buffer then holds exactly the expected
//! text; otherwise the session assumes it was not, so others' text is never
//! mistaken for a local deletion. The cost of guessing wrong that way is a
//! repeated passage, never a lost one.

use crate::convert;
use crate::mutations::ClientChannel;
use crossbeam_channel::{unbounded, Receiver, Sender, TryRecvError};
use lsp_types as lsp;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use vulcan_app::integrations::live::{
    open_bound, BoundSession, LiveStop, LiveText, RemoteEvent, CANCELLED, FLUSH_TIMEOUT,
};
use vulcan_app::AppError;
use vulcan_core::editor::{LineIndex, PositionEncoding};
use vulcan_core::VaultPaths;

/// The notification reporting a session's state to the client.
pub(crate) const STATUS_NOTIFICATION: &str = "vulcan/liveSession";
/// How long a session waits for remote events before looking at the buffer.
const TICK: Duration = Duration::from_millis(100);
/// How long the buffer must go unchanged before others' edits are merged
/// into it: an edit and a keystroke crossing costs a refused edit (and an
/// error message in Helix), or, in a client that applies edits without
/// checking versions (yegappan/lsp), text in the wrong place.
pub(crate) const TYPING_PAUSE: Duration = Duration::from_millis(300);
/// How long an unconfirmed edit waits for the buffer to show it.
const CONFIRM_WAIT: Duration = Duration::from_secs(2);
/// How long the client may take to answer an edit; an unanswered one
/// counts as refused.
const APPLY_WAIT: Duration = Duration::from_secs(10);
/// Edits refused in a row before the session gives up.
const MAX_REFUSALS: u32 = 50;

/// What the main loop tells a session.
enum Inbox {
    /// The buffer changed.
    Changed { version: i32, text: String },
    /// The buffer was saved.
    Saved,
}

/// How a client reports `workspace/applyEdit` for a stale version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EditTrust {
    /// It answers `applied: false` (the Vulcan Neovim plugin promises this).
    Checked,
    /// It may answer `applied: true` without applying (Neovim's default),
    /// or apply a stale edit at its old positions (yegappan/lsp).
    Unchecked,
    /// It takes live edits as `vulcan/liveEdit` requests, which carry the
    /// SHA-256 of the text they were computed for, and applies one only
    /// while its buffer still holds that text (vulcan.vim does: Vim's own
    /// `workspace/applyEdit` handler cannot be replaced, and a buffer's
    /// version moves on saves the server never hears about).
    Request,
}

struct Handle {
    inbox: Sender<Inbox>,
    stop: LiveStop,
    thread: std::thread::JoinHandle<()>,
}

/// The sessions this server holds, one per open bound note.
pub(crate) struct LiveHost {
    paths: VaultPaths,
    permissions: Option<String>,
    client: Arc<ClientChannel>,
    encoding: PositionEncoding,
    trust: EditTrust,
    typing_pause: Duration,
    /// Whether sessions start when bound notes are opened.
    pub(crate) automatic: bool,
    /// Whether the client can apply versioned edits at all.
    supported: bool,
    sessions: HashMap<String, Handle>,
    /// Sessions told to stop, joined when the server exits.
    ending: Vec<Handle>,
}

impl LiveHost {
    // Each argument is one plain setting of the host.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        paths: VaultPaths,
        permissions: Option<String>,
        client: Arc<ClientChannel>,
        encoding: PositionEncoding,
        trust: EditTrust,
        typing_pause: Duration,
        automatic: bool,
        supported: bool,
    ) -> Self {
        Self {
            paths,
            permissions,
            client,
            encoding,
            trust,
            typing_pause,
            automatic,
            supported,
            sessions: HashMap::new(),
            ending: Vec::new(),
        }
    }

    /// A note was opened: start its session when sessions start on their
    /// own.
    pub(crate) fn opened(&mut self, path: &str, uri: &lsp::Uri, version: i32, text: &str) {
        if self.automatic {
            self.start(path, uri, version, text, false);
        }
    }

    /// Starts a session on an open note. `explicit` reports a note with no
    /// live binding, which an automatic start passes over silently.
    pub(crate) fn start(
        &mut self,
        path: &str,
        uri: &lsp::Uri,
        version: i32,
        text: &str,
        explicit: bool,
    ) {
        self.reap();
        if self.sessions.contains_key(path) {
            return;
        }
        if !self.supported {
            if explicit {
                status(
                    &self.client,
                    uri,
                    path,
                    "failed",
                    None,
                    Some("live sessions need an editor that applies versioned workspace edits"),
                );
            }
            return;
        }
        let (inbox, receiver) = unbounded();
        let stop = LiveStop::new();
        let session = Session {
            paths: self.paths.clone(),
            path: path.to_string(),
            uri: uri.clone(),
            permissions: self.permissions.clone(),
            client: Arc::clone(&self.client),
            encoding: self.encoding,
            trust: self.trust,
            typing_pause: self.typing_pause,
            inbox: receiver,
            stop: stop.clone(),
            version,
            text: text.to_string(),
            saved: false,
            explicit,
            typed: Instant::now(),
        };
        let thread = std::thread::Builder::new()
            .name("vulcan-lsp-live".to_string())
            .spawn(move || session.run())
            .expect("live session thread should spawn");
        self.sessions.insert(
            path.to_string(),
            Handle {
                inbox,
                stop,
                thread,
            },
        );
    }

    pub(crate) fn changed(&mut self, path: &str, version: i32, text: &str) {
        if let Some(handle) = self.sessions.get(path) {
            let _ = handle.inbox.send(Inbox::Changed {
                version,
                text: text.to_string(),
            });
        }
    }

    pub(crate) fn saved(&mut self, path: &str) {
        if let Some(handle) = self.sessions.get(path) {
            let _ = handle.inbox.send(Inbox::Saved);
        }
    }

    /// The buffer closed (or the note moved): send the last edits and let
    /// go. Returns whether a session was held.
    pub(crate) fn stop(&mut self, path: &str) -> bool {
        let Some(handle) = self.sessions.remove(path) else {
            return false;
        };
        handle.stop.stop();
        self.ending.push(handle);
        self.reap();
        true
    }

    /// The paths with a session thread running.
    pub(crate) fn held(&mut self) -> Vec<String> {
        self.reap();
        let mut paths = self.sessions.keys().cloned().collect::<Vec<_>>();
        paths.sort();
        paths
    }

    /// Stops every session and waits for each to send its last edits.
    pub(crate) fn stop_all(&mut self) {
        for (_, handle) in self.sessions.drain() {
            handle.stop.stop();
            self.ending.push(handle);
        }
        for handle in self.ending.drain(..) {
            let _ = handle.thread.join();
        }
    }

    /// Forgets sessions whose threads ended.
    fn reap(&mut self) {
        self.sessions
            .retain(|_, handle| !handle.thread.is_finished());
        let (done, running): (Vec<_>, Vec<_>) = self
            .ending
            .drain(..)
            .partition(|handle| handle.thread.is_finished());
        self.ending = running;
        for handle in done {
            let _ = handle.thread.join();
        }
    }
}

fn status(
    client: &ClientChannel,
    uri: &lsp::Uri,
    path: &str,
    state: &str,
    remote: Option<&str>,
    message: Option<&str>,
) {
    client.notify(
        STATUS_NOTIFICATION,
        json!({
            "uri": uri.as_str(),
            "path": path,
            "state": state,
            "remoteUrl": remote,
            "message": message,
        }),
    );
}

/// An edit sent to the client and not yet seen in the buffer.
struct Pending {
    /// The buffer's whole text once the edit is taken.
    expected: String,
    /// The synced part of it, to record as taken.
    target: String,
    /// When to stop waiting for the buffer to show it.
    until: Instant,
}

/// One session, on its own thread.
struct Session {
    paths: VaultPaths,
    path: String,
    uri: lsp::Uri,
    permissions: Option<String>,
    client: Arc<ClientChannel>,
    encoding: PositionEncoding,
    trust: EditTrust,
    /// How long typing must pause before others' edits are merged.
    typing_pause: Duration,
    inbox: Receiver<Inbox>,
    stop: LiveStop,
    /// The buffer as last reported.
    version: i32,
    text: String,
    /// A save not yet recorded.
    saved: bool,
    explicit: bool,
    /// When the buffer last changed.
    typed: Instant,
}

impl Session {
    fn run(mut self) {
        if self.explicit {
            status(
                &self.client,
                &self.uri,
                &self.path,
                "connecting",
                None,
                None,
            );
        }
        let bound = match open_bound(
            &self.paths,
            &self.path,
            &self.text,
            self.permissions.as_deref(),
            "editor",
            &self.stop,
        ) {
            Ok(Some(bound)) => bound,
            // An automatic start on a note without a live binding says
            // nothing: most notes have none.
            Ok(None) if !self.explicit => return,
            Ok(None) if self.stop.requested() => {
                status(&self.client, &self.uri, &self.path, "stopped", None, None);
                return;
            }
            Ok(None) => {
                let message = "the note is not bound to a live document a profile serves";
                status(
                    &self.client,
                    &self.uri,
                    &self.path,
                    "failed",
                    None,
                    Some(message),
                );
                return;
            }
            Err(error) => {
                self.failed(&error, None);
                return;
            }
        };
        let remote = bound.open.document.remote_url().to_string();
        match self.hold(bound) {
            Ok(()) => status(
                &self.client,
                &self.uri,
                &self.path,
                "stopped",
                Some(&remote),
                None,
            ),
            Err(error) if error.code() == Some(CANCELLED) => status(
                &self.client,
                &self.uri,
                &self.path,
                "stopped",
                Some(&remote),
                None,
            ),
            Err(error) => self.failed(&error, Some(&remote)),
        }
    }

    fn failed(&self, error: &AppError, remote: Option<&str>) {
        let message = format!("Live session on {}: {error}", self.path);
        status(
            &self.client,
            &self.uri,
            &self.path,
            "failed",
            remote,
            Some(&error.to_string()),
        );
        self.client
            .show_message(lsp::MessageType::WARNING, &message);
    }

    fn hold(&mut self, bound: BoundSession) -> Result<(), AppError> {
        let BoundSession { open, claim } = bound;
        self.drain(&mut None);
        let (head, body) = split(open.document.as_ref(), &self.text);
        let (mut live, shared) =
            LiveText::start(open.document, &body, open.agreed.as_deref(), &self.path)?;
        let remote = live.document().remote_url().to_string();
        let mut pending = None;
        let mut refusals = 0;
        if shared != body {
            self.apply(&mut live, &head, &shared, &mut pending, &mut refusals);
        }
        self.record(&live);
        status(
            &self.client,
            &self.uri,
            &self.path,
            "live",
            Some(&remote),
            None,
        );
        loop {
            if self.stop.requested() || claim.stop_requested() {
                // Keystrokes reported just before the stop are the last
                // edits: send them (merged from the base, so an edit the
                // buffer never showed is not undone) before letting go.
                if let Some(target) = self.drain(&mut pending) {
                    live.applied(&target);
                }
                let (_, body) = split(live.document(), &self.text);
                let flushed = live
                    .sync(&body)
                    .and_then(|_| live.document_mut().flush(FLUSH_TIMEOUT));
                return match flushed {
                    Err(error) if error.code() == Some(CANCELLED) => Ok(()),
                    other => other,
                };
            }
            match live.document_mut().next_event(Instant::now() + TICK)? {
                Some(RemoteEvent::Disconnected { message }) => {
                    status(
                        &self.client,
                        &self.uri,
                        &self.path,
                        "disconnected",
                        Some(&remote),
                        Some(&message),
                    );
                }
                Some(RemoteEvent::Resynced) => {
                    status(
                        &self.client,
                        &self.uri,
                        &self.path,
                        "live",
                        Some(&remote),
                        None,
                    );
                }
                Some(RemoteEvent::Changed) | None => {}
            }
            if let Some(target) = self.drain(&mut pending) {
                live.applied(&target);
            }
            if let Some(waiting) = &pending {
                if Instant::now() < waiting.until {
                    // Wait for the buffer to show the edit before sending
                    // anything computed from it.
                    continue;
                }
                pending = None;
            }
            let (head, body) = split(live.document(), &self.text);
            if let Some(update) = live.sync(&body)? {
                // Others' edits wait for a pause in typing; the next tick
                // finds them again (the buffer still differs from them).
                if update.received && self.typed.elapsed() >= self.typing_pause {
                    self.apply(&mut live, &head, &update.text, &mut pending, &mut refusals);
                }
            }
            if refusals >= MAX_REFUSALS {
                return Err(AppError::operation(
                    "the editor kept refusing edits; the live session stopped",
                ));
            }
            if self.saved {
                self.record(&live);
            }
        }
    }

    /// Takes what the main loop sent. Returns the synced text of a pending
    /// edit the buffer now shows; the first buffer report after an edit
    /// settles it either way.
    fn drain(&mut self, pending: &mut Option<Pending>) -> Option<String> {
        let mut confirmed = None;
        loop {
            match self.inbox.try_recv() {
                Ok(Inbox::Changed { version, text }) => {
                    self.version = version;
                    self.text = text;
                    self.typed = Instant::now();
                    if let Some(waiting) = pending.take() {
                        if self.text == waiting.expected {
                            confirmed = Some(waiting.target);
                        }
                    }
                }
                Ok(Inbox::Saved) => self.saved = true,
                Err(TryRecvError::Empty) => return confirmed,
                // The server is gone: stop as if asked to.
                Err(TryRecvError::Disconnected) => {
                    self.stop.stop();
                    return confirmed;
                }
            }
        }
    }

    /// Asks the client to turn the buffer's synced part into `target`.
    fn apply(
        &mut self,
        live: &mut LiveText,
        head: &str,
        target: &str,
        pending: &mut Option<Pending>,
        refusals: &mut u32,
    ) {
        let expected = format!("{head}{target}");
        let edit = text_edit(&self.text, &expected, self.encoding);
        let mut params = json!({
            "label": "Live session",
            "edit": { "documentChanges": [{
                "textDocument": { "uri": self.uri.as_str(), "version": self.version },
                "edits": [edit],
            }]},
        });
        let method = if self.trust == EditTrust::Request {
            params["base"] = Value::String(sha256_hex(&self.text));
            "vulcan/liveEdit"
        } else {
            "workspace/applyEdit"
        };
        let response = self.client.call_within(method, params, APPLY_WAIT);
        let applied = response
            .and_then(|response| response.response_result.ok())
            .is_some_and(|result| result["applied"] == Value::Bool(true));
        if !applied {
            *refusals += 1;
            return;
        }
        *refusals = 0;
        match self.trust {
            EditTrust::Checked | EditTrust::Request => {
                live.applied(target);
                // The buffer's own report follows; until then, assume it.
                self.text = expected;
            }
            EditTrust::Unchecked => {
                *pending = Some(Pending {
                    expected,
                    target: target.to_string(),
                    until: Instant::now() + CONFIRM_WAIT,
                });
            }
        }
    }

    /// Records the note as agreed when the file holds what the remote has
    /// (at the start, and after each save).
    fn record(&mut self, live: &LiveText) {
        let Ok(bytes) = vulcan_core::paths::secure_read(
            self.paths.vault_root(),
            std::path::Path::new(&self.path),
        ) else {
            self.saved = false;
            return;
        };
        let Ok(markdown) = String::from_utf8(bytes) else {
            self.saved = false;
            return;
        };
        let (_, body) = split(live.document(), &markdown);
        if body != live.base() {
            self.saved = false;
            return;
        }
        // A route run holding its state is waited out: try on later ticks.
        self.saved = matches!(
            live.document().record_agreed(&self.paths, &self.path, &body),
            Err(error) if error.code() == Some("state_locked")
        );
    }
}

/// Lowercase hex SHA-256 of `text`, as Vim's `sha256()` gives it.
fn sha256_hex(text: &str) -> String {
    use sha2::Digest;
    use std::fmt::Write;
    sha2::Sha256::digest(text.as_bytes())
        .iter()
        .fold(String::with_capacity(64), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        })
}

/// The part of `markdown` kept locally and the part the document syncs.
fn split(
    document: &dyn vulcan_app::integrations::live::LiveDocument,
    markdown: &str,
) -> (String, String) {
    let (head, body) = document.split(markdown);
    (head.to_string(), body.to_string())
}

/// One edit replacing what differs between `old` and `new`.
fn text_edit(old: &str, new: &str, encoding: PositionEncoding) -> Value {
    // With both texts ending in a newline, leave it out: then no position
    // lies past the last line, which yegappan/lsp cannot edit at (it reads
    // no lines there and gives up), although appending lands there.
    let (old, new) = match (old.strip_suffix('\n'), new.strip_suffix('\n')) {
        (Some(old), Some(new)) => (old, new),
        _ => (old, new),
    };
    let mut prefix = old
        .bytes()
        .zip(new.bytes())
        .take_while(|(left, right)| left == right)
        .count();
    while !old.is_char_boundary(prefix) || !new.is_char_boundary(prefix) {
        prefix -= 1;
    }
    let mut suffix = old[prefix..]
        .bytes()
        .rev()
        .zip(new[prefix..].bytes().rev())
        .take_while(|(left, right)| left == right)
        .count();
    while !old.is_char_boundary(old.len() - suffix) || !new.is_char_boundary(new.len() - suffix) {
        suffix -= 1;
    }
    let index = LineIndex::new(old);
    let start = index.position(old, prefix, encoding);
    let end = index.position(old, old.len() - suffix, encoding);
    json!({
        "range": {
            "start": convert::lsp_position(start),
            "end": convert::lsp_position(end),
        },
        "newText": &new[prefix..new.len() - suffix],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edit(old: &str, new: &str) -> (u32, u32, u32, u32, String) {
        // UTF-8 positions are byte offsets, which `apply` relies on.
        let edit = text_edit(old, new, PositionEncoding::Utf8);
        let number = |pointer: &str| {
            u32::try_from(edit.pointer(pointer).unwrap().as_u64().unwrap()).unwrap()
        };
        (
            number("/range/start/line"),
            number("/range/start/character"),
            number("/range/end/line"),
            number("/range/end/character"),
            edit["newText"].as_str().unwrap().to_string(),
        )
    }

    fn apply(old: &str, new: &str) -> String {
        let (start_line, start_character, end_line, end_character, text) = edit(old, new);
        let offset = |line: u32, character: u32| {
            let start: usize = old
                .split_inclusive('\n')
                .take(line as usize)
                .map(str::len)
                .sum();
            start + character as usize
        };
        let mut result = old.to_string();
        result.replace_range(
            offset(start_line, start_character)..offset(end_line, end_character),
            &text,
        );
        result
    }

    #[test]
    fn edits_stay_inside_the_last_line_when_both_texts_end_in_a_newline() {
        // Appending a line: anchored at the end of the last line rather than
        // past it.
        assert_eq!(edit("a\n", "a\nb\n"), (0, 1, 0, 1, "\nb".to_string()));
        assert_eq!(edit("a\nb\n", "a\n"), (0, 1, 1, 1, String::new()));
        assert_eq!(edit("x\n", "y\n"), (0, 0, 0, 1, "y".to_string()));
        // Without a final newline on either side positions are unchanged.
        assert_eq!(edit("", "a\n"), (0, 0, 0, 0, "a\n".to_string()));
        assert_eq!(edit("a\n", "a"), (0, 1, 1, 0, String::new()));
        for (old, new) in [
            ("a\n", "a\nb\n"),
            ("---\nx: 1\n---\n", "---\nx: 1\n---\nremote\n"),
            ("a\nb\nc\n", "a\nc\n"),
            ("\n", "\n\n"),
            ("é\n", "éa\n"),
            ("a", "a\n"),
            ("a\n", ""),
        ] {
            assert_eq!(apply(old, new), new, "{old:?} -> {new:?}");
        }
    }
}
