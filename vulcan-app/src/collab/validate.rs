//! Validation of untrusted Yjs updates before they are applied (design
//! §8.3). `apply_update` cannot be rolled back and `yrs` keeps an item's
//! fields private, so a small lib0 v1 pre-parser reads every update first.
//!
//! - **Shape**: every item is string content or deleted content; an item
//!   without an origin names the root `content` as its parent; no map keys,
//!   nested types, embeds, formats or subdocuments; no skips; no zero-length
//!   items; nothing after the delete set.
//! - **Identity**: every client id the update inserts under is bound to the
//!   connection (at most [`MAX_BOUND_IDS`]); the run's and the seed's ids are
//!   reserved; each client's first clock is at most the document's (no gap);
//!   origins and deletions name only items the document or the update holds,
//!   and the update's items form no cycle, so nothing ever goes pending.
//! - **Size**: the text the update inserts and its encoded size are counted
//!   before applying, against the document's caps.

use super::doc::{CollabDoc, MAX_CLIENT_ID, ROOT};
use super::lib0::{Malformed, Reader};
use std::collections::{BTreeMap, BTreeSet};
use yrs::updates::decoder::Decode;

/// How many client ids one connection may insert under: Yjs changes a
/// client's id once when it detects a collision.
pub const MAX_BOUND_IDS: usize = 2;

const INFO_GC: u8 = 0;
const INFO_SKIP: u8 = 10;
const CONTENT_DELETED: u8 = 1;
const CONTENT_STRING: u8 = 4;
const HAS_ORIGIN: u8 = 0b1000_0000;
const HAS_RIGHT_ORIGIN: u8 = 0b0100_0000;
const HAS_PARENT_SUB: u8 = 0b0010_0000;
const CONTENT_MASK: u8 = 0b0001_1111;

/// Why an update was refused. Every refusal closes the connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// Malformed, a forbidden shape, or an identity breach:
    /// `closing {invalid_update, retry: false}`.
    Invalid(String),
    /// Over a size cap: `closing {limit, retry: false}`.
    Limit(String),
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(reason) => write!(formatter, "invalid update: {reason}"),
            Self::Limit(reason) => write!(formatter, "update over a limit: {reason}"),
        }
    }
}

impl From<Malformed> for Refusal {
    fn from(error: Malformed) -> Self {
        Self::Invalid(error.to_string())
    }
}

fn invalid(reason: impl Into<String>) -> Refusal {
    Refusal::Invalid(reason.into())
}

/// One item (or garbage-collected range) of an update.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedItem {
    pub clock: u32,
    /// Length in clock units (UTF-16 units for strings).
    pub len: u32,
    /// UTF-8 bytes of string content; 0 for deleted content and GC ranges.
    pub text_bytes: usize,
    pub origin: Option<(u64, u32)>,
    pub right_origin: Option<(u64, u32)>,
}

impl ParsedItem {
    fn end(&self) -> u32 {
        self.clock + self.len
    }
}

/// One client's contiguous items in an update.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedRun {
    pub client: u64,
    pub items: Vec<ParsedItem>,
}

impl ParsedRun {
    /// The first clock of the run.
    #[must_use]
    pub fn start(&self) -> u32 {
        self.items.first().map_or(0, |item| item.clock)
    }

    /// The clock after the run.
    #[must_use]
    pub fn end(&self) -> u32 {
        self.items.last().map_or(0, ParsedItem::end)
    }
}

/// An update's structure, as far as validation needs it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedUpdate {
    pub runs: Vec<ParsedRun>,
    /// Deleted ranges: client, first clock, length.
    pub deletes: Vec<(u64, u32, u32)>,
}

fn read_client(reader: &mut Reader<'_>) -> Result<u64, Refusal> {
    let client = reader.read_var()?;
    if client > MAX_CLIENT_ID {
        return Err(invalid("client id wider than 53 bits"));
    }
    Ok(client)
}

fn read_id(reader: &mut Reader<'_>) -> Result<(u64, u32), Refusal> {
    Ok((read_client(reader)?, reader.read_var_u32()?))
}

