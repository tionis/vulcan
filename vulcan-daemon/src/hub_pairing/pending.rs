//! The pending pairing requests of one remote, in memory only
//! (hub-pairing §3): a daemon restart drops them all, and nothing here is
//! ever written anywhere. Unclaimed, refused and over-limit requests touch
//! only these counters, so the unauthenticated endpoint cannot grow any
//! file, stream or log.

use std::collections::{BTreeMap, VecDeque};
use std::net::IpAddr;
use std::sync::Mutex;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use sha2::{Digest, Sha256};

use crate::registry::WikiId;

/// How long a request waits for an approver.
pub const REQUEST_SECONDS: u64 = 10 * 60;
/// The poll interval a requester is told, and the step `slow_down` adds.
pub const POLL_INTERVAL_SECONDS: u64 = 5;
/// How long an approved request stays redeemable, and how long a redeemed
/// token stays for one re-fetch.
pub const REDEMPTION_SECONDS: u64 = 2 * 60;
/// Requests waiting at once on one remote (rejected and redeemed ones do
/// not count).
pub const MAX_PENDING: usize = 5;
/// Requests waiting at once from one source address key.
pub const MAX_PENDING_PER_ADDRESS: usize = 2;
/// Source address keys counted apart; beyond them all share one count, so
/// the table stays small whatever addresses ask.
pub const MAX_ADDRESS_KEYS: usize = 4_096;
/// Requests an hour from one source address (an IPv6 /64).
pub const MAX_REQUESTS_PER_ADDRESS: usize = 10;
/// Wrong codes an hour one approver may enter before the form locks.
pub const MAX_WRONG_CODES: usize = 5;
const HOUR: u64 = 60 * 60;
/// The user code's alphabet: no `0`/`O`, `1`/`I`, so 32 symbols and 40 bits
/// in eight characters.
const CODE_ALPHABET: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
const CODE_LENGTH: usize = 8;

/// What a requester asks for, as checked when it asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairingAsk {
    pub name: String,
    pub profile: String,
    pub vault: WikiId,
    /// An expiry preset value (`90d`, `365d`).
    pub expiry: String,
    /// What the requester says it is; limited to the grant-name alphabet
    /// and shown apart, marked self-declared.
    pub host_label: Option<String>,
}

/// What an approver granted, possibly narrower than asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Approval {
    /// The approving human's `IndieAuth` identity.
    pub approver: String,
    pub profile: String,
    pub expiry: String,
    /// What `profile` allowed when it was approved: redemption refuses a
    /// profile a commit has widened since.
    pub permissions: Box<vulcan_core::PermissionGrant>,
}

/// Where the hub saw a request come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// The client: the TCP peer, or the forwarded address a trusted proxy
    /// named.
    Client(IpAddr),
    /// A peer not in `trusted_proxies` that sent `X-Forwarded-For`: a proxy
    /// whose clients cannot be told apart. Limits count the proxy.
    UntrustedProxy(IpAddr),
    /// A request made in process.
    Unknown,
}

impl Source {
    /// The key limits count this source under.
    #[must_use]
    pub fn key(&self) -> String {
        match self {
            Self::Client(address) | Self::UntrustedProxy(address) => address_key(Some(*address)),
            Self::Unknown => address_key(None),
        }
    }
}

/// A request as the Pair page shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimedRequest {
    pub ask: PairingAsk,
    /// Where the hub saw it come from.
    pub source: Source,
    pub requested_at: u64,
    pub expires_at: u64,
}

/// A secret handed out once: never logged or shown in debug output.
pub struct Secret(String);

impl Secret {
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Secret(<redacted>)")
    }
}

/// What a new request is told.
#[derive(Debug)]
pub struct Issued {
    /// Held by the requester in memory; only its hash is kept here.
    pub device_code: Secret,
    /// `WDJB-MJHT`: what the requester shows and the approver types.
    pub user_code: String,
    pub expires_in: u64,
    pub interval: u64,
}

/// Why a request was not taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// [`MAX_PENDING`] requests wait already.
    TooManyPending,
    /// [`MAX_PENDING_PER_ADDRESS`] requests from this address wait already.
    TooManyFromAddress,
    /// A waiting request has that name.
    NamePending,
}

