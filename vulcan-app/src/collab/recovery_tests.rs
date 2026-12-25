//! The update log, crash recovery, parking and rollover, driven through
//! `CollabHost` with a fake clock and file and a real store (design §6.4,
//! §6.6, §13 "Log and recovery").

use super::host::{CollabHost, Output};
use super::log::{parse_log, read_log, CollabStore, EpochState, Record};
use super::protocol::{CloseReason, Mode, Settled};
use super::recovery::{
    self, discard_recovery, expire_parked, list_recoveries, load_recovery, pending, recover,
    restore_recovery, Intent, Opened, Revival,
};
use super::tests::{count, params, Client, FakeAuthority, FakeFile, Harness};
use super::CollabSettings;
use std::sync::Arc;
use std::time::{Duration, Instant};
use yrs::updates::decoder::Decode;
use yrs::{ReadTxn, StateVector, Transact, Update};

fn store() -> (tempfile::TempDir, CollabStore) {
    let dir = tempfile::tempdir().unwrap();
    let store = CollabStore::at(dir.path().join("collab"));
    (dir, store)
}

fn record_names(store: &CollabStore, epoch: &str) -> Vec<&'static str> {
    read_log(&store.log_path(epoch))
        .unwrap()
        .records
        .iter()
        .map(Record::name)
        .collect()
}

/// A copy of a client as it was, to resume with later.
fn copy_client(client: &Client) -> Client {
    let mut copy = Client::new(client.doc.client_id().get());
    let state = client
        .doc
        .transact()
        .encode_state_as_update_v1(&StateVector::default());
    copy.doc
        .transact_mut()
        .apply_update(Update::decode_v1(&state).unwrap())
        .unwrap();
    copy.epoch.clone_from(&client.epoch);
    copy.acks.clone_from(&client.acks);
    copy
}

fn file_with(bytes: Option<&[u8]>, stamp: Option<&str>) -> Arc<FakeFile> {
    let file = FakeFile::default();
    {
        let mut state = file.state();
        state.bytes = bytes.map(<[u8]>::to_vec);
        state.stamp = stamp.map(str::to_string);
    }
    Arc::new(file)
}

/// Recovers `epoch` from `log` against a file holding `file`, in a fresh
/// store. Returns the harness around the live host and how it recovered.
fn recover_from(
    epoch: &str,
    log: &[u8],
    file: Option<&[u8]>,
    stamp: Option<&str>,
) -> (
    tempfile::TempDir,
    CollabStore,
    Option<(Harness, Revival)>,
    Opened,
) {
    let (dir, store) = store();
    std::fs::create_dir_all(store.log_path(epoch).parent().unwrap()).unwrap();
    std::fs::write(store.log_path(epoch), log).unwrap();
    store
        .update_index(|index| index.set("Plan.md", epoch, EpochState::Live, 0))
        .unwrap();
    let file = file_with(file, stamp);
    let authority = FakeAuthority::default();
    let now = Instant::now();
    let opened = recover(
        epoch,
        params(
            &file,
            &authority,
            CollabSettings::default(),
            now,
            Some(store.clone()),
        ),
    )
    .unwrap();
    match opened {
        Opened::Live { host, outputs, how } => {
            let mut harness = Harness::around(*host, file, authority, now);
            harness.take(outputs);
            harness.pump();
            (
                dir,
                store,
                Some((harness, how)),
                Opened::Locked {
                    epoch: String::new(),
                },
            )
        }
        other => (dir, store, None, other),
    }
}

// ------------------------------------------------- crash at every boundary

struct Capture {
    step: String,
    log: Vec<u8>,
    file: Option<Vec<u8>>,
    stamp: Option<String>,
    client: Option<Client>,
    /// Markers the client was told were safe.
    acked: Vec<String>,
    /// Every marker that exists anywhere by now.
    markers: Vec<String>,
    /// Outside markers the file holds.
    outside: Vec<String>,
}

struct Scenario {
    harness: Harness,
    store: CollabStore,
    epoch: String,
    conn: Option<super::host::ConnId>,
    gone: Option<Client>,
    /// Typed markers and the client's clock after each.
    typed: Vec<(String, u32)>,
    outside: Vec<String>,
    captures: Vec<Capture>,
}

impl Scenario {
    fn client(&self) -> Option<&Client> {
        self.conn
            .map(|conn| self.harness.client(conn))
            .or(self.gone.as_ref())
    }

    fn capture(&mut self, step: &str) {
        let client = self.client().map(copy_client);
        let own = client
            .as_ref()
            .and_then(|client| client.acks.get(&client.doc.client_id().get().to_string()))
            .copied()
            .unwrap_or(0);
        let acked = self
            .typed
            .iter()
            .filter(|(_, clock)| *clock <= own)
            .map(|(marker, _)| marker.clone())
            .collect();
        let file = self.harness.file.state().bytes.clone();
        let text = String::from_utf8(file.clone().unwrap_or_default()).unwrap();
        let mut markers: Vec<String> = self
            .typed
            .iter()
            .map(|(marker, _)| marker.clone())
            .collect();
        markers.extend(self.outside.iter().cloned());
        self.captures.push(Capture {
            step: step.to_string(),
            log: std::fs::read(self.store.log_path(&self.epoch)).unwrap(),
            file,
            stamp: self.harness.file.state().stamp.clone(),
            client,
            acked,
            markers,
            outside: self
                .outside
                .iter()
                .filter(|marker| text.contains(marker.as_str()))
                .cloned()
                .collect(),
        });
    }

