//! The shared document of one open note: a `yrs` document whose root text
//! `content` holds the whole note, normalized (design §4).
//!
//! Positions count UTF-16 code units, as Yjs does in the browser. The text
//! is the file's UTF-8 without a byte-order mark and with every line break
//! as `\n` (`CodeMirror` counts `\r\n` as one position, Yjs as two); the file's
//! style is kept in [`FileStyle`] and put back on every flush.
//!
//! An epoch names one Yjs history. Seeding uses a client id derived from the
//! epoch, so replaying the same seed rebuilds identical items; every process
//! run that hosts the document makes its own transactions (outside-write
//! merges) under a fresh random client id.

use crate::integrations::live::{LiveDocument, LiveMerge};
use crate::AppError;
use hedgesync_core::operation::Op;
use std::time::{Duration, Instant};
use ulid::Ulid;
use vulcan_core::VaultPaths;
use yrs::updates::decoder::Decode;
use yrs::{
    ClientID, Doc, GetString, OffsetKind, Options, ReadTxn, StateVector, Text, TextRef, Transact,
    Update,
};

/// The name of the root text every collab document holds.
pub const ROOT: &str = "content";

/// The connector name co-editing claims notes under.
pub const CONNECTOR: &str = "app";

/// The largest client id Yjs uses (53 bits, a safe JavaScript integer).
pub const MAX_CLIENT_ID: u64 = (1 << 53) - 1;

/// How the file spelled what the document normalizes away.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FileStyle {
    /// The file started with a UTF-8 byte-order mark.
    pub bom: bool,
    /// Most line breaks were `\r\n`.
    pub crlf: bool,
}

/// A file's text as the document holds it, and its style.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Normalized {
    pub text: String,
    pub style: FileStyle,
}

/// The file cannot be co-edited (design §9.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotCoeditable {
    /// The bytes are not UTF-8.
    NotUtf8,
    /// The text is larger than the per-document cap.
    TooLarge { bytes: usize, max: usize },
}

impl std::fmt::Display for NotCoeditable {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotUtf8 => formatter.write_str("the file is not valid UTF-8"),
            Self::TooLarge { bytes, max } => {
                write!(formatter, "the note holds {bytes} bytes, more than {max}")
            }
        }
    }
}

/// Decodes and normalizes a file: strips a leading byte-order mark and turns
/// `\r\n` and lone `\r` into `\n`. The style records the mark and whether
/// `\r\n` was the majority line break.
///
/// # Errors
///
/// [`NotCoeditable::NotUtf8`] for bytes that are not UTF-8.
pub fn normalize(bytes: &[u8]) -> Result<Normalized, NotCoeditable> {
    let (bom, body) = match bytes.strip_prefix(b"\xEF\xBB\xBF") {
        Some(rest) => (true, rest),
        None => (false, bytes),
    };
    let source = std::str::from_utf8(body).map_err(|_| NotCoeditable::NotUtf8)?;
    let mut text = String::with_capacity(source.len());
    let (mut crlf, mut other) = (0_usize, 0_usize);
    let mut chars = source.chars().peekable();
    while let Some(character) = chars.next() {
        match character {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                    crlf += 1;
                } else {
                    other += 1;
                }
                text.push('\n');
            }
            '\n' => {
                other += 1;
                text.push('\n');
            }
            character => text.push(character),
        }
    }
    Ok(Normalized {
        text,
        style: FileStyle {
            bom,
            crlf: crlf > other,
        },
    })
}

/// The file text for `text` in `style`.
#[must_use]
pub fn denormalize(text: &str, style: FileStyle) -> String {
    let mut out = String::with_capacity(text.len() + usize::from(style.bom) * 3);
    if style.bom {
        out.push('\u{feff}');
    }
    if style.crlf {
        out.push_str(&text.replace('\n', "\r\n"));
    } else {
        out.push_str(text);
    }
    out
}

/// BLAKE3 of a file's bytes, as lowercase hex: what `note_get` reports and
/// `expected_hash` compares.
#[must_use]
pub fn file_hash(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

/// The seed client id of `epoch`: fixed per epoch, so a replayed seed
/// rebuilds the same items.
#[must_use]
pub fn seed_client_id(epoch: Ulid) -> u64 {
    let digest = blake3::hash(format!("vulcan-collab-seed:{epoch}").as_bytes());
    let mut bytes = [0_u8; 8];
    bytes.copy_from_slice(&digest.as_bytes()[..8]);
    // Never 0, which some Yjs code treats as unset.
    (u64::from_le_bytes(bytes) & MAX_CLIENT_ID).max(1)
}

/// A fresh random client id for a process run, never `avoid`.
#[must_use]
pub fn random_client_id(avoid: &[u64]) -> u64 {
    loop {
        let mut bytes = [0_u8; 8];
        if getrandom::fill(&mut bytes).is_err() {
            // No OS randomness: fall back to the clock, still distinct per run.
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |elapsed| elapsed.as_nanos());
            bytes = u64::try_from(nanos & u128::from(u64::MAX))
                .unwrap_or_default()
                .to_le_bytes();
        }
        let id = u64::from_le_bytes(bytes) & MAX_CLIENT_ID;
        if id != 0 && !avoid.contains(&id) {
            return id;
        }
    }
}

