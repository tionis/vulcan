//! Forwarded sync notices (`docs/design/central-sync-notifications.md`
//! §5): a device's daemon sends its sync notices, through its Webhook sink,
//! to `POST <endpoint>/notify/<collector>` with a `forward` token, and this
//! module turns each into a `sync` record of the collector vault for the
//! token's one person.
//!
//! The device is named by the token, never by the payload: every key uses
//! the token's device name, and the payload's `machine` is ignored. The
//! body is kept as plain text, so a payload cannot place a link, and a
//! record has no link or actions. A fixed notice settles the problem's
//! records and is remembered in the outbox's settled-problems table, so a
//! replayed or reordered notice for a settled problem is dropped.
//!
//! The daemon authenticates the token and bounds the request; this module
//! parses the payload and writes the outbox.

use super::ingress::{IngressError, IngressOutcome};
use super::outbox::Outbox;
use super::NotificationPersonConfig;
use super::{cut, plan_deliveries, Notification, NotificationKind, NotificationLevel};
use serde::Deserialize;
use std::fmt::Write as _;

/// The largest request body a `forward` token may send.
pub const MAX_FORWARD_BODY_BYTES: usize = 64 * 1024;
/// Records one device may make per rolling hour.
pub const FORWARD_PER_HOUR: usize = 60;
const MAX_WIKI_CHARS: usize = 100;
const MAX_GROUP_WIKIS: usize = 50;
const MAX_TITLE_CHARS: usize = 120;
const MAX_BODY_CHARS: usize = 16 * 1024;
const MAX_NOTICE_ID_CHARS: usize = 64;
/// The most problem keys one fixed notice may close, as many as a device's
/// ledger keeps on one: a refused fix would be given up for good.
const MAX_CLOSES: usize = 512;
const HOUR_MS: i64 = 60 * 60 * 1_000;
const SYNC_RECOVERED: &str = "sync_recovered";
/// The event of `vulcan notify forward test`'s sample notice.
pub const SYNC_FORWARD_TEST: &str = "sync_forward_test";
const SYNC_REMINDER: &str = "sync_reminder";

/// Who forwards: a `forward` token and its settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForwardSource {
    /// The device's name: its identity in every key.
    pub device: String,
    pub person: String,
    pub may_alert: bool,
}

impl ForwardSource {
    /// The prefix of every key of this device's records.
    #[must_use]
    pub fn key_prefix(&self) -> String {
        format!("forward:{}:", self.device)
    }
}

/// What a forwarded notice is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForwardedKind {
    Opened,
    Reminder,
    Fixed,
    /// A sample from `vulcan notify forward test`: a `silent` record that
    /// settles nothing and is settled by nothing.
    Test,
}

/// One sync notice a device forwarded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForwardedNotice {
    pub kind: ForwardedKind,
    /// `<problem id>:<opened|reminder-N|fixed>`.
    pub notice_id: String,
    /// The notice id before its last `:`.
    pub problem: String,
    /// Every wiki the notice names, the first being its own.
    pub wikis: Vec<String>,
    pub cause: Option<String>,
    /// The notice's headline without its `<wiki> on <machine>: ` prefix.
    pub what: String,
    pub body: String,
    /// On a fixed notice, the problem keys the device says are now really
    /// closed (a group's only with its last member's fix); absent from an
    /// older device, when the notice's own key is settled.
    pub closes: Option<Vec<String>>,
}

/// The sync notice event a device's Webhook sink sends (`alerts.rs`,
/// version 1, with the rendered title and body). Fields not read here are
/// ignored, so new optional event fields need no change.
#[derive(Debug, Deserialize)]
struct NoticePayload {
    event: String,
    wiki_id: String,
    #[serde(default)]
    wikis: Vec<String>,
    notice_id: Option<String>,
    cause: Option<String>,
    #[serde(default)]
    title: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    closes: Option<Vec<String>>,
}

/// What a `forward` token may send.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ForwardRequest {
    Notice(ForwardedNotice),
    Heartbeat(super::devices::Heartbeat),
}

