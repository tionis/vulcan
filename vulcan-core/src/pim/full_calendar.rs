//! Full Calendar Remastered local event notes (an Obsidian plugin's
//! format) and their conversion to the native `event` keys.
//!
//! The plugin keeps one note per event under a local calendar's directory:
//! `title`, `date`, `endDate`, `allDay`, `startTime`, `endTime`; `type:
//! recurring` with `daysOfWeek` (`U M T W R F S`), `dayOfMonth`, `month`,
//! `repeatOn {week, weekday}`, `fcrDaily`, `repeatInterval`, `startRecur`,
//! `endRecur`; `type: rrule` with `startDate` and `rrule`; `skipDates` for
//! skipped occurrences; and an override of one occurrence as its own single
//! event naming the series note in `recurringEventId`. Its identity is the
//! note's path.

use std::fmt::Write as _;

use serde_json::{Map, Value};

/// Keys the plugin owns, removed by a migration to native keys.
pub const PLUGIN_KEYS: [&str; 18] = [
    "type",
    "allDay",
    "date",
    "endDate",
    "startTime",
    "endTime",
    "daysOfWeek",
    "dayOfMonth",
    "month",
    "repeatOn",
    "repeatInterval",
    "fcrDaily",
    "startRecur",
    "endRecur",
    "startDate",
    "rrule",
    "skipDates",
    "recurringEventId",
];

/// One note in native `event` keys.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct NativeConversion {
    /// The native keys and values to set (`type`, `title`, `date`, `start`,
    /// `end`, `rrule`, `exdates`).
    pub set: Map<String, Value>,
    /// Plugin keys to remove.
    pub remove: Vec<String>,
    /// What changes in meaning, or is kept but not part of the native type.
    pub notes: Vec<String>,
    /// The note overrides one occurrence of this series note.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub overrides: Option<String>,
}

