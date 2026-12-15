//! What one refresh changed: the added, changed and removed items of a
//! replica, as [`SourceDelta`].
//!
//! The delta is computed from the replica itself, before and after the
//! refresh, so every connector reports it the same way.

use std::collections::BTreeMap;

use serde::Serialize;
use vulcan_core::pim::contentline::Document;
use vulcan_core::pim::replica::Resource;

/// One item of a source: its UID and, for an override of one occurrence of a
/// recurring series, the `RECURRENCE-ID`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct ItemKey {
    pub uid: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recurrence_id: Option<String>,
}

/// The items one refresh added, changed and removed.
///
/// A `baseline` delta comes from a refresh that rebuilt the replica (the
/// first load, a full resync, a replaced file). Consumers update their state
/// from it but never treat its items as news.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct SourceDelta {
    pub baseline: bool,
    pub added: Vec<ItemKey>,
    pub changed: Vec<ItemKey>,
    pub removed: Vec<ItemKey>,
}

impl SourceDelta {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.changed.is_empty() && self.removed.is_empty()
    }
}

/// A fingerprint per item. DAV objects change with their `ETag`; items of a
/// webcal feed (one resource, one `ETag` for all of them) change with their
/// own content.
pub(crate) type Snapshot = BTreeMap<ItemKey, String>;

pub(crate) fn snapshot(resources: &[Resource]) -> Snapshot {
    let mut items = Snapshot::new();
    for resource in resources {
        let Ok(text) = std::str::from_utf8(&resource.body) else {
            continue;
        };
        let document = Document::parse(text);
        let (calendar, _) = vulcan_core::pim::ical::project(&document);
        // Every object of a DAV resource shares its resource's fingerprint, so
        // adding or removing an override changes the master with it.
        let resource_print = resource
            .etag
            .clone()
            .filter(|_| !is_feed(&resource.href))
            .unwrap_or_else(|| blake3::hash(&resource.body).to_hex().to_string());
        for event in &calendar.events {
            let Some(uid) = event.uid.clone() else {
                continue;
            };
            let key = ItemKey {
                uid,
                recurrence_id: event.recurrence_id.as_ref().map(ToString::to_string),
            };
            let print = if is_feed(&resource.href) {
                serde_json::to_vec(event)
                    .map_or_default(|bytes| blake3::hash(&bytes).to_hex().to_string())
            } else {
                resource_print.clone()
            };
            items.insert(key, print);
        }
        for contact in &vulcan_core::pim::vcard::project(&document).contacts {
            let Some(uid) = contact.uid.clone() else {
                continue;
            };
            items.insert(
                ItemKey {
                    uid,
                    recurrence_id: None,
                },
                resource_print.clone(),
            );
        }
    }
    items
}

/// The href of the single resource of a webcal replica, which holds every
/// event of the feed. Not the URL, which may be secret.
pub(crate) const FEED_HREF: &str = "feed";

fn is_feed(href: &str) -> bool {
    href == FEED_HREF
}

