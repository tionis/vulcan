//! Presence (design §8.4): awareness entries are accepted only for client
//! ids bound to the connection, and rewritten so the server decides who a
//! cursor belongs to. `user.name` is the person's (or grant's) name and
//! `user.color` derives from it; only `cursor`, `selection` and `user` pass
//! on. The server echoes a client's own awareness back, removes a leaving
//! connection's entries for everyone at once, and drops awareness past a
//! rate (it is state: the next message supersedes).

use super::doc::MAX_CLIENT_ID;
use super::lib0::{Malformed, Reader, Writer};
use std::collections::BTreeMap;

/// The colors presence picks from, by a hash of the name.
const COLORS: [&str; 12] = [
    "#e6194b", "#3cb44b", "#4363d8", "#f58231", "#911eb4", "#46a5a5", "#f032e6", "#6b8e23",
    "#c47a00", "#008080", "#9a6324", "#800000",
];

/// The color shown for `name`.
#[must_use]
pub fn color_for(name: &str) -> &'static str {
    let digest = blake3::hash(name.as_bytes());
    COLORS[usize::from(digest.as_bytes()[0]) % COLORS.len()]
}

/// One awareness entry as sent: a client id, its awareness clock, and its
/// JSON state (`null` when the client left).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub client: u64,
    pub clock: u32,
    pub json: String,
}

impl Entry {
    #[must_use]
    pub fn is_removal(&self) -> bool {
        self.json == "null"
    }
}

/// Reads an awareness update.
///
/// # Errors
///
/// When it is malformed.
pub fn decode(payload: &[u8]) -> Result<Vec<Entry>, Malformed> {
    let mut reader = Reader::new(payload);
    let count = reader.read_count(3)?;
    let mut entries = Vec::with_capacity(count);
    for _ in 0..count {
        let client = reader.read_var()?;
        if client > MAX_CLIENT_ID {
            return Err(Malformed("client id wider than 53 bits"));
        }
        let clock = reader.read_var_u32()?;
        let json = reader.read_str()?.to_string();
        entries.push(Entry {
            client,
            clock,
            json,
        });
    }
    if reader.remaining() != 0 {
        return Err(Malformed("bytes after the awareness update"));
    }
    Ok(entries)
}

/// Encodes an awareness update.
#[must_use]
pub fn encode(entries: &[Entry]) -> Vec<u8> {
    let mut writer = Writer::new();
    writer.write_var(entries.len() as u64);
    for entry in entries {
        writer
            .write_var(entry.client)
            .write_var(u64::from(entry.clock))
            .write_str(&entry.json);
    }
    writer.finish()
}

/// The state the server passes on for a client of `name`: its `cursor` and
/// `selection` as sent, and a `user` the server sets. `None` when the state
/// is not a JSON object.
#[must_use]
pub fn rewrite(json: &str, name: &str) -> Option<String> {
    let serde_json::Value::Object(mut state) = serde_json::from_str(json).ok()? else {
        return None;
    };
    let mut kept = serde_json::Map::new();
    for key in ["cursor", "selection"] {
        if let Some(value) = state.remove(key) {
            kept.insert(key.to_string(), value);
        }
    }
    kept.insert(
        "user".to_string(),
        serde_json::json!({"name": name, "color": color_for(name)}),
    );
    Some(serde_json::Value::Object(kept).to_string())
}

/// The presence states of one document's clients.
#[derive(Debug, Default)]
pub struct Presence {
    states: BTreeMap<u64, Entry>,
}

impl Presence {
    /// Records entries already checked and rewritten; returns those that
    /// changed something (a newer clock, or a removal of a known client).
    pub fn apply(&mut self, entries: Vec<Entry>) -> Vec<Entry> {
        let mut changed = Vec::new();
        for entry in entries {
            let newer = self.states.get(&entry.client).is_none_or(|known| {
                entry.clock > known.clock
                    || (entry.clock == known.clock && entry.is_removal() && !known.is_removal())
            });
            if !newer {
                continue;
            }
            if entry.is_removal() {
                if self.states.remove(&entry.client).is_none() {
                    continue;
                }
            } else {
                self.states.insert(entry.client, entry.clone());
            }
            changed.push(entry);
        }
        changed
    }

    /// Removes `clients`, returning the removal entries to broadcast.
    pub fn remove(&mut self, clients: &[u64]) -> Vec<Entry> {
        clients
            .iter()
            .filter_map(|client| self.states.remove(client))
            .map(|known| Entry {
                client: known.client,
                clock: known.clock.saturating_add(1),
                json: "null".to_string(),
            })
            .collect()
    }

    /// Every current state, for a joining connection or a query.
    #[must_use]
    pub fn all(&self) -> Vec<Entry> {
        self.states.values().cloned().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewriting_keeps_cursor_and_selection_and_sets_the_user() {
        let sent = r##"{"cursor":{"anchor":1,"head":2},"selection":null,"user":{"name":"Mallory","color":"#000"},"extra":1}"##;
        let rewritten: serde_json::Value =
            serde_json::from_str(&rewrite(sent, "Alice").unwrap()).unwrap();
        assert_eq!(
            rewritten,
            serde_json::json!({
                "cursor": {"anchor": 1, "head": 2},
                "selection": null,
                "user": {"name": "Alice", "color": color_for("Alice")},
            })
        );
        assert!(rewrite("[1]", "Alice").is_none());
        assert!(rewrite("nope", "Alice").is_none());
        assert_eq!(color_for("Alice"), color_for("Alice"));
    }

    #[test]
    fn updates_round_trip_and_wide_ids_are_refused() {
        let entries = vec![
            Entry {
                client: 5,
                clock: 2,
                json: "{}".into(),
            },
            Entry {
                client: 6,
                clock: 0,
                json: "null".into(),
            },
        ];
        assert_eq!(decode(&encode(&entries)).unwrap(), entries);
        let mut writer = Writer::new();
        writer
            .write_var(1)
            .write_var(1 << 53)
            .write_var(0)
            .write_str("{}");
        assert!(decode(&writer.finish()).is_err());
    }

    #[test]
    fn presence_keeps_the_newest_state_and_removes_leavers() {
        let mut presence = Presence::default();
        let entry = |client, clock, json: &str| Entry {
            client,
            clock,
            json: json.into(),
        };
        assert_eq!(presence.apply(vec![entry(1, 1, "{}")]).len(), 1);
        assert!(presence.apply(vec![entry(1, 1, "{}")]).is_empty());
        assert!(presence.apply(vec![entry(1, 0, "{\"old\":1}")]).is_empty());
        assert_eq!(presence.apply(vec![entry(2, 0, "{}")]).len(), 1);
        assert_eq!(presence.all().len(), 2);
        let removed = presence.remove(&[1, 9]);
        assert_eq!(removed, vec![entry(1, 2, "null")]);
        assert_eq!(presence.all(), vec![entry(2, 0, "{}")]);
        // A client's own removal is passed on once.
        assert_eq!(presence.apply(vec![entry(2, 0, "null")]).len(), 1);
        assert!(presence.all().is_empty());
    }
}