    fn type_marker(&mut self, marker: &str) {
        let conn = self.conn.unwrap();
        self.harness.type_text(conn, marker);
        let client = self.harness.client(conn);
        let clock = client
            .doc
            .transact()
            .state_vector()
            .get(&client.doc.client_id());
        self.typed.push((marker.to_string(), clock));
        self.capture(&format!("typed {marker}"));
    }

    fn advance(&mut self, ms: u64, step: &str) {
        self.harness.advance(ms);
        self.capture(step);
    }

    fn outside_write(&mut self, marker: &str) {
        let text = self.harness.file.text();
        let (head, rest) = text.split_once('\n').unwrap();
        self.harness
            .file
            .outside_write(&format!("{head}\n{marker}{rest}"));
        self.outside.push(marker.to_string());
    }

    /// Runs the next flush in two halves, capturing between the write and
    /// its report.
    fn run_flush(&mut self, step: &str, before_write: impl FnOnce(&mut Self)) {
        let job = self.harness.jobs.pop_front().expect("a flush is due");
        before_write(self);
        let outcome = job.run();
        self.capture(&format!("{step}: written"));
        let outputs = self.harness.host.on_flush_done(outcome, self.harness.now);
        self.harness.take(outputs);
        self.harness.pump();
        self.capture(&format!("{step}: reported"));
    }
}

/// The record boundaries of a log, as byte offsets where each whole record
/// ends (the header's end first).
fn boundaries(log: &[u8]) -> Vec<usize> {
    let read = parse_log(log).unwrap();
    let mut ends = vec![log.len()];
    let mut end = log.len();
    for record in read.records.iter().rev() {
        end -= record.encode().len();
        ends.push(end);
    }
    ends.reverse();
    ends
}

#[test]
#[allow(clippy::too_many_lines)]
fn a_crash_at_every_record_boundary_recovers_without_loss_or_duplication() {
    let (_dir, store) = store();
    let mut harness =
        Harness::with_store("# Plan\n", CollabSettings::default(), Some(store.clone()));
    harness.auto_flush = false;
    let epoch = harness.host.epoch();
    let mut scenario = Scenario {
        harness,
        store,
        epoch,
        conn: None,
        gone: None,
        typed: Vec::new(),
        outside: Vec::new(),
        captures: Vec::new(),
    };
    scenario.capture("seeded");
    scenario.conn = Some(scenario.harness.join("ada", 101));
    scenario.capture("joined");
    scenario.type_marker("<a1>\n");
    scenario.type_marker("<a2>\n");
    scenario.advance(250, "synced");
    scenario.advance(2000, "quiet: intent");
    scenario.run_flush("first flush", |_| {});
    scenario.type_marker("<a3>\n");
    scenario.advance(250, "synced");
    scenario.outside_write("<f1>\n");
    scenario.advance(250, "outside write merged");
    // An mdbase rule extends what the flush writes (W != T).
    scenario.harness.file.state().stamp = Some("stamp: on\n".into());
    scenario.type_marker("<a4>\n");
    scenario.advance(2250, "quiet: intent");
    scenario.run_flush("extended flush", |_| {});
    // A writer changes the file just before the flush writes: stale.
    scenario.type_marker("<a5>\n");
    scenario.advance(2250, "quiet: intent");
    scenario.run_flush("stale flush", |scenario| scenario.outside_write("<f2>\n"));
    scenario.run_flush("retried flush", |_| {});
    let conn = scenario.conn.take().unwrap();
    scenario.gone = Some(scenario.harness.leave(conn));
    scenario.capture("left");
    scenario.advance(5250, "leave grace");
    if !scenario.harness.jobs.is_empty() {
        scenario.run_flush("commit flush", |_| {});
    }
    assert_eq!(
        normalized(&scenario.harness.file.text()),
        scenario.harness.host.text()
    );

    let mut checked = 0;
    let mut previous: Option<Vec<u8>> = None;
    let mut previous_capture: Option<&Capture> = None;
    for capture in &scenario.captures {
        // Cuts at each record boundary written since the previous capture,
        // and torn cuts inside those records. After a compaction only the
        // whole new log is a state the process could die in.
        let ends = boundaries(&capture.log);
        let since = previous
            .as_ref()
            .filter(|before| capture.log.starts_with(before))
            .map_or(capture.log.len(), Vec::len);
        let mut cuts: Vec<usize> = ends.iter().copied().filter(|end| *end >= since).collect();
        for pair in ends.windows(2) {
            if pair[0] >= since {
                cuts.push(pair[0] + (pair[1] - pair[0]) / 2);
            }
        }
        // A snapshot-less prefix (before the first record) cannot exist.
        cuts.retain(|cut| *cut > ends[0]);
        for cut in cuts {
            // A process that died before the end of this step never sent
            // its broadcasts or acknowledgments: the client is as it was
            // after the previous step.
            let earlier = if cut < capture.log.len() {
                previous_capture
            } else {
                None
            };
            check_recovery(&scenario.epoch, capture, earlier, cut);
            checked += 1;
        }
        previous = Some(capture.log.clone());
        previous_capture = Some(capture);
    }
    assert!(checked > 30, "only {checked} crash states");
}

