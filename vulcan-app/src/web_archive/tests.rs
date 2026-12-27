use super::*;
use std::fs;
use vulcan_core::web_archive::ArchiveSubstitution;
use vulcan_core::{initialize_vulcan_dir, scan_vault, ScanMode};

/// A provider answering from tables: `lookups` and `captures` map a URL to
/// a snapshot timestamp or an error kind; unknown URLs have no snapshot
/// (lookup) or fail as rejected (capture). `failures` makes the first N
/// calls for a URL fail with the given kind.
struct FakeProvider {
    id: ArchiveProviderId,
    capture: bool,
    lookups: BTreeMap<&'static str, Result<&'static str, ProviderErrorKind>>,
    captures: BTreeMap<&'static str, Result<&'static str, ProviderErrorKind>>,
    failures: BTreeMap<&'static str, (u32, ProviderErrorKind)>,
    retries: u32,
    calls: Mutex<Vec<String>>,
}

impl FakeProvider {
    fn wayback() -> Self {
        Self {
            id: ArchiveProviderId::Wayback,
            capture: true,
            lookups: BTreeMap::new(),
            captures: BTreeMap::new(),
            failures: BTreeMap::new(),
            retries: 0,
            calls: Mutex::new(Vec::new()),
        }
    }

    fn archive_today() -> Self {
        Self {
            id: ArchiveProviderId::ArchiveToday,
            capture: false,
            ..Self::wayback()
        }
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }

    fn snapshot(&self, timestamp: &str, url: &str) -> ArchiveSnapshot {
        let base = match self.id {
            ArchiveProviderId::Wayback => format!("https://web.archive.org/web/{timestamp}/{url}"),
            ArchiveProviderId::ArchiveToday => format!("https://archive.md/{timestamp}/{url}"),
        };
        parse_snapshot_url(&base).unwrap()
    }

    fn fail_first(&self, operation: &str, url: &str) -> Option<ProviderError> {
        let (count, kind) = self.failures.get(url).copied()?;
        let previous = self
            .calls
            .lock()
            .unwrap()
            .iter()
            .filter(|call| **call == format!("{operation} {url}"))
            .count();
        (u32::try_from(previous).unwrap() <= count)
            .then(|| ProviderError::new(kind, "fake failure"))
    }
}

impl ArchiveProvider for FakeProvider {
    fn id(&self) -> ArchiveProviderId {
        self.id
    }

    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities {
            lookup: true,
            capture: self.capture,
        }
    }

    fn retries(&self) -> u32 {
        self.retries
    }

    fn lookup(&self, url: &str) -> Result<Option<ArchiveSnapshot>, ProviderError> {
        self.calls.lock().unwrap().push(format!("lookup {url}"));
        if let Some(error) = self.fail_first("lookup", url) {
            return Err(error);
        }
        match self.lookups.get(url) {
            Some(Ok(timestamp)) => Ok(Some(self.snapshot(timestamp, url))),
            Some(Err(kind)) => Err(ProviderError::new(*kind, "lookup failed")),
            None => Ok(None),
        }
    }

    fn capture(&self, url: &str) -> Result<ArchiveSnapshot, ProviderError> {
        self.calls.lock().unwrap().push(format!("capture {url}"));
        if let Some(error) = self.fail_first("capture", url) {
            return Err(error);
        }
        match self.captures.get(url) {
            Some(Ok(timestamp)) => Ok(self.snapshot(timestamp, url)),
            Some(Err(kind)) => Err(ProviderError::new(*kind, "capture failed")),
            None => Err(ProviderError::new(ProviderErrorKind::Rejected, "blocked")),
        }
    }
}

fn vault(files: &[(&str, &str)]) -> (tempfile::TempDir, VaultPaths) {
    let directory = tempfile::tempdir().unwrap();
    let paths = VaultPaths::new(directory.path());
    initialize_vulcan_dir(&paths).unwrap();
    for (path, text) in files {
        let target = directory.path().join(path);
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::write(target, text).unwrap();
    }
    scan_vault(&paths, ScanMode::Full).unwrap();
    (directory, paths)
}

fn read(paths: &VaultPaths, path: &str) -> String {
    fs::read_to_string(paths.vault_root().join(path)).unwrap()
}