/// The answer to a poll (RFC 8628 §3.5).
#[derive(Debug)]
pub enum Poll {
    AuthorizationPending,
    SlowDown,
    AccessDenied,
    ExpiredToken,
    /// Approved: the caller creates the grant now and reports back with
    /// [`PendingPairings::redeemed`] or [`PendingPairings::failed`].
    Redeem {
        ask: PairingAsk,
        approval: Approval,
    },
    /// The token of a redemption whose response was lost, once.
    Token(Secret),
}

/// Why a code did not reach a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaimError {
    /// No waiting request has that code; counted against the approver.
    NoSuchRequest,
    /// The approver entered [`MAX_WRONG_CODES`] wrong codes this hour.
    Locked,
}

enum State {
    Pending,
    Approved(Approval),
    /// A poll is creating the grant.
    Redeeming,
    /// The token, kept for one re-fetch until the entry's `expires_at`.
    Redeemed(Secret),
    Rejected,
}

struct Entry {
    device_code_hash: String,
    user_code: String,
    ask: PairingAsk,
    source: Source,
    requested_at: u64,
    expires_at: u64,
    interval: u64,
    last_poll: Option<u64>,
    state: State,
}

#[derive(Default)]
struct Inner {
    entries: Vec<Entry>,
    /// Request times in the last hour, by source address key.
    attempts: BTreeMap<String, VecDeque<u64>>,
    /// Wrong-code times in the last hour, by approver.
    wrong_codes: BTreeMap<String, VecDeque<u64>>,
    /// Codes each approver reached, until an hour after their request
    /// ended: entering one again (a second click on an expired card) is
    /// not a wrong code.
    claimed: BTreeMap<String, Vec<(String, u64)>>,
}

impl Entry {
    /// Whether the entry holds one of the remote's waiting slots.
    fn waiting(&self) -> bool {
        matches!(
            self.state,
            State::Pending | State::Approved(_) | State::Redeeming
        )
    }
}

fn drop_older(times: &mut VecDeque<u64>, hour_ago: u64) {
    while times.front().is_some_and(|time| *time <= hour_ago) {
        times.pop_front();
    }
}

impl Inner {
    /// Drops ended requests. The counters are purged where they are used:
    /// request counts in `admit`, approvers' in `claim`.
    fn purge(&mut self, now: u64) {
        self.entries.retain(|entry| now < entry.expires_at);
    }

    fn by_device_code(&mut self, device_code: &str) -> Option<usize> {
        let hash = hash(device_code);
        self.entries
            .iter()
            .position(|entry| entry.device_code_hash == hash)
    }

    /// The waiting request with `code`, counting a miss against `approver`.
    fn claim(&mut self, code: &str, approver: &str, now: u64) -> Result<usize, ClaimError> {
        let hour_ago = now.saturating_sub(HOUR);
        self.wrong_codes.retain(|_, times| {
            drop_older(times, hour_ago);
            !times.is_empty()
        });
        self.claimed.retain(|_, codes| {
            codes.retain(|(_, until)| now < *until);
            !codes.is_empty()
        });
        if self
            .wrong_codes
            .get(approver)
            .is_some_and(|times| times.len() >= MAX_WRONG_CODES)
        {
            return Err(ClaimError::Locked);
        }
        let code = normalize_code(code);
        let found = self.entries.iter().position(|entry| {
            matches!(entry.state, State::Pending) && !code.is_empty() && entry.user_code == code
        });
        if let Some(index) = found {
            let until = self.entries[index].expires_at + HOUR;
            let codes = self.claimed.entry(approver.to_string()).or_default();
            if !codes.iter().any(|(known, _)| known == &code) {
                codes.push((code, until));
            }
            return Ok(index);
        }
        let known = self
            .claimed
            .get(approver)
            .is_some_and(|codes| codes.iter().any(|(known, _)| known == &code));
        if !known {
            self.wrong_codes
                .entry(approver.to_string())
                .or_default()
                .push_back(now);
        }
        Err(ClaimError::NoSuchRequest)
    }
}

/// One remote's pending requests and limits.
#[derive(Default)]
pub struct PendingPairings {
    inner: Mutex<Inner>,
}

impl std::fmt::Debug for PendingPairings {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("PendingPairings")
    }
}

