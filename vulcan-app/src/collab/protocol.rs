//! The co-editing wire protocol (design §5): binary frames as y-protocols
//! encodes them (`varUint messageType` then the payload) and Vulcan's own
//! JSON messages under type `100`.
//!
//! Neither side sends or applies a sync message until the server's `hello`
//! has settled the epoch ([`Settled`]); the server enforces that gate for
//! every connection, so a client that ignores it still cannot merge a stale
//! history into the document.

use super::doc::MAX_CLIENT_ID;
use super::lib0::{Malformed, Reader, Writer};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use yrs::{ClientID, StateVector};

pub const MESSAGE_SYNC: u64 = 0;
pub const MESSAGE_AWARENESS: u64 = 1;
pub const MESSAGE_AUTH: u64 = 2;
pub const MESSAGE_QUERY_AWARENESS: u64 = 3;
pub const MESSAGE_VULCAN: u64 = 100;

const SYNC_STEP_1: u64 = 0;
const SYNC_STEP_2: u64 = 1;
const SYNC_UPDATE: u64 = 2;

/// A decoded incoming frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Incoming<'a> {
    SyncStep1(StateVector),
    SyncStep2(&'a [u8]),
    Update(&'a [u8]),
    /// An awareness update's payload ([`super::awareness`] reads it).
    Awareness(&'a [u8]),
    QueryAwareness,
    Vulcan(VulcanMessage),
    /// A message type this protocol does not use (auth, unknown types).
    Ignored(u64),
}

/// Decodes one frame.
///
/// # Errors
///
/// When the frame is malformed.
pub fn decode(frame: &[u8]) -> Result<Incoming<'_>, Malformed> {
    let mut reader = Reader::new(frame);
    let kind = reader.read_var()?;
    let incoming = match kind {
        MESSAGE_SYNC => match reader.read_var()? {
            SYNC_STEP_1 => Incoming::SyncStep1(read_state_vector(reader.read_buf()?)?),
            SYNC_STEP_2 => Incoming::SyncStep2(reader.read_buf()?),
            SYNC_UPDATE => Incoming::Update(reader.read_buf()?),
            _ => return Err(Malformed("unknown sync message")),
        },
        MESSAGE_AWARENESS => Incoming::Awareness(reader.read_buf()?),
        MESSAGE_QUERY_AWARENESS => Incoming::QueryAwareness,
        MESSAGE_VULCAN => {
            let json = reader.read_str()?;
            Incoming::Vulcan(
                serde_json::from_str(json).map_err(|_| Malformed("unknown Vulcan message"))?,
            )
        }
        other => {
            reader.rest();
            return Ok(Incoming::Ignored(other));
        }
    };
    if reader.remaining() != 0 {
        return Err(Malformed("bytes after the message"));
    }
    Ok(incoming)
}

/// Reads an encoded state vector, refusing client ids `yrs` would assert on.
fn read_state_vector(bytes: &[u8]) -> Result<StateVector, Malformed> {
    let mut reader = Reader::new(bytes);
    let count = reader.read_count(2)?;
    let mut vector = StateVector::default();
    for _ in 0..count {
        let client = reader.read_var()?;
        if client > MAX_CLIENT_ID {
            return Err(Malformed("client id wider than 53 bits"));
        }
        let clock = reader.read_var_u32()?;
        vector.set_max(ClientID::new(client), clock);
    }
    if reader.remaining() != 0 {
        return Err(Malformed("bytes after the state vector"));
    }
    Ok(vector)
}

fn encode_state_vector(vector: &StateVector) -> Vec<u8> {
    let mut entries: Vec<(u64, u32)> = vector
        .iter()
        .map(|(client, clock)| (client.get(), *clock))
        .collect();
    entries.sort_unstable();
    let mut writer = Writer::new();
    writer.write_var(entries.len() as u64);
    for (client, clock) in entries {
        writer.write_var(client).write_var(u64::from(clock));
    }
    writer.finish()
}

fn sync_frame(step: u64, payload: &[u8]) -> Vec<u8> {
    let mut writer = Writer::new();
    writer
        .write_var(MESSAGE_SYNC)
        .write_var(step)
        .write_buf(payload);
    writer.finish()
}

/// Sync step 1: the server's state vector.
#[must_use]
pub fn sync_step1(vector: &StateVector) -> Vec<u8> {
    sync_frame(SYNC_STEP_1, &encode_state_vector(vector))
}

/// Sync step 2: what the client lacks.
#[must_use]
pub fn sync_step2(update: &[u8]) -> Vec<u8> {
    sync_frame(SYNC_STEP_2, update)
}

/// An update another client (or the server) made.
#[must_use]
pub fn sync_update(update: &[u8]) -> Vec<u8> {
    sync_frame(SYNC_UPDATE, update)
}

/// An awareness frame around an encoded awareness update.
#[must_use]
pub fn awareness_frame(payload: &[u8]) -> Vec<u8> {
    let mut writer = Writer::new();
    writer.write_var(MESSAGE_AWARENESS).write_buf(payload);
    writer.finish()
}

/// A Vulcan message frame.
#[must_use]
pub fn vulcan_frame(message: &VulcanMessage) -> Vec<u8> {
    let json = serde_json::to_string(message).expect("Vulcan messages serialize");
    let mut writer = Writer::new();
    writer.write_var(MESSAGE_VULCAN).write_str(&json);
    writer.finish()
}

/// Whether a connection edits or only reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    Edit,
    Read,
}