fn run(
    paths: &VaultPaths,
    request: &WebArchiveRequest,
    profile: &ArchiveProfile,
    providers: &[&dyn ArchiveProvider],
) -> WebArchiveReport {
    archive_web_links_with(paths, request, "test", profile, providers).unwrap()
}

fn statuses(report: &WebArchiveReport) -> Vec<(String, ArchiveItemStatus)> {
    report
        .files
        .iter()
        .flat_map(|file| {
            file.items
                .iter()
                .map(|item| (item.url.clone(), item.status))
        })
        .collect()
}

#[test]
fn appends_annotations_and_repeats_idempotently() {
    let (_dir, paths) = vault(&[(
        "a.md",
        "See [A](https://a.example/) and https://b.example/x.\n",
    )]);
    let mut provider = FakeProvider::wayback();
    provider
        .captures
        .insert("https://a.example/", Ok("20240102030405"));
    provider
        .captures
        .insert("https://b.example/x", Ok("20240103000000"));
    let profile = ArchiveProfile::default();
    let report = run(
        &paths,
        &WebArchiveRequest::default(),
        &profile,
        &[&provider],
    );
    assert_eq!(report.summary.recorded, 2, "{report:#?}");
    assert_eq!(report.changed_paths, vec!["a.md".to_string()]);
    assert_eq!(
        read(&paths, "a.md"),
        "See [A](https://a.example/) [(Archived on 2024-01-02)](https://web.archive.org/web/20240102030405/https://a.example/) and https://b.example/x [(Archived on 2024-01-03)](https://web.archive.org/web/20240103000000/https://b.example/x).\n"
    );
    // Captured without a lookup first: no freshness window.
    assert_eq!(provider.calls().len(), 2);

    let again = run(
        &paths,
        &WebArchiveRequest::default(),
        &profile,
        &[&provider],
    );
    assert_eq!(again.summary.current, 2);
    assert!(again.changed_paths.is_empty());
    assert_eq!(provider.calls().len(), 2, "no provider call on a repeat");
}

#[test]
fn dry_run_plans_without_network_or_writes() {
    let original = "[A](https://a.example/)\n[B](https://b.example/) [(x)](https://web.archive.org/web/20240102030405/https://b.example/)\n";
    let (_dir, paths) = vault(&[("a.md", original)]);
    let provider = FakeProvider::wayback();
    let request = WebArchiveRequest {
        dry_run: true,
        ..WebArchiveRequest::default()
    };
    let report = run(&paths, &request, &ArchiveProfile::default(), &[&provider]);
    assert_eq!(
        statuses(&report),
        vec![
            ("https://a.example/".to_string(), ArchiveItemStatus::Planned),
            ("https://b.example/".to_string(), ArchiveItemStatus::Current),
        ]
    );
    assert_eq!(report.summary.urls, 1);
    assert!(provider.calls().is_empty());
    assert!(report.changed_paths.is_empty());
    assert_eq!(read(&paths, "a.md"), original);
    // Deterministic: the same plan twice.
    assert_eq!(
        run(&paths, &request, &ArchiveProfile::default(), &[&provider]),
        report
    );
}

#[test]
fn falls_back_to_the_next_provider() {
    let (_dir, paths) = vault(&[("a.md", "https://a.example/\n")]);
    let wayback = FakeProvider::wayback();
    let mut today = FakeProvider::archive_today();
    today
        .lookups
        .insert("https://a.example/", Ok("20230101000000"));
    let profile = ArchiveProfile {
        providers: vec![ArchiveProviderId::Wayback, ArchiveProviderId::ArchiveToday],
        ..ArchiveProfile::default()
    };
    let report = run(
        &paths,
        &WebArchiveRequest::default(),
        &profile,
        &[&wayback, &today],
    );
    assert_eq!(report.urls[0].status, ArchiveUrlStatus::Found);
    assert_eq!(
        report.urls[0].provider,
        Some(ArchiveProviderId::ArchiveToday)
    );
    assert_eq!(report.urls[0].attempts.len(), 2);
    assert_eq!(
        read(&paths, "a.md"),
        "https://a.example/ [(Archived on 2023-01-01)](https://archive.md/20230101000000/https://a.example/)\n"
    );
}

