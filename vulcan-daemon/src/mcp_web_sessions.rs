//! Web sessions of named remotes, kept in the daemon's authorization state
//! so a restart does not sign anyone out (`docs/specs/hub-attention.md`
//! §7.4). Only a SHA-256 hash of each session token is stored, as for
//! service tokens; a session lasts 30 days from its last use.

use serde::{Deserialize, Serialize};
use ulid::Ulid;

use crate::mcp_remote::McpRemoteId;
use crate::mcp_state::{
    generate_secret, hashes_equal, token_hash, McpAuthorizationStore, McpStateError, StateLock,
};

const WEB_SESSIONS: &str = "web-sessions";
/// How long a web session lasts after its last use.
pub const WEB_SESSION_LIFETIME_SECONDS: u64 = 30 * 24 * 60 * 60;
/// A use moves the session's end at most this often, so reads rarely write.
const WEB_SESSION_TOUCH_SECONDS: u64 = 60;
/// The most sessions a remote keeps; a new sign-in ends the least recently
/// used one beyond it.
pub const MAX_WEB_SESSIONS: usize = 256;

/// A stored web session, keyed by its token's hash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct WebSessionRecord {
    id: Ulid,
    token_hash: String,
    remote_id: McpRemoteId,
    subject: String,
    created_at: u64,
    last_used_at: u64,
    expires_at: u64,
}

/// A web session as listed: never its token or hash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WebSessionReport {
    pub id: Ulid,
    pub remote_id: McpRemoteId,
    pub subject: String,
    pub created_at: u64,
    pub last_used_at: u64,
    pub expires_at: u64,
}

impl WebSessionRecord {
    fn report(&self) -> WebSessionReport {
        WebSessionReport {
            id: self.id,
            remote_id: self.remote_id.clone(),
            subject: self.subject.clone(),
            created_at: self.created_at,
            last_used_at: self.last_used_at,
            expires_at: self.expires_at,
        }
    }
}

impl McpAuthorizationStore {
    /// A new web session for `subject` on `remote`; returns its token,
    /// which only the cookie holds.
    pub fn create_web_session(
        &self,
        remote: &McpRemoteId,
        subject: &str,
        now: u64,
    ) -> Result<(WebSessionReport, String), McpStateError> {
        let token = generate_secret()?.expose().to_string();
        let record = WebSessionRecord {
            id: Ulid::new(),
            token_hash: token_hash(&token),
            remote_id: remote.clone(),
            subject: subject.to_string(),
            created_at: now,
            last_used_at: now,
            expires_at: now + WEB_SESSION_LIFETIME_SECONDS,
        };
        let _lock = StateLock::acquire(self.path())?;
        let mut store = self.open_writable()?;
        let sessions = store.load_map::<WebSessionRecord>(WEB_SESSIONS)?;
        let mut stale = Vec::new();
        let mut live = Vec::new();
        for (key, session) in &sessions {
            if session.expires_at <= now {
                stale.push(key.clone());
            } else if &session.remote_id == remote {
                live.push((session.last_used_at, key.clone()));
            }
        }
        live.sort();
        let excess = (live.len() + 1).saturating_sub(MAX_WEB_SESSIONS);
        stale.extend(live.into_iter().take(excess).map(|(_, key)| key));
        store.write(|writer| {
            for key in &stale {
                writer.delete(WEB_SESSIONS, key)?;
            }
            writer.put(WEB_SESSIONS, &record.token_hash, &record)
        })?;
        Ok((record.report(), token))
    }