impl PendingPairings {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Counts a request from `source` and says whether it is within
    /// [`MAX_REQUESTS_PER_ADDRESS`]. Every request counts, refused or not;
    /// requests from an unknown source share one count.
    pub fn admit(&self, source: Source, now: u64) -> bool {
        let mut inner = self.lock();
        let hour_ago = now.saturating_sub(HOUR);
        inner.attempts.retain(|_, times| {
            drop_older(times, hour_ago);
            !times.is_empty()
        });
        let mut key = source.key();
        if !inner.attempts.contains_key(&key) && inner.attempts.len() >= MAX_ADDRESS_KEYS {
            key = "overflow".to_string();
        }
        let times = inner.attempts.entry(key).or_default();
        if times.len() >= MAX_REQUESTS_PER_ADDRESS {
            return false;
        }
        times.push_back(now);
        true
    }

    /// Whether a waiting request has `name`.
    pub fn name_pending(&self, name: &str, now: u64) -> bool {
        let mut inner = self.lock();
        inner.purge(now);
        inner
            .entries
            .iter()
            .any(|entry| crate::mcp_state::same_name(&entry.ask.name, name))
    }

    /// Takes a checked request.
    pub fn insert(&self, ask: PairingAsk, source: Source, now: u64) -> Result<Issued, Refusal> {
        let mut inner = self.lock();
        inner.purge(now);
        if inner.entries.iter().filter(|entry| entry.waiting()).count() >= MAX_PENDING {
            return Err(Refusal::TooManyPending);
        }
        let key = source.key();
        let from_here = inner
            .entries
            .iter()
            .filter(|entry| entry.waiting() && entry.source.key() == key)
            .count();
        if from_here >= MAX_PENDING_PER_ADDRESS {
            return Err(Refusal::TooManyFromAddress);
        }
        if inner
            .entries
            .iter()
            .any(|entry| crate::mcp_state::same_name(&entry.ask.name, &ask.name))
        {
            return Err(Refusal::NamePending);
        }
        let device_code = random_device_code();
        let user_code = loop {
            let code = random_user_code();
            if inner.entries.iter().all(|entry| entry.user_code != code) {
                break code;
            }
        };
        inner.entries.push(Entry {
            device_code_hash: hash(&device_code),
            user_code: user_code.clone(),
            ask,
            source,
            requested_at: now,
            expires_at: now + REQUEST_SECONDS,
            interval: POLL_INTERVAL_SECONDS,
            last_poll: None,
            state: State::Pending,
        });
        Ok(Issued {
            device_code: Secret(device_code),
            user_code: display_code(&user_code),
            expires_in: REQUEST_SECONDS,
            interval: POLL_INTERVAL_SECONDS,
        })
    }

    /// A requester's poll with its `device_code`.
    pub fn poll(&self, device_code: &str, now: u64) -> Poll {
        let mut inner = self.lock();
        inner.purge(now);
        let Some(index) = inner.by_device_code(device_code) else {
            return Poll::ExpiredToken;
        };
        let entry = &mut inner.entries[index];
        match std::mem::replace(&mut entry.state, State::Redeeming) {
            State::Pending => {
                entry.state = State::Pending;
                let too_soon = entry
                    .last_poll
                    .is_some_and(|last| now < last + entry.interval);
                entry.last_poll = Some(now);
                if too_soon {
                    entry.interval += POLL_INTERVAL_SECONDS;
                    Poll::SlowDown
                } else {
                    Poll::AuthorizationPending
                }
            }
            State::Approved(approval) => Poll::Redeem {
                ask: entry.ask.clone(),
                approval,
            },
            State::Redeeming => Poll::AuthorizationPending,
            State::Redeemed(secret) => {
                inner.entries.remove(index);
                Poll::Token(secret)
            }
            State::Rejected => {
                inner.entries.remove(index);
                Poll::AccessDenied
            }
        }
    }

    /// The grant of a [`Poll::Redeem`] was created: keep its token for one
    /// re-fetch within [`REDEMPTION_SECONDS`].
    pub fn redeemed(&self, device_code: &str, token: &str, now: u64) {
        let mut inner = self.lock();
        if let Some(index) = inner.by_device_code(device_code) {
            let entry = &mut inner.entries[index];
            entry.state = State::Redeemed(Secret(token.to_string()));
            entry.expires_at = now + REDEMPTION_SECONDS;
        }
    }

    /// The grant of a [`Poll::Redeem`] could not be created: the request
    /// ends.
    pub fn failed(&self, device_code: &str) {
        let mut inner = self.lock();
        if let Some(index) = inner.by_device_code(device_code) {
            inner.entries.remove(index);
        }
    }

