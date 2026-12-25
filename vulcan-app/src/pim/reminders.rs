//! Reminders for the items of calendar and contact sources
//! (`docs/specs/calendars-and-contacts.md`, Reminders).
//!
//! A source opts in with `[integrations.routes.<name>.reminders]`: `alarms`
//! mirrors the `DISPLAY` and `AUDIO` `VALARM`s of its events, `rules` reminds
//! a duration `before` items start or `at` a local time on their day. The
//! chat bot's reminder ledger (`crate::chat::reminders`) delivers what this
//! plans, on the route's owner device only.
//!
//! Plans are recomputed from the replica, never stored, so a refresh needs
//! no bookkeeping: every reminder has a key derived from its source, UID,
//! start and rule, which the ledger sends at most once. A moved event has a
//! new start and so a new key (its old reminder is dropped unsent, or its
//! sent message is updated), and a removed one is no longer planned.
//! Reminders that came due before the source's last baseline (a first load
//! or a full resync) are planned but marked `silent`, never sent: they are
//! not news.

use std::collections::BTreeSet;

use jiff::tz::TimeZone;
use jiff::{Span, Timestamp, ToSpan};
use vulcan_core::config::{
    IntegrationConnectorConfig, SourceReminderKind, SourceReminderMode, SourceRemindersConfig,
    VaultConfig,
};
use vulcan_core::expression::functions::parse_duration_string;
use vulcan_core::pim::contentline::Document;
use vulcan_core::pim::ical::{project, Alarm, DateValue, Event, Trigger};
use vulcan_core::pim::identity::disambiguate_uids;
use vulcan_core::pim::occurrences::{occurrences, Occurrence, Window};
use vulcan_core::pim::tz::ZoneResolver;
use vulcan_core::{PermissionGuard, VaultPaths};

use super::replica::{meta, replica_path, Replica};
use super::sources::reference_routes;
use crate::integrations::ensure_route_owner;

/// How far ahead source reminders are planned. Plans are rebuilt at least
/// hourly, so this only needs to outlast one plan.
pub const SOURCE_REMINDER_HORIZON_MS: i64 = 48 * 60 * 60 * 1_000;
/// How far before an occurrence's start its `VALARM`s are looked for.
/// Alarms set further ahead are not planned.
const ALARM_LEAD_DAYS: i64 = 7;
const DAY_MS: i64 = 24 * 60 * 60 * 1_000;
/// Occurrences generated per series while planning.
const SERIES_LIMIT: usize = 1_000;

/// One reminder for an item of a source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceReminder {
    pub source: String,
    /// The ledger key, `pim:<source>:<uid>:<start>:<rule>`: one send per
    /// occurrence, start and rule.
    pub key: String,
    /// The item, `pim:<source>:<uid>:<recurrence-id>` (empty for a single
    /// event or a birthday), which stays the same when an occurrence moves.
    pub item_key: String,
    pub kind: SourceReminderKind,
    pub notify_ms: i64,
    pub start_ms: i64,
    pub title: String,
    pub location: Option<String>,
    /// Came due before the source's last baseline: keep it in the plan, so
    /// a message already sent stays, but never send it.
    pub silent: bool,
}

/// The source reminders of one recipient.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SourceReminders {
    /// Ordered by notify time.
    pub reminders: Vec<SourceReminder>,
    /// Sources with reminders on whose replica could not be read; their
    /// sent messages are left alone rather than treated as removed.
    pub skipped: Vec<String>,
}