#[test]
fn authentication_failure_switches_capture_off_for_the_run() {
    let (_dir, paths) = vault(&[("a.md", "https://a.example/ https://b.example/\n")]);
    let mut wayback = FakeProvider::wayback();
    wayback
        .captures
        .insert("https://a.example/", Err(ProviderErrorKind::Auth));
    wayback
        .captures
        .insert("https://b.example/", Err(ProviderErrorKind::Auth));
    let profile = ArchiveProfile {
        concurrency: 1,
        ..ArchiveProfile::default()
    };
    let report = run(&paths, &WebArchiveRequest::default(), &profile, &[&wayback]);
    assert_eq!(report.summary.failed, 2);
    assert_eq!(report.providers[0].state, ProviderRunState::AuthFailed);
    assert_eq!(
        wayback.calls(),
        vec!["capture https://a.example/".to_string()]
    );
    assert_eq!(
        report.urls[1].attempts[0].outcome,
        AttemptOutcome::SkippedForRun
    );
    assert_eq!(
        read(&paths, "a.md"),
        "https://a.example/ https://b.example/\n"
    );
}

#[test]
fn rate_limits_are_retried_then_reported() {
    let (_dir, paths) = vault(&[(
        "a.md",
        "https://a.example/ https://b.example/ https://c.example/\n",
    )]);
    let mut wayback = FakeProvider::wayback();
    wayback.retries = 2;
    // a: one 429, then success; b: always 429.
    wayback
        .failures
        .insert("https://a.example/", (1, ProviderErrorKind::RateLimited));
    wayback
        .captures
        .insert("https://a.example/", Ok("20240102030405"));
    wayback
        .captures
        .insert("https://b.example/", Err(ProviderErrorKind::RateLimited));
    wayback
        .captures
        .insert("https://c.example/", Ok("20240102030405"));
    let profile = ArchiveProfile {
        concurrency: 1,
        ..ArchiveProfile::default()
    };
    let report = run(&paths, &WebArchiveRequest::default(), &profile, &[&wayback]);
    assert_eq!(report.urls[0].status, ArchiveUrlStatus::Captured);
    assert_eq!(report.urls[0].attempts[0].requests, 2);
    assert_eq!(report.urls[1].status, ArchiveUrlStatus::Failed);
    assert_eq!(report.urls[1].attempts[0].requests, 3);
    assert_eq!(
        report.urls[1].attempts[0].error_kind,
        Some(ProviderErrorKind::RateLimited)
    );
    // c is not sent once the provider keeps rate-limiting.
    assert_eq!(
        report.urls[2].attempts[0].outcome,
        AttemptOutcome::SkippedForRun
    );
    assert_eq!(report.providers[0].state, ProviderRunState::RateLimited);
    assert_eq!(report.summary.recorded, 1);
}

#[test]
fn budget_defers_and_the_next_run_continues() {
    let (_dir, paths) = vault(&[
        ("a.md", "https://a.example/\n"),
        ("b.md", "https://b.example/\n"),
    ]);
    let mut wayback = FakeProvider::wayback();
    wayback
        .captures
        .insert("https://a.example/", Ok("20240102030405"));
    wayback
        .captures
        .insert("https://b.example/", Ok("20240102030405"));
    let profile = ArchiveProfile::default();
    let request = WebArchiveRequest {
        max_urls: Some(1),
        ..WebArchiveRequest::default()
    };
    let first = run(&paths, &request, &profile, &[&wayback]);
    assert_eq!(first.summary.recorded, 1);
    assert_eq!(first.summary.deferred, 1);
    assert_eq!(first.changed_paths, vec!["a.md".to_string()]);
    let second = run(&paths, &request, &profile, &[&wayback]);
    assert_eq!(second.summary.current, 1);
    assert_eq!(second.summary.recorded, 1);
    assert_eq!(second.changed_paths, vec!["b.md".to_string()]);
    assert_eq!(wayback.calls().len(), 2);
}

