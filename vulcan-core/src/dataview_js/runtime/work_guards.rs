//! Performance regression guards that run in CI.
//!
//! Timings cannot run in CI, so these tests count work instead (see
//! `crate::work_counters`): for each benchmark dashboard of
//! `scripts/generate_dataviewjs_vault.py`, the Rust bytes allocated, the
//! JSON handed to JavaScript, the notes hydrated, and the note files read
//! while it renders, and for pages and list items kept alive in a script,
//! the `QuickJS` heap they take. Each is measured on generated journals of
//! two sizes and divided by the difference in notes, so fixed costs drop
//! out, and must stay under a bound set about 30% above what was
//! measured when the guard was written. A third size checks that the cost
//! grows linearly, which is what lets a lifetime of notes render at all.
//!
//! When a change trips a bound, find out why before raising it: putting
//! back the full copy of every page before serialization, removed in
//! November 2026, adds half again to `allocated_bytes` and trips every
//! dashboard's bound.

#![allow(clippy::cast_precision_loss)] // Counts stay far below 2^52.

use std::fmt::Write as _;

use tempfile::tempdir;

use super::*;
use crate::work_counters::{snapshot, Work};
use crate::{scan_vault, ScanMode};

const CATEGORIES: [&str; 5] = ["work", "study", "admin", "health", "social"];
const MOODS: [&str; 4] = ["good", "ok", "tired", "great"];
const TAGS: [&str; 5] = ["journal", "focus", "travel", "remote", "office"];
const PROJECTS: usize = 8;

/// A journal of `days` daily notes shaped like the benchmark vault's: list
/// items with inline fields and children, tasks, and links to projects.
/// Deterministic, so the counts are too.
fn journal_vault(days: usize) -> (tempfile::TempDir, VaultPaths) {
    let temp_dir = tempdir().expect("temp dir should be created");
    let root = temp_dir.path().join("vault");
    std::fs::create_dir_all(root.join(".vulcan")).unwrap();
    std::fs::create_dir_all(root.join("Journal")).unwrap();
    std::fs::create_dir_all(root.join("Projects")).unwrap();
    for project in 0..PROJECTS {
        std::fs::write(
            root.join(format!("Projects/Project {project}.md")),
            format!(
                "---\nstatus: {}\nowner: person{}\n---\n# Project {project}\n",
                ["active", "paused", "done"][project % 3],
                project % 3
            ),
        )
        .unwrap();
    }
    let start = chrono::NaiveDate::from_ymd_opt(2000, 1, 1).unwrap();
    for day in 0..days {
        let date = start + chrono::Days::new(day as u64);
        let tags = (0..=day % 3)
            .map(|offset| TAGS[(day + offset) % TAGS.len()])
            .collect::<Vec<_>>()
            .join(", ");
        let mut note = format!(
            "---\ndate: {date}\nmood: {}\ntags: [{tags}]\nenergy: {}\n---\n# {date}\n\n## Log\n\n",
            MOODS[day % MOODS.len()],
            day % 5 + 1
        );
        let mut hour = 8;
        for entry in 0..(4 + day % 6) {
            let end = (hour + 1 + entry % 2).min(23);
            let _ = writeln!(
                note,
                "- [start:: {hour:02}:15] [end:: {end:02}:45] [category:: {}] on [[Project {}]]",
                CATEGORIES[(day + entry) % CATEGORIES.len()],
                (day * 3 + entry) % PROJECTS
            );
            if entry % 3 == 0 {
                let _ = writeln!(note, "    - detail {entry} for the day");
            }
            hour = end;
        }
        let _ = writeln!(note, "\n## Tasks\n");
        for task in 0..=day % 3 {
            let mark = if (day + task) % 4 == 0 { "x" } else { " " };
            let _ = writeln!(
                note,
                "- [{mark}] follow up {task} [[Project {}]]",
                task % PROJECTS
            );
        }
        std::fs::write(root.join(format!("Journal/{date}.md")), note).unwrap();
    }
    let paths = VaultPaths::new(&root);
    scan_vault(&paths, ScanMode::Full).expect("vault should scan");
    (temp_dir, paths)
}

