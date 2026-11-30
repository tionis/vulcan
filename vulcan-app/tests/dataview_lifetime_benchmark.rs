//! Developer-only dashboard diagnostic (QRY.10): renders the dashboards of a
//! vault from `scripts/generate_dataviewjs_vault.py` the way the daemon's
//! `note_get` does, with a retained `DataviewJS` universe, where
//! `scripts/benchmark_dataviewjs.sh` times one-shot CLI renders. Generate a
//! vault (it is scanned here), then run alone in release:
//!
//! ```sh
//! scripts/generate_dataviewjs_vault.py /tmp/dv-50y --days 18250
//! VULCAN_DV_BENCH_VAULT=/tmp/dv-50y \
//!   cargo test --release -p vulcan-app --test dataview_lifetime_benchmark \
//!   -- --ignored --nocapture --test-threads=1
//! ```
//!
//! Variables: `VULCAN_DV_BENCH_SAMPLES` (warm renders per dashboard,
//! default 5), `VULCAN_DV_BENCH_ONLY` (a comma-separated subset of dashboard
//! names, such as `Due DQL,Due Tasks`), and `VULCAN_DV_BENCH_REPORT` (a path
//! for the JSON report). For each dashboard it reports a cold render (a new
//! host loads the universe) and the warm median and maximum.
//!
//! The vault's "Due" dashboards ask one task question through `DataviewJS`,
//! DQL, and a Tasks query; the run fails unless they list the same tasks, so
//! a faster route is never a different answer.

use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use vulcan_app::notes::{read_note_with_universe, NoteGetOptions, NoteReadMode};
use vulcan_app::routed::render::RetainedJsUniverses;
use vulcan_core::note_session::NoteStoreSession;
use vulcan_core::{
    resolve_permission_profile, scan_vault, DataviewJsRenderPolicy, PermissionGuard,
    ProfilePermissionGuard, ScanMode, VaultPaths,
};

fn env_number(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

fn millis(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}

/// The open tasks a rendered dashboard lists, by their text, sorted. Each
/// route decorates a task differently (Tasks adds a backlink), so the text
/// ends before the due date.
fn open_tasks(markdown: &str) -> Vec<String> {
    let mut tasks: Vec<String> = markdown
        .lines()
        .filter_map(|line| line.trim_start().strip_prefix("- [ ] "))
        .map(|text| text.split(" 📅").next().unwrap_or(text).trim().to_string())
        .collect();
    tasks.sort();
    tasks
}

/// The dashboards under `Dashboards/`, by name, sorted.
fn dashboard_names(root: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(root.join("Dashboards"))
        .expect("the vault has no Dashboards folder")
        .filter_map(|entry| {
            let name = entry.ok()?.file_name().into_string().ok()?;
            name.strip_suffix(".md").map(str::to_string)
        })
        .collect();
    names.sort();
    names
}

#[test]
#[ignore = "lifetime-scale diagnostic; run alone in release with VULCAN_DV_BENCH_VAULT"]
fn dataview_dashboard_benchmark() {
    let root = std::env::var("VULCAN_DV_BENCH_VAULT")
        .expect("set VULCAN_DV_BENCH_VAULT to a vault from scripts/generate_dataviewjs_vault.py");
    let root = Path::new(&root);
    let samples = env_number("VULCAN_DV_BENCH_SAMPLES", 5).max(1);
    let only: Option<Vec<String>> = std::env::var("VULCAN_DV_BENCH_ONLY").ok().map(|list| {
        list.split(',')
            .map(|name| name.trim().to_string())
            .collect()
    });

    let paths = VaultPaths::new(root);
    let started = Instant::now();
    scan_vault(&paths, ScanMode::Incremental).expect("scan");
    let scanned = started.elapsed();
    let journal = fs::read_dir(root.join("Journal")).map_or(0, Iterator::count);
    eprintln!(
        "BENCH vault: {journal} journal notes, scanned in {:.0} ms",
        millis(scanned)
    );

    let guard = ProfilePermissionGuard::new(
        &paths,
        resolve_permission_profile(&paths, None).expect("profile"),
    );
    let session = NoteStoreSession::new(paths.clone());
    let render = |name: &str, retained: &RetainedJsUniverses| {
        let note = format!("Dashboards/{name}.md");
        let universe = retained.universe(&session, &paths, Some(guard.profile_name()));
        let options = NoteGetOptions {
            note: &note,
            mode: NoteReadMode::Markdown,
            section_id: None,
            heading: None,
            block_ref: None,
            lines: None,
            match_pattern: None,
            context: 0,
            no_frontmatter: false,
            raw: false,
            evaluate: true,
            dataview_js: DataviewJsRenderPolicy::Static,
            guard: Some(&guard),
        };
        let started = Instant::now();
        let content = read_note_with_universe(&paths, options, universe)
            .expect("render")
            .content;
        (started.elapsed(), content)
    };

    let mut rows = Vec::new();
    let mut due_answers = Vec::new();
    for name in dashboard_names(root) {
        if only.as_ref().is_some_and(|names| !names.contains(&name)) {
            continue;
        }
        // Cold: a new host, so the render loads the universe.
        let (cold, content) = render(&name, &RetainedJsUniverses::default());
        for failure in ["DataviewJS threw", "Exception generated", "timed out"] {
            assert!(!content.contains(failure), "{name} failed:\n{content}");
        }
        let retained = RetainedJsUniverses::default();
        render(&name, &retained);
        let mut warm: Vec<Duration> = (0..samples).map(|_| render(&name, &retained).0).collect();
        warm.sort();
        let (warm_median, warm_max) = (warm[warm.len() / 2], warm[warm.len() - 1]);
        eprintln!(
            "BENCH {name:<12} cold {:>9.1} ms   warm median {:>9.1} ms   max {:>9.1} ms",
            millis(cold),
            millis(warm_median),
            millis(warm_max),
        );
        if name.starts_with("Due ") {
            due_answers.push((name.clone(), open_tasks(&content)));
        }
        rows.push(serde_json::json!({
            "name": name,
            "cold_ms": millis(cold),
            "warm_median_ms": millis(warm_median),
            "warm_max_ms": millis(warm_max),
        }));
    }

    if let Some((first, expected)) = due_answers.first() {
        assert!(!expected.is_empty(), "{first} lists no tasks");
        for (name, tasks) in &due_answers[1..] {
            assert_eq!(tasks, expected, "{name} and {first} list different tasks");
        }
    }

    if let Ok(path) = std::env::var("VULCAN_DV_BENCH_REPORT") {
        let report = serde_json::json!({
            "benchmark": "dataview_dashboards_retained",
            "journal_notes": journal,
            "samples": samples,
            "scan_ms": millis(scanned),
            "dashboards": rows,
        });
        fs::write(path, serde_json::to_string_pretty(&report).expect("json")).expect("report");
    }
}

#[test]
fn open_tasks_compare_by_text_whatever_the_route_appends() {
    let tasks = "- [ ] Task 2 for [[Project 03]] 📅 2024-03-10 ([[2024-03-02]])\n\
                 - [x] Task 1 📅 2024-03-10\n  - [ ] Task 1 for [[Project 01]] 📅 2024-03-10\n";
    assert_eq!(
        open_tasks(tasks),
        vec![
            "Task 1 for [[Project 01]]".to_string(),
            "Task 2 for [[Project 03]]".to_string()
        ]
    );
}
