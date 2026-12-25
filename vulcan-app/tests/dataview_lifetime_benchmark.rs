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
//! names, such as `Due DQL,Due Tasks`), `VULCAN_DV_BENCH_MODE` (`html`
//! renders HTML instead of Markdown, then times the web wiki's page views:
//! a host without retained renders, and the first and repeated views of
//! one that keeps them; `editor` times an editor session's
//! evaluated previews, the first and the repeated ones, as `vulcan lsp`
//! renders them), and `VULCAN_DV_BENCH_REPORT` (a path for the JSON
//! report). For each dashboard it reports a cold render (a new
//! host loads the universe and notes), the warm median and maximum, the
//! first render after the newest journal note is edited and scanned (the
//! note is restored afterwards), and the median answer from the host's
//! render cache once the dashboard is kept there (`-` when the dashboard
//! reads the time of day and is never kept).
//!
//! The vault's "Due" dashboards ask one task question through `DataviewJS`,
//! DQL, and a Tasks query; the run fails unless they list the same tasks, so
//! a faster route is never a different answer.

use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use vulcan_app::notes::{read_note_with_universe, NoteGetOptions, NoteReadMode};
use vulcan_app::routed::render::{RenderCache, RetainedJsUniverses};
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

/// A long-lived host rendering the vault's dashboards.
struct Host<'a> {
    paths: &'a VaultPaths,
    session: NoteStoreSession,
    guard: &'a ProfilePermissionGuard,
    mode: NoteReadMode,
}