fn checked_end(clock: u32, len: u32) -> Result<u32, Refusal> {
    clock
        .checked_add(len)
        .ok_or_else(|| invalid("clock overflows 32 bits"))
}

/// Reads a v1 update and checks its shape.
///
/// # Errors
///
/// [`Refusal::Invalid`] for malformed bytes or a forbidden shape.
pub fn parse_update(bytes: &[u8]) -> Result<ParsedUpdate, Refusal> {
    let mut reader = Reader::new(bytes);
    let mut parsed = ParsedUpdate::default();
    let mut seen = BTreeSet::new();
    let clients = reader.read_count(3)?;
    for _ in 0..clients {
        let structs = reader.read_count(2)?;
        let client = read_client(&mut reader)?;
        if !seen.insert(client) {
            return Err(invalid("a client appears twice"));
        }
        let mut clock = reader.read_var_u32()?;
        let mut items = Vec::with_capacity(structs);
        for _ in 0..structs {
            let item = parse_struct(&mut reader, clock)?;
            clock = checked_end(clock, item.len)?;
            items.push(item);
        }
        if !items.is_empty() {
            parsed.runs.push(ParsedRun { client, items });
        }
    }
    let delete_clients = reader.read_count(2)?;
    for _ in 0..delete_clients {
        let client = read_client(&mut reader)?;
        let ranges = reader.read_count(2)?;
        if ranges == 0 {
            return Err(invalid("an empty delete-set entry"));
        }
        for _ in 0..ranges {
            let clock = reader.read_var_u32()?;
            let len = reader.read_var_u32()?;
            checked_end(clock, len)?;
            // `yrs` keeps even an empty range, and one naming an unknown
            // client goes pending.
            if len == 0 {
                return Err(invalid("a zero-length deletion"));
            }
            parsed.deletes.push((client, clock, len));
        }
    }
    if reader.remaining() != 0 {
        return Err(invalid("bytes after the delete set"));
    }
    Ok(parsed)
}

fn parse_struct(reader: &mut Reader<'_>, clock: u32) -> Result<ParsedItem, Refusal> {
    let info = reader.read_u8()?;
    let item = |len: u32, text_bytes, origin, right_origin| {
        if len == 0 {
            return Err(invalid("zero-length item"));
        }
        Ok(ParsedItem {
            clock,
            len,
            text_bytes,
            origin,
            right_origin,
        })
    };
    match info {
        INFO_GC => item(reader.read_var_u32()?, 0, None, None),
        INFO_SKIP => Err(invalid("skips are not accepted")),
        info => {
            if info & HAS_PARENT_SUB != 0 {
                return Err(invalid("map keys are not accepted"));
            }
            let origin = if info & HAS_ORIGIN == 0 {
                None
            } else {
                Some(read_id(reader)?)
            };
            let right_origin = if info & HAS_RIGHT_ORIGIN == 0 {
                None
            } else {
                Some(read_id(reader)?)
            };
            if origin.is_none() && right_origin.is_none() {
                if reader.read_var()? != 1 {
                    return Err(invalid("nested types are not accepted"));
                }
                if reader.read_str()? != ROOT {
                    return Err(invalid(format!("only the root `{ROOT}` is accepted")));
                }
            }
            match info & CONTENT_MASK {
                CONTENT_DELETED => item(reader.read_var_u32()?, 0, origin, right_origin),
                CONTENT_STRING => {
                    let text = reader.read_str()?;
                    let units = u32::try_from(text.encode_utf16().count())
                        .map_err(|_| invalid("string too long"))?;
                    item(units, text.len(), origin, right_origin)
                }
                _ => Err(invalid(
                    "only string and deleted content is accepted (no embeds, formats, types or subdocuments)",
                )),
            }
        }
    }
}