/// Plan the reminders due in `[from_ms, to_ms)` of every enabled source with
/// reminders on that `guard` may read, this device owns, and that reminds
/// `recipient` (any of the names a bot user goes by: its `hub_human`, its
/// platform id). Times are local to `zone`.
pub fn plan_source_reminders(
    paths: &VaultPaths,
    config: &VaultConfig,
    guard: &impl PermissionGuard,
    recipient: &[&str],
    from_ms: i64,
    to_ms: i64,
    zone: &TimeZone,
) -> SourceReminders {
    let mut planned = SourceReminders::default();
    for (name, route) in reference_routes(config) {
        let Some(settings) = route.reminders.as_ref() else {
            continue;
        };
        if !route.enabled
            || settings.mode == SourceReminderMode::None
            || !reminds(settings, recipient)
            || guard.check_source_read(name).is_err()
            || ensure_route_owner(name, route).is_err()
        {
            continue;
        }
        let path = replica_path(paths, name);
        if !path.exists() {
            continue;
        }
        let Some(texts) = Replica::open_read_only(&path).and_then(|replica| {
            let baseline = replica
                .meta(meta::BASELINE)
                .ok()?
                .and_then(|value| value.parse::<i64>().ok())
                .map_or(i64::MIN, |seconds| seconds.saturating_mul(1_000));
            let texts = replica
                .resources()
                .ok()?
                .into_iter()
                .filter_map(|resource| String::from_utf8(resource.body).ok())
                .collect::<Vec<_>>();
            Some((baseline, texts))
        }) else {
            planned.skipped.push(name.clone());
            continue;
        };
        let (baseline_ms, texts) = texts;
        let mut plan = Planner {
            source: name,
            settings,
            zone,
            from_ms,
            to_ms,
            baseline_ms,
            out: &mut planned.reminders,
        };
        if route.connector == IntegrationConnectorConfig::Carddav {
            for text in &texts {
                plan.birthdays(text);
            }
        } else {
            for text in &texts {
                plan.events(text);
            }
        }
    }
    planned.reminders.sort_by(|left, right| {
        left.notify_ms
            .cmp(&right.notify_ms)
            .then_with(|| left.key.cmp(&right.key))
    });
    planned
        .reminders
        .dedup_by(|left, right| left.key == right.key);
    planned
}

/// The generation of every source with reminders on: a plan built while
/// these hold stays right, so a caller that keeps plans replans when one
/// moves (a refresh that changed the source, by any process).
#[must_use]
pub fn source_reminder_generations(paths: &VaultPaths, config: &VaultConfig) -> Vec<(String, u64)> {
    reference_routes(config)
        .filter(|(_, route)| {
            route
                .reminders
                .as_ref()
                .is_some_and(|settings| settings.mode != SourceReminderMode::None)
        })
        .map(|(name, _)| {
            let generation = Replica::open_read_only(&replica_path(paths, name))
                .and_then(|replica| replica.generation().ok())
                .unwrap_or(0);
            (name.clone(), generation)
        })
        .collect()
}

/// Whether `settings` reminds a user known by any of `names`.
fn reminds(settings: &SourceRemindersConfig, names: &[&str]) -> bool {
    settings.recipients.is_empty()
        || settings
            .recipients
            .iter()
            .any(|recipient| names.contains(&recipient.trim()))
}

/// When a rule fires relative to an item.
#[derive(Debug, Clone, Copy)]
enum When {
    BeforeMs(i64),
    At(jiff::civil::Time),
}

struct Planner<'a> {
    source: &'a str,
    settings: &'a SourceRemindersConfig,
    zone: &'a TimeZone,
    from_ms: i64,
    to_ms: i64,
    baseline_ms: i64,
    out: &'a mut Vec<SourceReminder>,
}