/// Parses a forwarded request: a heartbeat when it has `"type":
/// "heartbeat"`, otherwise a sync notice.
pub fn parse_forward(body: &[u8]) -> Result<ForwardRequest, IngressError> {
    if body.len() > MAX_FORWARD_BODY_BYTES {
        return Err(invalid(format!(
            "a forwarded request is at most {MAX_FORWARD_BODY_BYTES} bytes"
        )));
    }
    let value: serde_json::Value = serde_json::from_slice(body)
        .map_err(|error| invalid(format!("the body is not JSON: {error}")))?;
    if value.get("type").and_then(serde_json::Value::as_str) == Some("heartbeat") {
        let heartbeat: super::devices::Heartbeat = serde_json::from_value(value)
            .map_err(|error| invalid(format!("not a heartbeat: {error}")))?;
        heartbeat.validate()?;
        return Ok(ForwardRequest::Heartbeat(heartbeat));
    }
    parse_forward_notice(body).map(ForwardRequest::Notice)
}

/// Parses a forwarded notice.
pub fn parse_forward_notice(body: &[u8]) -> Result<ForwardedNotice, IngressError> {
    if body.len() > MAX_FORWARD_BODY_BYTES {
        return Err(invalid(format!(
            "a forwarded request is at most {MAX_FORWARD_BODY_BYTES} bytes"
        )));
    }
    let payload: NoticePayload = serde_json::from_slice(body)
        .map_err(|error| invalid(format!("not a forwarded sync notice: {error}")))?;
    let kind = match payload.event.as_str() {
        SYNC_RECOVERED => ForwardedKind::Fixed,
        SYNC_FORWARD_TEST => ForwardedKind::Test,
        SYNC_REMINDER => ForwardedKind::Reminder,
        event if event.starts_with("sync_") => ForwardedKind::Opened,
        event => return Err(invalid(format!("`{event}` is not a sync notice event"))),
    };
    let notice_id = payload
        .notice_id
        .ok_or_else(|| invalid("a forwarded notice needs its `notice_id`".to_string()))?;
    let problem = notice_id
        .rsplit_once(':')
        .map(|(problem, _)| problem.to_string())
        .filter(|problem| !problem.is_empty() && problem != super::devices::STALE_KEY)
        .ok_or_else(|| invalid("`notice_id` is `<problem>:<notice>`, not `stale`".to_string()))?;
    if let Some(closes) = &payload.closes {
        if closes.len() > MAX_CLOSES || !closes.iter().all(|key| valid_key(key)) {
            return Err(invalid(format!(
                "`closes` lists at most {MAX_CLOSES} problem keys of letters, digits, `:` and `-`, not `stale`"
            )));
        }
    }
    if notice_id.len() > MAX_NOTICE_ID_CHARS
        || !notice_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b':' | b'-'))
    {
        return Err(invalid(format!(
            "`notice_id` is at most {MAX_NOTICE_ID_CHARS} letters, digits, `:` and `-`"
        )));
    }
    let mut wikis = vec![payload.wiki_id];
    for wiki in payload.wikis {
        if !wikis.contains(&wiki) {
            wikis.push(wiki);
        }
    }
    if wikis.len() > MAX_GROUP_WIKIS {
        return Err(invalid(format!(
            "a forwarded notice names at most {MAX_GROUP_WIKIS} wikis"
        )));
    }
    if let Some(bad) = wikis.iter().find(|wiki| !valid_wiki(wiki)) {
        return Err(invalid(format!(
            "`{}` is not a wiki id: 1 to {MAX_WIKI_CHARS} characters without spaces or control characters",
            cut(bad, 40)
        )));
    }
    let title = payload.title.trim();
    // The device's headline reads `<wiki> on <machine>: <what>`; the device
    // named there is the payload's, so only what follows is kept.
    let what = title
        .split_once(": ")
        .map_or(title, |(_, what)| what)
        .trim();
    let what = if what.is_empty() {
        "sync needs attention"
    } else {
        what
    };
    Ok(ForwardedNotice {
        kind,
        notice_id,
        problem,
        wikis,
        cause: payload.cause.map(|cause| cut(cause.trim(), 100)),
        what: cut(what, MAX_TITLE_CHARS),
        body: cut(payload.body.trim(), MAX_BODY_CHARS),
        closes: (kind == ForwardedKind::Fixed)
            .then_some(payload.closes)
            .flatten(),
    })
}