/// The dashboards of `scripts/generate_dataviewjs_vault.py`.
const DASHBOARDS: [(&str, &str); 4] = [
    (
        "time report",
        r#"const minutes = (start, end) => {
  const [sh, sm] = String(start).split(":").map(Number);
  const [eh, em] = String(end).split(":").map(Number);
  return (eh * 60 + em) - (sh * 60 + sm);
};
const rows = new Map();
for (const page of dv.pages('"Journal"')) {
  const month = page.file.day ? page.file.day.toFormat("yyyy-MM") : page.file.name.slice(0, 7);
  for (const item of page.file.lists) {
    if (!item.start || !item.end) continue;
    const key = `${month}|${item.category ?? "none"}`;
    rows.set(key, (rows.get(key) ?? 0) + minutes(item.start, item.end));
  }
}
dv.table(["Month", "Category", "Hours"],
  [...rows.entries()].sort().map(([key, total]) => [...key.split("|"), (total / 60).toFixed(1)]));"#,
    ),
    (
        "open tasks",
        r#"const open = dv.pages('"Journal"').file.tasks.where((task) => !task.completed);
dv.paragraph(`${open.length} open tasks`);
for (const group of open.groupBy((task) => task.link).sort((group) => group.key, "desc").limit(30)) {
  dv.header(3, group.key);
  dv.taskList(group.rows, false);
}"#,
    ),
    (
        "projects",
        r#"const pages = dv.pages('"Projects"');
dv.table(["Project", "Status", "Owner", "Mentions", "Last mention"],
  pages.sort((page) => page.file.inlinks.length, "desc").map((page) => {
    const days = page.file.inlinks.map((link) => dv.page(link.path)?.file.day).where((day) => day);
    return [page.file.link, page.status, page.owner, page.file.inlinks.length,
            days.length ? days.sort().last().toFormat("yyyy-MM-dd") : "-"];
  }));"#,
    ),
    (
        "moods",
        r#"const byMood = dv.pages('"Journal"').groupBy((page) => page.mood);
dv.list(byMood.map((group) => `${group.key}: ${group.rows.length} days, ${
  group.rows.file.lists.where((item) => item.children.length > 0).length} items with notes`));
const tags = dv.pages('#focus').file.frontmatter.tags.distinct();
dv.paragraph(`Tags on focus days: ${tags.array().join(", ")}`);"#,
    ),
];

/// The work of rendering `script` as a block of `Dashboard.md`, from
/// opening the session to dropping it.
fn render_work(paths: &VaultPaths, script: &str) -> Work {
    let before = snapshot();
    let session = DataviewJsSession::new(
        paths,
        Some("Dashboard.md"),
        DataviewJsEvalOptions::default(),
    )
    .expect("session should open");
    let result = session
        .evaluate_block(script)
        .expect("dashboard should render");
    assert!(!result.outputs.is_empty(), "dashboard rendered nothing");
    drop(result);
    drop(session);
    snapshot() - before
}

/// Work per note between journals of `small` and `large` days.
fn per_note(small: (usize, Work), large: (usize, Work)) -> [f64; 5] {
    let notes = (large.0 - small.0) as f64;
    let fields = |work: Work| {
        [
            work.allocated_bytes,
            work.json_values,
            work.json_bytes,
            work.hydrated_notes,
            work.note_reads,
        ]
    };
    let (small, large) = (fields(small.1), fields(large.1));
    std::array::from_fn(|index| (large[index] as f64 - small[index] as f64) / notes)
}

const FIELDS: [&str; 5] = [
    "allocated bytes",
    "JSON values",
    "JSON bytes",
    "hydrated notes",
    "note reads",
];