fn options(client: u64) -> Options {
    let mut options = Options::with_client_id(ClientID::new(client));
    options.offset_kind = OffsetKind::Utf16;
    options
}

/// The seed update of an epoch: `text` inserted in one transaction by the
/// epoch's seed client. Deterministic.
#[must_use]
pub fn seed_update(epoch: Ulid, text: &str) -> Vec<u8> {
    let doc = Doc::with_options(options(seed_client_id(epoch)));
    let root = doc.get_or_insert_text(ROOT);
    let mut txn = doc.transact_mut();
    if !text.is_empty() {
        root.insert(&mut txn, 0, text);
    }
    txn.encode_update_v1()
}

/// The UTF-16 length of `text`.
#[must_use]
pub fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

fn to_u32(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

/// One open note's shared document.
pub struct CollabDoc {
    doc: Doc,
    root: TextRef,
    epoch: Ulid,
    seed: u64,
    run: u64,
    text: String,
    revision: u64,
    /// Updates of this run's own transactions not yet taken by the host.
    local_updates: Vec<Vec<u8>>,
}

impl std::fmt::Debug for CollabDoc {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CollabDoc")
            .field("epoch", &self.epoch)
            .field("seed", &self.seed)
            .field("run", &self.run)
            .field("revision", &self.revision)
            .finish_non_exhaustive()
    }
}

impl CollabDoc {
    /// A new epoch seeded with `text`, hosted under a fresh run client id.
    #[must_use]
    pub fn seed(text: &str) -> Self {
        let epoch = Ulid::new();
        let seed = seed_client_id(epoch);
        Self::resume(
            epoch,
            random_client_id(&[seed]),
            &[seed_update(epoch, text)],
        )
        .expect("a seed update applies to an empty document")
    }

    /// The document of `epoch` rebuilt from trusted `updates` (its seed and
    /// what followed, as a log replays them), hosted under client id `run`.
    ///
    /// # Errors
    ///
    /// When an update cannot be decoded or applied.
    pub fn resume(epoch: Ulid, run: u64, updates: &[Vec<u8>]) -> Result<Self, AppError> {
        let seed = seed_client_id(epoch);
        let doc = Doc::with_options(options(run));
        let root = doc.get_or_insert_text(ROOT);
        let mut collab = Self {
            doc,
            root,
            epoch,
            seed,
            run,
            text: String::new(),
            revision: 0,
            local_updates: Vec::new(),
        };
        for update in updates {
            let update = Update::decode_v1(update).map_err(AppError::operation)?;
            collab.apply(update)?;
        }
        Ok(collab)
    }

    #[must_use]
    pub fn epoch(&self) -> Ulid {
        self.epoch
    }

    #[must_use]
    pub fn seed_client(&self) -> u64 {
        self.seed
    }

    /// This run's client id, used for the server's own transactions.
    #[must_use]
    pub fn run_client(&self) -> u64 {
        self.run
    }

    /// The document's normalized text.
    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    #[must_use]
    pub fn state_vector(&self) -> StateVector {
        self.doc.transact().state_vector()
    }

    /// The next clock of `client`: how many units it has inserted.
    #[must_use]
    pub fn clock(&self, client: u64) -> u32 {
        if client == 0 || client > MAX_CLIENT_ID {
            return 0;
        }
        self.state_vector().get(&ClientID::new(client))
    }

    /// Whether `yrs` holds updates it could not integrate yet. Validation
    /// refuses anything that would leave some, so this stays `false`.
    #[must_use]
    pub fn has_pending(&self) -> bool {
        self.doc.transact().has_missing_updates()
    }

    /// Everything the holder of `remote` lacks, as a v1 update (sync step 2).
    #[must_use]
    pub fn diff(&self, remote: &StateVector) -> Vec<u8> {
        self.doc.transact().encode_diff_v1(remote)
    }

    /// The whole state as one v1 update.
    #[must_use]
    pub fn encode_state(&self) -> Vec<u8> {
        self.diff(&StateVector::default())
    }