/// What the document and connection look like to [`admit`].
pub struct Admission<'a> {
    /// The document's next clock per client.
    pub clock: &'a dyn Fn(u64) -> u32,
    /// Ids already bound to this connection.
    pub bound: &'a [u64],
    /// Whether this connection may bind a new id: it is not reserved, not
    /// bound to another connection, and not owned by someone else.
    pub may_bind: &'a dyn Fn(u64) -> bool,
    /// The document's text size in bytes, and its cap.
    pub text_bytes: usize,
    pub max_text_bytes: usize,
    /// The document's encoded size (an estimate never below it), and its cap.
    pub encoded_bytes: usize,
    pub max_encoded_bytes: usize,
}

/// Checks a parsed update's identity and size against the document and the
/// connection. Returns the client ids the update newly binds.
///
/// # Errors
///
/// [`Refusal::Invalid`] for an identity breach, [`Refusal::Limit`] past a cap.
pub fn admit(
    parsed: &ParsedUpdate,
    update_len: usize,
    admission: &Admission<'_>,
) -> Result<Vec<u64>, Refusal> {
    let mut newly_bound = Vec::new();
    // The highest clock each client reaches with this update.
    let mut upper: BTreeMap<u64, u32> = BTreeMap::new();
    let mut new_text = 0_usize;
    for run in &parsed.runs {
        let client = run.client;
        if !admission.bound.contains(&client) {
            if admission.bound.len() + newly_bound.len() >= MAX_BOUND_IDS {
                return Err(invalid("too many client ids on one connection"));
            }
            if !(admission.may_bind)(client) {
                return Err(invalid(format!(
                    "client id {client} is reserved or belongs to someone else"
                )));
            }
            newly_bound.push(client);
        }
        let known = (admission.clock)(client);
        if run.start() > known {
            return Err(invalid(format!(
                "client {client} skips from clock {known} to {}",
                run.start()
            )));
        }
        upper.insert(client, known.max(run.end()));
        new_text += run
            .items
            .iter()
            .filter(|item| item.end() > known)
            .map(|item| item.text_bytes)
            .sum::<usize>();
    }
    let reach = |client: u64| {
        upper
            .get(&client)
            .copied()
            .unwrap_or_else(|| (admission.clock)(client))
    };
    for run in &parsed.runs {
        for item in &run.items {
            for (client, clock) in item.origin.iter().chain(&item.right_origin) {
                if *clock >= reach(*client) {
                    return Err(invalid("an origin names an unknown item"));
                }
            }
        }
    }
    for &(client, clock, len) in &parsed.deletes {
        if clock + len > reach(client) {
            return Err(invalid("a deletion names unknown items"));
        }
    }
    if has_cycle(parsed, admission.clock) {
        return Err(invalid("items depend on each other in a cycle"));
    }
    if admission.text_bytes.saturating_add(new_text) > admission.max_text_bytes {
        return Err(Refusal::Limit(format!(
            "the note would exceed {} bytes",
            admission.max_text_bytes
        )));
    }
    if admission.encoded_bytes.saturating_add(update_len) > admission.max_encoded_bytes {
        return Err(Refusal::Limit(format!(
            "the document's history would exceed {} bytes",
            admission.max_encoded_bytes
        )));
    }
    Ok(newly_bound)
}

/// Validates `bytes` as an update from a fresh connection with no bound ids
/// and applies it: the path untrusted updates take, for the fuzz target and
/// tests. Returns the ids it binds.
///
/// # Errors
///
/// The refusal, when the update is not admitted; nothing is applied then.
///
/// # Panics
///
/// When an admitted update cannot be applied or leaves `yrs` holding
/// pending updates: a validation bug.
pub fn apply_untrusted(doc: &mut CollabDoc, bytes: &[u8]) -> Result<Vec<u64>, Refusal> {
    let parsed = parse_update(bytes)?;
    let reserved = [doc.seed_client(), doc.run_client()];
    let bound = {
        let clock = |client| doc.clock(client);
        let may_bind = |client| !reserved.contains(&client);
        admit(
            &parsed,
            bytes.len(),
            &Admission {
                clock: &clock,
                bound: &[],
                may_bind: &may_bind,
                text_bytes: doc.text().len(),
                max_text_bytes: 1 << 20,
                encoded_bytes: doc.encode_state().len(),
                max_encoded_bytes: 8 << 20,
            },
        )?
    };
    let update = yrs::Update::decode_v1(bytes).expect("an admitted update decodes");
    doc.apply(update).expect("an admitted update applies");
    assert!(!doc.has_pending(), "an admitted update left pending items");
    Ok(bound)
}

