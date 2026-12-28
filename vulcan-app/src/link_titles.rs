//! `vulcan refactor link-titles`: give untitled web links in notes the
//! titles of the pages they point to (OBS.9).
//!
//! The selected notes are scanned with [`vulcan_core::link_titles`], each
//! distinct URL is fetched once (normalized, with bounded concurrency,
//! per-request timeouts, and retries for transient failures) through
//! [`vulcan_core::fetch_page_title`], which checks the caller's network
//! permissions on every URL it requests, redirects included. A URL that
//! fails leaves its links untouched and is reported; the others still
//! apply. The rewrite is one journaled write whose preimages are the texts
//! that were scanned, so a note edited meanwhile fails the run instead of
//! being patched at stale offsets.

use crate::export::execute_export_query;
use crate::note_writes::{apply_planned_note_write, PlannedNoteWrite};
use crate::AppError;
use serde::Serialize;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Duration;
use vulcan_core::link_titles::{
    apply_link_title_edits, find_link_title_candidates, normalize_url_for_fetch, titled_link_text,
    LinkTitleCandidate, LinkTitleKind, LinkTitleSelection, LinkTitleSkipReason, LinkTitlesConfig,
};
use vulcan_core::ordinary_write::OrdinaryWriteChange;
use vulcan_core::{
    fetch_page_title, load_vault_config, resolve_permission_profile, PageTitleError,
    PageTitleFetch, PageTitleOptions, PageTitleSource, PermissionGuard, ProfilePermissionGuard,
    VaultPaths, Verbosity,
};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LinkTitlesRequest {
    /// Native note query selecting the notes; every note when absent.
    pub query: Option<String>,
    pub query_json: Option<String>,
    /// Replace authored link text too, not only missing titles.
    pub overwrite: bool,
    /// Override `[link_titles].bare_urls`.
    pub bare_urls: Option<bool>,
    /// Override `[link_titles].autolinks`.
    pub autolinks: Option<bool>,
    /// Only links whose URL starts with one of these.
    pub urls: Vec<String>,
    pub dry_run: bool,
    pub permission_profile: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct LinkTitlesSummary {
    /// Notes scanned.
    pub notes: usize,
    /// Links selected for a title.
    pub links: usize,
    /// Distinct URLs requested.
    pub urls: usize,
    /// Links given a title (or that would be, on a dry run).
    pub titled: usize,
    /// URLs that failed or had no title.
    pub failed: usize,
    pub skipped: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LinkTitleChange {
    pub line: usize,
    pub kind: LinkTitleKind,
    pub url: String,
    pub before: String,
    pub after: String,
    pub title_source: PageTitleSource,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LinkTitlesFileReport {
    pub path: String,
    pub changes: Vec<LinkTitleChange>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkTitleFetchStatus {
    Titled,
    /// The page answered without any usable title.
    Untitled,
    Failed,
}

/// One distinct URL and what fetching it gave.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LinkTitleFetchOutcome {
    /// The normalized URL that was requested.
    pub url: String,
    pub status: LinkTitleFetchStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub final_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title_source: Option<PageTitleSource>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub attempts: usize,
    /// Links in the selected notes that use this URL.
    pub links: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LinkTitleSkipped {
    pub path: String,
    pub line: usize,
    pub url: String,
    pub reason: LinkTitleSkipReason,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LinkTitlesReport {
    pub dry_run: bool,
    pub summary: LinkTitlesSummary,
    pub files: Vec<LinkTitlesFileReport>,
    pub fetches: Vec<LinkTitleFetchOutcome>,
    pub skipped: Vec<LinkTitleSkipped>,
    /// Notes written, or that would be on a dry run.
    pub changed_paths: Vec<String>,
}

/// Fetches one URL's title; [`fetch_page_title`] in production, a stand-in
/// in tests.
pub trait PageTitleFetcher: Sync {
    /// # Errors
    ///
    /// Returns the failed request.
    fn fetch(&self, url: &str) -> Result<PageTitleFetch, PageTitleError>;
}

/// [`fetch_page_title`] under the vault's web config and a permission
/// profile's network rules.
pub struct WebPageTitleFetcher {
    config: vulcan_core::config::WebConfig,
    options: PageTitleOptions,
    guard: ProfilePermissionGuard,
}

impl PageTitleFetcher for WebPageTitleFetcher {
    fn fetch(&self, url: &str) -> Result<PageTitleFetch, PageTitleError> {
        fetch_page_title(&self.config, url, &self.options, &|target| {
            self.guard
                .check_network(target)
                .map_err(|error| error.to_string())
        })
    }
}

/// Fill in link titles in the selected notes, fetching them from the web.
///
/// # Errors
///
/// Fails on an invalid `[link_titles]` config, a query or permission error,
/// a selected note the profile may not write, or a note that changed while
/// titles were fetched. Failed URLs are reported, not errors.
pub fn refactor_link_titles(
    paths: &VaultPaths,
    request: &LinkTitlesRequest,
) -> Result<LinkTitlesReport, AppError> {
    refactor_link_titles_with_guard(paths, request, &permission_guard(paths, request)?)
}

/// [`refactor_link_titles`] under a caller's guard, such as an MCP
/// connection's, which a grant may narrow below its profile.
///
/// # Errors
///
/// As [`refactor_link_titles`].
pub fn refactor_link_titles_with_guard(
    paths: &VaultPaths,
    request: &LinkTitlesRequest,
    guard: &ProfilePermissionGuard,
) -> Result<LinkTitlesReport, AppError> {
    let loaded = load_vault_config(paths).config;
    let config = loaded.link_titles;
    config.validate().map_err(AppError::operation)?;
    let fetcher = WebPageTitleFetcher {
        config: loaded.web,
        options: PageTitleOptions {
            timeout: Duration::from_secs(config.timeout_seconds),
            ..PageTitleOptions::default()
        },
        guard: guard.clone(),
    };
    refactor_link_titles_checked(paths, request, &config, &fetcher, guard)
}

fn permission_guard(
    paths: &VaultPaths,
    request: &LinkTitlesRequest,
) -> Result<ProfilePermissionGuard, AppError> {
    let selection = resolve_permission_profile(paths, request.permission_profile.as_deref())
        .map_err(AppError::operation)?;
    Ok(ProfilePermissionGuard::new(paths, selection))
}

/// [`refactor_link_titles`] with an explicit config and fetcher.
///
/// # Errors
///
/// As [`refactor_link_titles`].
pub fn refactor_link_titles_with(
    paths: &VaultPaths,
    request: &LinkTitlesRequest,
    config: &LinkTitlesConfig,
    fetcher: &dyn PageTitleFetcher,
) -> Result<LinkTitlesReport, AppError> {
    let guard = permission_guard(paths, request)?;
    refactor_link_titles_checked(paths, request, config, fetcher, &guard)
}

/// [`refactor_link_titles_with`] under a caller's guard.
///
/// # Errors
///
/// As [`refactor_link_titles`].
pub fn refactor_link_titles_checked(
    paths: &VaultPaths,
    request: &LinkTitlesRequest,
    config: &LinkTitlesConfig,
    fetcher: &dyn PageTitleFetcher,
    guard: &ProfilePermissionGuard,
) -> Result<LinkTitlesReport, AppError> {
    let notes = selected_notes(paths, request, guard)?;
    let (scanned, skipped) = scan_notes(paths, &notes, request, config, guard)?;

    // Distinct URLs in order of first use, so plans and reports are stable.
    let mut order: Vec<String> = Vec::new();
    let mut uses: BTreeMap<String, usize> = BTreeMap::new();
    for note in &scanned {
        for candidate in &note.candidates {
            let normalized = normalize_url_for_fetch(&candidate.url);
            let count = uses.entry(normalized.clone()).or_insert(0);
            if *count == 0 {
                order.push(normalized);
            }
            *count += 1;
        }
    }
    let outcomes = fetch_all(&order, config, fetcher)
        .into_iter()
        .zip(&order)
        .map(|((result, attempts), url)| outcome(url, result, attempts, uses[url]))
        .collect::<Vec<_>>();
    let titles: BTreeMap<&str, (&str, PageTitleSource)> = outcomes
        .iter()
        .filter_map(|fetched| {
            Some((
                fetched.url.as_str(),
                (fetched.title.as_deref()?, fetched.title_source?),
            ))
        })
        .collect();

    let (files, changes) = plan_rewrites(&scanned, &titles, config)?;
    if !changes.is_empty() {
        apply_planned_note_write(
            paths,
            &PlannedNoteWrite::new(&changes, request.permission_profile.as_deref())
                .dry_run(request.dry_run)
                .verbosity(Verbosity::Quiet)
                .rewrite_journal(),
        )?;
    }

    Ok(LinkTitlesReport {
        dry_run: request.dry_run,
        summary: LinkTitlesSummary {
            notes: notes.len(),
            links: scanned.iter().map(|note| note.candidates.len()).sum(),
            urls: outcomes.len(),
            titled: files.iter().map(|file| file.changes.len()).sum(),
            failed: outcomes
                .iter()
                .filter(|fetched| fetched.status != LinkTitleFetchStatus::Titled)
                .count(),
            skipped: skipped.len(),
        },
        changed_paths: files.iter().map(|file| file.path.clone()).collect(),
        files,
        fetches: outcomes,
        skipped,
    })
}

/// The Markdown notes the query selects among those the profile may read,
/// sorted.
fn selected_notes(
    paths: &VaultPaths,
    request: &LinkTitlesRequest,
    guard: &ProfilePermissionGuard,
) -> Result<Vec<String>, AppError> {
    let filter = guard.read_filter();
    let mut notes = execute_export_query(
        paths,
        request.query.as_deref(),
        request.query_json.as_deref(),
        Some(&filter),
    )?
    .notes
    .into_iter()
    .map(|note| note.document_path)
    .filter(|path| {
        std::path::Path::new(path)
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
    })
    .collect::<Vec<_>>();
    notes.sort();
    notes.dedup();
    Ok(notes)
}

/// A note with links to title, and the text they were found in.
struct ScannedNote {
    path: String,
    text: String,
    candidates: Vec<LinkTitleCandidate>,
}

/// Read and scan each note. A note with links to title must be writable
/// under the profile.
fn scan_notes(
    paths: &VaultPaths,
    notes: &[String],
    request: &LinkTitlesRequest,
    config: &LinkTitlesConfig,
    guard: &ProfilePermissionGuard,
) -> Result<(Vec<ScannedNote>, Vec<LinkTitleSkipped>), AppError> {
    let selection = LinkTitleSelection {
        bare_urls: request.bare_urls.unwrap_or(config.bare_urls),
        autolinks: request.autolinks.unwrap_or(config.autolinks),
        overwrite: request.overwrite,
    };
    let mut scanned = Vec::new();
    let mut skipped = Vec::new();
    for path in notes {
        let text = std::fs::read_to_string(paths.vault_root().join(path))
            .map_err(|error| AppError::operation(format!("failed to read {path}: {error}")))?;
        let scan = find_link_title_candidates(&text, selection, config);
        skipped.extend(scan.skipped.into_iter().map(|skip| LinkTitleSkipped {
            path: path.clone(),
            line: skip.line,
            url: skip.url,
            reason: skip.reason,
        }));
        let candidates = scan
            .candidates
            .into_iter()
            .filter(|candidate| {
                request.urls.is_empty()
                    || request
                        .urls
                        .iter()
                        .any(|prefix| candidate.url.starts_with(prefix.as_str()))
            })
            .collect::<Vec<_>>();
        if candidates.is_empty() {
            continue;
        }
        guard.check_write_path(path).map_err(AppError::operation)?;
        scanned.push(ScannedNote {
            path: path.clone(),
            text,
            candidates,
        });
    }
    Ok((scanned, skipped))
}

/// Each note's titled text, from the titles that were found.
fn plan_rewrites(
    scanned: &[ScannedNote],
    titles: &BTreeMap<&str, (&str, PageTitleSource)>,
    config: &LinkTitlesConfig,
) -> Result<(Vec<LinkTitlesFileReport>, Vec<OrdinaryWriteChange>), AppError> {
    let mut files = Vec::new();
    let mut changes = Vec::new();
    for note in scanned {
        let mut edits = Vec::new();
        let mut file_changes = Vec::new();
        for candidate in &note.candidates {
            let Some((title, source)) = titles
                .get(normalize_url_for_fetch(&candidate.url).as_str())
                .copied()
            else {
                continue;
            };
            let after = titled_link_text(candidate, title, config.max_length);
            if after == candidate.text {
                continue;
            }
            file_changes.push(change(candidate, &after, source));
            edits.push((candidate.span.clone(), candidate.text.as_str(), after));
        }
        if edits.is_empty() {
            continue;
        }
        let updated = apply_link_title_edits(&note.text, &edits)
            .map_err(|error| AppError::operation(format!("{}: {error}", note.path)))?;
        changes.push(OrdinaryWriteChange {
            path: note.path.clone(),
            before: Some(note.text.clone()),
            after: Some(updated),
        });
        files.push(LinkTitlesFileReport {
            path: note.path.clone(),
            changes: file_changes,
        });
    }
    Ok((files, changes))
}

fn change(candidate: &LinkTitleCandidate, after: &str, source: PageTitleSource) -> LinkTitleChange {
    LinkTitleChange {
        line: candidate.line,
        kind: candidate.kind,
        url: candidate.url.clone(),
        before: candidate.text.clone(),
        after: after.to_string(),
        title_source: source,
    }
}

type FetchResult = (Result<PageTitleFetch, PageTitleError>, usize);

/// Fetch every URL with at most `config.concurrency` requests in flight,
/// retrying retryable failures `config.retries` times with backoff. Results
/// come back in the order of `urls`.
fn fetch_all(
    urls: &[String],
    config: &LinkTitlesConfig,
    fetcher: &dyn PageTitleFetcher,
) -> Vec<FetchResult> {
    let results: Vec<Mutex<Option<FetchResult>>> = urls.iter().map(|_| Mutex::new(None)).collect();
    let next = AtomicUsize::new(0);
    let workers = config.concurrency.clamp(1, urls.len().max(1));
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| loop {
                let index = next.fetch_add(1, Ordering::SeqCst);
                let Some(url) = urls.get(index) else {
                    break;
                };
                let mut attempts = 0;
                let result = loop {
                    attempts += 1;
                    match fetcher.fetch(url) {
                        Err(error) if error.retryable && attempts <= config.retries => {
                            std::thread::sleep(crate::http_retry::exponential_backoff(
                                u32::try_from(attempts).unwrap_or(u32::MAX),
                            ));
                        }
                        result => break result,
                    }
                };
                *results[index].lock().expect("result slot") = Some((result, attempts));
            });
        }
    });
    results
        .into_iter()
        .map(|slot| {
            slot.into_inner()
                .expect("result slot")
                .expect("every URL is fetched")
        })
        .collect()
}

fn outcome(
    url: &str,
    result: Result<PageTitleFetch, PageTitleError>,
    attempts: usize,
    links: usize,
) -> LinkTitleFetchOutcome {
    match result {
        Ok(fetched) => {
            let (status, error) = if fetched.title.is_some() {
                (LinkTitleFetchStatus::Titled, None)
            } else {
                (
                    LinkTitleFetchStatus::Untitled,
                    Some("the page has no title".to_string()),
                )
            };
            LinkTitleFetchOutcome {
                url: url.to_string(),
                status,
                final_url: (fetched.final_url != url).then_some(fetched.final_url),
                title_source: fetched.title.as_ref().map(|title| title.source),
                title: fetched.title.map(|title| title.title),
                error,
                attempts,
                links,
            }
        }
        Err(error) => LinkTitleFetchOutcome {
            url: url.to_string(),
            status: LinkTitleFetchStatus::Failed,
            final_url: None,
            title: None,
            title_source: None,
            error: Some(error.message),
            attempts,
            links,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use vulcan_core::{initialize_vulcan_dir, scan_vault, PageTitle, ScanMode};

    /// Answers from a table; `flaky` URLs fail retryably once first, and
    /// `on_fetch` runs before each answer.
    /// A title, no title, or an error message and whether it is retryable.
    type Answer = Result<Option<&'static str>, (&'static str, bool)>;

    struct FakeFetcher {
        titles: BTreeMap<&'static str, Answer>,
        flaky: Vec<&'static str>,
        calls: Mutex<Vec<String>>,
        on_fetch: Box<dyn Fn() + Sync>,
    }

    impl FakeFetcher {
        fn new(titles: &[(&'static str, Answer)]) -> Self {
            Self {
                titles: titles.iter().copied().collect(),
                flaky: Vec::new(),
                calls: Mutex::new(Vec::new()),
                on_fetch: Box::new(|| {}),
            }
        }

        fn calls(&self) -> Vec<String> {
            let mut calls = self.calls.lock().unwrap().clone();
            calls.sort();
            calls
        }
    }

    impl PageTitleFetcher for FakeFetcher {
        fn fetch(&self, url: &str) -> Result<PageTitleFetch, PageTitleError> {
            (self.on_fetch)();
            let previous = {
                let mut calls = self.calls.lock().unwrap();
                let previous = calls.iter().filter(|call| *call == url).count();
                calls.push(url.to_string());
                previous
            };
            if self.flaky.contains(&url) && previous == 0 {
                return Err(PageTitleError {
                    message: "timed out".to_string(),
                    retryable: true,
                });
            }
            match self
                .titles
                .get(url)
                .copied()
                .unwrap_or(Err(("unknown", false)))
            {
                Ok(title) => Ok(PageTitleFetch {
                    url: url.to_string(),
                    final_url: url.to_string(),
                    status: 200,
                    content_type: "text/html".to_string(),
                    title: title.map(|title| PageTitle {
                        title: title.to_string(),
                        source: PageTitleSource::Title,
                    }),
                }),
                Err((message, retryable)) => Err(PageTitleError {
                    message: message.to_string(),
                    retryable,
                }),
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

    fn quick_config() -> LinkTitlesConfig {
        LinkTitlesConfig {
            retries: 1,
            ..LinkTitlesConfig::default()
        }
    }

    #[test]
    fn fills_titles_once_per_url_and_keeps_failed_links() {
        let a = "# A\n\nhttps://one.example/ and https://ONE.example/#top\n[](https://two.example/) https://down.example/\n";
        let b = "[Kept](https://one.example/) https://untitled.example/\n";
        let (_dir, paths) = vault(&[("a.md", a), ("b.md", b)]);
        let fetcher = FakeFetcher::new(&[
            ("https://one.example/", Ok(Some("One | Site"))),
            ("https://two.example/", Ok(Some("Two"))),
            ("https://down.example/", Err(("HTTP 404 Not Found", false))),
            ("https://untitled.example/", Ok(None)),
        ]);
        let report = refactor_link_titles_with(
            &paths,
            &LinkTitlesRequest::default(),
            &quick_config(),
            &fetcher,
        )
        .unwrap();

        assert_eq!(
            read(&paths, "a.md"),
            "# A\n\n[One \\| Site](https://one.example/) and [One \\| Site](https://ONE.example/#top)\n[Two](https://two.example/) https://down.example/\n"
        );
        assert_eq!(read(&paths, "b.md"), b);
        assert_eq!(
            fetcher.calls(),
            vec![
                "https://down.example/",
                "https://one.example/",
                "https://two.example/",
                "https://untitled.example/",
            ]
        );
        assert_eq!(report.changed_paths, vec!["a.md"]);
        assert_eq!(report.summary.titled, 3);
        assert_eq!(report.summary.failed, 2);
        let statuses: Vec<_> = report
            .fetches
            .iter()
            .map(|fetch| (fetch.url.as_str(), fetch.status, fetch.links))
            .collect();
        assert_eq!(
            statuses,
            vec![
                ("https://one.example/", LinkTitleFetchStatus::Titled, 2),
                ("https://two.example/", LinkTitleFetchStatus::Titled, 1),
                ("https://down.example/", LinkTitleFetchStatus::Failed, 1),
                (
                    "https://untitled.example/",
                    LinkTitleFetchStatus::Untitled,
                    1
                ),
            ]
        );
    }

    #[test]
    fn dry_runs_fetch_and_plan_without_writing() {
        let text = "https://one.example/\n";
        let (_dir, paths) = vault(&[("a.md", text)]);
        let fetcher = FakeFetcher::new(&[("https://one.example/", Ok(Some("One")))]);
        let request = LinkTitlesRequest {
            dry_run: true,
            ..LinkTitlesRequest::default()
        };
        let first = refactor_link_titles_with(&paths, &request, &quick_config(), &fetcher).unwrap();
        let second =
            refactor_link_titles_with(&paths, &request, &quick_config(), &fetcher).unwrap();
        assert_eq!(read(&paths, "a.md"), text);
        assert_eq!(first, second);
        assert!(first.dry_run);
        assert_eq!(
            first.files[0].changes[0].after,
            "[One](https://one.example/)"
        );
    }

    #[test]
    fn retries_transient_failures_up_to_the_limit() {
        let (_dir, paths) = vault(&[("a.md", "https://flaky.example/\n")]);
        let mut fetcher = FakeFetcher::new(&[("https://flaky.example/", Ok(Some("Flaky")))]);
        fetcher.flaky = vec!["https://flaky.example/"];
        let no_retries = LinkTitlesConfig {
            retries: 0,
            ..LinkTitlesConfig::default()
        };
        let report = refactor_link_titles_with(
            &paths,
            &LinkTitlesRequest {
                dry_run: true,
                ..LinkTitlesRequest::default()
            },
            &no_retries,
            &fetcher,
        )
        .unwrap();
        assert_eq!(report.fetches[0].status, LinkTitleFetchStatus::Failed);
        assert_eq!(report.fetches[0].attempts, 1);

        let mut fetcher = FakeFetcher::new(&[("https://flaky.example/", Ok(Some("Flaky")))]);
        fetcher.flaky = vec!["https://flaky.example/"];
        let report = refactor_link_titles_with(
            &paths,
            &LinkTitlesRequest::default(),
            &quick_config(),
            &fetcher,
        )
        .unwrap();
        assert_eq!(report.fetches[0].attempts, 2);
        assert_eq!(read(&paths, "a.md"), "[Flaky](https://flaky.example/)\n");
    }

    #[test]
    fn overwrite_url_filters_and_queries_narrow_the_selection() {
        let a =
            "---\ntags: [web]\n---\n[Old](https://one.example/) [Other](https://two.example/)\n";
        let b = "https://one.example/\n";
        let (_dir, paths) = vault(&[("a.md", a), ("b.md", b)]);
        let fetcher = FakeFetcher::new(&[
            ("https://one.example/", Ok(Some("One"))),
            ("https://two.example/", Ok(Some("Two"))),
        ]);
        refactor_link_titles_with(
            &paths,
            &LinkTitlesRequest {
                query: Some("from notes where file.tags contains \"web\"".to_string()),
                overwrite: true,
                urls: vec!["https://one.example".to_string()],
                ..LinkTitlesRequest::default()
            },
            &quick_config(),
            &fetcher,
        )
        .unwrap();
        assert_eq!(
            read(&paths, "a.md"),
            "---\ntags: [web]\n---\n[One](https://one.example/) [Other](https://two.example/)\n"
        );
        assert_eq!(read(&paths, "b.md"), b);
    }

    #[test]
    fn a_note_edited_while_titles_are_fetched_is_not_patched() {
        let text = "https://one.example/\n";
        let (_dir, paths) = vault(&[("a.md", text)]);
        let target = paths.vault_root().join("a.md");
        let mut fetcher = FakeFetcher::new(&[("https://one.example/", Ok(Some("One")))]);
        fetcher.on_fetch = Box::new(move || {
            fs::write(&target, "edited https://one.example/\n").unwrap();
        });
        let error = refactor_link_titles_with(
            &paths,
            &LinkTitlesRequest::default(),
            &quick_config(),
            &fetcher,
        )
        .expect_err("stale preimage");
        assert!(!error.to_string().is_empty());
        assert_eq!(read(&paths, "a.md"), "edited https://one.example/\n");
    }

    #[test]
    fn max_length_and_exclusions_apply() {
        let (_dir, paths) = vault(&[("a.md", "https://long.example/ https://skip.example/\n")]);
        let fetcher = FakeFetcher::new(&[("https://long.example/", Ok(Some("A very long title")))]);
        let config = LinkTitlesConfig {
            max_length: 6,
            exclude: vec!["skip.example".to_string()],
            ..quick_config()
        };
        let report =
            refactor_link_titles_with(&paths, &LinkTitlesRequest::default(), &config, &fetcher)
                .unwrap();
        assert_eq!(
            read(&paths, "a.md"),
            "[A very...](https://long.example/) https://skip.example/\n"
        );
        assert_eq!(report.skipped[0].reason, LinkTitleSkipReason::Excluded);
        assert_eq!(fetcher.calls(), vec!["https://long.example/"]);
    }
}