fn normalized(text: &str) -> String {
    super::doc::normalize(text.as_bytes()).unwrap().text
}

fn check_recovery(epoch: &str, capture: &Capture, earlier: Option<&Capture>, cut: usize) {
    let context = format!("{} (cut at {cut} of {})", capture.step, capture.log.len());
    let (held_client, acked) = match earlier {
        Some(earlier) => (earlier.client.as_ref(), &earlier.acked),
        None => (capture.client.as_ref(), &capture.acked),
    };
    let (_dir, store, live, _) = recover_from(
        epoch,
        &capture.log[..cut],
        capture.file.as_deref(),
        capture.stamp.as_deref(),
    );
    let (mut harness, how) = live.unwrap_or_else(|| panic!("{context}: not live"));
    assert!(matches!(how, Revival::Recovered { .. }), "{context}");
    harness.advance(8000);
    let mut client = None;
    if let Some(held) = held_client {
        // The client resumes the same epoch without duplicating anything.
        let conn = harness.rejoin("ada", copy_client(held));
        assert_eq!(
            harness.client(conn).settled,
            Some(Settled::Resume),
            "{context}"
        );
        client = Some(conn);
    }
    harness.advance(8000);
    harness.assert_converged();
    assert!(harness.closed.is_empty(), "{context}: {:?}", harness.closed);
    let text = harness.host.text().to_string();
    let kept: String = list_recoveries(&store)
        .unwrap()
        .iter()
        .map(|record| record.text.clone())
        .collect();
    for marker in &capture.markers {
        assert!(
            count(&text, marker) <= 1,
            "{context}: {marker:?} twice in {text:?}"
        );
    }
    for marker in acked.iter().chain(&capture.outside) {
        assert!(
            count(&text, marker) == 1 || kept.contains(marker.as_str()),
            "{context}: {marker:?} lost from {text:?}"
        );
    }
    if let Some(conn) = client {
        // Everything the client held is in now, acknowledged.
        assert!(harness.client(conn).all_acked(), "{context}");
        let held = held_client.unwrap().content();
        for marker in &capture.markers {
            if held.contains(marker.as_str()) {
                assert_eq!(count(&text, marker), 1, "{context}: {marker:?}");
            }
        }
    }
    assert!(count(&text, "stamp: on\n") <= 1, "{context}: {text:?}");
}

// ----------------------------------------------------------- group sync

#[test]
fn acknowledgments_and_broadcasts_wait_for_the_log_sync() {
    let (_dir, store) = store();
    let mut harness =
        Harness::with_store("# Plan\n", CollabSettings::default(), Some(store.clone()));
    let ada = harness.join("ada", 101);
    let bob = harness.join("bob", 102);
    harness.advance(250);
    // The first update after a quiet spell syncs at once.
    harness.type_text(ada, "one\n");
    assert!(harness.client(bob).content().contains("one\n"));
    // A second within the group window waits for the next sync.
    harness.type_text(ada, "two\n");
    assert!(!harness.client(bob).content().contains("two\n"));
    let acked = harness.client(ada).acks.get("101").copied();
    assert_eq!(acked, Some(4), "only the synced update is acknowledged");
    assert!(harness.host.log().unwrap().needs_sync());
    harness.advance(250);
    assert!(harness.client(bob).content().contains("two\n"));
    assert_eq!(harness.client(ada).acks.get("101").copied(), Some(8));
    assert!(!harness.host.log().unwrap().needs_sync());
    let epoch = harness.host.epoch();
    assert_eq!(
        record_names(&store, &epoch),
        ["snapshot", "run", "update", "update"]
    );
}

#[test]
fn a_completed_flush_compacts_and_so_does_a_long_log() {
    let (_dir, store) = store();
    let settings = CollabSettings {
        compact_every: 6,
        ..CollabSettings::default()
    };
    let mut harness = Harness::with_store("# Plan\n", settings, Some(store.clone()));
    let epoch = harness.host.epoch();
    let ada = harness.join("ada", 101);
    harness.type_text(ada, "one\n");
    harness.advance(2500);
    assert_eq!(harness.writes(), 1);
    // Intent, flushed, then compaction to a snapshot and this run.
    assert_eq!(record_names(&store, &epoch), ["snapshot", "run"]);
    for line in ["a\n", "b\n", "c\n", "d\n", "e\n"] {
        harness.type_text(ada, line);
        harness.advance_by(250, 250);
    }
    let names = record_names(&store, &epoch);
    assert!(names.len() < 6, "compacted after six records: {names:?}");
    assert_eq!(names[0], "snapshot");
    // The compacted log replays to the document.
    let read = read_log(&store.log_path(&epoch)).unwrap();
    let replayed = recovery::replay(&read).unwrap();
    assert_eq!(replayed.contributions.len(), 5);
}