#[test]
fn a_note_edited_mid_run_is_not_written() {
    struct Editing<'a> {
        inner: FakeProvider,
        path: std::path::PathBuf,
        _paths: &'a VaultPaths,
    }
    impl ArchiveProvider for Editing<'_> {
        fn id(&self) -> ArchiveProviderId {
            self.inner.id()
        }
        fn capabilities(&self) -> ProviderCapabilities {
            self.inner.capabilities()
        }
        fn lookup(&self, url: &str) -> Result<Option<ArchiveSnapshot>, ProviderError> {
            self.inner.lookup(url)
        }
        fn capture(&self, url: &str) -> Result<ArchiveSnapshot, ProviderError> {
            fs::write(&self.path, "edited meanwhile https://a.example/\n").unwrap();
            self.inner.capture(url)
        }
    }
    let (_dir, paths) = vault(&[("a.md", "https://a.example/\n")]);
    let mut inner = FakeProvider::wayback();
    inner
        .captures
        .insert("https://a.example/", Ok("20240102030405"));
    let provider = Editing {
        inner,
        path: paths.vault_root().join("a.md"),
        _paths: &paths,
    };
    let report = run(
        &paths,
        &WebArchiveRequest::default(),
        &ArchiveProfile::default(),
        &[&provider],
    );
    assert!(report.files[0].error.is_some());
    assert_eq!(report.summary.failed, 1);
    assert!(report.changed_paths.is_empty());
    assert_eq!(
        read(&paths, "a.md"),
        "edited meanwhile https://a.example/\n"
    );
}

#[test]
fn replace_mode_swaps_destinations_and_keeps_reference_links() {
    let (_dir, paths) = vault(&[(
        "a.md",
        "[A](https://a.example/) [(old)](https://web.archive.org/web/20200101000000/https://a.example/)\n[R][r] <https://c.example/>\n\n[r]: https://b.example/\n",
    )]);
    let mut wayback = FakeProvider::wayback();
    wayback
        .captures
        .insert("https://c.example/", Ok("20240102030405"));
    let profile = ArchiveProfile {
        record: ArchiveRecord::Replace,
        ..ArchiveProfile::default()
    };
    let report = run(&paths, &WebArchiveRequest::default(), &profile, &[&wayback]);
    assert_eq!(
        statuses(&report),
        vec![
            (
                "https://a.example/".to_string(),
                ArchiveItemStatus::Recorded
            ),
            (
                "https://b.example/".to_string(),
                ArchiveItemStatus::Conflict
            ),
            (
                "https://c.example/".to_string(),
                ArchiveItemStatus::Recorded
            ),
        ]
    );
    assert_eq!(
        read(&paths, "a.md"),
        "[A](https://web.archive.org/web/20200101000000/https://a.example/)\n[R][r] <https://web.archive.org/web/20240102030405/https://c.example/>\n\n[r]: https://b.example/\n"
    );
    // The existing annotation was used: one call, for c only.
    assert_eq!(
        wayback.calls(),
        vec!["capture https://c.example/".to_string()]
    );
    let again = run(&paths, &WebArchiveRequest::default(), &profile, &[&wayback]);
    assert!(again.changed_paths.is_empty());
}

#[test]
fn mismatched_and_ambiguous_annotations_are_reported() {
    let original = "[A](https://a.example/new) [(x)](https://web.archive.org/web/20200101000000/https://a.example/old)\n\
        [B](https://b.example/) [(1)](https://web.archive.org/web/20200101000000/https://b.example/) [(2)](https://archive.md/20210101000000/https://b.example/)\n";
    let (_dir, paths) = vault(&[("a.md", original)]);
    let wayback = FakeProvider::wayback();
    let request = WebArchiveRequest {
        recapture: true,
        ..WebArchiveRequest::default()
    };
    let report = run(&paths, &request, &ArchiveProfile::default(), &[&wayback]);
    assert_eq!(
        statuses(&report),
        vec![
            (
                "https://a.example/new".to_string(),
                ArchiveItemStatus::Mismatched
            ),
            (
                "https://b.example/".to_string(),
                ArchiveItemStatus::Ambiguous
            ),
        ]
    );
    assert_eq!(report.summary.review, 2);
    assert!(wayback.calls().is_empty());
    assert_eq!(read(&paths, "a.md"), original);
}