impl Planner<'_> {
    /// The configured rules applying to `kind`, with their indexes.
    fn rules(&self, kind: SourceReminderKind) -> Vec<(usize, When)> {
        if self.settings.mode != SourceReminderMode::Rules {
            return Vec::new();
        }
        self.settings
            .rules
            .iter()
            .enumerate()
            .filter(|(_, rule)| rule.kinds.is_empty() || rule.kinds.contains(&kind))
            .filter_map(|(index, rule)| {
                let when = match (rule.before.as_deref(), rule.at.as_deref()) {
                    (Some(before), None) => {
                        When::BeforeMs(parse_duration_string(before.trim())?.max(0))
                    }
                    (None, Some(at)) => {
                        When::At(jiff::civil::Time::strptime("%H:%M", at.trim()).ok()?)
                    }
                    _ => return None,
                };
                Some((index, when))
            })
            .collect()
    }

    /// How long before an item's start its reminders may fire.
    fn lead_ms(&self) -> i64 {
        let rules = self
            .settings
            .rules
            .iter()
            .filter_map(|rule| parse_duration_string(rule.before.as_deref()?.trim()))
            .max()
            .unwrap_or(0);
        let alarms = if self.settings.mode == SourceReminderMode::Alarms {
            ALARM_LEAD_DAYS * DAY_MS
        } else {
            0
        };
        rules.max(alarms).max(DAY_MS)
    }

    fn rule_time(&self, when: When, start_ms: i64, day: jiff::civil::Date) -> Option<i64> {
        match when {
            When::BeforeMs(before) => Some(start_ms.saturating_sub(before)),
            When::At(time) => self
                .zone
                .to_ambiguous_timestamp(day.to_datetime(time))
                .compatible()
                .ok()
                .map(Timestamp::as_millisecond),
        }
    }

    fn push(&mut self, reminder: SourceReminder) {
        if reminder.notify_ms >= self.from_ms && reminder.notify_ms < self.to_ms {
            self.out.push(SourceReminder {
                silent: reminder.notify_ms < self.baseline_ms,
                ..reminder
            });
        }
    }

    fn events(&mut self, text: &str) {
        let lead = self.lead_ms();
        let (Some(from), Some(to)) = (
            ms_timestamp(self.from_ms.saturating_sub(lead)),
            ms_timestamp(self.to_ms.saturating_add(lead)),
        ) else {
            return;
        };
        let document = Document::parse(text);
        let (mut calendar, roots) = project(&document);
        disambiguate_uids(&mut calendar);
        let (zones, _) = ZoneResolver::from_calendar(&document, &roots);
        let window = Window {
            from,
            to,
            zone: self.zone.clone(),
            series_limit: SERIES_LIMIT,
        };
        for occurrence in occurrences(&calendar, &zones, &window).occurrences {
            if occurrence.status.as_deref() == Some("CANCELLED") {
                continue;
            }
            let Some(event) = calendar.events.get(occurrence.event) else {
                continue;
            };
            self.occurrence(&occurrence, event, &zones);
        }
    }

    fn occurrence(&mut self, occurrence: &Occurrence, event: &Event, zones: &ZoneResolver) {
        let uid = occurrence.uid.clone().unwrap_or_default();
        let start_ms = occurrence.span.0.as_millisecond();
        let day = occurrence.span.0.to_zoned(self.zone.clone()).date();
        let start = if occurrence.all_day {
            day.to_string()
        } else {
            occurrence.span.0.to_string()
        };
        let kind = if occurrence.all_day {
            SourceReminderKind::AllDay
        } else {
            SourceReminderKind::Timed
        };
        let base = SourceReminder {
            source: self.source.to_string(),
            key: String::new(),
            item_key: format!(
                "pim:{}:{uid}:{}",
                self.source,
                occurrence.recurrence_id.as_deref().unwrap_or_default()
            ),
            kind,
            notify_ms: 0,
            start_ms,
            title: occurrence
                .summary
                .clone()
                .unwrap_or_else(|| "(untitled event)".to_string()),
            location: occurrence.location.clone(),
            silent: false,
        };
        let source = self.source;
        let key = |rule: String| format!("pim:{source}:{uid}:{start}:{rule}");
        for (index, when) in self.rules(kind) {
            if let Some(notify_ms) = self.rule_time(when, start_ms, day) {
                self.push(SourceReminder {
                    key: key(format!("rule{index}")),
                    notify_ms,
                    ..base.clone()
                });
            }
        }
        if self.settings.mode == SourceReminderMode::Alarms {
            for (index, alarm) in event.alarms.iter().enumerate() {
                if let Some(notify_ms) = self.alarm_time(alarm, occurrence, zones) {
                    self.push(SourceReminder {
                        key: key(format!("alarm{index}")),
                        notify_ms,
                        ..base.clone()
                    });
                }
            }
        }
    }

    /// When `alarm` fires for `occurrence`: `None` for alarms that only send
    /// mail or run procedures, acknowledged ones, and unreadable triggers.
    fn alarm_time(
        &self,
        alarm: &Alarm,
        occurrence: &Occurrence,
        zones: &ZoneResolver,
    ) -> Option<i64> {
        if alarm.acknowledged || !matches!(alarm.action.as_deref(), Some("DISPLAY" | "AUDIO")) {
            return None;
        }
        let at = match alarm.trigger.as_ref()? {
            Trigger::Relative {
                offset,
                related_to_end,
            } => {
                let base = if *related_to_end {
                    occurrence.span.1
                } else {
                    occurrence.span.0
                };
                // Nominal days follow the calendar in the viewer's zone, so
                // a "1 day before" alarm keeps its local time across DST.
                base.to_zoned(self.zone.clone())
                    .checked_add(Span::new().days(offset.signed_days()))
                    .ok()?
                    .timestamp()
                    .checked_add(offset.signed_seconds().seconds())
                    .ok()?
            }
            Trigger::Absolute { at } => match at {
                DateValue::Utc(at) => *at,
                DateValue::Zoned { datetime, tzid } => {
                    zones.resolve(tzid)?.to_timestamp(*datetime)?
                }
                DateValue::Floating(local) => {
                    self.zone.to_ambiguous_timestamp(*local).compatible().ok()?
                }
                DateValue::Date(date) => self
                    .zone
                    .to_ambiguous_timestamp(date.to_datetime(jiff::civil::Time::midnight()))
                    .compatible()
                    .ok()?,
            },
        };
        Some(at.as_millisecond())
    }

    fn birthdays(&mut self, text: &str) {
        let rules = self.rules(SourceReminderKind::Birthday);
        if rules.is_empty() {
            return;
        }
        let lead = self.lead_ms();
        let (Some(first), Some(last)) = (
            ms_timestamp(self.from_ms.saturating_sub(lead)),
            ms_timestamp(self.to_ms.saturating_add(DAY_MS)),
        ) else {
            return;
        };
        let first = first.to_zoned(self.zone.clone()).date();
        let last = last.to_zoned(self.zone.clone()).date();
        let days = first
            .series(1.day())
            .take_while(|day| *day <= last)
            .collect::<Vec<_>>();
        let mut seen = BTreeSet::new();
        for contact in vulcan_core::pim::vcard::project(&Document::parse(text)).contacts {
            let Some(birthday) = contact.birthday else {
                continue;
            };
            let (Some(month), Some(date)) = (birthday.month, birthday.day) else {
                continue;
            };
            let name = contact
                .display_name()
                .unwrap_or_else(|| "(unnamed contact)".to_string());
            let uid = contact.uid.clone().unwrap_or_else(|| name.clone());
            for day in &days {
                let leap_day_moved = day.month() == 2 && day.day() == 28 && !day.in_leap_year();
                if !((month == day.month() && date == day.day())
                    || (leap_day_moved && month == 2 && date == 29))
                    || !seen.insert((uid.clone(), *day))
                {
                    continue;
                }
                let Some(start_ms) = self
                    .zone
                    .to_ambiguous_timestamp(day.to_datetime(jiff::civil::Time::midnight()))
                    .compatible()
                    .ok()
                    .map(Timestamp::as_millisecond)
                else {
                    continue;
                };
                let title = match birthday.year.map(|year| day.year() - year) {
                    Some(age) if age > 0 => format!("{name}'s birthday ({age})"),
                    _ => format!("{name}'s birthday"),
                };
                for (index, when) in &rules {
                    if let Some(notify_ms) = self.rule_time(*when, start_ms, *day) {
                        self.push(SourceReminder {
                            source: self.source.to_string(),
                            key: format!("pim:{}:{uid}:{day}:rule{index}", self.source),
                            item_key: format!("pim:{}:{uid}:", self.source),
                            kind: SourceReminderKind::Birthday,
                            notify_ms,
                            start_ms,
                            title: title.clone(),
                            location: None,
                            silent: false,
                        });
                    }
                }
            }
        }
    }
}