/// How `hello` settled the epoch (design §5.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Settled {
    /// No epoch asked for: the client starts from an empty document.
    Fresh,
    /// The client's epoch is the document's: ordinary sync.
    Resume,
    /// The client's epoch is unknown or ended: no sync either way.
    Stale,
}

impl Settled {
    /// Whether sync messages may flow on a connection settled this way.
    #[must_use]
    pub fn syncs(self) -> bool {
        !matches!(self, Self::Stale)
    }
}

/// Settles a connection's epoch: `requested` is the client's `epoch`
/// parameter, `current` the document's.
#[must_use]
pub fn settle(requested: Option<&str>, current: &str) -> Settled {
    match requested {
        None | Some("") => Settled::Fresh,
        Some(epoch) if epoch == current => Settled::Resume,
        Some(_) => Settled::Stale,
    }
}

/// Who holds a note another way, for `hello {reason: "held"}`. Never the
/// session record's remote URL, which may be a writable HedgeDoc link.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Holder {
    pub connector: String,
    pub holder: String,
}

/// Why a deliberate close happened.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CloseReason {
    Deleted,
    Orphaned,
    Revoked,
    Shutdown,
    Limit,
    InvalidUpdate,
    Overloaded,
    /// Nothing arrived for too long (no `closing` is sent for this one).
    Timeout,
}

/// Vulcan's own messages (type `100`), a JSON object tagged by `t`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum VulcanMessage {
    Hello {
        epoch: String,
        mode: Mode,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        holder: Option<Holder>,
        path: String,
        #[serde(rename = "maxBytes")]
        max_bytes: usize,
        settled: Settled,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        flushed: Option<bool>,
    },
    /// Per client id bound to the connection, the highest clock applied
    /// (and, once there is an update log, synced to it).
    Ack {
        clocks: BTreeMap<String, u32>,
    },
    Status {
        saved: bool,
        #[serde(default, rename = "flushedAt", skip_serializing_if = "Option::is_none")]
        flushed_at: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    Ping,
    Pong,
    Closing {
        reason: CloseReason,
        retry: bool,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_round_trip_through_the_decoder() {
        let mut vector = StateVector::default();
        vector.set_max(ClientID::new(7), 3);
        vector.set_max(ClientID::new(MAX_CLIENT_ID), 1);
        assert_eq!(
            decode(&sync_step1(&vector)).unwrap(),
            Incoming::SyncStep1(vector)
        );
        assert_eq!(
            decode(&sync_step2(b"abc")).unwrap(),
            Incoming::SyncStep2(b"abc")
        );
        assert_eq!(decode(&sync_update(b"u")).unwrap(), Incoming::Update(b"u"));
        assert_eq!(
            decode(&awareness_frame(b"aw")).unwrap(),
            Incoming::Awareness(b"aw")
        );
        assert_eq!(decode(&[3]).unwrap(), Incoming::QueryAwareness);
        assert_eq!(
            decode(&vulcan_frame(&VulcanMessage::Ping)).unwrap(),
            Incoming::Vulcan(VulcanMessage::Ping)
        );
        assert_eq!(decode(&[2, 1, 0]).unwrap(), Incoming::Ignored(MESSAGE_AUTH));
    }

    #[test]
    fn malformed_frames_are_refused() {
        // A state vector naming a client id wider than 53 bits.
        let mut payload = Writer::new();
        payload.write_var(1).write_var(1 << 53).write_var(1);
        let mut frame = Writer::new();
        frame.write_var(0).write_var(0).write_buf(&payload.finish());
        assert!(decode(&frame.finish()).is_err());
        assert!(decode(&[]).is_err());
        assert!(decode(&[0, 9]).is_err());
        assert!(decode(&[0, 2, 5, 1]).is_err());
        let mut trailing = sync_update(b"u");
        trailing.push(0);
        assert!(decode(&trailing).is_err());
        let mut unknown = Writer::new();
        unknown.write_var(100).write_str(r#"{"t":"nope"}"#);
        assert!(decode(&unknown.finish()).is_err());
    }

    #[test]
    fn hello_serializes_as_the_design_names_it() {
        let hello = VulcanMessage::Hello {
            epoch: "01J".into(),
            mode: Mode::Read,
            reason: Some("held".into()),
            holder: Some(Holder {
                connector: "hedgedoc".into(),
                holder: "cli".into(),
            }),
            path: "Plan.md".into(),
            max_bytes: 1024,
            settled: Settled::Stale,
            flushed: Some(false),
        };
        let json = serde_json::to_value(&hello).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "t": "hello", "epoch": "01J", "mode": "read", "reason": "held",
                "holder": {"connector": "hedgedoc", "holder": "cli"},
                "path": "Plan.md", "maxBytes": 1024, "settled": "stale", "flushed": false
            })
        );
        let closing = serde_json::to_value(VulcanMessage::Closing {
            reason: CloseReason::InvalidUpdate,
            retry: false,
        })
        .unwrap();
        assert_eq!(
            closing,
            serde_json::json!({"t": "closing", "reason": "invalid_update", "retry": false})
        );
    }

    #[test]
    fn the_epoch_gate_settles_fresh_resume_and_stale() {
        assert_eq!(settle(None, "E1"), Settled::Fresh);
        assert_eq!(settle(Some(""), "E1"), Settled::Fresh);
        assert_eq!(settle(Some("E1"), "E1"), Settled::Resume);
        assert_eq!(settle(Some("E0"), "E1"), Settled::Stale);
        assert!(Settled::Fresh.syncs() && Settled::Resume.syncs());
        assert!(!Settled::Stale.syncs());
    }
}