/// Whether the update's new items depend on each other in a cycle (through
/// origins, and each item on the one before it in its run), which `yrs`
/// could never integrate and would keep pending.
fn has_cycle(parsed: &ParsedUpdate, clock: &dyn Fn(u64) -> u32) -> bool {
    let runs: BTreeMap<u64, usize> = parsed
        .runs
        .iter()
        .enumerate()
        .map(|(index, run)| (run.client, index))
        .collect();
    // The new item holding (client, clock), if any.
    let locate = |(client, at): (u64, u32)| -> Option<(usize, usize)> {
        if at < clock(client) {
            return None;
        }
        let run_index = *runs.get(&client)?;
        let items = &parsed.runs[run_index].items;
        let item_index = items.partition_point(|item| item.end() <= at);
        (item_index < items.len() && items[item_index].clock <= at)
            .then_some((run_index, item_index))
    };
    let dependencies = |(run_index, item_index): (usize, usize)| -> Vec<(usize, usize)> {
        let run = &parsed.runs[run_index];
        let item = &run.items[item_index];
        let mut out = Vec::new();
        if item_index > 0 && item.clock > clock(run.client) {
            out.push((run_index, item_index - 1));
        }
        out.extend(
            item.origin
                .iter()
                .chain(&item.right_origin)
                .copied()
                .filter_map(locate),
        );
        out
    };
    // Iterative depth-first search: 1 = on the stack, 2 = done.
    let mut state: BTreeMap<(usize, usize), u8> = BTreeMap::new();
    for (run_index, run) in parsed.runs.iter().enumerate() {
        for item_index in 0..run.items.len() {
            let start = (run_index, item_index);
            if state.contains_key(&start) {
                continue;
            }
            let mut stack = vec![(start, dependencies(start))];
            state.insert(start, 1);
            while let Some((node, pending)) = stack.last_mut() {
                if let Some(next) = pending.pop() {
                    match state.get(&next) {
                        Some(1) => return true,
                        Some(_) => {}
                        None => {
                            state.insert(next, 1);
                            let next_dependencies = dependencies(next);
                            stack.push((next, next_dependencies));
                        }
                    }
                } else {
                    state.insert(*node, 2);
                    stack.pop();
                }
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::super::doc::CollabDoc;
    use super::super::lib0::Writer;
    use super::*;
    use yrs::updates::decoder::Decode;
    use yrs::{
        Any, Array, ClientID, Doc, Map, OffsetKind, Options, ReadTxn, Text, Transact, Update,
    };

    fn browser(client: u64, from: &CollabDoc) -> (Doc, yrs::TextRef) {
        let mut options = Options::with_client_id(ClientID::new(client));
        options.offset_kind = OffsetKind::Utf16;
        let doc = Doc::with_options(options);
        let text = doc.get_or_insert_text(ROOT);
        doc.transact_mut()
            .apply_update(Update::decode_v1(&from.encode_state()).unwrap())
            .unwrap();
        (doc, text)
    }

    struct Fixture {
        doc: CollabDoc,
        bound: Vec<u64>,
        reserved: Vec<u64>,
    }

    impl Fixture {
        fn new(text: &str) -> Self {
            let doc = CollabDoc::seed(text);
            let reserved = vec![doc.run_client(), doc.seed_client()];
            Self {
                doc,
                bound: Vec::new(),
                reserved,
            }
        }

        fn check(&self, update: &[u8]) -> Result<Vec<u64>, Refusal> {
            self.check_with(update, 1 << 20, 8 << 20)
        }

        fn check_with(
            &self,
            update: &[u8],
            text: usize,
            encoded: usize,
        ) -> Result<Vec<u64>, Refusal> {
            let parsed = parse_update(update)?;
            let clock = |client| self.doc.clock(client);
            let may_bind = |client| !self.reserved.contains(&client);
            admit(
                &parsed,
                update.len(),
                &Admission {
                    clock: &clock,
                    bound: &self.bound,
                    may_bind: &may_bind,
                    text_bytes: self.doc.text().len(),
                    max_text_bytes: text,
                    encoded_bytes: self.doc.encode_state().len(),
                    max_encoded_bytes: encoded,
                },
            )
        }
    }

    fn edit(doc: &Doc, change: impl FnOnce(&mut yrs::TransactionMut<'_>)) -> Vec<u8> {
        let mut txn = doc.transact_mut();
        change(&mut txn);
        txn.encode_update_v1()
    }

    fn assert_invalid(result: Result<Vec<u64>, Refusal>, needle: &str) {
        match result {
            Err(Refusal::Invalid(reason)) => assert!(reason.contains(needle), "{reason}"),
            other => panic!("expected an invalid update ({needle}), got {other:?}"),
        }
    }

    #[test]
    fn text_edits_from_a_browser_are_accepted_and_bind_its_id() {
        let fixture = Fixture::new("hello\n");
        let (peer, text) = browser(11, &fixture.doc);
        let insert = edit(&peer, |txn| text.insert(txn, 5, " world"));
        assert_eq!(fixture.check(&insert).unwrap(), vec![11]);
        // A deletion of the seed's items inserts nothing and binds nothing.
        let fixture = Fixture::new("hello\n");
        let (peer, text) = browser(12, &fixture.doc);
        let delete = edit(&peer, |txn| text.remove_range(txn, 0, 3));
        let parsed = parse_update(&delete).unwrap();
        assert!(parsed.runs.is_empty());
        assert_eq!(parsed.deletes.len(), 1);
        assert_eq!(fixture.check(&delete).unwrap(), Vec::<u64>::new());
    }

    #[test]
    fn each_forbidden_shape_is_refused() {
        let fixture = Fixture::new("hello\n");
        let (peer, text) = browser(11, &fixture.doc);
        // A map key under another root.
        let map = peer.get_or_insert_map("meta");
        assert_invalid(
            fixture.check(&edit(&peer, |txn| {
                map.insert(txn, "k", "v");
            })),
            "map keys",
        );
        // A foreign root holding text.
        let other = peer.get_or_insert_text("other");
        assert_invalid(
            fixture.check(&edit(&peer, |txn| other.insert(txn, 0, "x"))),
            "only the root",
        );
        // Any content in an array root.
        let array = peer.get_or_insert_array("list");
        assert_invalid(
            fixture.check(&edit(&peer, |txn| {
                array.push_back(txn, Any::from(1_i64));
            })),
            "only the root",
        );
        // An embed and a format inside `content`.
        assert_invalid(
            fixture.check(&edit(&peer, |txn| {
                text.insert_embed(txn, 0, Any::from(true));
            })),
            "only string",
        );
        let attributes = yrs::types::Attrs::from([("bold".into(), Any::from(true))]);
        assert_invalid(
            fixture.check(&edit(&peer, |txn| text.format(txn, 0, 2, attributes))),
            "only string",
        );
        // A nested type inside `content`.
        assert_invalid(
            fixture.check(&edit(&peer, |txn| {
                text.insert_embed(txn, 0, yrs::MapPrelim::default());
            })),
            "only string",
        );
        // A subdocument (content type 9) under the root.
        assert_invalid(
            fixture.check(&handmade(5, 0, 9, |writer| {
                writer.write_var(1).write_str(ROOT).write_str("guid");
            })),
            "only string",
        );
    }

    fn handmade(client: u64, clock: u32, info: u8, tail: impl FnOnce(&mut Writer)) -> Vec<u8> {
        let mut writer = Writer::new();
        writer
            .write_var(1)
            .write_var(1)
            .write_var(client)
            .write_var(u64::from(clock));
        writer.write_u8(info);
        tail(&mut writer);
        writer.write_var(0);
        writer.finish()
    }

    fn root_string(text: &'static str) -> impl FnOnce(&mut Writer) {
        move |writer| {
            writer.write_var(1).write_str(ROOT).write_str(text);
        }
    }

    #[test]
    fn malformed_bytes_never_reach_yrs() {
        let fixture = Fixture::new("x");
        for bytes in [
            &[][..],
            &[1][..],
            &[0xff, 0xff, 0xff][..],
            &[0, 0, 7][..],
            &[1, 1, 1, 0, 4][..],
        ] {
            assert!(
                matches!(fixture.check(bytes), Err(Refusal::Invalid(_))),
                "{bytes:?}"
            );
        }
        // A client id over 53 bits, which `yrs` would assert on.
        assert_invalid(
            fixture.check(&handmade(1 << 53, 0, CONTENT_STRING, root_string("a"))),
            "53 bits",
        );
        // A skip, a zero-length string, a parent given by id.
        assert_invalid(
            fixture.check(&handmade(5, 0, INFO_SKIP, |writer| {
                writer.write_var(3);
            })),
            "skips",
        );
        assert_invalid(
            fixture.check(&handmade(5, 0, CONTENT_STRING, root_string(""))),
            "zero-length",
        );
        assert_invalid(
            fixture.check(&handmade(5, 0, CONTENT_STRING, |writer| {
                writer.write_var(0).write_var(1).write_var(0).write_str("a");
            })),
            "nested types",
        );
        // A clock that overflows.
        assert_invalid(
            fixture.check(&handmade(5, u32::MAX, CONTENT_STRING, root_string("ab"))),
            "overflows",
        );
        // A handmade string under the root is fine.
        assert_eq!(
            fixture
                .check(&handmade(5, 0, CONTENT_STRING, root_string("a")))
                .unwrap(),
            vec![5]
        );
    }

    #[test]
    fn each_identity_breach_is_refused() {
        let mut fixture = Fixture::new("hello\n");
        let seed = fixture.doc.seed_client();
        let run = fixture.doc.run_client();
        // Reserved ids: the seed and this run.
        for reserved in [seed, run] {
            let (peer, text) = browser(reserved, &fixture.doc);
            assert_invalid(
                fixture.check(&edit(&peer, |txn| text.insert(txn, 0, "x"))),
                "reserved",
            );
        }
        // A gap: the update starts past the document's clock for its client.
        let (peer, text) = browser(21, &fixture.doc);
        let _first = edit(&peer, |txn| text.insert(txn, 0, "a"));
        let second = edit(&peer, |txn| text.insert(txn, 1, "b"));
        assert_invalid(fixture.check(&second), "skips from clock");
        // A third id on a connection that bound two.
        fixture.bound = vec![31, 32];
        let (peer, text) = browser(33, &fixture.doc);
        assert_invalid(
            fixture.check(&edit(&peer, |txn| text.insert(txn, 0, "x"))),
            "too many",
        );
        // Another client's id (owned by someone else).
        fixture.bound.clear();
        fixture.reserved.push(44);
        let (peer, text) = browser(44, &fixture.doc);
        assert_invalid(
            fixture.check(&edit(&peer, |txn| text.insert(txn, 0, "x"))),
            "someone else",
        );
        // A deletion of items the document lacks.
        let mut writer = Writer::new();
        writer
            .write_var(0)
            .write_var(1)
            .write_var(seed)
            .write_var(1)
            .write_var(3)
            .write_var(100);
        assert_invalid(fixture.check(&writer.finish()), "deletion");
        // A zero-length deletion of an unknown client, which `yrs` would
        // keep pending (found by the mutation test).
        let zero = [0, 2, 11, 1, 0, 0, 1, 1, 0, 1];
        assert_invalid(fixture.check(&zero), "zero-length");
        // An origin the document lacks.
        let unknown_origin = handmade(5, 0, CONTENT_STRING | HAS_ORIGIN, |writer| {
            writer.write_var(seed).write_var(500).write_str("x");
        });
        assert_invalid(fixture.check(&unknown_origin), "unknown item");
    }

    #[test]
    fn a_cycle_between_two_bound_clients_is_refused() {
        let fixture = Fixture::new("");
        // Client 5's item has client 6's item as origin, and vice versa.
        let mut writer = Writer::new();
        writer.write_var(2);
        for (client, other) in [(5_u64, 6_u64), (6, 5)] {
            writer.write_var(1).write_var(client).write_var(0);
            writer.write_u8(CONTENT_STRING | HAS_ORIGIN);
            writer.write_var(other).write_var(0).write_str("x");
        }
        writer.write_var(0);
        assert_invalid(fixture.check(&writer.finish()), "cycle");
    }

    #[test]
    fn size_caps_are_counted_before_applying() {
        let fixture = Fixture::new("hello\n");
        let (peer, text) = browser(11, &fixture.doc);
        let insert = edit(&peer, |txn| text.insert(txn, 0, "0123456789"));
        assert!(matches!(
            fixture.check_with(&insert, 10, 1 << 20),
            Err(Refusal::Limit(_))
        ));
        assert!(fixture.check_with(&insert, 16, 1 << 20).is_ok());
        let encoded = fixture.doc.encode_state().len();
        assert!(matches!(
            fixture.check_with(&insert, 1 << 20, encoded + insert.len() - 1),
            Err(Refusal::Limit(_))
        ));
    }

    /// The fuzz target's property on mutated real updates: nothing panics,
    /// and nothing admitted leaves pending items.
    #[test]
    fn mutated_updates_never_panic_or_go_pending() {
        let seed_doc = CollabDoc::seed("hello\nworld\n");
        let (peer, text) = browser(11, &seed_doc);
        let mut samples = vec![
            edit(&peer, |txn| text.insert(txn, 3, "abc")),
            edit(&peer, |txn| text.remove_range(txn, 1, 4)),
            edit(&peer, |txn| {
                text.insert(txn, 0, "x😀");
                text.insert(txn, 8, "y");
            }),
        ];
        samples.push(peer.transact().encode_diff_v1(&yrs::StateVector::default()));
        let mut state = 0x2545_F491_4F6C_DD1D_u64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let rounds: usize = std::env::var("VULCAN_COLLAB_MUTATIONS")
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(2000);
        for sample in &samples {
            for round in 0..rounds {
                let mut bytes = sample.clone();
                for _ in 0..=(next() % 3) {
                    if bytes.is_empty() {
                        break;
                    }
                    match (round + usize::try_from(next() % 4).unwrap()) % 4 {
                        0 => {
                            let at = usize::try_from(next()).unwrap() % bytes.len();
                            bytes[at] ^= 1 << (next() % 8);
                        }
                        1 => {
                            let at = usize::try_from(next()).unwrap() % bytes.len();
                            bytes.truncate(at);
                        }
                        2 => {
                            let at = usize::try_from(next()).unwrap() % bytes.len();
                            bytes[at] = u8::try_from(next() % 256).unwrap();
                        }
                        _ => {
                            let at = usize::try_from(next()).unwrap() % (bytes.len() + 1);
                            bytes.insert(at, u8::try_from(next() % 256).unwrap());
                        }
                    }
                }
                let mut doc = CollabDoc::resume(
                    seed_doc.epoch(),
                    seed_doc.run_client(),
                    &[seed_doc.encode_state()],
                )
                .unwrap();
                let _ = apply_untrusted(&mut doc, &bytes);
            }
        }
    }

    #[test]
    fn accepted_updates_apply_and_resent_items_count_once() {
        let mut fixture = Fixture::new("hello\n");
        let (peer, text) = browser(11, &fixture.doc);
        let insert = edit(&peer, |txn| text.insert(txn, 5, "!"));
        fixture.bound = fixture.check(&insert).unwrap();
        fixture
            .doc
            .apply(Update::decode_v1(&insert).unwrap())
            .unwrap();
        assert_eq!(fixture.doc.text(), "hello!\n");
        // The same update again inserts no new text.
        assert!(fixture
            .check_with(&insert, fixture.doc.text().len(), 1 << 20)
            .is_ok());
    }
}