#[test]
fn a_stale_client_learns_from_the_index_whether_its_epoch_was_flushed() {
    let (_dir, store) = store();
    let mut harness =
        Harness::with_store("# Plan\n", CollabSettings::default(), Some(store.clone()));
    store
        .update_index(|index| {
            index.end("01JOLDFLUSHED0000000000000", "Plan.md", true, 1);
            index.end("01JOLDLOST000000000000000A", "Plan.md", false, 1);
        })
        .unwrap();
    for (epoch, flushed) in [
        ("01JOLDFLUSHED0000000000000", true),
        ("01JOLDLOST000000000000000A", false),
        ("01JUNKNOWN0000000000000000", false),
    ] {
        let mut client = Client::new(200);
        client.epoch = Some(epoch.into());
        let conn = harness.rejoin("ada", client);
        assert_eq!(harness.client(conn).settled, Some(Settled::Stale));
        let hello = harness.client(conn).flushed;
        assert_eq!(hello, Some(flushed), "{epoch}");
    }
}

// ------------------------------------------------------------ recovery

#[test]
fn a_fresh_run_id_after_a_power_loss_keeps_lost_and_new_items_apart() {
    let (_dir, store) = store();
    let mut harness =
        Harness::with_store("# Plan\n", CollabSettings::default(), Some(store.clone()));
    let epoch = harness.host.epoch();
    let first_run = harness.host.document().run_client();
    let ada = harness.join("ada", 101);
    harness.advance(250);
    harness.type_text(ada, "synced\n");
    let synced_log = std::fs::read(store.log_path(&epoch)).unwrap();
    // This one is written but not synced when the power goes.
    harness.type_text(ada, "lost\n");
    let browser = copy_client(harness.client(ada));
    assert!(browser.content().contains("lost\n"));

    let (_dir2, store2, live, _) = recover_from(&epoch, &synced_log, Some(b"# Plan\n"), None);
    let (mut recovered, _) = live.unwrap();
    let run = recovered.host.document().run_client();
    assert_ne!(run, first_run, "a new run never reuses an old run's id");
    let runs = recovery::replay(&read_log(&store2.log_path(&epoch)).unwrap())
        .unwrap()
        .runs;
    assert_eq!(runs, [first_run, run]);
    // The new run merges an outside write under its own id, then the
    // browser resumes with the item the server lost.
    recovered.advance(4000);
    recovered.file.outside_write("# Plan\nfile\nsynced\n");
    recovered.advance(500);
    let conn = recovered.rejoin("ada", browser);
    recovered.advance(4000);
    recovered.assert_converged();
    let text = recovered.host.text().to_string();
    for line in ["file\n", "synced\n", "lost\n"] {
        assert_eq!(count(&text, line), 1, "{line:?} in {text:?}");
    }
    assert!(recovered.client(conn).all_acked());
    assert!(recovered.host.document().clock(run) > 0);
}

#[test]
fn a_second_process_cannot_recover_a_log_another_holds() {
    let (_dir, store) = store();
    let harness = Harness::with_store("# Plan\n", CollabSettings::default(), Some(store.clone()));
    let epoch = harness.host.epoch();
    let file = FakeFile::new("# Plan\n");
    let opened = recover(
        &epoch,
        params(
            &file,
            &FakeAuthority::default(),
            CollabSettings::default(),
            Instant::now(),
            Some(store.clone()),
        ),
    )
    .unwrap();
    assert!(matches!(opened, Opened::Locked { .. }), "{opened:?}");
    // The index still names the live epoch, untouched.
    assert_eq!(store.index().unwrap().paths["Plan.md"].epoch, epoch);
    drop(harness);
}

#[test]
fn an_outside_revert_after_a_flush_is_not_undone() {
    let (_dir, store) = store();
    let mut harness =
        Harness::with_store("# Plan\n", CollabSettings::default(), Some(store.clone()));
    let epoch = harness.host.epoch();
    let ada = harness.join("ada", 101);
    harness.type_text(ada, "typed\n");
    harness.advance(2500);
    assert_eq!(harness.file.text(), "# Plan\ntyped\n");
    let log = std::fs::read(store.log_path(&epoch)).unwrap();
    // The process dies; someone reverts the file before it comes back.
    let (_dir2, _store2, live, _) = recover_from(&epoch, &log, Some(b"# Plan\n"), None);
    let (mut recovered, _) = live.unwrap();
    recovered.advance(8000);
    recovered.assert_converged();
    assert_eq!(recovered.host.text(), "# Plan\n");
}