    /// The waiting request an approver's `code` names.
    pub fn claim(
        &self,
        code: &str,
        approver: &str,
        now: u64,
    ) -> Result<ClaimedRequest, ClaimError> {
        let mut inner = self.lock();
        inner.purge(now);
        let index = inner.claim(code, approver, now)?;
        let entry = &inner.entries[index];
        Ok(ClaimedRequest {
            ask: entry.ask.clone(),
            source: entry.source,
            requested_at: entry.requested_at,
            expires_at: entry.expires_at,
        })
    }

    /// Records a miss against `approver`, for a right code whose request
    /// the approver may not decide.
    pub fn count_wrong_code(&self, approver: &str, now: u64) {
        // Not purged here: `claim` purges before it reads the count.
        self.lock()
            .wrong_codes
            .entry(approver.to_string())
            .or_default()
            .push_back(now);
    }

    /// Approves the waiting request `code` names, which `expected` must
    /// still describe (the caller checked it). The requester then has at
    /// least [`REDEMPTION_SECONDS`] to redeem it.
    pub fn approve(
        &self,
        code: &str,
        expected: &PairingAsk,
        approval: Approval,
        now: u64,
    ) -> Result<(), ClaimError> {
        let mut inner = self.lock();
        inner.purge(now);
        let index = inner.claim(code, &approval.approver, now)?;
        let entry = &mut inner.entries[index];
        if &entry.ask != expected {
            return Err(ClaimError::NoSuchRequest);
        }
        entry.state = State::Approved(approval);
        entry.expires_at = entry.expires_at.max(now + REDEMPTION_SECONDS);
        Ok(())
    }

    /// Rejects the waiting request `code` names; its next poll is told
    /// `access_denied`.
    pub fn reject(&self, code: &str, approver: &str, now: u64) -> Result<PairingAsk, ClaimError> {
        let mut inner = self.lock();
        inner.purge(now);
        let index = inner.claim(code, approver, now)?;
        let entry = &mut inner.entries[index];
        entry.state = State::Rejected;
        Ok(entry.ask.clone())
    }
}

/// The key a source address is counted under: an IPv4 address, or an IPv6
/// address's /64 (one host's usual allocation). IPv4-mapped addresses
/// count as IPv4.
#[must_use]
pub fn address_key(source: Option<IpAddr>) -> String {
    match source.map(|address| address.to_canonical()) {
        None => "unknown".to_string(),
        Some(IpAddr::V4(address)) => address.to_string(),
        Some(IpAddr::V6(address)) => {
            let segments = address.segments();
            format!(
                "{:x}:{:x}:{:x}:{:x}::/64",
                segments[0], segments[1], segments[2], segments[3]
            )
        }
    }
}

/// A typed code as stored: capitals, without the separator or spaces.
#[must_use]
pub fn normalize_code(code: &str) -> String {
    code.chars()
        .filter(|character| !matches!(character, '-' | ' '))
        .map(|character| character.to_ascii_uppercase())
        .collect()
}

fn display_code(code: &str) -> String {
    format!("{}-{}", &code[..CODE_LENGTH / 2], &code[CODE_LENGTH / 2..])
}

fn random_bytes<const N: usize>() -> [u8; N] {
    let mut bytes = [0_u8; N];
    getrandom::fill(&mut bytes).expect("the system random source should be available");
    bytes
}

fn random_device_code() -> String {
    URL_SAFE_NO_PAD.encode(random_bytes::<32>())
}

fn random_user_code() -> String {
    random_bytes::<CODE_LENGTH>()
        .iter()
        .map(|byte| char::from(CODE_ALPHABET[usize::from(byte % 32)]))
        .collect()
}