#[test]
fn dashboards_do_bounded_linear_work_per_note() {
    // Per-note bounds for allocated bytes, JSON values, JSON bytes,
    // hydrated notes, and note reads. The counts are exact: one JSON value
    // per page for its lazy lists or tasks (projects: one per `dv.page()`
    // call), each note hydrated at most once, and no note file read.
    let bounds: [(&str, [f64; 5]); 4] = [
        ("time report", [105_000.0, 1.0, 7_500.0, 1.0, 0.0]),
        ("open tasks", [105_000.0, 1.0, 7_500.0, 1.0, 0.0]),
        ("projects", [190_000.0, 9.0, 9_000.0, 0.0, 0.0]),
        ("moods", [137_000.0, 1.0, 8_000.0, 1.0, 0.0]),
    ];
    let sizes = [40, 80, 160];
    let vaults = sizes.map(journal_vault);
    let mut report = String::new();
    let mut failures = Vec::new();
    for ((name, script), (bound_name, bound)) in DASHBOARDS.iter().zip(bounds) {
        assert_eq!(*name, bound_name);
        let works = [0, 1, 2].map(|index| (sizes[index], render_work(&vaults[index].1, script)));
        let early = per_note(works[0], works[1]);
        let late = per_note(works[1], works[2]);
        let _ = writeln!(report, "{name}: per note {late:.1?} (earlier {early:.1?})");
        for (index, field) in FIELDS.iter().enumerate() {
            if late[index] > bound[index] {
                failures.push(format!(
                    "{name}: {field} per note {:.1} exceeds {}",
                    late[index], bound[index]
                ));
            }
            // Linear growth: the second doubling costs about what the first
            // did per note. Allow some slack for hash tables that grow in
            // steps.
            if late[index] > early[index] * 1.25 + 64.0 {
                failures.push(format!(
                    "{name}: {field} grows faster than linearly ({:.1} per note, then {:.1})",
                    early[index], late[index]
                ));
            }
        }
    }
    eprintln!("{report}");
    assert!(failures.is_empty(), "{}\n{report}", failures.join("\n"));
}

/// `QuickJS` heap bytes and objects per kept page and per kept list item.
#[test]
fn kept_pages_and_list_items_take_bounded_heap() {
    let heap = |paths: &VaultPaths, keep: &str| {
        let session = DataviewJsSession::new(paths, None, DataviewJsEvalOptions::default())
            .expect("session should open");
        session.evaluate("globalThis.kept = 0;").expect("evaluates");
        session.runtime.run_gc();
        let before = session.runtime.memory_usage();
        let count = session.evaluate(keep).expect("evaluates");
        session.runtime.run_gc();
        let after = session.runtime.memory_usage();
        let count = count
            .value
            .and_then(|value| value.as_f64())
            .expect("a count");
        (
            count,
            (after.memory_used_size - before.memory_used_size) as f64,
            (after.obj_count - before.obj_count) as f64,
        )
    };
    let pages = "globalThis.kept = dv.pages('\"Journal\"').array();
                 for (const page of kept) { page.file.name; page.mood; }
                 kept.length";
    let lists = "globalThis.kept = dv.pages('\"Journal\"').file.lists.array();
                 for (const item of kept) { item.text; item.category; item.children; }
                 kept.length";
    // Bytes and objects per page, then per list item.
    let bounds = [
        ("pages", pages, 7_200.0, 26.0),
        ("list items", lists, 2_400.0, 11.5),
    ];
    let (_small_dir, small) = journal_vault(40);
    let (_large_dir, large) = journal_vault(120);
    let mut report = String::new();
    let mut failures = Vec::new();
    for (name, keep, max_bytes, max_objects) in bounds {
        let (small_count, small_bytes, small_objects) = heap(&small, keep);
        let (large_count, large_bytes, large_objects) = heap(&large, keep);
        let kept = large_count - small_count;
        let bytes = (large_bytes - small_bytes) / kept;
        let objects = (large_objects - small_objects) / kept;
        let _ = writeln!(
            report,
            "{name}: {bytes:.0} heap bytes and {objects:.1} objects each"
        );
        if bytes > max_bytes {
            failures.push(format!(
                "{name}: {bytes:.0} heap bytes each exceeds {max_bytes}"
            ));
        }
        if objects > max_objects {
            failures.push(format!(
                "{name}: {objects:.1} objects each exceeds {max_objects}"
            ));
        }
    }
    eprintln!("{report}");
    assert!(failures.is_empty(), "{}\n{report}", failures.join("\n"));
}