#[test]
fn an_unmatched_intent_is_resolved_against_the_file() {
    let (_dir, store) = store();
    let mut harness =
        Harness::with_store("# Plan\n", CollabSettings::default(), Some(store.clone()));
    harness.auto_flush = false;
    let epoch = harness.host.epoch();
    let ada = harness.join("ada", 101);
    harness.type_text(ada, "typed\n");
    harness.advance(2500);
    assert_eq!(harness.jobs.len(), 1);
    let log = std::fs::read(store.log_path(&epoch)).unwrap();
    assert_eq!(record_names(&store, &epoch).last(), Some(&"flush_intent"));
    let cases: [(&[u8], Intent, &str); 4] = [
        (b"# Plan\n", Intent::NotWritten, "# Plan\ntyped\n"),
        (b"# Plan\ntyped\n", Intent::Written, "# Plan\ntyped\n"),
        // Written, then changed by someone else.
        (
            b"# Plan\ntyped\nlater\n",
            Intent::Ambiguous { written: true },
            "# Plan\ntyped\nlater\n",
        ),
        // Changed by someone else first, so never written: the flushed
        // line stays.
        (
            b"# Plan\nother\n",
            Intent::Ambiguous { written: false },
            "# Plan\nother\ntyped\n",
        ),
    ];
    for (file, expected, text) in cases {
        let (_dir2, store2, live, _) = recover_from(&epoch, &log, Some(file), None);
        let (mut recovered, how) = live.unwrap();
        assert_eq!(
            how,
            Revival::Recovered {
                intent: expected,
                torn: false
            }
        );
        recovered.advance(8000);
        recovered.assert_converged();
        assert_eq!(recovered.host.text(), text, "{expected:?}");
        // Only the ambiguous case keeps a copy of the document.
        let records = list_recoveries(&store2).unwrap();
        assert_eq!(
            records.len(),
            usize::from(matches!(expected, Intent::Ambiguous { .. }))
        );
        if let Some(record) = records.first() {
            assert_eq!(record.reason, "ambiguous_flush");
            assert_eq!(record.text, "# Plan\ntyped\n");
        }
    }
}

#[test]
fn an_intent_recovery_settled_is_not_resolved_again_after_another_crash() {
    let (_dir, store) = store();
    let mut harness =
        Harness::with_store("# Plan\n", CollabSettings::default(), Some(store.clone()));
    harness.auto_flush = false;
    let epoch = harness.host.epoch();
    let ada = harness.join("ada", 101);
    harness.type_text(ada, "typed\n");
    harness.advance(2500);
    let log = std::fs::read(store.log_path(&epoch)).unwrap();
    // The flush wrote before the crash; recovery settles its intent.
    let (_dir2, store2, live, _) = recover_from(&epoch, &log, Some(b"# Plan\ntyped\n"), None);
    let (recovered, how) = live.unwrap();
    assert!(matches!(
        how,
        Revival::Recovered {
            intent: Intent::Written,
            ..
        }
    ));
    let names = record_names(&store2, &epoch);
    assert_eq!(names[names.len() - 3..], ["run", "flush_aborted", "merge"]);
    let log = std::fs::read(store2.log_path(&epoch)).unwrap();
    drop(recovered);
    // It dies again; meanwhile someone deletes the typed line. The next
    // recovery starts from the settled base and keeps the deletion.
    let (_dir3, _store3, live, _) = recover_from(&epoch, &log, Some(b"# Plan\nmore\n"), None);
    let (mut again, how) = live.unwrap();
    assert!(matches!(
        how,
        Revival::Recovered {
            intent: Intent::None,
            ..
        }
    ));
    again.advance(8000);
    again.assert_converged();
    assert_eq!(again.host.text(), "# Plan\nmore\n");
}

#[test]
fn a_broken_log_is_moved_aside_and_never_replayed() {
    let (_dir, store) = store();
    let harness = Harness::with_store("# Plan\n", CollabSettings::default(), Some(store.clone()));
    let epoch = harness.host.epoch();
    let mut log = std::fs::read(store.log_path(&epoch)).unwrap();
    log[0] = b'X';
    let (_dir2, store2, live, opened) = recover_from(&epoch, &log, Some(b"# Plan\n"), None);
    assert!(live.is_none());
    assert!(matches!(opened, Opened::Broken { .. }), "{opened:?}");
    assert_eq!(store2.broken_logs().unwrap(), [format!("{epoch}.ylog")]);
    assert!(!store2.log_path(&epoch).exists());
    let index = store2.index().unwrap();
    assert_eq!(index.flushed(&epoch), Some(false));
    assert!(index.paths.is_empty());
}