    /// The subject signed in with `token` on `remote` while its session
    /// lasts; a use extends it to 30 days from now. A write (at most once a
    /// minute per session) also drops every expired session.
    pub fn web_session_subject(
        &self,
        remote: &McpRemoteId,
        token: &str,
        now: u64,
    ) -> Result<Option<String>, McpStateError> {
        let hash = token_hash(token);
        let Some(session) = self.live_web_session(remote, &hash, now)? else {
            return Ok(None);
        };
        if now.saturating_sub(session.last_used_at) >= WEB_SESSION_TOUCH_SECONDS {
            let _lock = StateLock::acquire(self.path())?;
            let mut store = self.open_writable()?;
            // Revoked in the meantime: no longer signed in.
            let Some(mut current) = store.entry::<WebSessionRecord>(WEB_SESSIONS, &hash)? else {
                return Ok(None);
            };
            current.last_used_at = now;
            current.expires_at = now + WEB_SESSION_LIFETIME_SECONDS;
            let sessions = store.load_map::<WebSessionRecord>(WEB_SESSIONS)?;
            let expired = sessions
                .iter()
                .filter(|(_, session)| session.expires_at <= now)
                .map(|(key, _)| key.clone())
                .collect::<Vec<_>>();
            store.write(|writer| {
                for key in &expired {
                    writer.delete(WEB_SESSIONS, key)?;
                }
                writer.put(WEB_SESSIONS, &hash, &current)
            })?;
        }
        Ok(Some(session.subject))
    }

    /// As [`Self::web_session_subject`], without counting as a use.
    pub fn web_session_peek(
        &self,
        remote: &McpRemoteId,
        token: &str,
        now: u64,
    ) -> Result<Option<String>, McpStateError> {
        Ok(self
            .live_web_session(remote, &token_hash(token), now)?
            .map(|session| session.subject))
    }

    fn live_web_session(
        &self,
        remote: &McpRemoteId,
        hash: &str,
        now: u64,
    ) -> Result<Option<WebSessionRecord>, McpStateError> {
        let Some(store) = self.open_readable()? else {
            return Ok(None);
        };
        Ok(store
            .entry::<WebSessionRecord>(WEB_SESSIONS, hash)?
            .filter(|session| {
                hashes_equal(&session.token_hash, hash)
                    && &session.remote_id == remote
                    && session.expires_at > now
            }))
    }

    /// Ends the session of `token`, if any.
    pub fn end_web_session(&self, token: &str) -> Result<(), McpStateError> {
        let _lock = StateLock::acquire(self.path())?;
        let mut store = self.open_writable()?;
        let hash = token_hash(token);
        store.write(|writer| writer.delete(WEB_SESSIONS, &hash))?;
        Ok(())
    }

    /// The live web sessions, of one remote or all, most recently used
    /// first.
    pub fn list_web_sessions(
        &self,
        remote: Option<&McpRemoteId>,
        now: u64,
    ) -> Result<Vec<WebSessionReport>, McpStateError> {
        let Some(store) = self.open_readable()? else {
            return Ok(Vec::new());
        };
        let sessions = store.load_map::<WebSessionRecord>(WEB_SESSIONS)?;
        let mut reports = sessions
            .values()
            .filter(|session| session.expires_at > now)
            .filter(|session| remote.is_none_or(|remote| &session.remote_id == remote))
            .map(WebSessionRecord::report)
            .collect::<Vec<_>>();
        reports.sort_by_key(|report| std::cmp::Reverse(report.last_used_at));
        Ok(reports)
    }

    /// The id of the live session `token` holds on `remote`, to mark it in
    /// a list.
    pub fn web_session_id(
        &self,
        remote: &McpRemoteId,
        token: &str,
        now: u64,
    ) -> Result<Option<Ulid>, McpStateError> {
        Ok(self
            .live_web_session(remote, &token_hash(token), now)?
            .map(|session| session.id))
    }