    /// Applies an update that was validated ([`super::validate`]) or comes
    /// from a trusted log.
    ///
    /// # Errors
    ///
    /// When `yrs` refuses the update.
    pub fn apply(&mut self, update: Update) -> Result<(), AppError> {
        {
            let mut txn = self.doc.transact_mut();
            txn.apply_update(update).map_err(AppError::operation)?;
        }
        self.refresh();
        Ok(())
    }

    /// Changes the text to `target` by its line-aware diff, in one transaction
    /// under the run client id. Returns the transaction's update, also kept
    /// for [`Self::take_local_updates`]; `None` when nothing changed.
    pub fn set_text(&mut self, target: &str) -> Option<Vec<u8>> {
        if target == self.text {
            return None;
        }
        let operation = super::diff::diff(&self.text, target);
        let update = {
            let mut txn = self.doc.transact_mut();
            let mut position = 0_u32;
            for op in operation.ops() {
                match op {
                    Op::Retain(units) => position += to_u32(*units),
                    Op::Insert(inserted) => {
                        self.root.insert(&mut txn, position, inserted);
                        position += to_u32(utf16_len(inserted));
                    }
                    Op::Delete(units) => self.root.remove_range(&mut txn, position, to_u32(*units)),
                }
            }
            txn.encode_update_v1()
        };
        self.refresh();
        self.local_updates.push(update.clone());
        Some(update)
    }

    /// The updates this run's own transactions made since the last call, to
    /// log and broadcast.
    pub fn take_local_updates(&mut self) -> Vec<Vec<u8>> {
        std::mem::take(&mut self.local_updates)
    }

    fn refresh(&mut self) {
        self.text = self.root.get_string(&self.doc.transact());
        self.revision += 1;
    }
}