#[test]
fn a_note_gone_while_its_process_was_down_becomes_a_recovery_record() {
    let (_dir, store) = store();
    let mut harness =
        Harness::with_store("# Plan\n", CollabSettings::default(), Some(store.clone()));
    harness.auto_flush = false;
    let epoch = harness.host.epoch();
    let ada = harness.join("ada", 101);
    harness.type_text(ada, "unsaved\n");
    harness.advance(250);
    let log = std::fs::read(store.log_path(&epoch)).unwrap();
    let (_dir2, store2, live, opened) = recover_from(&epoch, &log, None, None);
    assert!(live.is_none());
    let Opened::Orphaned { record, .. } = opened else {
        panic!("{opened:?}");
    };
    let record = load_recovery(&store2, &record).unwrap();
    assert_eq!(record.text, "# Plan\nunsaved\n");
    assert_eq!(record.reason, "orphaned");
    assert_eq!(record.contributors, ["ada"]);
    assert_eq!(store2.index().unwrap().flushed(&epoch), Some(false));
    assert!(!store2.log_path(&epoch).exists());
}

#[test]
fn a_deleted_and_recreated_note_does_not_revive_the_old_epoch() {
    let (_dir, store) = store();
    let mut harness =
        Harness::with_store("# Plan\n", CollabSettings::default(), Some(store.clone()));
    let epoch = harness.host.epoch();
    let ada = harness.join("ada", 101);
    harness.type_text(ada, "typed\n");
    harness.advance(2500);
    let browser = copy_client(harness.client(ada));
    // A Vulcan delete: flush, close everyone, keep the text, end flushed.
    let host = std::mem::replace(
        &mut harness.host,
        CollabHost::new(params_with_bytes(b"x")).unwrap(),
    );
    let (outputs, record) = host.discard(CloseReason::Deleted, "deleted", true, harness.now);
    assert!(outputs.iter().any(|output| matches!(
        output,
        Output::Close {
            reason: CloseReason::Deleted,
            ..
        }
    )));
    assert_eq!(record.unwrap().unwrap().text, "# Plan\ntyped\n");
    assert_eq!(store.index().unwrap().flushed(&epoch), Some(true));
    assert!(!store.log_path(&epoch).exists());

    // A new note at the same path seeds a new epoch.
    let file = FakeFile::new("# New\n");
    let authority = FakeAuthority::default();
    let now = Instant::now();
    let Opened::Live { host, how, .. } = recovery::open(params(
        &file,
        &authority,
        CollabSettings::default(),
        now,
        Some(store.clone()),
    ))
    .unwrap() else {
        panic!("not live");
    };
    assert_eq!(how, Revival::Seeded);
    assert_ne!(host.epoch(), epoch);
    let mut fresh = Harness::around(*host, file, authority, now);
    let conn = fresh.rejoin("ada", browser);
    assert_eq!(fresh.client(conn).settled, Some(Settled::Stale));
    assert_eq!(fresh.client(conn).flushed, Some(true));
    assert_eq!(fresh.host.text(), "# New\n");
}

fn params_with_bytes(bytes: &[u8]) -> super::host::HostParams {
    let mut params = params(
        &FakeFile::new(""),
        &FakeAuthority::default(),
        CollabSettings::default(),
        Instant::now(),
        None,
    );
    params.bytes = bytes.to_vec();
    params
}

// ------------------------------------------------- parking and rollover

#[test]
fn a_flushed_document_parks_and_revives_with_its_epoch() {
    let (_dir, store) = store();
    let mut harness =
        Harness::with_store("# Plan\n", CollabSettings::default(), Some(store.clone()));
    let epoch = harness.host.epoch();
    let ada = harness.join("ada", 101);
    harness.type_text(ada, "typed\n");
    let browser = harness.leave(ada);
    harness.advance(6000);
    assert_eq!(
        harness.file.state().after.last(),
        Some(&true),
        "the last leave commits"
    );
    assert!(!harness.host.parkable(harness.now));
    harness.advance(60_000);
    assert!(harness.host.parkable(harness.now));
    let host = std::mem::replace(
        &mut harness.host,
        CollabHost::new(params_with_bytes(b"x")).unwrap(),
    );
    let parked = host.park(harness.now).unwrap();
    assert_eq!(parked.epoch, epoch);
    assert!(!parked.rolled_over);
    assert_eq!(
        store.index().unwrap().paths["Plan.md"].state,
        EpochState::Parked
    );
    assert_eq!(record_names(&store, &epoch), ["snapshot", "run"]);
    assert!(pending(&store).unwrap().is_empty(), "parked is not pending");

    // Someone edits the file while it is parked; opening revives the same
    // epoch, merges the edit first, and the browser resumes.
    harness.file.outside_write("# Plan\noutside\ntyped\n");
    let authority = FakeAuthority::default();
    let now = Instant::now();
    let Opened::Live { host, outputs, how } = recovery::open(params(
        &harness.file,
        &authority,
        CollabSettings::default(),
        now,
        Some(store.clone()),
    ))
    .unwrap() else {
        panic!("not live");
    };
    assert!(matches!(how, Revival::Recovered { .. }));
    assert_eq!(host.epoch(), epoch);
    assert_eq!(host.text(), "# Plan\noutside\ntyped\n");
    let mut revived = Harness::around(*host, Arc::clone(&harness.file), authority, now);
    revived.take(outputs);
    let conn = revived.rejoin("ada", browser);
    assert_eq!(revived.client(conn).settled, Some(Settled::Resume));
    revived.advance(3000);
    revived.assert_converged();
    assert_eq!(
        store.index().unwrap().paths["Plan.md"].state,
        EpochState::Live
    );
}