/// Sessions given one universe load the index once and hydrate each note
/// once between them, render what unshared sessions render, and leave no
/// page sets behind; a session of another permission scope loads its own.
#[test]
fn sessions_sharing_a_universe_load_and_hydrate_once() {
    let (_dir, paths) = journal_vault(40);
    std::fs::write(
        paths.vault_root().join(".vulcan/config.toml"),
        "[permissions.profiles.projects]\nread = { allow = [\"folder:Projects/**\"] }\n",
    )
    .unwrap();
    let script = DASHBOARDS[0].1;
    let render = |options: DataviewJsEvalOptions| {
        let before = snapshot();
        let session = DataviewJsSession::new(&paths, Some("Dashboard.md"), options)
            .expect("session should open");
        let outputs = session.evaluate_block(script).expect("renders").outputs;
        drop(session);
        (outputs, snapshot() - before)
    };
    let (alone, alone_work) = render(DataviewJsEvalOptions::default());
    assert_eq!(alone_work.hydrated_notes, 40);

    let universe = DataviewJsUniverse::new();
    let shared = || DataviewJsEvalOptions {
        universe: Some(universe.clone()),
        ..DataviewJsEvalOptions::default()
    };
    let (first, first_work) = render(shared());
    let (second, second_work) = render(shared());
    assert_eq!(first, alone);
    assert_eq!(second, alone);
    assert_eq!(first_work.hydrated_notes, 40);
    assert_eq!(second_work.hydrated_notes, 0);
    assert!(
        second_work.allocated_bytes * 5 < first_work.allocated_bytes * 4,
        "{first_work:?} then {second_work:?}"
    );
    // Released page sets are dropped once no session holds one, so a
    // universe kept across requests does not grow with each render.
    assert_eq!(universe.page_set_count(), 0, "page sets kept");
    let holder = DataviewJsSession::new(&paths, Some("Dashboard.md"), shared())
        .expect("session should open");
    holder
        .evaluate("globalThis.kept = dv.pages(); kept.length")
        .expect("evaluates");
    let (while_held, _) = render(shared());
    assert_eq!(while_held, alone);
    assert!(
        universe.page_set_count() > 0,
        "a live session's set dropped"
    );
    let tags = holder
        .evaluate("kept.map((page) => page.file.tags.length).length")
        .expect("a held set still hydrates");
    assert!(tags.value.is_some());
    drop(holder);
    assert_eq!(universe.page_set_count(), 0, "page sets kept");

    // Another scope sees only its own notes, through the same handle.
    let session = DataviewJsSession::new(
        &paths,
        None,
        DataviewJsEvalOptions {
            permission_profile: Some("projects".to_string()),
            universe: Some(universe.clone()),
            ..DataviewJsEvalOptions::default()
        },
    )
    .expect("session should open");
    let count = session.evaluate("dv.pages().length").expect("evaluates");
    assert_eq!(count.value, Some(serde_json::json!(PROJECTS)));
    drop(session);
    let (third, _) = render(shared());
    assert_eq!(third, alone);
}

/// Listing pages costs the same once their notes are hydrated: page objects
/// leave out the fields hydration fills in, so must not compute them.
#[test]
fn listing_hydrated_pages_costs_no_more_than_unhydrated() {
    let (_dir, paths) = journal_vault(40);
    let session = DataviewJsSession::new(&paths, None, DataviewJsEvalOptions::default())
        .expect("session should open");
    let list = || {
        let before = snapshot();
        session
            .evaluate("dv.pages('\"Journal\"').length")
            .expect("evaluates");
        snapshot() - before
    };
    let unhydrated = list();
    session
        .evaluate("dv.pages('\"Journal\"').file.lists.length")
        .expect("evaluates");
    let hydrated = list();
    assert_eq!(hydrated.json_bytes, unhydrated.json_bytes);
    assert!(
        hydrated.allocated_bytes * 10 <= unhydrated.allocated_bytes * 11,
        "{unhydrated:?} then {hydrated:?}"
    );
}