#[test]
fn refresh_replaces_stale_annotations_in_place() {
    let (_dir, paths) = vault(&[(
        "a.md",
        "[A](https://a.example/) [(Archived on 2020-01-01)](https://web.archive.org/web/20200101000000/https://a.example/) tail\n",
    )]);
    let mut wayback = FakeProvider::wayback();
    wayback
        .lookups
        .insert("https://a.example/", Ok("20200101000000"));
    wayback
        .captures
        .insert("https://a.example/", Ok("20240102030405"));
    let profile = ArchiveProfile {
        freshness_days: 30,
        ..ArchiveProfile::default()
    };
    let plain = run(&paths, &WebArchiveRequest::default(), &profile, &[&wayback]);
    assert_eq!(plain.summary.stale, 1);
    assert!(wayback.calls().is_empty());
    let request = WebArchiveRequest {
        recapture: true,
        ..WebArchiveRequest::default()
    };
    let report = run(&paths, &request, &profile, &[&wayback]);
    assert_eq!(report.summary.recorded, 1, "{report:#?}");
    // The stale lookup result was not used; a capture followed.
    assert_eq!(
        wayback.calls(),
        vec![
            "lookup https://a.example/".to_string(),
            "capture https://a.example/".to_string()
        ]
    );
    assert_eq!(
        read(&paths, "a.md"),
        "[A](https://a.example/) [(Archived on 2024-01-02)](https://web.archive.org/web/20240102030405/https://a.example/) tail\n"
    );
}

#[test]
fn lookup_mode_never_captures() {
    let (_dir, paths) = vault(&[("a.md", "https://a.example/ https://b.example/\n")]);
    let mut wayback = FakeProvider::wayback();
    wayback
        .lookups
        .insert("https://a.example/", Ok("20190101000000"));
    let profile = ArchiveProfile {
        mode: ArchiveMode::Lookup,
        ..ArchiveProfile::default()
    };
    let report = run(&paths, &WebArchiveRequest::default(), &profile, &[&wayback]);
    assert_eq!(report.summary.recorded, 1);
    assert_eq!(report.summary.failed, 1);
    assert!(wayback
        .calls()
        .iter()
        .all(|call| call.starts_with("lookup ")));
}

#[test]
fn frontmatter_recording_and_properties() {
    let (_dir, paths) = vault(&[(
        "a.md",
        "---\nsource: https://p.example/\ntitle: T\n---\nBody [A](https://a.example/).\n",
    )]);
    let mut wayback = FakeProvider::wayback();
    wayback
        .captures
        .insert("https://p.example/", Ok("20240102030405"));
    wayback
        .captures
        .insert("https://a.example/", Ok("20240103000000"));
    let profile = ArchiveProfile {
        record: ArchiveRecord::Frontmatter,
        properties: true,
        ..ArchiveProfile::default()
    };
    let report = run(&paths, &WebArchiveRequest::default(), &profile, &[&wayback]);
    assert_eq!(report.summary.recorded, 2, "{report:#?}");
    let text = read(&paths, "a.md");
    assert!(
        text.ends_with("---\nBody [A](https://a.example/).\n"),
        "{text}"
    );
    assert!(
        text.contains(
            "archive_source: https://web.archive.org/web/20240102030405/https://p.example/"
        ),
        "{text}"
    );
    assert!(
        text.contains("archives:\n- https://web.archive.org/web/20240103000000/https://a.example/")
            || text.contains(
                "archives:\n  - https://web.archive.org/web/20240103000000/https://a.example/"
            ),
        "{text}"
    );
    let again = run(&paths, &WebArchiveRequest::default(), &profile, &[&wayback]);
    assert_eq!(again.summary.current, 2);
    assert!(again.changed_paths.is_empty());
}

#[test]
fn conflicting_frontmatter_values_are_left_alone() {
    let original = "---\narchives: not a list of snapshots\n---\n[A](https://a.example/)\n";
    let (_dir, paths) = vault(&[("a.md", original)]);
    let wayback = FakeProvider::wayback();
    let profile = ArchiveProfile {
        record: ArchiveRecord::Frontmatter,
        ..ArchiveProfile::default()
    };
    let report = run(&paths, &WebArchiveRequest::default(), &profile, &[&wayback]);
    assert_eq!(statuses(&report)[0].1, ArchiveItemStatus::Conflict);
    assert_eq!(read(&paths, "a.md"), original);
}