pub(crate) fn diff(before: &Snapshot, after: &Snapshot, baseline: bool) -> SourceDelta {
    let mut delta = SourceDelta {
        baseline,
        ..SourceDelta::default()
    };
    for (key, print) in after {
        match before.get(key) {
            None => delta.added.push(key.clone()),
            Some(old) if old != print => delta.changed.push(key.clone()),
            Some(_) => {}
        }
    }
    delta.removed = before
        .keys()
        .filter(|key| !after.contains_key(*key))
        .cloned()
        .collect();
    // An override added to or removed from a series changes the series.
    let masters: Vec<ItemKey> = delta
        .added
        .iter()
        .chain(&delta.removed)
        .filter(|key| key.recurrence_id.is_some())
        .map(|key| ItemKey {
            uid: key.uid.clone(),
            recurrence_id: None,
        })
        .filter(|master| before.contains_key(master) && after.contains_key(master))
        .collect();
    for master in masters {
        if !delta.changed.contains(&master) {
            delta.changed.push(master);
        }
    }
    delta.changed.sort();
    delta
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(uid: &str, recurrence_id: Option<&str>, summary: &str) -> String {
        let recurrence = recurrence_id.map_or_default(|value| format!("RECURRENCE-ID:{value}\r\n"));
        format!(
            "BEGIN:VEVENT\r\nUID:{uid}\r\n{recurrence}DTSTART:20261201T090000Z\r\nSUMMARY:{summary}\r\nEND:VEVENT\r\n"
        )
    }

    fn object(events: &[String]) -> Vec<u8> {
        format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\n{}END:VCALENDAR\r\n",
            events.concat()
        )
        .into_bytes()
    }

    fn dav(href: &str, etag: &str, events: &[String]) -> Resource {
        Resource {
            href: href.to_string(),
            etag: Some(etag.to_string()),
            body: object(events),
        }
    }

    fn key(uid: &str, recurrence_id: Option<&str>) -> ItemKey {
        ItemKey {
            uid: uid.into(),
            recurrence_id: recurrence_id.map(Into::into),
        }
    }

    #[test]
    fn dav_items_change_with_their_etag() {
        let before = snapshot(&[
            dav("/a.ics", "\"1\"", &[event("a", None, "A")]),
            dav("/b.ics", "\"1\"", &[event("b", None, "B")]),
        ]);
        let after = snapshot(&[
            dav("/a.ics", "\"2\"", &[event("a", None, "A moved")]),
            dav("/c.ics", "\"1\"", &[event("c", None, "C")]),
        ]);
        let delta = diff(&before, &after, false);
        assert_eq!(delta.added, [key("c", None)]);
        assert_eq!(delta.changed, [key("a", None)]);
        assert_eq!(delta.removed, [key("b", None)]);
        assert!(!delta.baseline);
        assert_eq!(diff(&before, &before, false), SourceDelta::default());
    }

    #[test]
    fn an_override_added_to_a_series_changes_the_master_too() {
        let master = event("s", None, "Series");
        let before = snapshot(&[dav("/s.ics", "\"1\"", std::slice::from_ref(&master))]);
        let over = event("s", Some("20261208T090000Z"), "Moved");
        let after = snapshot(&[dav("/s.ics", "\"2\"", &[master.clone(), over.clone()])]);
        let delta = diff(&before, &after, false);
        assert_eq!(delta.added, [key("s", Some("2026-12-08T09:00:00Z"))]);
        assert_eq!(delta.changed, [key("s", None)]);
        let back = diff(&after, &before, false);
        assert_eq!(back.removed, [key("s", Some("2026-12-08T09:00:00Z"))]);
        assert_eq!(back.changed, [key("s", None)]);
    }

    #[test]
    fn feed_items_change_with_their_own_content() {
        let feed = |events: &[String], etag: &str| Resource {
            href: FEED_HREF.to_string(),
            etag: Some(etag.into()),
            body: object(events),
        };
        let before = snapshot(&[feed(
            &[event("a", None, "A"), event("b", None, "B")],
            "\"1\"",
        )]);
        let after = snapshot(&[feed(
            &[event("a", None, "A"), event("b", None, "B2")],
            "\"2\"",
        )]);
        let delta = diff(&before, &after, false);
        assert_eq!(delta.changed, [key("b", None)]);
        assert!(delta.added.is_empty() && delta.removed.is_empty());
    }

    #[test]
    fn contacts_are_items_too() {
        let card = |uid: &str, name: &str| Resource {
            href: format!("/{uid}.vcf"),
            etag: Some(format!("\"{name}\"")),
            body: format!("BEGIN:VCARD\r\nVERSION:4.0\r\nUID:{uid}\r\nFN:{name}\r\nEND:VCARD\r\n")
                .into_bytes(),
        };
        let before = snapshot(&[card("u1", "Ada")]);
        let after = snapshot(&[card("u1", "Ada L"), card("u2", "Bo")]);
        let delta = diff(&before, &after, true);
        assert!(delta.baseline);
        assert_eq!(delta.added, [key("u2", None)]);
        assert_eq!(delta.changed, [key("u1", None)]);
    }
}
