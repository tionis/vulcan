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
//! authority. [`log`] keeps each epoch's update log and the epoch index, and
//! [`recovery`] brings documents back from their logs after a crash or
//! parking and keeps what cannot reach the file as recovery records.
//! [`vault`] connects the host to a real vault, and [`service`] runs one
//! actor thread per open document for a listener. The daemon
//! (`vulcan-daemon::collab_ws`) only moves frames between sockets and the
//! service.

pub mod awareness;
pub mod diff;
pub mod doc;
pub mod doctor;
pub mod host;
mod lib0;
pub mod log;
pub mod moves;
pub mod protocol;
pub mod recovery;
pub mod renames;
pub mod service;
pub mod validate;
pub mod vault;

#[cfg(test)]
mod recovery_tests;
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
    /// Live documents per vault (`[web] collab_max_documents`).
    pub max_documents: usize,
    /// Collab connections per listener process
    /// (`[web] collab_max_connections`).
    pub max_connections: usize,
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
    /// The update log is synced at most this often; acknowledgments and
    /// broadcasts wait for it (design §6.6).
    pub log_sync_every: Duration,
    /// A log is compacted after this many records.
    pub compact_every: usize,
    /// A flushed document nobody is connected to parks after this long.
    pub park_after: Duration,
    /// A parked epoch is kept this long (`[web] collab_park_hours`).
    pub park_retention: Duration,
    /// An unflushed document becomes a recovery record after this long.
    pub unflushed_retention: Duration,
    /// A parking document whose encoded state outgrew this many times its
    /// text parks as a fresh epoch.
    pub rollover_factor: usize,
    /// Logs and recovery records of one vault together; past it new
    /// documents are refused.
    pub max_store_bytes: u64,
    /// How long a document whose file disappeared looks for the note it was
    /// renamed to outside Vulcan before it becomes an orphan (design §9.4).
    pub rename_grace: Duration,
    /// How often it looks during that grace.
    pub rename_search_every: Duration,
}

impl Default for CollabSettings {
    fn default() -> Self {
        Self {
            max_note_bytes: 1 << 20,
            encoded_factor: 8,
            max_documents: 64,
            max_connections: 128,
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
            log_sync_every: Duration::from_millis(250),
            compact_every: 1000,
            park_after: Duration::from_secs(60),
            park_retention: Duration::from_hours(24),
            unflushed_retention: Duration::from_hours(24),
            rollover_factor: 4,
            max_store_bytes: 256 << 20,
            rename_grace: Duration::from_secs(10),
            rename_search_every: Duration::from_secs(1),
        }
    }
}

impl CollabSettings {
    /// The defaults, with what `[web]` configures (open question Q5).
    #[must_use]
    pub fn from_config(web: &vulcan_core::config::WebConfig) -> Self {
        Self {
            max_note_bytes: web.collab_max_note_bytes,
            max_documents: web.collab_max_documents,
            max_connections: web.collab_max_connections,
            park_retention: Duration::from_hours(web.collab_park_hours),
            max_store_bytes: web.collab_quota_mib.saturating_mul(1 << 20),
            ..Self::default()
        }
    }

    /// The settings of the vault at `paths`.
    #[must_use]
    pub fn for_vault(paths: &vulcan_core::VaultPaths) -> Self {
        Self::from_config(&vulcan_core::load_vault_config(paths).config.web)
    }

    /// The encoded-document cap.
    #[must_use]
    pub fn max_encoded_bytes(&self) -> usize {
        self.max_note_bytes.saturating_mul(self.encoded_factor)
    }
}

#[cfg(test)]
mod settings_tests {
    use super::*;

    #[test]
    fn web_settings_default_to_the_designs_numbers_and_take_overrides() {
        let defaults = CollabSettings::from_config(&vulcan_core::config::WebConfig::default());
        assert_eq!(defaults, CollabSettings::default());

        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".vulcan")).unwrap();
        std::fs::write(
            dir.path().join(".vulcan/config.toml"),
            "[web]\ncollab_max_note_bytes = 4096\ncollab_max_documents = 2\n\
             collab_max_connections = 3\ncollab_park_hours = 1\ncollab_quota_mib = 5\n",
        )
        .unwrap();
        let settings = CollabSettings::for_vault(&vulcan_core::VaultPaths::new(dir.path()));
        assert_eq!(settings.max_note_bytes, 4096);
        assert_eq!(settings.max_documents, 2);
        assert_eq!(settings.max_connections, 3);
        assert_eq!(settings.park_retention, Duration::from_hours(1));
        assert_eq!(settings.max_store_bytes, 5 << 20);
        assert_eq!(settings.quiet, CollabSettings::default().quiet);
    }
}