/// The actor drives the document through its channel, so the live-session
/// interface is used only for [`crate::integrations::live::LiveText::sync`]
/// and `applied` (design §7).
impl LiveDocument for CollabDoc {
    fn connector(&self) -> &'static str {
        CONNECTOR
    }

    fn remote_url(&self) -> &'static str {
        ""
    }

    fn text(&self) -> &str {
        &self.text
    }

    fn revision(&self) -> u64 {
        self.revision
    }

    fn merge(&mut self, base: &str, local: &str) -> Result<LiveMerge, AppError> {
        let merged = super::diff::merge(base, local, &self.text).map_err(AppError::operation)?;
        self.set_text(&merged);
        Ok(LiveMerge {
            merged_others: merged != local,
            text: merged,
        })
    }

    fn replace(&mut self, text: &str) -> Result<(), AppError> {
        self.set_text(text);
        Ok(())
    }

    fn next_event(
        &mut self,
        _deadline: Instant,
    ) -> Result<Option<crate::integrations::live::RemoteEvent>, AppError> {
        Ok(None)
    }

    fn flush(&mut self, _timeout: Duration) -> Result<(), AppError> {
        Ok(())
    }

    fn record_agreed(&self, _paths: &VaultPaths, _path: &str, _text: &str) -> Result<(), AppError> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::integrations::live::LiveText;

    /// A browser-like peer: a Yjs document counting UTF-16 units.
    fn peer(client: u64) -> (Doc, TextRef) {
        let doc = Doc::with_options(options(client));
        let text = doc.get_or_insert_text(ROOT);
        (doc, text)
    }

    #[test]
    fn normalization_round_trips_line_endings_and_the_byte_order_mark() {
        for (file, text, style) in [
            ("a\nb\n", "a\nb\n", FileStyle::default()),
            ("a\nb", "a\nb", FileStyle::default()),
            (
                "a\r\nb\r\n",
                "a\nb\n",
                FileStyle {
                    bom: false,
                    crlf: true,
                },
            ),
            (
                "\u{feff}a\r\nb",
                "a\nb",
                FileStyle {
                    bom: true,
                    crlf: true,
                },
            ),
            (
                "\u{feff}x",
                "x",
                FileStyle {
                    bom: true,
                    crlf: false,
                },
            ),
            ("", "", FileStyle::default()),
        ] {
            let normalized = normalize(file.as_bytes()).unwrap();
            assert_eq!(normalized.text, text, "{file:?}");
            assert_eq!(normalized.style, style, "{file:?}");
            assert_eq!(denormalize(&normalized.text, normalized.style), file);
        }
        // Mixed endings take the majority; a lone `\r` is a line break too,
        // as CodeMirror counts it.
        let mixed = normalize(b"a\r\nb\r\nc\nd\re").unwrap();
        assert_eq!(mixed.text, "a\nb\nc\nd\ne");
        assert!(!mixed.style.crlf);
        let mostly_crlf = normalize(b"a\r\nb\r\nc\r\nd\n").unwrap();
        assert!(mostly_crlf.style.crlf);
        assert_eq!(
            denormalize(&mostly_crlf.text, mostly_crlf.style),
            "a\r\nb\r\nc\r\nd\r\n"
        );
        // A stray `\r` before `\r\n` never leaves a `\r\n` in the text.
        assert_eq!(normalize(b"a\r\r\nb").unwrap().text, "a\n\nb");
        assert_eq!(normalize(b"\xff\xfe").unwrap_err(), NotCoeditable::NotUtf8);
    }

    #[test]
    fn seeding_is_deterministic_per_epoch_and_runs_use_their_own_ids() {
        let epoch = Ulid::new();
        assert_eq!(seed_update(epoch, "hello"), seed_update(epoch, "hello"));
        assert_ne!(
            seed_update(epoch, "hello"),
            seed_update(Ulid::new(), "hello")
        );
        let seed = seed_client_id(epoch);
        assert!(seed > 0 && seed <= MAX_CLIENT_ID);

        let first = CollabDoc::resume(epoch, 7, &[seed_update(epoch, "hello")]).unwrap();
        let second = CollabDoc::resume(epoch, 8, &[seed_update(epoch, "hello")]).unwrap();
        assert_eq!(first.text(), "hello");
        assert_eq!(first.encode_state(), second.encode_state());
        assert_eq!(first.clock(seed), 5);

        let fresh = CollabDoc::seed("x");
        assert_ne!(fresh.run_client(), fresh.seed_client());
    }

    #[test]
    fn edits_with_astral_and_cjk_text_converge_from_both_sides() {
        let mut server = CollabDoc::seed("日本語 😀 text\n");
        let (browser, text) = peer(42);
        sync_into_doc(&server, &browser);
        assert_eq!(text.get_string(&browser.transact()), server.text());

        // The browser inserts right after the emoji (UTF-16 offset 6: three
        // CJK units, a space, two surrogate units).
        text.insert(&mut browser.transact_mut(), 6, "🎉漢");
        // The server changes text around it at the same time.
        server.set_text("日本語 😀 text, more 𝄞\n");
        let from_browser = browser.transact().encode_diff_v1(&server.state_vector());
        server
            .apply(Update::decode_v1(&from_browser).unwrap())
            .unwrap();
        sync_into_doc(&server, &browser);
        let browser_text = text.get_string(&browser.transact());
        assert_eq!(browser_text, server.text());
        assert_eq!(server.text(), "日本語 😀🎉漢 text, more 𝄞\n");
        assert_eq!(server.text().as_bytes(), browser_text.as_bytes());
    }

    fn sync_into_doc(server: &CollabDoc, browser: &Doc) {
        let update = server.diff(&browser.transact().state_vector());
        browser
            .transact_mut()
            .apply_update(Update::decode_v1(&update).unwrap())
            .unwrap();
    }

    #[test]
    fn set_text_records_one_update_under_the_run_client() {
        let mut doc = CollabDoc::seed("abc");
        let run = doc.run_client();
        assert!(doc.set_text("abc").is_none());
        let update = doc.set_text("aXbc").unwrap();
        assert_eq!(doc.take_local_updates(), vec![update.clone()]);
        assert!(doc.take_local_updates().is_empty());
        assert_eq!(doc.clock(run), 1);

        // A peer holding only the seed takes the update as is.
        let (browser, text) = peer(5);
        let seeded =
            CollabDoc::resume(doc.epoch(), 99, &[seed_update(doc.epoch(), "abc")]).unwrap();
        sync_into_doc(&seeded, &browser);
        browser
            .transact_mut()
            .apply_update(Update::decode_v1(&update).unwrap())
            .unwrap();
        assert_eq!(text.get_string(&browser.transact()), "aXbc");
    }

    #[test]
    fn live_text_merges_an_outside_write_from_the_shared_base() {
        // The file moved from base to F, the document from base to D.
        let mut doc = CollabDoc::seed("one\ntwo\n");
        doc.set_text("one\ntwo\nthree (editor)\n");
        doc.take_local_updates();
        let mut live = LiveText::with_base(Box::new(doc), "one\ntwo\n");
        let update = live.sync("zero (file)\none\ntwo\n").unwrap().unwrap();
        assert!(update.sent);
        assert_eq!(
            live.document().text(),
            "zero (file)\none\ntwo\nthree (editor)\n"
        );
        assert_eq!(live.base(), "zero (file)\none\ntwo\n");
        assert_eq!(live.document_mut().take_local_updates().len(), 1);
        // An emptied file is merged, not taken over.
        let mut doc = CollabDoc::seed("keep\n");
        doc.set_text("keep\nmine\n");
        let mut live = LiveText::with_base(Box::new(doc), "keep\n");
        live.sync("").unwrap();
        assert_eq!(live.document().text(), "mine\n");
    }
}