fn ms_timestamp(ms: i64) -> Option<Timestamp> {
    Timestamp::from_millisecond(ms).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pim::replica::Resource;
    use vulcan_core::config::{
        IntegrationRouteAuthorityConfig, IntegrationRouteConfig, IntegrationRouteDirectionConfig,
        SourceReminderRuleConfig,
    };

    const HOUR: i64 = 60 * 60 * 1_000;

    fn at(text: &str) -> i64 {
        text.parse::<Timestamp>().unwrap().as_millisecond()
    }

    fn rule(
        before: Option<&str>,
        at: Option<&str>,
        kinds: &[SourceReminderKind],
    ) -> SourceReminderRuleConfig {
        SourceReminderRuleConfig {
            before: before.map(str::to_string),
            at: at.map(str::to_string),
            kinds: kinds.to_vec(),
        }
    }

    fn source(
        connector: IntegrationConnectorConfig,
        mode: SourceReminderMode,
        rules: Vec<SourceReminderRuleConfig>,
        recipients: &[&str],
    ) -> IntegrationRouteConfig {
        IntegrationRouteConfig {
            connector,
            profile: "p".into(),
            direction: IntegrationRouteDirectionConfig::Pull,
            authority: IntegrationRouteAuthorityConfig::Remote,
            reminders: Some(SourceRemindersConfig {
                mode,
                rules,
                recipients: recipients.iter().map(ToString::to_string).collect(),
            }),
            ..IntegrationRouteConfig::default()
        }
    }

    fn store(paths: &VaultPaths, name: &str, body: &str, baseline: Option<&str>) {
        let mut replica = Replica::open(&replica_path(paths, name)).unwrap();
        replica
            .replace_all(
                &[Resource {
                    href: "feed".into(),
                    etag: None,
                    body: body.as_bytes().to_vec(),
                }],
                &[
                    (meta::REFRESHED, Some("1796083200")),
                    (meta::BASELINE, baseline),
                ],
            )
            .unwrap();
    }

    fn setup() -> (tempfile::TempDir, VaultPaths, VaultConfig) {
        let dir = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(dir.path());
        (dir, paths, VaultConfig::default())
    }

    fn open_guard(paths: &VaultPaths) -> vulcan_core::ProfilePermissionGuard {
        vulcan_core::ProfilePermissionGuard::new(
            paths,
            vulcan_core::resolve_permission_profile(paths, None).unwrap(),
        )
    }

    fn berlin() -> TimeZone {
        TimeZone::get("Europe/Berlin").unwrap()
    }

    const WORK: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:standup\r\nDTSTART;TZID=Europe/Berlin:20261201T090000\r\nDTEND;TZID=Europe/Berlin:20261201T091500\r\nRRULE:FREQ=DAILY;COUNT=3\r\nSUMMARY:Standup\r\nLOCATION:Room 1\r\nBEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT10M\r\nEND:VALARM\r\nBEGIN:VALARM\r\nACTION:EMAIL\r\nTRIGGER:-PT1H\r\nEND:VALARM\r\nBEGIN:VALARM\r\nACTION:AUDIO\r\nTRIGGER:-PT5M\r\nACKNOWLEDGED:20261201T075500Z\r\nEND:VALARM\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nUID:holiday\r\nDTSTART;VALUE=DATE:20261202\r\nSUMMARY:Holiday\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nUID:gone\r\nDTSTART:20261201T120000Z\r\nSTATUS:CANCELLED\r\nSUMMARY:Gone\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";

    fn keys(planned: &SourceReminders) -> Vec<(String, i64, bool)> {
        planned
            .reminders
            .iter()
            .map(|r| (r.key.clone(), r.notify_ms, r.silent))
            .collect()
    }

    #[test]
    fn rules_plan_timed_and_all_day_items_in_the_window() {
        let (_dir, paths, mut config) = setup();
        config.integrations.routes.insert(
            "work".into(),
            source(
                IntegrationConnectorConfig::Caldav,
                SourceReminderMode::Rules,
                vec![
                    rule(Some("15m"), None, &[SourceReminderKind::Timed]),
                    rule(None, Some("08:00"), &[SourceReminderKind::AllDay]),
                ],
                &[],
            ),
        );
        store(&paths, "work", WORK, None);
        let from = at("2026-12-01T00:00:00Z");
        let planned = plan_source_reminders(
            &paths,
            &config,
            &open_guard(&paths),
            &["eric"],
            from,
            from + 48 * HOUR,
            &berlin(),
        );
        assert!(planned.skipped.is_empty());
        assert_eq!(
            keys(&planned),
            [
                (
                    "pim:work:standup:2026-12-01T08:00:00Z:rule0".to_string(),
                    at("2026-12-01T07:45:00Z"),
                    false
                ),
                (
                    "pim:work:holiday:2026-12-02:rule1".to_string(),
                    at("2026-12-02T07:00:00Z"),
                    false
                ),
                (
                    "pim:work:standup:2026-12-02T08:00:00Z:rule0".to_string(),
                    at("2026-12-02T07:45:00Z"),
                    false
                ),
            ]
        );
        let first = &planned.reminders[0];
        assert_eq!(first.title, "Standup");
        assert_eq!(first.location.as_deref(), Some("Room 1"));
        assert_eq!(first.item_key, "pim:work:standup:2026-12-01T09:00:00");
        assert_eq!(planned.reminders[1].item_key, "pim:work:holiday:");
    }

    #[test]
    fn alarms_mirror_display_and_audio_alarms_not_acknowledged() {
        let (_dir, paths, mut config) = setup();
        config.integrations.routes.insert(
            "work".into(),
            source(
                IntegrationConnectorConfig::Caldav,
                SourceReminderMode::Alarms,
                Vec::new(),
                &[],
            ),
        );
        store(&paths, "work", WORK, None);
        let from = at("2026-12-01T00:00:00Z");
        let planned = plan_source_reminders(
            &paths,
            &config,
            &open_guard(&paths),
            &[],
            from,
            from + 24 * HOUR,
            &berlin(),
        );
        assert_eq!(
            keys(&planned),
            [(
                "pim:work:standup:2026-12-01T08:00:00Z:alarm0".to_string(),
                at("2026-12-01T07:50:00Z"),
                false
            )]
        );
    }

    #[test]
    fn a_moved_event_gets_a_new_key_and_a_removed_one_is_not_planned() {
        let (_dir, paths, mut config) = setup();
        config.integrations.routes.insert(
            "work".into(),
            source(
                IntegrationConnectorConfig::Caldav,
                SourceReminderMode::Rules,
                vec![rule(Some("10m"), None, &[])],
                &[],
            ),
        );
        let guard = open_guard(&paths);
        let from = at("2026-12-01T00:00:00Z");
        let plan = |body: &str| {
            store(&paths, "work", body, None);
            keys(&plan_source_reminders(
                &paths,
                &config,
                &guard,
                &[],
                from,
                from + 24 * HOUR,
                &berlin(),
            ))
        };
        let single = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:x\r\nDTSTART:20261201T100000Z\r\nSUMMARY:X\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let before = plan(single);
        // Renamed only: the same key, so a sent reminder is not sent again.
        assert_eq!(plan(&single.replace("SUMMARY:X", "SUMMARY:Y")), before);
        // Moved: a new key and time.
        let moved = plan(&single.replace("T100000Z", "T110000Z"));
        assert_eq!(
            moved,
            [(
                "pim:work:x:2026-12-01T11:00:00Z:rule0".to_string(),
                at("2026-12-01T10:50:00Z"),
                false
            )]
        );
        assert_ne!(moved, before);
        // Removed.
        assert!(plan("BEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n").is_empty());
    }

    #[test]
    fn reminders_due_before_a_baseline_are_silent() {
        let (_dir, paths, mut config) = setup();
        config.integrations.routes.insert(
            "work".into(),
            source(
                IntegrationConnectorConfig::Caldav,
                SourceReminderMode::Rules,
                vec![rule(Some("15m"), None, &[SourceReminderKind::Timed])],
                &[],
            ),
        );
        // Loaded for the first time at 08:00 UTC on the 1st, after the first
        // standup's reminder came due.
        store(&paths, "work", WORK, Some("1796112000"));
        assert_eq!(at("2026-12-01T08:00:00Z") / 1_000, 1_796_112_000);
        let from = at("2026-12-01T00:00:00Z");
        let planned = plan_source_reminders(
            &paths,
            &config,
            &open_guard(&paths),
            &[],
            from,
            from + 48 * HOUR,
            &berlin(),
        );
        let silent = planned
            .reminders
            .iter()
            .map(|r| r.silent)
            .collect::<Vec<_>>();
        assert_eq!(silent, [true, false]);
    }

    #[test]
    fn birthdays_are_planned_on_the_day_and_recipients_filter() {
        let (_dir, paths, mut config) = setup();
        config.integrations.routes.insert(
            "people".into(),
            source(
                IntegrationConnectorConfig::Carddav,
                SourceReminderMode::Rules,
                vec![rule(None, Some("08:00"), &[SourceReminderKind::Birthday])],
                &["eric"],
            ),
        );
        let cards = "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:ada\r\nFN:Ada\r\nBDAY:19901202\r\nEND:VCARD\r\nBEGIN:VCARD\r\nVERSION:4.0\r\nUID:leap\r\nFN:Leap\r\nBDAY:--0229\r\nEND:VCARD\r\n";
        store(&paths, "people", cards, None);
        let guard = open_guard(&paths);
        let from = at("2026-12-01T00:00:00Z");
        let planned = plan_source_reminders(
            &paths,
            &config,
            &guard,
            &["eric"],
            from,
            from + 48 * HOUR,
            &berlin(),
        );
        assert_eq!(
            keys(&planned),
            [(
                "pim:people:ada:2026-12-02:rule0".to_string(),
                at("2026-12-02T07:00:00Z"),
                false
            )]
        );
        assert_eq!(planned.reminders[0].title, "Ada's birthday (36)");
        assert_eq!(planned.reminders[0].kind, SourceReminderKind::Birthday);
        // Someone else is not reminded.
        let other = plan_source_reminders(
            &paths,
            &config,
            &guard,
            &["mallory", "42"],
            from,
            from + 48 * HOUR,
            &berlin(),
        );
        assert!(other.reminders.is_empty());
        // A 29 February birthday counts on 28 February in other years.
        let feb = at("2027-02-27T12:00:00Z");
        let leap = plan_source_reminders(
            &paths,
            &config,
            &guard,
            &["eric"],
            feb,
            feb + 24 * HOUR,
            &berlin(),
        );
        assert_eq!(leap.reminders.len(), 1);
        assert_eq!(leap.reminders[0].key, "pim:people:leap:2027-02-28:rule0");
    }

    #[test]
    fn sources_off_unreadable_or_owned_elsewhere_plan_nothing() {
        let (_dir, paths, mut config) = setup();
        let rules = vec![rule(Some("15m"), None, &[])];
        config.integrations.routes.insert(
            "off".into(),
            source(
                IntegrationConnectorConfig::Caldav,
                SourceReminderMode::None,
                Vec::new(),
                &[],
            ),
        );
        let mut elsewhere = source(
            IntegrationConnectorConfig::Caldav,
            SourceReminderMode::Rules,
            rules.clone(),
            &[],
        );
        elsewhere.owner_device = Some("another-device-that-is-not-this-one".into());
        config
            .integrations
            .routes
            .insert("elsewhere".into(), elsewhere);
        let mut disabled = source(
            IntegrationConnectorConfig::Caldav,
            SourceReminderMode::Rules,
            rules.clone(),
            &[],
        );
        disabled.enabled = false;
        config
            .integrations
            .routes
            .insert("disabled".into(), disabled);
        config.integrations.routes.insert(
            "never-refreshed".into(),
            source(
                IntegrationConnectorConfig::Caldav,
                SourceReminderMode::Rules,
                rules,
                &[],
            ),
        );
        for name in ["off", "elsewhere", "disabled"] {
            store(&paths, name, WORK, None);
        }
        let from = at("2026-12-01T00:00:00Z");
        let planned = plan_source_reminders(
            &paths,
            &config,
            &open_guard(&paths),
            &[],
            from,
            from + 48 * HOUR,
            &berlin(),
        );
        assert_eq!(planned, SourceReminders::default());
    }

    #[test]
    fn generations_cover_the_sources_with_reminders_on() {
        let (_dir, paths, mut config) = setup();
        let rules = vec![rule(Some("15m"), None, &[])];
        for (name, mode) in [
            ("work", SourceReminderMode::Rules),
            ("off", SourceReminderMode::None),
            ("new", SourceReminderMode::Rules),
        ] {
            let rules = if mode == SourceReminderMode::Rules {
                rules.clone()
            } else {
                Vec::new()
            };
            config.integrations.routes.insert(
                name.into(),
                source(IntegrationConnectorConfig::Caldav, mode, rules, &[]),
            );
        }
        store(&paths, "work", WORK, None);
        Replica::open(&replica_path(&paths, "work"))
            .unwrap()
            .set_generation(4)
            .unwrap();
        assert_eq!(
            source_reminder_generations(&paths, &config),
            [("new".to_string(), 0), ("work".to_string(), 4)]
        );
    }
}