/// A problem key: at most 64 letters, digits, `:` and `-`, and never the
/// key of a device's staleness.
fn valid_key(key: &str) -> bool {
    !key.is_empty()
        && key != super::devices::STALE_KEY
        && key.len() <= MAX_NOTICE_ID_CHARS
        && key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b':' | b'-'))
}

fn valid_wiki(wiki: &str) -> bool {
    !wiki.is_empty()
        && wiki.chars().count() <= MAX_WIKI_CHARS
        && !wiki
            .chars()
            .any(|character| character.is_control() || character.is_whitespace())
}

fn invalid(message: String) -> IngressError {
    IngressError::Invalid(message)
}

/// The level of a forwarded notice (design §5.2): `alert` only for a token
/// that may alert and a branch pause or shared identity, never for a
/// reminder; `silent` for a fixed notice; `notify` otherwise.
fn level(source: &ForwardSource, notice: &ForwardedNotice) -> NotificationLevel {
    match notice.kind {
        ForwardedKind::Fixed | ForwardedKind::Test => NotificationLevel::Silent,
        ForwardedKind::Opened
            if source.may_alert
                && matches!(
                    notice.cause.as_deref(),
                    Some("branch-paused" | "shared-identity")
                ) =>
        {
            NotificationLevel::Alert
        }
        ForwardedKind::Opened | ForwardedKind::Reminder => NotificationLevel::Notify,
    }
}