fn text(map: &Map<String, Value>, key: &str) -> Option<String> {
    match map.get(key)? {
        Value::String(text) if !text.trim().is_empty() => Some(text.trim().to_string()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

fn integer(map: &Map<String, Value>, key: &str) -> Option<i64> {
    match map.get(key)? {
        Value::Number(number) => number.as_i64(),
        Value::String(text) => text.trim().parse().ok(),
        _ => None,
    }
}

fn valid_date(value: &str) -> bool {
    value.parse::<jiff::civil::Date>().is_ok()
}

/// `HH:mm` (or `H:mm`) as `HH:MM:00`.
fn time(value: &str) -> Option<String> {
    let (hour, minute) = value.split_once(':')?;
    let hour: u8 = hour.trim().parse().ok()?;
    let minute: u8 = minute.trim().get(..2)?.parse().ok()?;
    (hour < 24 && minute < 60).then(|| format!("{hour:02}:{minute:02}:00"))
}

/// Converts one plugin note's frontmatter to native `event` keys. `title`
/// falls back to `file_stem`.
pub fn convert_full_calendar_note(
    frontmatter: &Value,
    file_stem: &str,
) -> Result<NativeConversion, String> {
    let map = frontmatter
        .as_object()
        .ok_or("the note has no frontmatter mapping")?;
    let kind = text(map, "type").unwrap_or_else(|| "single".to_string());
    let mut set = Map::new();
    let mut notes = Vec::new();
    set.insert("type".to_string(), Value::String("event".to_string()));
    let title = text(map, "title").unwrap_or_else(|| file_stem.to_string());
    set.insert("title".to_string(), Value::String(title));

    let date = match kind.as_str() {
        "recurring" => text(map, "startRecur").or_else(|| text(map, "date")),
        "rrule" => text(map, "startDate").or_else(|| text(map, "date")),
        _ => ["date", "due", "scheduled", "start", "startDate"]
            .iter()
            .find_map(|key| text(map, key)),
    }
    .ok_or("the event has no date")?;
    if !valid_date(&date) {
        return Err(format!("`{date}` is not a YYYY-MM-DD date"));
    }
    set.insert("date".to_string(), Value::String(date.clone()));

    let all_day = map.get("allDay").and_then(Value::as_bool).unwrap_or(false);
    let end_date = text(map, "endDate").filter(|end| valid_date(end));
    if all_day {
        if let Some(end) = &end_date {
            set.insert("end".to_string(), Value::String(end.clone()));
        }
    } else {
        let start = text(map, "startTime")
            .ok_or("a timed event needs `startTime`")
            .and_then(|value| time(&value).ok_or("`startTime` is not HH:mm"))?;
        set.insert(
            "start".to_string(),
            Value::String(format!("{date}T{start}")),
        );
        if let Some(end) = text(map, "endTime") {
            let end_time = time(&end).ok_or("`endTime` is not HH:mm")?;
            // For a series, the end is the first occurrence's.
            let end_day = if kind == "single" {
                end_date.clone().unwrap_or_else(|| date.clone())
            } else {
                date.clone()
            };
            set.insert(
                "end".to_string(),
                Value::String(format!("{end_day}T{end_time}")),
            );
        }
    }

    let rule = match kind.as_str() {
        "recurring" => Some(recurring_rule(map, all_day)?),
        "rrule" => Some(rrule_line(
            &text(map, "rrule").ok_or("an rrule event needs `rrule`")?,
        )?),
        "single" => None,
        other => return Err(format!("unknown event type `{other}`")),
    };
    if let Some(rule) = rule {
        set.insert("rrule".to_string(), Value::String(rule));
        let skipped: Vec<Value> =
            map.get("skipDates")
                .and_then(Value::as_array)
                .map_or_else(Vec::new, |dates| {
                    dates
                        .iter()
                        .filter_map(Value::as_str)
                        .filter(|date| valid_date(date))
                        .map(|date| Value::String(date.to_string()))
                        .collect()
                });
        if !skipped.is_empty() {
            set.insert("exdates".to_string(), Value::Array(skipped));
        }
    }

    let overrides = text(map, "recurringEventId");
    if let Some(master) = &overrides {
        notes.push(format!(
            "overrides one occurrence of `{master}`; it stays its own event, and the series already skips that date"
        ));
    }
    for key in ["completed", "isTask", "category", "subCategory", "display"] {
        if map.contains_key(key) {
            notes.push(format!(
                "`{key}` is kept but is not part of the native event type"
            ));
        }
    }
    let remove = PLUGIN_KEYS
        .iter()
        .filter(|key| map.contains_key(**key) && !set.contains_key(**key))
        .map(|key| (*key).to_string())
        .collect();
    Ok(NativeConversion {
        set,
        remove,
        notes,
        overrides,
    })
}

/// The RRULE a `type: recurring` note describes.
fn recurring_rule(map: &Map<String, Value>, all_day: bool) -> Result<String, String> {
    const DAYS: [(char, &str); 7] = [
        ('U', "SU"),
        ('M', "MO"),
        ('T', "TU"),
        ('W', "WE"),
        ('R', "TH"),
        ('F', "FR"),
        ('S', "SA"),
    ];
    let interval = integer(map, "repeatInterval").filter(|interval| *interval > 1);
    let mut rule = if map.get("fcrDaily").and_then(Value::as_bool) == Some(true) {
        "FREQ=DAILY".to_string()
    } else if let Some(days) = map.get("daysOfWeek").and_then(Value::as_array) {
        let codes: Vec<&str> = days
            .iter()
            .filter_map(Value::as_str)
            .filter_map(|day| {
                let letter = day.chars().next()?;
                DAYS.iter()
                    .find(|(code, _)| *code == letter)
                    .map(|(_, rule)| *rule)
            })
            .collect();
        if codes.is_empty() {
            return Err("`daysOfWeek` names no days".to_string());
        }
        format!("FREQ=WEEKLY;BYDAY={}", codes.join(","))
    } else if let Some(day) = integer(map, "dayOfMonth") {
        match integer(map, "month") {
            Some(month) => format!("FREQ=YEARLY;BYMONTH={month};BYMONTHDAY={day}"),
            None => format!("FREQ=MONTHLY;BYMONTHDAY={day}"),
        }
    } else if let Some(repeat) = map.get("repeatOn").and_then(Value::as_object) {
        let week = integer(repeat, "week").ok_or("`repeatOn` needs `week`")?;
        let weekday = integer(repeat, "weekday").ok_or("`repeatOn` needs `weekday`")?;
        let day = usize::try_from(weekday)
            .ok()
            .and_then(|index| DAYS.get(index))
            .ok_or("`repeatOn.weekday` is not 0-6")?
            .1;
        format!("FREQ=MONTHLY;BYDAY={week}{day}")
    } else {
        return Err(
            "a recurring event needs daysOfWeek, dayOfMonth, repeatOn, or fcrDaily".to_string(),
        );
    };
    if let Some(interval) = interval {
        let _ = write!(rule, ";INTERVAL={interval}");
    }
    if let Some(end) = text(map, "endRecur").filter(|end| valid_date(end)) {
        let compact = end.replace('-', "");
        if all_day {
            let _ = write!(rule, ";UNTIL={compact}");
        } else {
            let _ = write!(rule, ";UNTIL={compact}T235959");
        }
    }
    Ok(rule)
}

/// The `FREQ=...` part of an rrule string that may carry `DTSTART` and
/// `RRULE:` lines.
fn rrule_line(value: &str) -> Result<String, String> {
    let line = value
        .lines()
        .map(str::trim)
        .find(|line| line.starts_with("RRULE:") || line.starts_with("FREQ="))
        .ok_or("`rrule` has no RRULE")?;
    let rule = line.trim_start_matches("RRULE:").to_string();
    crate::pim::recurrence::Rule::parse(&rule).map_err(|error| format!("`rrule`: {error}"))?;
    Ok(rule)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn single_events_convert_to_native_keys() {
        let converted = convert_full_calendar_note(
            &json!({"title": "Dentist", "date": "2026-12-03", "allDay": false, "startTime": "9:30", "endTime": "10:15", "completed": null, "location": "Main St"}),
            "2026-12-03 Dentist",
        )
        .unwrap();
        assert_eq!(converted.set["start"], "2026-12-03T09:30:00");
        assert_eq!(converted.set["end"], "2026-12-03T10:15:00");
        assert_eq!(converted.set["type"], "event");
        assert_eq!(converted.remove, ["allDay", "startTime", "endTime"]);
        assert_eq!(converted.notes.len(), 1);

        let all_day = convert_full_calendar_note(
            &json!({"date": "2026-12-24", "endDate": "2026-12-26", "allDay": true}),
            "2026-12-24 Holidays",
        )
        .unwrap();
        assert_eq!(all_day.set["title"], "2026-12-24 Holidays");
        assert_eq!(all_day.set["end"], "2026-12-26");
        assert!(!all_day.set.contains_key("start"));
    }

    #[test]
    fn recurring_shapes_become_rrules() {
        let rule = |frontmatter: Value| {
            convert_full_calendar_note(&frontmatter, "x").unwrap().set["rrule"]
                .as_str()
                .unwrap()
                .to_string()
        };
        assert_eq!(
            rule(
                json!({"type": "recurring", "daysOfWeek": ["M", "W"], "startRecur": "2026-12-01", "endRecur": "2027-01-31", "allDay": false, "startTime": "09:00", "repeatInterval": 2})
            ),
            "FREQ=WEEKLY;BYDAY=MO,WE;INTERVAL=2;UNTIL=20270131T235959"
        );
        assert_eq!(
            rule(
                json!({"type": "recurring", "dayOfMonth": 20, "month": 5, "startRecur": "2026-05-20", "allDay": true})
            ),
            "FREQ=YEARLY;BYMONTH=5;BYMONTHDAY=20"
        );
        assert_eq!(
            rule(
                json!({"type": "recurring", "repeatOn": {"week": -1, "weekday": 5}, "startRecur": "2026-12-01", "allDay": true})
            ),
            "FREQ=MONTHLY;BYDAY=-1FR"
        );
        let converted = convert_full_calendar_note(
            &json!({"type": "rrule", "startDate": "2026-12-01", "rrule": "DTSTART:20261201T090000Z\nRRULE:FREQ=DAILY;COUNT=5", "skipDates": ["2026-12-03"], "allDay": true}),
            "x",
        )
        .unwrap();
        assert_eq!(converted.set["rrule"], "FREQ=DAILY;COUNT=5");
        assert_eq!(converted.set["exdates"], json!(["2026-12-03"]));
        assert!(converted.remove.contains(&"skipDates".to_string()));
    }

    #[test]
    fn overrides_and_bad_notes_are_reported() {
        let child = convert_full_calendar_note(
            &json!({"title": "Standup (moved)", "date": "2026-12-08", "allDay": true, "recurringEventId": "(Every MON) Standup.md"}),
            "x",
        )
        .unwrap();
        assert_eq!(child.overrides.as_deref(), Some("(Every MON) Standup.md"));
        assert!(child.remove.contains(&"recurringEventId".to_string()));
        assert!(convert_full_calendar_note(&json!({"title": "No date"}), "x").is_err());
        assert!(convert_full_calendar_note(
            &json!({"date": "2026-12-01", "startTime": "late"}),
            "x"
        )
        .is_err());
        assert!(convert_full_calendar_note(
            &json!({"type": "recurring", "startRecur": "2026-12-01", "allDay": true}),
            "x"
        )
        .is_err());
    }
}