impl Host<'_> {
    fn options<'n>(&'n self, note: &'n str) -> NoteGetOptions<'n> {
        NoteGetOptions {
            note,
            mode: self.mode,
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
            guard: Some(self.guard),
        }
    }

    /// One render with `retained`'s universe and `session`'s notes: its
    /// time and Markdown.
    fn render(
        &self,
        name: &str,
        retained: &RetainedJsUniverses,
        session: &NoteStoreSession,
    ) -> (Duration, String) {
        let note = format!("Dashboards/{name}.md");
        let universe = retained.universe(session, self.paths, Some(self.guard.profile_name()));
        let started = Instant::now();
        let content =
            read_note_with_universe(self.paths, self.options(&note), universe, Some(session))
                .expect("render")
                .content;
        (started.elapsed(), content)
    }

    /// The first render after the newest journal note gains a line and is
    /// scanned, as when someone writes in today's note with the dashboard
    /// open; the note is restored and scanned again afterwards.
    fn edited(&self, name: &str, retained: &RetainedJsUniverses) -> Duration {
        let journal = self.paths.vault_root().join("Journal");
        let newest = fs::read_dir(&journal)
            .expect("journal")
            .filter_map(|entry| Some(entry.ok()?.path()))
            .max()
            .expect("the journal has notes");
        let original = fs::read_to_string(&newest).expect("read");
        fs::write(&newest, format!("{original}\n- Wrote more today\n")).expect("write");
        scan_vault(self.paths, ScanMode::Incremental).expect("scan");
        let (elapsed, _) = self.render(name, retained, &self.session);
        fs::write(&newest, original).expect("restore");
        scan_vault(self.paths, ScanMode::Incremental).expect("scan");
        elapsed
    }

    /// The median answer from a render cache, as the daemon's `note_get`
    /// gives it, once the first request has rendered; `None` when the
    /// dashboard is never kept.
    fn cached_median(
        &self,
        name: &str,
        retained: &RetainedJsUniverses,
        samples: usize,
    ) -> Option<Duration> {
        let note = format!("Dashboards/{name}.md");
        let cache = RenderCache::default();
        let request = || {
            let rendered = std::cell::Cell::new(false);
            let started = Instant::now();
            cache
                .render(&self.session, self.paths, self.guard, note.clone(), || {
                    rendered.set(true);
                    let universe = retained.universe(
                        &self.session,
                        self.paths,
                        Some(self.guard.profile_name()),
                    );
                    read_note_with_universe(
                        self.paths,
                        self.options(&note),
                        universe,
                        Some(&self.session),
                    )
                })
                .expect("render");
            (started.elapsed(), rendered.get())
        };
        assert!(request().1, "the first request renders");
        let mut hits: Vec<(Duration, bool)> = (0..samples).map(|_| request()).collect();
        let kept = hits.iter().all(|(_, rendered)| !rendered);
        hits.sort();
        kept.then(|| hits[hits.len() / 2].0)
    }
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
    let host = Host {
        session: NoteStoreSession::new(paths.clone()),
        paths: &paths,
        guard: &guard,
        mode: match std::env::var("VULCAN_DV_BENCH_MODE").as_deref() {
            Ok("html") => NoteReadMode::Html,
            _ => NoteReadMode::Markdown,
        },
    };

    if std::env::var("VULCAN_DV_BENCH_MODE").as_deref() == Ok("editor") {
        editor_previews(&paths, root, only.as_deref(), samples);
        return;
    }

    let mut rows = Vec::new();
    let mut due_answers = Vec::new();
    for name in dashboard_names(root) {
        if only.as_ref().is_some_and(|names| !names.contains(&name)) {
            continue;
        }
        // Cold: a new host, so the render loads the universe and notes.
        let (cold, content) = host.render(
            &name,
            &RetainedJsUniverses::default(),
            &NoteStoreSession::new(paths.clone()),
        );
        for failure in ["DataviewJS threw", "Exception generated", "timed out"] {
            assert!(!content.contains(failure), "{name} failed:\n{content}");
        }
        let retained = RetainedJsUniverses::default();
        host.render(&name, &retained, &host.session);
        let mut warm: Vec<Duration> = (0..samples)
            .map(|_| host.render(&name, &retained, &host.session).0)
            .collect();
        warm.sort();
        let (warm_median, warm_max) = (warm[warm.len() / 2], warm[warm.len() - 1]);
        let edited = host.edited(&name, &retained);
        let cached_median = host.cached_median(&name, &retained, samples);
        eprintln!(
            "BENCH {name:<12} cold {:>8.1} ms   warm median {:>8.1} ms   max {:>8.1} ms   \
             after edit {:>8.1} ms   cached {}",
            millis(cold),
            millis(warm_median),
            millis(warm_max),
            millis(edited),
            cached_median.map_or_else(|| "-".to_string(), |hit| format!("{:.2} ms", millis(hit))),
        );
        // HTML lists tasks differently; the routes compare in Markdown.
        if name.starts_with("Due ") && host.mode == NoteReadMode::Markdown {
            due_answers.push((name.clone(), open_tasks(&content)));
        }
        rows.push(serde_json::json!({
            "name": name,
            "cold_ms": millis(cold),
            "warm_median_ms": millis(warm_median),
            "warm_max_ms": millis(warm_max),
            "after_edit_ms": millis(edited),
            "cached_median_ms": cached_median.map(millis),
        }));
    }

    if host.mode == NoteReadMode::Html {
        wiki_pages(&paths, root, only.as_deref(), samples);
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

/// Each dashboard's evaluated previews in an editor session with the note
/// open: the first render and the median of repeated ones.
fn editor_previews(paths: &VaultPaths, root: &Path, only: Option<&[String]>, samples: usize) {
    use vulcan_app::editor::EditorSession;
    use vulcan_core::editor::PositionEncoding;
    let mut session = EditorSession::new(paths.clone(), PositionEncoding::Utf16);
    for name in dashboard_names(root) {
        if only.is_some_and(|names| !names.contains(&name)) {
            continue;
        }
        let note = format!("Dashboards/{name}.md");
        let text = fs::read_to_string(root.join(&note)).expect("read");
        session.open(&note, 1, text);
        let render = || {
            let started = Instant::now();
            session
                .render(&note, None, Some(DataviewJsRenderPolicy::Static))
                .expect("render")
                .expect("an open note renders");
            started.elapsed()
        };
        let first = render();
        let mut repeated: Vec<Duration> = (0..samples).map(|_| render()).collect();
        repeated.sort();
        eprintln!(
            "BENCH editor {name:<12} first {:>8.1} ms   repeated median {:>8.2} ms",
            millis(first),
            millis(repeated[repeated.len() / 2]),
        );
    }
}

/// Each dashboard's page in the web wiki (`app/api/<vault>/note`): the
/// median view of a host that keeps no renders, and the first and the
/// median repeated view of one that does, as the daemon's listener does.
fn wiki_pages(paths: &VaultPaths, root: &Path, only: Option<&[String]>, samples: usize) {
    use vulcan_app::routed::render::RetainedRenders;
    use vulcan_app::web_api::{handle_web_api_retained, WebApiRequest, WebAppAddress};
    let renders = RetainedRenders::new(paths);
    for name in dashboard_names(root) {
        if only.is_some_and(|names| !names.contains(&name)) {
            continue;
        }
        let query = format!("path=Dashboards/{name}.md");
        let view = |retained: Option<&RetainedRenders>| {
            let started = Instant::now();
            let response = handle_web_api_retained(
                paths,
                None,
                WebAppAddress {
                    base: "/app/",
                    vault: "bench",
                },
                &WebApiRequest {
                    method: "GET",
                    route: "note",
                    query: &query,
                    body: b"",
                },
                retained,
            );
            assert_eq!(response.status, 200, "{name}: {}", response.body);
            started.elapsed()
        };
        let median = |retained: Option<&RetainedRenders>| {
            let mut views: Vec<Duration> = (0..samples).map(|_| view(retained)).collect();
            views.sort();
            views[views.len() / 2]
        };
        let direct = median(None);
        let first = view(Some(&renders));
        let repeated = median(Some(&renders));
        eprintln!(
            "BENCH wiki {name:<12} uncached median {:>8.1} ms   first {:>8.1} ms   \
             repeated median {:>8.2} ms",
            millis(direct),
            millis(first),
            millis(repeated),
        );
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
