//! Stable item identity inside a reference-source replica.
//!
//! Some feeds reuse one `UID` for unrelated events. A note can only refer to
//! an item by source and UID, so the replica gives each such event its own
//! UID. The new UID never leaves the replica: Vulcan does not write to
//! reference sources, and write-through (15.11.5) uses the server's UID.

use std::collections::BTreeMap;

use super::ical::{Calendar, Event};

/// One event whose UID was replaced inside the replica.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenamedUid {
    /// Index into [`Calendar::events`].
    pub event: usize,
    pub original: String,
    pub replacement: String,
}

/// Gives every master event (no `RECURRENCE-ID`) that shares its UID with
/// another master a UID of its own: `<uid>#<digest>`. The digest covers the
/// event's start and summary, so it stays the same across refreshes while
/// those do, whatever order the feed lists the events in. Events with equal
/// start and summary are numbered in feed order.
///
/// Overrides of a reused UID cannot be attributed to one master, so they
/// keep the original UID and show as standalone events.
pub fn disambiguate_uids(calendar: &mut Calendar) -> Vec<RenamedUid> {
    let mut masters: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for (index, event) in calendar.events.iter().enumerate() {
        if event.recurrence_id.is_none() {
            if let Some(uid) = event.uid.as_deref() {
                masters.entry(uid).or_default().push(index);
            }
        }
    }
    let mut renames = Vec::new();
    for (uid, indexes) in masters {
        if indexes.len() < 2 {
            continue;
        }
        let mut seen: BTreeMap<String, usize> = BTreeMap::new();
        for index in indexes {
            let digest = event_digest(&calendar.events[index]);
            let ordinal = seen.entry(digest.clone()).or_insert(0);
            *ordinal += 1;
            let replacement = if *ordinal == 1 {
                format!("{uid}#{digest}")
            } else {
                format!("{uid}#{digest}-{ordinal}")
            };
            renames.push(RenamedUid {
                event: index,
                original: uid.to_string(),
                replacement,
            });
        }
    }
    for rename in &renames {
        calendar.events[rename.event].uid = Some(rename.replacement.clone());
    }
    renames.sort_by_key(|rename| rename.event);
    renames
}

fn event_digest(event: &Event) -> String {
    let start = event.start.as_ref().map_or_else(String::new, |start| {
        format!("{}|{}", start.civil(), start.tzid().unwrap_or_default())
    });
    let mut hasher = blake3::Hasher::new();
    hasher.update(start.as_bytes());
    hasher.update(&[0]);
    hasher.update(event.summary.as_deref().unwrap_or_default().as_bytes());
    hasher.finalize().to_hex()[..12].to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pim::contentline::Document;
    use crate::pim::ical::project;

    fn calendar(events: &str) -> Calendar {
        let text = format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\n{events}END:VCALENDAR\r\n");
        project(&Document::parse(&text)).0
    }

    const ONE: &str =
        "BEGIN:VEVENT\r\nUID:dup\r\nDTSTART:20261201T090000Z\r\nSUMMARY:One\r\nEND:VEVENT\r\n";
    const TWO: &str =
        "BEGIN:VEVENT\r\nUID:dup\r\nDTSTART:20261202T090000Z\r\nSUMMARY:Two\r\nEND:VEVENT\r\n";
    const UNIQUE: &str =
        "BEGIN:VEVENT\r\nUID:solo\r\nDTSTART:20261203T090000Z\r\nSUMMARY:Solo\r\nEND:VEVENT\r\n";

    #[test]
    fn unique_uids_are_left_alone() {
        let mut parsed = calendar(UNIQUE);
        assert!(disambiguate_uids(&mut parsed).is_empty());
        assert_eq!(parsed.events[0].uid.as_deref(), Some("solo"));
    }

    #[test]
    fn reused_uids_get_stable_replacements_independent_of_order() {
        let mut forward = calendar(&format!("{ONE}{TWO}{UNIQUE}"));
        let renames = disambiguate_uids(&mut forward);
        assert_eq!(renames.len(), 2);
        let one = forward.events[0].uid.clone().unwrap();
        let two = forward.events[1].uid.clone().unwrap();
        assert!(one.starts_with("dup#") && two.starts_with("dup#"));
        assert_ne!(one, two);
        assert_eq!(forward.events[2].uid.as_deref(), Some("solo"));

        let mut reversed = calendar(&format!("{TWO}{ONE}"));
        disambiguate_uids(&mut reversed);
        assert_eq!(reversed.events[1].uid.as_deref(), Some(one.as_str()));
        assert_eq!(reversed.events[0].uid.as_deref(), Some(two.as_str()));
    }

    #[test]
    fn identical_duplicates_are_numbered_and_overrides_keep_the_original_uid() {
        let overridden = "BEGIN:VEVENT\r\nUID:dup\r\nRECURRENCE-ID:20261201T090000Z\r\nDTSTART:20261201T100000Z\r\nSUMMARY:Moved\r\nEND:VEVENT\r\n";
        let mut parsed = calendar(&format!("{ONE}{ONE}{overridden}"));
        disambiguate_uids(&mut parsed);
        let first = parsed.events[0].uid.clone().unwrap();
        assert_eq!(
            parsed.events[1].uid.as_deref(),
            Some(format!("{first}-2").as_str())
        );
        assert_eq!(parsed.events[2].uid.as_deref(), Some("dup"));
    }
}