    /// Ends session `id`, when `allowed` accepts it; the ended session, or
    /// `None` when there is no such session (or it is not allowed).
    pub fn revoke_web_session(
        &self,
        id: Ulid,
        dry_run: bool,
        allowed: impl Fn(&WebSessionReport) -> bool,
    ) -> Result<Option<WebSessionReport>, McpStateError> {
        let _lock = StateLock::acquire(self.path())?;
        let mut store = self.open_writable()?;
        let sessions = store.load_map::<WebSessionRecord>(WEB_SESSIONS)?;
        let Some((key, session)) = sessions
            .iter()
            .find(|(_, session)| session.id == id)
            .map(|(key, session)| (key.clone(), session.report()))
        else {
            return Ok(None);
        };
        if !allowed(&session) {
            return Ok(None);
        }
        if !dry_run {
            store.write(|writer| writer.delete(WEB_SESSIONS, &key))?;
        }
        Ok(Some(session))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_use_drops_expired_sessions() {
        let temporary = tempfile::tempdir().unwrap();
        let remote = McpRemoteId::parse("personal").unwrap();
        let store = McpAuthorizationStore::at(temporary.path());
        let (_, stale) = store.create_web_session(&remote, "a", 1_000).unwrap();
        let later = 1_000 + WEB_SESSION_LIFETIME_SECONDS - 100;
        let (_, live) = store.create_web_session(&remote, "b", later).unwrap();
        let after = 1_000 + WEB_SESSION_LIFETIME_SECONDS + 100;
        assert!(store
            .web_session_subject(&remote, &live, after)
            .unwrap()
            .is_some());
        let raw = store.open_readable().unwrap().unwrap();
        assert!(raw
            .entry::<WebSessionRecord>(WEB_SESSIONS, &token_hash(&stale))
            .unwrap()
            .is_none());
    }

    #[test]
    fn sessions_survive_a_new_store_slide_and_are_listed_and_revoked() {
        let temporary = tempfile::tempdir().unwrap();
        let remote = McpRemoteId::parse("personal").unwrap();
        let other = McpRemoteId::parse("work").unwrap();
        let store = McpAuthorizationStore::at(temporary.path());
        let (report, token) = store
            .create_web_session(&remote, "https://eric.example/", 1_000)
            .unwrap();
        assert_eq!(report.expires_at, 1_000 + WEB_SESSION_LIFETIME_SECONDS);
        // Only the hash is stored.
        let raw = std::fs::read(store.path()).unwrap();
        assert!(!raw
            .windows(token.len())
            .any(|window| window == token.as_bytes()));

        // A restart opens the store afresh: still signed in.
        let reopened = McpAuthorizationStore::at(temporary.path());
        let later = 1_000 + WEB_SESSION_LIFETIME_SECONDS - 10;
        assert_eq!(
            reopened
                .web_session_subject(&remote, &token, later)
                .unwrap()
                .as_deref(),
            Some("https://eric.example/")
        );
        assert_eq!(
            reopened.web_session_subject(&other, &token, later).unwrap(),
            None
        );
        assert_eq!(
            reopened
                .web_session_subject(&remote, "forged", later)
                .unwrap(),
            None
        );
        // That use slid the end 30 days on.
        let listed = reopened.list_web_sessions(Some(&remote), later).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].expires_at, later + WEB_SESSION_LIFETIME_SECONDS);
        assert_eq!(listed[0].last_used_at, later);
        assert!(reopened
            .list_web_sessions(Some(&other), later)
            .unwrap()
            .is_empty());
        assert_eq!(
            reopened.web_session_id(&remote, &token, later).unwrap(),
            Some(report.id)
        );
        assert_eq!(
            reopened.web_session_id(&other, &token, later).unwrap(),
            None
        );
        // A peek does not slide the session.
        assert!(reopened
            .web_session_peek(&remote, &token, later + 3_600)
            .unwrap()
            .is_some());
        assert_eq!(
            reopened.list_web_sessions(Some(&remote), later).unwrap()[0].last_used_at,
            later
        );

        // Unused for 30 days, it is over.
        let gone = later + WEB_SESSION_LIFETIME_SECONDS;
        assert_eq!(
            reopened.web_session_subject(&remote, &token, gone).unwrap(),
            None
        );

        // Revoking: refused by the check, then for real.
        assert_eq!(
            reopened
                .revoke_web_session(report.id, false, |_| false)
                .unwrap(),
            None
        );
        assert!(reopened
            .revoke_web_session(report.id, true, |_| true)
            .unwrap()
            .is_some());
        assert!(reopened
            .web_session_subject(&remote, &token, later + 1)
            .unwrap()
            .is_some());
        assert!(reopened
            .revoke_web_session(report.id, false, |_| true)
            .unwrap()
            .is_some());
        assert_eq!(
            reopened
                .web_session_subject(&remote, &token, later + 2)
                .unwrap(),
            None
        );

        // Signing out ends a session too.
        let (_, second) = store.create_web_session(&remote, "a", 5_000).unwrap();
        store.end_web_session(&second).unwrap();
        assert_eq!(
            store.web_session_subject(&remote, &second, 5_001).unwrap(),
            None
        );
    }
}