#[test]
fn selection_filters_and_substitutions() {
    let (_dir, paths) = vault(&[
        (
            "a.md",
            "https://m.example.com/a https://skip.example/ https://other.org/\n",
        ),
        ("b.md", "https://b.example/\n"),
        ("private/c.md", "https://c.example/\n"),
    ]);
    let mut wayback = FakeProvider::wayback();
    wayback
        .captures
        .insert("https://example.com/a", Ok("20240102030405"));
    wayback
        .captures
        .insert("https://other.org/", Ok("20240102030405"));
    let profile = ArchiveProfile {
        exclude_domains: vec!["skip.example".into()],
        exclude_paths: vec!["private".into()],
        substitutions: vec![ArchiveSubstitution {
            find: "://m.".into(),
            replace: "://".into(),
            regex: false,
        }],
        ..ArchiveProfile::default()
    };
    let request = WebArchiveRequest {
        notes: vec!["a.md".into()],
        urls: vec!["https://m.".into(), "https://skip".into()],
        ..WebArchiveRequest::default()
    };
    let report = run(&paths, &request, &profile, &[&wayback]);
    assert_eq!(report.summary.notes, 1);
    assert_eq!(report.summary.recorded, 1);
    assert_eq!(
        report.files[0].items[0].target.as_deref(),
        Some("https://example.com/a")
    );
    assert_eq!(report.skipped.len(), 1);
    assert_eq!(report.skipped[0].rule.as_deref(), Some("exclude_domains"));
    assert_eq!(
        wayback.calls(),
        vec!["capture https://example.com/a".to_string()]
    );
    assert!(read(&paths, "a.md").contains(
        "https://m.example.com/a [(Archived on 2024-01-02)](https://web.archive.org/web/20240102030405/https://example.com/a)"
    ));
    // Every note, but the excluded folder stays out.
    let all = run(
        &paths,
        &WebArchiveRequest {
            dry_run: true,
            ..WebArchiveRequest::default()
        },
        &profile,
        &[&wayback],
    );
    assert_eq!(all.summary.notes, 2);
    // A query.
    let query = run(
        &paths,
        &WebArchiveRequest {
            query: Some("from notes where file.name = \"b\"".into()),
            dry_run: true,
            ..WebArchiveRequest::default()
        },
        &profile,
        &[&wayback],
    );
    assert_eq!(query.summary.notes, 1);
    assert_eq!(query.files[0].path, "b.md");
}

#[test]
fn malformed_responses_fail_the_url_only() {
    let (_dir, paths) = vault(&[("a.md", "https://a.example/ https://b.example/\n")]);
    let mut wayback = FakeProvider::wayback();
    wayback
        .captures
        .insert("https://a.example/", Err(ProviderErrorKind::Malformed));
    wayback
        .captures
        .insert("https://b.example/", Ok("20240102030405"));
    wayback.retries = 3;
    let report = run(
        &paths,
        &WebArchiveRequest::default(),
        &ArchiveProfile::default(),
        &[&wayback],
    );
    assert_eq!(
        report.urls[0].attempts[0].requests, 1,
        "malformed is not retried"
    );
    assert_eq!(report.summary.failed, 1);
    assert_eq!(report.summary.recorded, 1);
    assert_eq!(report.providers[0].state, ProviderRunState::Available);
}

#[test]
fn a_snapshot_of_another_url_is_not_recorded() {
    struct Confused;
    impl ArchiveProvider for Confused {
        fn id(&self) -> ArchiveProviderId {
            ArchiveProviderId::Wayback
        }
        fn capabilities(&self) -> ProviderCapabilities {
            ProviderCapabilities {
                lookup: true,
                capture: true,
            }
        }
        fn lookup(&self, _url: &str) -> Result<Option<ArchiveSnapshot>, ProviderError> {
            Ok(None)
        }
        fn capture(&self, _url: &str) -> Result<ArchiveSnapshot, ProviderError> {
            Ok(parse_snapshot_url(
                "https://web.archive.org/web/20240102030405/https://other.example/",
            )
            .unwrap())
        }
    }
    let (_dir, paths) = vault(&[("a.md", "https://a.example/\n")]);
    let report = run(
        &paths,
        &WebArchiveRequest::default(),
        &ArchiveProfile::default(),
        &[&Confused],
    );
    assert_eq!(report.summary.failed, 1);
    assert_eq!(
        report.urls[0].attempts[0].error_kind,
        Some(ProviderErrorKind::Malformed)
    );
    assert_eq!(read(&paths, "a.md"), "https://a.example/\n");
}