fn hash(device_code: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(device_code.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask(name: &str) -> PairingAsk {
        PairingAsk {
            name: name.to_string(),
            profile: "agent".to_string(),
            vault: WikiId::parse("notes").expect("wiki"),
            expiry: "90d".to_string(),
            host_label: Some("sprite-7".to_string()),
        }
    }

    fn approval(profile: &str) -> Approval {
        Approval {
            approver: "https://eric.example.test/".to_string(),
            profile: profile.to_string(),
            expiry: "30d".to_string(),
            permissions: vulcan_core::resolve_permission_profile(
                &vulcan_core::VaultPaths::new("/nonexistent"),
                Some("readonly"),
            )
            .expect("built-in profile")
            .grant
            .into(),
        }
    }

    /// A new client address for each request, so the per-address limit
    /// stays out of tests about other things.
    fn src() -> Source {
        use std::sync::atomic::{AtomicU8, Ordering};
        static NEXT: AtomicU8 = AtomicU8::new(1);
        Source::Client(IpAddr::from([
            192,
            0,
            2,
            NEXT.fetch_add(1, Ordering::Relaxed),
        ]))
    }

    const EVE: &str = "https://eve.example.test/";

    #[test]
    fn a_request_waits_is_approved_redeemed_and_fetched_once_more() {
        let pending = PendingPairings::default();
        let issued = pending
            .insert(ask("sprite-a"), src(), 1_000)
            .expect("issued");
        assert_eq!(issued.user_code.len(), 9);
        assert_eq!(issued.user_code.as_bytes()[4], b'-');
        assert_eq!((issued.expires_in, issued.interval), (600, 5));
        assert!(format!("{issued:?}").contains("<redacted>"));
        let code = issued.device_code.expose().to_string();
        assert!(matches!(
            pending.poll(&code, 1_000),
            Poll::AuthorizationPending
        ));
        // Faster than the interval: slow down, and the interval grows.
        assert!(matches!(pending.poll(&code, 1_002), Poll::SlowDown));
        assert!(matches!(pending.poll(&code, 1_009), Poll::SlowDown));
        assert!(matches!(
            pending.poll(&code, 1_025),
            Poll::AuthorizationPending
        ));

        // The approver types the code, in any case and spacing.
        let typed = issued.user_code.to_lowercase().replace('-', " ");
        let claimed = pending.claim(&typed, EVE, 1_030).expect("claimed");
        assert_eq!(claimed.ask, ask("sprite-a"));
        assert_eq!(claimed.expires_at, 1_600);
        pending
            .approve(&typed, &claimed.ask, approval("agent"), 1_040)
            .expect("approved");
        // A decided request can no longer be claimed.
        assert_eq!(
            pending.claim(&typed, EVE, 1_041),
            Err(ClaimError::NoSuchRequest)
        );
        let Poll::Redeem {
            ask: asked,
            approval,
        } = pending.poll(&code, 1_050)
        else {
            panic!("redeem");
        };
        assert_eq!(asked.name, "sprite-a");
        assert_eq!(approval.expiry, "30d");
        // A concurrent poll waits for the redemption in flight.
        assert!(matches!(
            pending.poll(&code, 1_051),
            Poll::AuthorizationPending
        ));
        pending.redeemed(&code, "vst_token", 1_052);
        // One re-fetch within the window, then nothing.
        let Poll::Token(token) = pending.poll(&code, 1_100) else {
            panic!("token");
        };
        assert_eq!(token.expose(), "vst_token");
        assert!(format!("{token:?}").contains("<redacted>"));
        assert!(matches!(pending.poll(&code, 1_101), Poll::ExpiredToken));
    }

    #[test]
    fn a_redeemed_token_is_gone_after_the_window() {
        let pending = PendingPairings::default();
        let issued = pending
            .insert(ask("sprite-a"), src(), 1_000)
            .expect("issued");
        let code = issued.device_code.expose().to_string();
        let claimed = pending.claim(&issued.user_code, EVE, 1_001).unwrap();
        pending
            .approve(&issued.user_code, &claimed.ask, approval("agent"), 1_002)
            .unwrap();
        assert!(matches!(pending.poll(&code, 1_003), Poll::Redeem { .. }));
        pending.redeemed(&code, "vst_token", 1_003);
        assert!(matches!(
            pending.poll(&code, 1_003 + REDEMPTION_SECONDS),
            Poll::ExpiredToken
        ));
    }

    #[test]
    fn rejected_expired_and_failed_requests_end() {
        let pending = PendingPairings::default();
        let rejected = pending.insert(ask("a"), src(), 1_000).unwrap();
        pending.reject(&rejected.user_code, EVE, 1_001).unwrap();
        let code = rejected.device_code.expose().to_string();
        assert!(matches!(pending.poll(&code, 1_002), Poll::AccessDenied));
        assert!(matches!(pending.poll(&code, 1_010), Poll::ExpiredToken));

        let expired = pending.insert(ask("b"), src(), 1_000).unwrap();
        let code = expired.device_code.expose().to_string();
        assert!(matches!(pending.poll(&code, 1_600), Poll::ExpiredToken));
        assert_eq!(
            pending.claim(&expired.user_code, EVE, 1_600),
            Err(ClaimError::NoSuchRequest)
        );

        let failed = pending.insert(ask("c"), src(), 1_000).unwrap();
        let code = failed.device_code.expose().to_string();
        let claimed = pending.claim(&failed.user_code, EVE, 1_001).unwrap();
        pending
            .approve(&failed.user_code, &claimed.ask, approval("agent"), 1_002)
            .unwrap();
        assert!(matches!(pending.poll(&code, 1_003), Poll::Redeem { .. }));
        pending.failed(&code);
        assert!(matches!(pending.poll(&code, 1_010), Poll::ExpiredToken));

        // An unknown device code, as after a restart, is expired.
        assert!(matches!(
            PendingPairings::default().poll(&code, 1_010),
            Poll::ExpiredToken
        ));
    }

    #[test]
    fn an_approval_late_in_the_ten_minutes_keeps_two_minutes_to_redeem() {
        let pending = PendingPairings::default();
        let issued = pending.insert(ask("a"), src(), 1_000).unwrap();
        let code = issued.device_code.expose().to_string();
        let claimed = pending.claim(&issued.user_code, EVE, 1_590).unwrap();
        pending
            .approve(&issued.user_code, &claimed.ask, approval("agent"), 1_590)
            .unwrap();
        assert!(matches!(pending.poll(&code, 1_700), Poll::Redeem { .. }));
        let late = pending.insert(ask("b"), src(), 1_000).unwrap();
        let claimed = pending.claim(&late.user_code, EVE, 1_590).unwrap();
        pending
            .approve(&late.user_code, &claimed.ask, approval("agent"), 1_590)
            .unwrap();
        let code = late.device_code.expose().to_string();
        assert!(matches!(
            pending.poll(&code, 1_590 + REDEMPTION_SECONDS),
            Poll::ExpiredToken
        ));
    }

    #[test]
    fn an_approval_of_a_changed_request_is_refused() {
        let pending = PendingPairings::default();
        let issued = pending.insert(ask("a"), src(), 1_000).unwrap();
        let mut other = ask("a");
        other.profile = "researcher".to_string();
        assert_eq!(
            pending.approve(&issued.user_code, &other, approval("agent"), 1_001),
            Err(ClaimError::NoSuchRequest)
        );
    }

    #[test]
    fn limits_per_remote_per_address_and_per_approver() {
        let pending = PendingPairings::default();
        for index in 0..MAX_PENDING {
            pending
                .insert(ask(&format!("agent-{index}")), src(), 1_000)
                .expect("room");
        }
        assert_eq!(
            pending.insert(ask("one-more"), src(), 1_000).unwrap_err(),
            Refusal::TooManyPending
        );
        // Room again once they expire.
        assert!(pending.insert(ask("one-more"), src(), 1_600).is_ok());
        assert!(pending.name_pending("one-more", 1_600));
        assert_eq!(
            pending.insert(ask("one-more"), src(), 1_600).unwrap_err(),
            Refusal::NamePending
        );

        // Ten requests an hour per address; an IPv6 /64 is one address.
        let pending = PendingPairings::default();
        let first: IpAddr = "2001:db8:1:2::1".parse().unwrap();
        let sibling: IpAddr = "2001:db8:1:2:ffff::9".parse().unwrap();
        let elsewhere: IpAddr = "2001:db8:1:3::1".parse().unwrap();
        for _ in 0..5 {
            assert!(pending.admit(Source::Client(first), 1_000));
            assert!(pending.admit(Source::Client(sibling), 1_000));
        }
        assert!(!pending.admit(Source::Client(first), 1_000));
        assert!(!pending.admit(Source::Client(sibling), 1_000));
        assert!(pending.admit(Source::Client(elsewhere), 1_000));
        assert!(pending.admit(Source::Client(first), 1_000 + HOUR));
        let mapped: IpAddr = "::ffff:192.0.2.7".parse().unwrap();
        assert_eq!(address_key(Some(mapped)), "192.0.2.7");
        assert_eq!(address_key(None), "unknown");

        // Five wrong codes an hour lock one approver's form.
        let pending = PendingPairings::default();
        let issued = pending.insert(ask("a"), src(), 1_000).unwrap();
        for _ in 0..MAX_WRONG_CODES {
            assert_eq!(
                pending.claim("AAAA-AAAA", EVE, 1_000),
                Err(ClaimError::NoSuchRequest)
            );
        }
        assert_eq!(
            pending.claim(&issued.user_code, EVE, 1_001),
            Err(ClaimError::Locked)
        );
        assert!(pending
            .claim(&issued.user_code, "https://eric.example.test/", 1_001)
            .is_ok());
        let later = pending.insert(ask("b"), src(), 1_000 + HOUR).unwrap();
        assert!(pending
            .claim(&later.user_code, EVE, 1_000 + HOUR + 1)
            .is_ok());
    }

    #[test]
    fn one_address_holds_two_waiting_slots_and_decided_requests_free_theirs() {
        let pending = PendingPairings::default();
        let proxy = Source::UntrustedProxy("198.51.100.1".parse().unwrap());
        let first = pending.insert(ask("a"), proxy, 1_000).unwrap();
        pending.insert(ask("b"), proxy, 1_000).unwrap();
        assert_eq!(
            pending.insert(ask("c"), proxy, 1_000).unwrap_err(),
            Refusal::TooManyFromAddress
        );
        // A rejected request frees its slot, as a redeemed one does; the
        // remote's five are b, c, d, e and g.
        pending.reject(&first.user_code, EVE, 1_001).unwrap();
        pending.insert(ask("c"), proxy, 1_002).unwrap();
        let mut others = Vec::new();
        for name in ["d", "e", "g"] {
            others.push(pending.insert(ask(name), src(), 1_002).unwrap());
        }
        assert_eq!(
            pending.insert(ask("f"), src(), 1_002).unwrap_err(),
            Refusal::TooManyPending
        );
        let claimed = pending.claim(&others[0].user_code, EVE, 1_003).unwrap();
        let mut approved = approval("agent");
        approved.approver = EVE.to_string();
        pending
            .approve(&others[0].user_code, &claimed.ask, approved, 1_003)
            .unwrap();
        let code = others[0].device_code.expose().to_string();
        assert!(matches!(pending.poll(&code, 1_004), Poll::Redeem { .. }));
        pending.redeemed(&code, "vst_t", 1_004);
        pending.insert(ask("f"), src(), 1_005).unwrap();
    }

    #[test]
    fn the_address_table_is_bounded() {
        let pending = PendingPairings::default();
        for index in 0..MAX_ADDRESS_KEYS {
            let [_, high, middle, low] = u32::try_from(index).unwrap().to_be_bytes();
            let address = IpAddr::from([10, high, middle, low]);
            assert!(pending.admit(Source::Client(address), 1_000));
        }
        // Past the cap every new address shares one count.
        for index in 0..MAX_REQUESTS_PER_ADDRESS {
            let address = IpAddr::from([11, 0, 0, u8::try_from(index).unwrap()]);
            assert!(pending.admit(Source::Client(address), 1_000));
        }
        assert!(!pending.admit(Source::Client(IpAddr::from([12, 0, 0, 1])), 1_000));
        assert_eq!(pending.lock().attempts.len(), MAX_ADDRESS_KEYS + 1);
        // An hour later the table empties at the next request.
        assert!(pending.admit(Source::Unknown, 1_000 + HOUR));
        assert_eq!(pending.lock().attempts.len(), 1);
    }

    #[test]
    fn a_code_the_approver_already_reached_is_not_a_wrong_code() {
        let pending = PendingPairings::default();
        let issued = pending.insert(ask("a"), src(), 1_000).unwrap();
        pending.claim(&issued.user_code, EVE, 1_001).unwrap();
        // The card expires; the approver clicks again and again.
        for _ in 0..(MAX_WRONG_CODES + 2) {
            assert_eq!(
                pending.claim(&issued.user_code, EVE, 1_700),
                Err(ClaimError::NoSuchRequest)
            );
        }
        let other = pending.insert(ask("b"), src(), 1_700).unwrap();
        assert!(pending.claim(&other.user_code, EVE, 1_701).is_ok());
        // Someone else typing that code is counted.
        for _ in 0..MAX_WRONG_CODES {
            let _ = pending.claim(&issued.user_code, "https://mallory.example.test/", 1_702);
        }
        assert_eq!(
            pending.claim(&other.user_code, "https://mallory.example.test/", 1_703),
            Err(ClaimError::Locked)
        );
    }
}