#[test]
fn a_document_whose_state_outgrew_its_text_parks_as_a_fresh_epoch() {
    let (_dir, store) = store();
    let settings = CollabSettings {
        // Any state outgrows zero times its text.
        rollover_factor: 0,
        ..CollabSettings::default()
    };
    let mut harness = Harness::with_store("# Plan\n", settings, Some(store.clone()));
    let epoch = harness.host.epoch();
    let ada = harness.join("ada", 101);
    harness.type_text(ada, "typed\n");
    let browser = harness.leave(ada);
    harness.advance(70_000);
    let host = std::mem::replace(
        &mut harness.host,
        CollabHost::new(params_with_bytes(b"x")).unwrap(),
    );
    let parked = host.park(harness.now).unwrap();
    assert!(parked.rolled_over);
    assert_ne!(parked.epoch, epoch);
    let index = store.index().unwrap();
    assert_eq!(index.flushed(&epoch), Some(true));
    assert_eq!(index.paths["Plan.md"].epoch, parked.epoch);
    assert!(!store.log_path(&epoch).exists());
    // The old client is told its epoch ended flushed, so it may reload.
    let now = Instant::now();
    let authority = FakeAuthority::default();
    let Opened::Live { host, .. } = recovery::open(params(
        &harness.file,
        &authority,
        CollabSettings::default(),
        now,
        Some(store.clone()),
    ))
    .unwrap() else {
        panic!("not live");
    };
    assert_eq!(host.epoch(), parked.epoch);
    let mut revived = Harness::around(*host, Arc::clone(&harness.file), authority, now);
    let conn = revived.rejoin("ada", browser);
    assert_eq!(revived.client(conn).settled, Some(Settled::Stale));
    assert_eq!(revived.client(conn).flushed, Some(true));
}

#[test]
fn reaching_the_encoded_cap_rolls_everyone_over_to_a_fresh_epoch() {
    let (_dir, store) = store();
    let settings = CollabSettings {
        max_note_bytes: 4096,
        encoded_factor: 2,
        ..CollabSettings::default()
    };
    let mut harness = Harness::with_store("# Plan\n", settings, Some(store.clone()));
    let epoch = harness.host.epoch();
    let ada = harness.join("ada", 101);
    let bob = harness.join("bob", 102);
    let mut rounds = 0;
    while harness.client(ada).settled == Some(Settled::Resume)
        || harness.client(ada).settled == Some(Settled::Fresh)
    {
        let line = format!("{rounds:0>300}\n");
        harness.type_text(ada, &line);
        let frame = harness
            .clients
            .get_mut(&ada)
            .unwrap()
            .edit(|root, txn| yrs::Text::remove_range(root, txn, 7, 301));
        harness.send(ada, frame);
        harness.advance(250);
        rounds += 1;
        assert!(rounds < 100, "never rolled over");
    }
    harness.advance(2500);
    for conn in [ada, bob] {
        assert_eq!(harness.client(conn).settled, Some(Settled::Stale));
        assert_eq!(harness.client(conn).flushed, Some(true));
        assert_eq!(harness.client(conn).mode, Some(Mode::Edit));
    }
    assert!(harness.closed.is_empty(), "{:?}", harness.closed);
    let new_epoch = harness.host.epoch();
    assert_ne!(new_epoch, epoch);
    assert_eq!(store.index().unwrap().flushed(&epoch), Some(true));
    assert_eq!(store.index().unwrap().paths["Plan.md"].epoch, new_epoch);
    // A fresh connection edits the new epoch.
    let carol = harness.join("carol", 103);
    harness.type_text(carol, "after\n");
    harness.advance(2500);
    harness.assert_converged();
    assert!(harness.file.text().ends_with("after\n"));
}

#[test]
fn an_unflushed_document_becomes_a_recovery_record_after_its_retention() {
    let (_dir, store) = store();
    let mut harness =
        Harness::with_store("# Plan\n", CollabSettings::default(), Some(store.clone()));
    let epoch = harness.host.epoch();
    harness.file.state().refuse = Some("denied by mdbase".into());
    let ada = harness.join("ada", 101);
    harness.type_text(ada, "kept\n");
    harness.advance(3000);
    assert_eq!(
        store.index().unwrap().paths["Plan.md"]
            .unflushed
            .as_ref()
            .map(|unflushed| unflushed.reason.as_str()),
        Some("denied by mdbase")
    );
    harness.leave(ada);
    harness.advance(70_000);
    assert!(!harness.host.parkable(harness.now), "unflushed never parks");
    assert!(!harness.host.expired(harness.now));
    harness.now += Duration::from_hours(24);
    assert!(harness.host.expired(harness.now));
    let host = std::mem::replace(
        &mut harness.host,
        CollabHost::new(params_with_bytes(b"x")).unwrap(),
    );
    let (_, record) = host.discard(CloseReason::Revoked, "unflushed", false, harness.now);
    let record = record.unwrap().unwrap();
    assert_eq!(record.text, "# Plan\nkept\n");
    assert_eq!(record.reason, "unflushed");
    assert_eq!(store.index().unwrap().flushed(&epoch), Some(false));
    assert_eq!(list_recoveries(&store).unwrap().len(), 1);
}

