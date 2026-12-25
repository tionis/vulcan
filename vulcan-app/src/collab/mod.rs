//! Web co-editing: several people (and agents) edit one note at once in the
//! web app over Yjs, while the `.md` file stays canonical and receives the
//! shared text through the ordinary note-write workflow. The contract is
//! `docs/design/web-coediting.md`.
//!
//! Everything here is synchronous and transport-free: [`doc`] is the shared
//! document ([`doc::CollabDoc`]), [`diff`] finds and merges changes by whole
//! lines, [`validate`] checks untrusted updates before they are applied,
//! [`protocol`] holds the frames and the epoch gate, [`awareness`] rewrites
//! presence, and [`host`] is the per-note state machine
//! ([`host::CollabHost`]) that flushes, merges outside writes and rechecks
//! authority. [`vault`] connects the host to a real vault. The
//! daemon (`vulcan-daemon::collab_ws`) only moves frames between sockets and
//! one actor thread per document.

pub mod awareness;
pub mod diff;
pub mod doc;
pub mod host;
mod lib0;
pub mod log;
pub mod protocol;
pub mod validate;
pub mod vault;

#[cfg(test)]
mod tests;

use std::time::Duration;

/// The numbers co-editing runs by: limits (design §10) and timings (§5.3,
/// §6.2, §6.3, §8.1). The defaults are the design's; this struct is the one
/// place they are decided, so each can become a `[web]` setting
/// (open question Q5) without touching the host.
#[derive(Debug, Clone, PartialEq)]
pub struct CollabSettings {
    /// Text per document (`[web] collab_max_note_bytes`).
    pub max_note_bytes: usize,
    /// The encoded document may grow to this many times the text cap.
    pub encoded_factor: usize,
    pub max_connections_per_document: usize,
    pub max_connections_per_principal: usize,
    /// One WebSocket message.
    pub max_message_bytes: usize,
    pub updates_per_second: f64,
    pub bytes_per_second: f64,
    /// How long a connection may exceed the incoming rates before it is
    /// closed.
    pub burst: Duration,
    pub awareness_per_second: f64,
    /// A flush is due this long after the last change...
    pub quiet: Duration,
    /// ...and at most this long after the first unflushed change.
    pub max_unflushed: Duration,
    /// The grace after the last `edit` connection left before the
    /// commit-bearing flush.
    pub leave_grace: Duration,
    pub stat_every: Duration,
    pub hash_every: Duration,
    pub recheck_every: Duration,
    pub ack_every: Duration,
    pub ping_every: Duration,
    /// The server closes a connection silent this long.
    pub silence_close: Duration,
    pub refused_retry: Duration,
    pub stale_immediate_retries: u32,
    pub backoff_start: Duration,
    pub backoff_max: Duration,
}

impl Default for CollabSettings {
    fn default() -> Self {
        Self {
            max_note_bytes: 1 << 20,
            encoded_factor: 8,
            max_connections_per_document: 32,
            max_connections_per_principal: 16,
            max_message_bytes: 1 << 20,
            updates_per_second: 200.0,
            bytes_per_second: f64::from(4_u32 << 20),
            burst: Duration::from_secs(2),
            awareness_per_second: 20.0,
            quiet: Duration::from_secs(2),
            max_unflushed: Duration::from_secs(30),
            leave_grace: Duration::from_secs(5),
            stat_every: Duration::from_millis(250),
            hash_every: Duration::from_secs(2),
            recheck_every: Duration::from_secs(5),
            ack_every: Duration::from_millis(250),
            ping_every: Duration::from_secs(10),
            silence_close: Duration::from_secs(45),
            refused_retry: Duration::from_secs(60),
            stale_immediate_retries: 3,
            backoff_start: Duration::from_secs(1),
            backoff_max: Duration::from_secs(60),
        }
    }
}

impl CollabSettings {
    /// The encoded-document cap.
    #[must_use]
    pub fn max_encoded_bytes(&self) -> usize {
        self.max_note_bytes.saturating_mul(self.encoded_factor)
    }
}