/// Records a device's forwarded notice in the collector `vault` for its
/// person. A fixed notice settles the problem's records, remembers the
/// settlement, and is itself a `silent` record; a notice for a problem
/// settled before is dropped (counted as a duplicate, so the device's
/// ledger marks it delivered).
pub fn record_forwarded(
    outbox: &mut Outbox,
    person: Option<&NotificationPersonConfig>,
    vault: &str,
    source: &ForwardSource,
    notice: &ForwardedNotice,
    now_ms: i64,
) -> Result<IngressOutcome, IngressError> {
    let person_config = person.ok_or_else(|| IngressError::UnknownPerson(source.person.clone()))?;
    let prefix = source.key_prefix();
    let settles = format!("{prefix}{}", notice.problem);
    let mut outcome = IngressOutcome::default();
    if outbox.forward_settled(&source.device, &notice.problem)? {
        outcome.duplicates += 1;
        return Ok(outcome);
    }
    if notice.kind == ForwardedKind::Fixed {
        // Each fix leaves a 90-day row, so fixes count against the hourly
        // limit too; the device retries a refused one later. A fix that
        // arrives before its opening is remembered all the same.
        if outbox.forward_settled_since(&source.device, now_ms - HOUR_MS)? >= FORWARD_PER_HOUR {
            outcome.rate_limited += 1;
            return Ok(outcome);
        }
        // Exactly what the device says is closed: a group member's fix
        // leaves the group's key to the last member's.
        let closes = notice
            .closes
            .clone()
            .unwrap_or_else(|| vec![notice.problem.clone()]);
        for key in closes {
            outcome.settled += outbox.settle(&format!("{prefix}{key}"), now_ms)?;
            outbox.put_forward_settled(&source.device, &key, now_ms)?;
        }
    }
    if outbox.count_since(&prefix, now_ms - HOUR_MS)? >= FORWARD_PER_HOUR {
        outcome.rate_limited += 1;
        return Ok(outcome);
    }
    let own = &notice.wikis[0];
    let subject = if notice.wikis.len() > 1 {
        format!(
            "{} wikis on {}: {}",
            notice.wikis.len(),
            source.device,
            notice.what
        )
    } else {
        format!("{own} on {}: {}", source.device, notice.what)
    };
    let mut body = notice.body.clone();
    if notice.wikis.len() > 1 {
        if !body.is_empty() {
            body.push_str("\n\n");
        }
        let _ = write!(body, "Wikis: {}", notice.wikis.join(", "));
    }
    if !body.is_empty() {
        body.push_str("\n\n");
    }
    let _ = write!(body, "Forwarded from {}", source.device);
    let mut record = Notification::new(
        NotificationKind::Sync,
        level(source, notice),
        &source.person,
        vault,
        format!("{prefix}{}", notice.notice_id),
        &subject,
        body,
    )
    .plain()
    .threaded(settles.clone());
    if !matches!(notice.kind, ForwardedKind::Fixed | ForwardedKind::Test) {
        record = record.settling(settles);
    }
    record.created_ms = now_ms;
    let deliveries = plan_deliveries(&record, person_config, now_ms);
    if deliveries.is_empty() {
        outcome.unrouted += 1;
        return Ok(outcome);
    }
    if outbox.enqueue(&record, &deliveries, now_ms)? {
        outcome.recorded.push(record.id);
    } else {
        outcome.duplicates += 1;
    }
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn person() -> NotificationPersonConfig {
        NotificationPersonConfig {
            email: Some("eric@example.org".to_string()),
            routes: BTreeMap::from([("sync".to_string(), vec!["email".to_string()])]),
            ..NotificationPersonConfig::default()
        }
    }

    fn source(may_alert: bool) -> ForwardSource {
        ForwardSource {
            device: "mako".to_string(),
            person: "eric".to_string(),
            may_alert,
        }
    }

    fn payload(event: &str, notice_id: &str, cause: &str) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({
            "version": 1,
            "event": event,
            "severity": "warning",
            "job_id": "job-1",
            "wiki_id": "grimoire",
            "state": "failed",
            "retryable": false,
            "notice_id": notice_id,
            "class": "needs-you",
            "cause": cause,
            "machine": "citadel",
            "title": "grimoire on citadel: the branch needs you",
            "body": "See [this](https://evil.example.org) <b>now</b>.",
        }))
        .unwrap()
    }

    fn outbox() -> (tempfile::TempDir, Outbox) {
        let temporary = tempfile::tempdir().unwrap();
        let outbox = Outbox::open(temporary.path()).unwrap();
        (temporary, outbox)
    }

    fn record(
        outbox: &mut Outbox,
        source: &ForwardSource,
        body: &[u8],
        now: i64,
    ) -> IngressOutcome {
        let notice = parse_forward_notice(body).unwrap();
        record_forwarded(outbox, Some(&person()), "grimoire", source, &notice, now).unwrap()
    }

    fn rows(outbox: &Outbox) -> Vec<Notification> {
        outbox
            .due(i64::MAX, 100)
            .unwrap()
            .into_iter()
            .map(|due| due.notification)
            .collect()
    }

    #[test]
    fn a_notice_becomes_a_plain_text_record_named_by_the_token_device() {
        let (_temporary, mut outbox) = outbox();
        let outcome = record(
            &mut outbox,
            &source(true),
            &payload("sync_branch_paused", "01PROB:opened", "branch-paused"),
            1_000,
        );
        assert_eq!(outcome.recorded.len(), 1);
        let records = rows(&outbox);
        let record = &records[0];
        assert_eq!(record.kind, NotificationKind::Sync);
        assert_eq!(record.level, NotificationLevel::Alert);
        assert_eq!(record.vault, "grimoire");
        assert_eq!(record.dedupe, "forward:mako:01PROB:opened");
        assert_eq!(record.settles.as_deref(), Some("forward:mako:01PROB"));
        assert_eq!(record.subject, "grimoire on mako: the branch needs you");
        assert!(
            !record.subject.contains("citadel"),
            "payload identity is ignored"
        );
        assert!(record.plain_text);
        assert!(record.body.ends_with("Forwarded from mako"));
        assert!(record.link.is_none() && record.actions.is_empty());
    }

    #[test]
    fn alerts_need_the_token_and_never_come_from_reminders() {
        let (_temporary, mut outbox) = outbox();
        record(
            &mut outbox,
            &source(false),
            &payload("sync_branch_paused", "01A:opened", "branch-paused"),
            1_000,
        );
        record(
            &mut outbox,
            &source(true),
            &payload("sync_reminder", "01B:reminder-1", "branch-paused"),
            1_000,
        );
        record(
            &mut outbox,
            &source(true),
            &payload("sync_failed", "01C:opened", "authentication"),
            1_000,
        );
        assert!(rows(&outbox)
            .iter()
            .all(|record| record.level == NotificationLevel::Notify));
    }

    #[test]
    fn a_replay_is_one_record_and_a_settled_problem_stays_settled() {
        let (_temporary, mut outbox) = outbox();
        let opened = payload("sync_failed", "01PROB:opened", "authentication");
        record(&mut outbox, &source(true), &opened, 1_000);
        let again = record(&mut outbox, &source(true), &opened, 2_000);
        assert_eq!(again.duplicates, 1);
        let fixed = record(
            &mut outbox,
            &source(true),
            &payload("sync_recovered", "01PROB:fixed", "authentication"),
            3_000,
        );
        assert_eq!(fixed.settled, 1);
        assert_eq!(fixed.recorded.len(), 1);
        let records = rows(&outbox);
        assert_eq!(records.len(), 1, "only the fixed record is still due");
        assert_eq!(records[0].level, NotificationLevel::Silent);
        assert!(records[0].settles.is_none());

        // A replay of the opening after the fix, even a month later, is
        // dropped rather than opening the problem again.
        let month = 30 * 24 * 60 * 60 * 1_000;
        let replay = record(&mut outbox, &source(true), &opened, 3_000 + month);
        assert!(replay.recorded.is_empty());
        assert_eq!(replay.duplicates, 1);
        outbox.prune(3_000 + month).unwrap();
        let replay = record(&mut outbox, &source(true), &opened, 3_000 + month);
        assert!(
            replay.recorded.is_empty(),
            "kept through pruning for 90 days"
        );
        // Another device's problem of the same id is its own.
        let other = ForwardSource {
            device: "normandy".to_string(),
            ..source(true)
        };
        assert_eq!(
            record(&mut outbox, &other, &opened, 4_000).recorded.len(),
            1
        );
    }

    #[test]
    fn a_test_notice_is_a_silent_record_that_settles_nothing() {
        let (_temporary, mut outbox) = outbox();
        let opened = payload("sync_failed", "01PROB:opened", "network");
        record(&mut outbox, &source(true), &opened, 1_000);
        let test = serde_json::to_vec(&serde_json::json!({
            "event": SYNC_FORWARD_TEST,
            "wiki_id": "grimoire",
            "notice_id": "test-01TEST:test",
            "title": "grimoire on mako: forwarding works",
            "body": "A test notice from `vulcan notify forward test`.",
        }))
        .unwrap();
        let outcome = record(&mut outbox, &source(true), &test, 2_000);
        assert_eq!((outcome.recorded.len(), outcome.settled), (1, 0));
        let records = rows(&outbox);
        assert_eq!(records.len(), 2);
        let sample = records
            .iter()
            .find(|record| record.subject.ends_with("forwarding works"))
            .unwrap();
        assert_eq!(sample.level, NotificationLevel::Silent);
        assert!(sample.settles.is_none());
    }

    #[test]
    fn fixes_are_limited_per_hour_and_remembered_before_their_opening() {
        let (_temporary, mut outbox) = outbox();
        // A fix that arrives before its opening still blocks the opening.
        record(
            &mut outbox,
            &source(true),
            &payload("sync_recovered", "01EARLY:fixed", "network"),
            1_000,
        );
        let late = record(
            &mut outbox,
            &source(true),
            &payload("sync_failed", "01EARLY:opened", "network"),
            2_000,
        );
        assert!(late.recorded.is_empty());
        // A flood of fixes (a stolen token) stops at the hourly limit.
        for index in 1..FORWARD_PER_HOUR {
            record(
                &mut outbox,
                &source(true),
                &payload("sync_recovered", &format!("01F{index}:fixed"), "network"),
                3_000,
            );
        }
        let refused = record(
            &mut outbox,
            &source(true),
            &payload("sync_recovered", "01FLOOD:fixed", "network"),
            4_000,
        );
        assert_eq!(refused.rate_limited, 1);
        assert!(!outbox.forward_settled("mako", "01FLOOD").unwrap());
        assert_eq!(
            outbox.forward_settled_since("mako", 0).unwrap(),
            FORWARD_PER_HOUR
        );
    }

    #[test]
    fn settled_problems_are_capped_per_device() {
        let (_temporary, outbox) = outbox();
        let cap = usize::try_from(super::super::outbox::MAX_FORWARD_SETTLED_PER_DEVICE).unwrap();
        for index in 0..cap + 5 {
            outbox
                .put_forward_settled("mako", &format!("p{index}"), i64::try_from(index).unwrap())
                .unwrap();
        }
        assert_eq!(outbox.forward_settled_since("mako", -1).unwrap(), cap);
        assert!(
            !outbox.forward_settled("mako", "p0").unwrap(),
            "the oldest go"
        );
        assert!(outbox
            .forward_settled("mako", &format!("p{}", cap + 4))
            .unwrap());
    }

    #[test]
    fn a_grouped_notice_names_its_wikis() {
        let (_temporary, mut outbox) = outbox();
        let body = serde_json::to_vec(&serde_json::json!({
            "event": "sync_failed",
            "wiki_id": "grimoire",
            "wikis": ["grimoire", "saga", "mimir"],
            "notice_id": "01NET:opened",
            "cause": "network",
            "title": "3 wikis on mako: cannot reach the remote",
            "body": "No network.",
        }))
        .unwrap();
        record(&mut outbox, &source(true), &body, 1_000);
        let record = &rows(&outbox)[0];
        assert_eq!(record.subject, "3 wikis on mako: cannot reach the remote");
        assert!(record.body.contains("Wikis: grimoire, saga, mimir"));
    }

    #[test]
    fn a_device_takes_sixty_records_an_hour() {
        let (_temporary, mut outbox) = outbox();
        for index in 0..FORWARD_PER_HOUR {
            let body = payload("sync_failed", &format!("01P{index}:opened"), "network");
            assert_eq!(
                record(&mut outbox, &source(true), &body, 1_000)
                    .recorded
                    .len(),
                1
            );
        }
        let limited = record(
            &mut outbox,
            &source(true),
            &payload("sync_failed", "01LAST:opened", "network"),
            2_000,
        );
        assert_eq!(limited.rate_limited, 1);
        assert_eq!(
            record(
                &mut outbox,
                &source(true),
                &payload("sync_failed", "01LAST:opened", "network"),
                2_000 + HOUR_MS,
            )
            .recorded
            .len(),
            1
        );
    }

    #[test]
    fn forwarded_payloads_are_checked() {
        let base = serde_json::json!({
            "event": "sync_failed", "wiki_id": "grimoire", "notice_id": "01P:opened",
        });
        assert!(parse_forward_notice(&serde_json::to_vec(&base).unwrap()).is_ok());
        let with = |key: &str, value: serde_json::Value| {
            let mut payload = base.clone();
            payload[key] = value;
            serde_json::to_vec(&payload).unwrap()
        };
        for invalid in [
            with("event", serde_json::json!("integration_route_failed")),
            with("notice_id", serde_json::Value::Null),
            with("notice_id", serde_json::json!("no-colon")),
            with("notice_id", serde_json::json!("bad id:opened")),
            with("wiki_id", serde_json::json!("has space")),
            with("wiki_id", serde_json::json!("x".repeat(101))),
            with(
                "wikis",
                serde_json::json!((0..51).map(|index| format!("w{index}")).collect::<Vec<_>>()),
            ),
            br#"{"subject": "a notify payload"}"#.to_vec(),
            vec![b' '; MAX_FORWARD_BODY_BYTES + 1],
        ] {
            assert!(
                matches!(
                    parse_forward_notice(&invalid),
                    Err(IngressError::Invalid(_))
                ),
                "{}",
                String::from_utf8_lossy(&invalid[..invalid.len().min(120)])
            );
        }
        let long =
            parse_forward_notice(&with("title", serde_json::json!("x".repeat(500)))).unwrap();
        assert_eq!(long.what.chars().count(), MAX_TITLE_CHARS);
    }

    #[test]
    fn an_unknown_person_is_refused() {
        let (_temporary, mut outbox) = outbox();
        let notice =
            parse_forward_notice(&payload("sync_failed", "01P:opened", "network")).unwrap();
        assert!(matches!(
            record_forwarded(&mut outbox, None, "grimoire", &source(true), &notice, 1),
            Err(IngressError::UnknownPerson(_))
        ));
    }
}