#[test]
fn parked_epochs_expire_and_pending_lists_what_a_listener_recovers() {
    let (_dir, store) = store();
    let live = Harness::with_store("# Plan\n", CollabSettings::default(), Some(store.clone()));
    let live_epoch = live.host.epoch();
    store
        .update_index(|index| {
            index.set(
                "Old.md",
                "01JPARKED00000000000000000",
                EpochState::Parked,
                0,
            );
        })
        .unwrap();
    std::fs::write(store.log_path("01JPARKED00000000000000000"), b"x").unwrap();
    // A log the index lost, and one of an epoch that ended.
    let orphan_log = std::fs::read(store.log_path(&live_epoch)).unwrap();
    std::fs::write(store.log_path("01JUNINDEXED00000000000000"), &orphan_log).unwrap();
    store
        .update_index(|index| index.end("01JENDED000000000000000000", "Gone.md", true, 1))
        .unwrap();
    std::fs::write(store.log_path("01JENDED000000000000000000"), b"x").unwrap();

    let found = pending(&store).unwrap();
    let epochs: Vec<&str> = found.iter().map(|pending| pending.epoch.as_str()).collect();
    assert_eq!(epochs, [live_epoch.as_str(), "01JUNINDEXED00000000000000"]);
    assert_eq!(found[1].path, "Plan.md");
    assert!(!store.log_path("01JENDED000000000000000000").exists());

    let expired = expire_parked(&store, 60_000).unwrap();
    assert_eq!(expired, ["01JPARKED00000000000000000"]);
    let index = store.index().unwrap();
    assert_eq!(index.flushed("01JPARKED00000000000000000"), Some(true));
    assert!(!store.log_path("01JPARKED00000000000000000").exists());
    drop(live);
}

#[test]
fn the_store_quota_refuses_new_documents() {
    let (_dir, store) = store();
    let settings = CollabSettings {
        max_store_bytes: 10,
        ..CollabSettings::default()
    };
    std::fs::create_dir_all(store.recovery_dir()).unwrap();
    std::fs::write(store.recovery_dir().join("x.json"), [0_u8; 64]).unwrap();
    let file = FakeFile::new("# Plan\n");
    let error = recovery::open(params(
        &file,
        &FakeAuthority::default(),
        settings,
        Instant::now(),
        Some(store),
    ))
    .unwrap_err();
    assert!(error.to_string().contains("quota"), "{error}");
}

// ---------------------------------------------------- recovery records

#[test]
fn recovery_records_are_listed_restored_and_discarded() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join(".vulcan")).unwrap();
    std::fs::write(dir.path().join(".vulcan/config.toml"), "").unwrap();
    let paths = vulcan_core::VaultPaths::new(dir.path());
    let store = CollabStore::open(&paths).unwrap();
    let first = recovery::RecoveryRecord::new(
        "Plan.md",
        "E1",
        "# Plan\nfirst\n".into(),
        vec!["ada".into()],
        "orphaned",
    );
    first.save(&store).unwrap();
    let second = recovery::RecoveryRecord::new(
        "Plan.md",
        "E2",
        "# Plan\nsecond\n".into(),
        Vec::new(),
        "unflushed",
    );
    second.save(&store).unwrap();
    assert_eq!(list_recoveries(&store).unwrap().len(), 2);

    // The path is free: restored there.
    let report = restore_recovery(&paths, &store, &first.id, None, true).unwrap();
    assert!(report.dry_run && report.original_path);
    assert_eq!(list_recoveries(&store).unwrap().len(), 2);
    let report = restore_recovery(&paths, &store, &first.id, None, false).unwrap();
    assert_eq!(report.path, "Plan.md");
    assert_eq!(
        std::fs::read_to_string(dir.path().join("Plan.md")).unwrap(),
        "# Plan\nfirst\n"
    );
    // Now it is taken: restored beside it.
    let report = restore_recovery(&paths, &store, &second.id, None, false).unwrap();
    assert!(!report.original_path);
    assert!(
        report.path.starts_with("Plan (recovered "),
        "{}",
        report.path
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join(&report.path)).unwrap(),
        "# Plan\nsecond\n"
    );
    assert!(list_recoveries(&store).unwrap().is_empty());

    let third = recovery::RecoveryRecord::new("Plan.md", "E3", "x".into(), Vec::new(), "deleted");
    third.save(&store).unwrap();
    discard_recovery(&store, &third.id, false).unwrap();
    assert!(list_recoveries(&store).unwrap().is_empty());
    assert_eq!(
        discard_recovery(&store, &third.id, false)
            .unwrap_err()
            .code(),
        Some("not_found")
    );
    assert_eq!(
        load_recovery(&store, "../escape").unwrap_err().code(),
        Some("not_found")
    );
}
