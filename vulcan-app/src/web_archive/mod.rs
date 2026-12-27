//! `vulcan web archive`: record web archive snapshots of the external URLs
//! notes link to (OBS.7).
//!
//! A run scans the selected notes with [`vulcan_core::web_archive`], plans
//! each URL against the profile (excluded, already annotated, stale,
//! conflicting, or to resolve), and on a dry run stops there, with no
//! network access. Otherwise each distinct URL (after substitution rules)
//! goes to the profile's providers in order, within the run's URL budget
//! and a bounded number of concurrent requests: a fresh existing snapshot
//! is reused, else a capture is requested where the provider can and the
//! profile allows, else the next provider is tried. A provider that
//! rejects the credentials or keeps rate-limiting is not asked again in
//! the same run. Each note is written as soon as its URLs are resolved, in
//! one journaled change whose preimage is the scanned text, so an
//! interrupted batch keeps what it recorded and the next run, which reads
//! the annotations back from the notes, continues where it stopped.

pub mod providers;

use crate::export::execute_export_query;
use crate::note_writes::{apply_planned_note_write, PlannedNoteWrite};
use crate::AppError;
use providers::{
    ArchiveProvider, ArchiveTodayProvider, ProviderCapabilities, ProviderError, ProviderErrorKind,
    WaybackProvider,
};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Duration;
use vulcan_core::ordinary_write::OrdinaryWriteChange;
use vulcan_core::web_archive::{
    annotation_text, apply_archive_edits, find_archive_candidates, frontmatter_snapshots,
    parse_snapshot_url, snapshot_is_fresh, snapshot_matches, ArchiveCandidate, ArchiveLinkKind,
    ArchiveMode, ArchiveProfile, ArchiveProviderId, ArchiveRecord, ArchiveSkipReason,
    ArchiveSnapshot, ExistingAnnotation,
};
use vulcan_core::{
    load_vault_config, resolve_permission_profile, PermissionGuard, ProfilePermissionGuard,
    VaultPaths, Verbosity,
};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WebArchiveRequest {
    /// Native note query selecting the notes; every note when absent and
    /// no `notes` are named.
    pub query: Option<String>,
    pub query_json: Option<String>,
    /// Vault-relative note paths to archive (for example the current note).
    pub notes: Vec<String>,
    /// The archive profile; `[web.archive].default_profile` when absent.
    pub profile: Option<String>,
    /// Only URLs starting with one of these.
    pub urls: Vec<String>,
    /// Override the profile's recording policy.
    pub record: Option<ArchiveRecord>,
    /// Override the profile's mode.
    pub mode: Option<ArchiveMode>,
    /// Recapture URLs whose recorded snapshot is older than the profile's
    /// `freshness_days` (all of them when it is 0) and replace the old
    /// annotation.
    pub recapture: bool,
    /// Override the profile's `max_urls`.
    pub max_urls: Option<usize>,
    pub dry_run: bool,
    pub permission_profile: Option<String>,
}

/// What happens, or happened, to one URL occurrence in a note.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ArchiveItemStatus {
    /// Dry run: the URL would be sent to the providers.
    Planned,
    /// A snapshot was recorded (or would be, from an annotation already in
    /// the note, on a dry run).
    Recorded,
    /// A matching snapshot is already recorded.
    Current,
    /// A matching snapshot is recorded but older than `freshness_days`;
    /// `--recapture` replaces it.
    Stale,
    /// The annotations next to the link are for another URL (the link was
    /// edited after it was archived); left for review.
    Mismatched,
    /// Several recorded snapshots match, so which one to replace is
    /// unclear; left for review.
    Ambiguous,
    /// The recording target holds something other than snapshots, or the
    /// link's form cannot be recorded with this policy.
    Conflict,
    /// The providers found or made no snapshot.
    Failed,
    /// Over the run's URL budget; the next run picks it up.
    Deferred,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ArchiveItem {
    pub line: usize,
    pub kind: ArchiveLinkKind,
    pub url: String,
    /// The URL sent to providers, when substitution rules changed it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub property: Option<String>,
    pub status: ArchiveItemStatus,
    /// The snapshot recorded or already present.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ArchiveFileReport {
    pub path: String,
    pub items: Vec<ArchiveItem>,
    /// Whether the note was written (or would be).
    pub changed: bool,
    /// Why writing the note failed, when it did.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// One provider request made for a URL.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProviderAttempt {
    pub provider: ArchiveProviderId,
    pub operation: ProviderOperation,
    pub outcome: AttemptOutcome,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_kind: Option<ProviderErrorKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// Requests made, retries included.
    pub requests: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderOperation {
    Lookup,
    Capture,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AttemptOutcome {
    /// A usable snapshot.
    Snapshot,
    /// A snapshot older than `freshness_days`, not used.
    Stale,
    NotFound,
    Error,
    /// Not asked: the provider was switched off for this run after an
    /// authentication failure or repeated rate limiting.
    SkippedForRun,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ArchiveUrlStatus {
    /// A new capture.
    Captured,
    /// An existing snapshot.
    Found,
    Failed,
}

/// One distinct URL sent to providers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ArchiveUrlOutcome {
    pub url: String,
    pub status: ArchiveUrlStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<ArchiveProviderId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<String>,
    pub attempts: Vec<ProviderAttempt>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderRunState {
    Available,
    /// Credentials were missing or rejected; not asked to capture again
    /// this run.
    AuthFailed,
    /// Still rate-limited after retries; not asked again this run.
    RateLimited,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProviderReport {
    pub id: ArchiveProviderId,
    pub capabilities: ProviderCapabilities,
    pub state: ProviderRunState,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ArchiveSkipped {
    pub path: String,
    pub line: usize,
    pub url: String,
    pub reason: ArchiveSkipReason,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rule: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct WebArchiveSummary {
    pub notes: usize,
    /// URL occurrences considered.
    pub links: usize,
    /// Distinct URLs sent to providers (or that would be).
    pub urls: usize,
    pub planned: usize,
    pub recorded: usize,
    pub current: usize,
    pub stale: usize,
    /// Mismatched, ambiguous, and conflicting occurrences left for review.
    pub review: usize,
    pub failed: usize,
    pub deferred: usize,
    pub skipped: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WebArchiveReport {
    pub dry_run: bool,
    pub profile: String,
    pub mode: ArchiveMode,
    pub record: ArchiveRecord,
    pub summary: WebArchiveSummary,
    pub files: Vec<ArchiveFileReport>,
    pub urls: Vec<ArchiveUrlOutcome>,
    pub providers: Vec<ProviderReport>,
    pub skipped: Vec<ArchiveSkipped>,
    /// Notes written, or that would be on a dry run.
    pub changed_paths: Vec<String>,
}

/// Archive the external URLs of the selected notes.
///
/// # Errors
///
/// Fails on an unknown or invalid profile, invalid provider settings, a
/// query or permission error, or a selected note the profile may not write.
/// Provider failures and notes that changed during the run are reported,
/// not errors.
pub fn archive_web_links(
    paths: &VaultPaths,
    request: &WebArchiveRequest,
) -> Result<WebArchiveReport, AppError> {
    let loaded = load_vault_config(paths).config;
    let archive = &loaded.web.archive;
    archive.providers.validate().map_err(AppError::operation)?;
    let (name, profile) = archive
        .profile(request.profile.as_deref())
        .map_err(AppError::operation)?;
    let guard = permission_guard(paths, request)?;
    let gate = |url: &str| guard.check_network(url).map_err(|error| error.to_string());
    let mut built: Vec<Box<dyn ArchiveProvider + '_>> = Vec::new();
    for id in &profile.providers {
        let provider: Box<dyn ArchiveProvider + '_> = match id {
            ArchiveProviderId::Wayback => Box::new(
                WaybackProvider::new(
                    &archive.providers.wayback,
                    &loaded.web.user_agent,
                    profile.freshness_days,
                    &gate,
                )
                .map_err(|error| AppError::operation(error.message))?,
            ),
            ArchiveProviderId::ArchiveToday => Box::new(
                ArchiveTodayProvider::new(
                    &archive.providers.archive_today,
                    &loaded.web.user_agent,
                    &gate,
                )
                .map_err(|error| AppError::operation(error.message))?,
            ),
        };
        built.push(provider);
    }
    let providers = built.iter().map(AsRef::as_ref).collect::<Vec<_>>();
    archive_web_links_with(paths, request, &name, &profile, &providers)
}

fn permission_guard(
    paths: &VaultPaths,
    request: &WebArchiveRequest,
) -> Result<ProfilePermissionGuard, AppError> {
    let selection = resolve_permission_profile(paths, request.permission_profile.as_deref())
        .map_err(AppError::operation)?;
    Ok(ProfilePermissionGuard::new(paths, selection))
}

/// What a candidate needs.
#[derive(Debug, Clone)]
enum Plan {
    /// Nothing to resolve: the item's final status.
    Done(ArchiveItemStatus, Option<String>, Option<String>),
    /// Record an annotation already in the note (replace mode).
    UseExisting(ArchiveSnapshot),
    /// Resolve the target; `replacing` is the annotation a refresh swaps.
    Resolve {
        replacing: Option<ExistingAnnotation>,
    },
}

struct PlannedItem {
    candidate: ArchiveCandidate,
    target: String,
    plan: Plan,
}

struct NoteWork {
    path: String,
    text: String,
    frontmatter: Option<yaml_serde::Mapping>,
    items: Vec<PlannedItem>,
}

/// [`archive_web_links`] with an explicit profile and providers.
///
/// # Errors
///
/// As [`archive_web_links`].
#[allow(clippy::too_many_lines)]
pub fn archive_web_links_with(
    paths: &VaultPaths,
    request: &WebArchiveRequest,
    profile_name: &str,
    profile: &ArchiveProfile,
    providers: &[&dyn ArchiveProvider],
) -> Result<WebArchiveReport, AppError> {
    let mut profile = profile.clone();
    if let Some(record) = request.record {
        profile.record = record;
    }
    if let Some(mode) = request.mode {
        profile.mode = mode;
    }
    if let Some(max_urls) = request.max_urls {
        profile.max_urls = max_urls;
    }
    profile
        .validate(profile_name)
        .map_err(AppError::operation)?;
    let guard = permission_guard(paths, request)?;
    let now = chrono::Utc::now();
    let notes = selected_notes(paths, request, &guard, &profile)?;

    let mut skipped = Vec::new();
    let mut work = Vec::new();
    for path in &notes {
        let text = std::fs::read_to_string(paths.vault_root().join(path))
            .map_err(|error| AppError::operation(format!("failed to read {path}: {error}")))?;
        let scan = find_archive_candidates(&text, &profile);
        skipped.extend(scan.skipped.into_iter().map(|skip| ArchiveSkipped {
            path: path.clone(),
            line: skip.line,
            url: skip.url,
            reason: skip.reason,
            rule: skip.rule,
        }));
        let items = scan
            .candidates
            .into_iter()
            .filter(|candidate| {
                request.urls.is_empty()
                    || request
                        .urls
                        .iter()
                        .any(|prefix| candidate.url.starts_with(prefix.as_str()))
            })
            .map(|candidate| {
                let target = profile.substitute(&candidate.url);
                let plan = plan_item(
                    &candidate,
                    &target,
                    scan.frontmatter.as_ref(),
                    &profile,
                    request.recapture,
                    now,
                );
                PlannedItem {
                    candidate,
                    target,
                    plan,
                }
            })
            .collect::<Vec<_>>();
        if items.is_empty() {
            continue;
        }
        if items
            .iter()
            .any(|item| !matches!(item.plan, Plan::Done(..)))
        {
            guard.check_write_path(path).map_err(AppError::operation)?;
        }
        work.push(NoteWork {
            path: path.clone(),
            text,
            frontmatter: scan.frontmatter,
            items,
        });
    }

    let mut resolver = Resolver::new(providers, &profile, now);
    let mut files = Vec::new();
    let mut changed_paths = Vec::new();
    let mut planned_targets = BTreeSet::new();
    for note in &work {
        let targets = note
            .items
            .iter()
            .filter(|item| matches!(item.plan, Plan::Resolve { .. }))
            .map(|item| item.target.clone())
            .collect::<Vec<_>>();
        if request.dry_run {
            planned_targets.extend(targets);
        } else {
            resolver.resolve(&targets);
        }
        let (items, updated) = record_note(note, &profile, &resolver, request.dry_run, now)?;
        let mut report = ArchiveFileReport {
            path: note.path.clone(),
            items,
            changed: false,
            error: None,
        };
        if let Some(updated) = updated {
            let change = OrdinaryWriteChange {
                path: note.path.clone(),
                before: Some(note.text.clone()),
                after: Some(updated),
            };
            match apply_planned_note_write(
                paths,
                &PlannedNoteWrite::new(
                    std::slice::from_ref(&change),
                    request.permission_profile.as_deref(),
                )
                .dry_run(request.dry_run)
                .verbosity(Verbosity::Quiet)
                .rewrite_journal(),
            ) {
                Ok(_) => {
                    report.changed = true;
                    changed_paths.push(note.path.clone());
                }
                Err(error) => {
                    // The note changed since it was scanned (or cannot be
                    // written): nothing of it is recorded, and the next run
                    // plans it afresh.
                    report.error = Some(error.to_string());
                    for item in &mut report.items {
                        if item.status == ArchiveItemStatus::Recorded {
                            item.status = ArchiveItemStatus::Failed;
                            item.detail = Some("the note could not be written".to_string());
                        }
                    }
                }
            }
        }
        files.push(report);
    }

    let mut summary = WebArchiveSummary {
        notes: notes.len(),
        skipped: skipped.len(),
        urls: if request.dry_run {
            planned_targets.len()
        } else {
            resolver.outcomes.len()
        },
        ..WebArchiveSummary::default()
    };
    for item in files.iter().flat_map(|file| &file.items) {
        summary.links += 1;
        match item.status {
            ArchiveItemStatus::Planned => summary.planned += 1,
            ArchiveItemStatus::Recorded => summary.recorded += 1,
            ArchiveItemStatus::Current => summary.current += 1,
            ArchiveItemStatus::Stale => summary.stale += 1,
            ArchiveItemStatus::Mismatched
            | ArchiveItemStatus::Ambiguous
            | ArchiveItemStatus::Conflict => summary.review += 1,
            ArchiveItemStatus::Failed => summary.failed += 1,
            ArchiveItemStatus::Deferred => summary.deferred += 1,
        }
    }
    let providers = providers
        .iter()
        .map(|provider| ProviderReport {
            id: provider.id(),
            capabilities: provider.capabilities(),
            state: resolver
                .disabled
                .get(&provider.id())
                .copied()
                .unwrap_or(ProviderRunState::Available),
        })
        .collect();
    let urls = resolver
        .order
        .iter()
        .map(|url| resolver.outcomes[url].clone())
        .collect();
    Ok(WebArchiveReport {
        dry_run: request.dry_run,
        profile: profile_name.to_string(),
        mode: profile.mode,
        record: profile.record,
        summary,
        files,
        urls,
        providers,
        skipped,
        changed_paths,
    })
}

/// The Markdown notes selected by path or query among those the profile may
/// read and the archive profile does not exclude, sorted.
fn selected_notes(
    paths: &VaultPaths,
    request: &WebArchiveRequest,
    guard: &ProfilePermissionGuard,
    profile: &ArchiveProfile,
) -> Result<Vec<String>, AppError> {
    let has_query = request.query.is_some() || request.query_json.is_some();
    let mut named = Vec::new();
    for note in &request.notes {
        let path = note.trim_start_matches("./").to_string();
        if path.split('/').any(|part| part == "..") {
            return Err(AppError::operation(format!("{note} is outside the vault")));
        }
        if !paths.vault_root().join(&path).is_file() {
            return Err(AppError::operation(format!("note not found: {note}")));
        }
        guard.check_read_path(&path).map_err(AppError::operation)?;
        named.push(path);
    }
    let mut notes = if named.is_empty() || has_query {
        let filter = guard.read_filter();
        execute_export_query(
            paths,
            request.query.as_deref(),
            request.query_json.as_deref(),
            Some(&filter),
        )?
        .notes
        .into_iter()
        .map(|note| note.document_path)
        .collect::<Vec<_>>()
    } else {
        named.clone()
    };
    if !named.is_empty() && has_query {
        // Both given: the named notes the query also selects.
        notes.retain(|path| named.contains(path));
    }
    notes.retain(|path| {
        std::path::Path::new(path)
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
            && !profile.excludes_path(path)
    });
    notes.sort();
    notes.dedup();
    Ok(notes)
}

/// The recorded snapshots a candidate is compared with, and whether they
/// are an adjacent run of annotation links.
fn existing_for(
    candidate: &ArchiveCandidate,
    frontmatter: Option<&yaml_serde::Mapping>,
    profile: &ArchiveProfile,
) -> Result<(Vec<ExistingAnnotation>, bool), String> {
    if candidate.kind == ArchiveLinkKind::Property {
        let key = format!("archive_{}", candidate.property.as_deref().unwrap_or(""));
        return snapshot_list(frontmatter, &key).map(|list| (list, false));
    }
    if profile.record == ArchiveRecord::Frontmatter {
        return snapshot_list(frontmatter, &profile.frontmatter_key).map(|list| (list, false));
    }
    Ok((candidate.annotations.clone(), true))
}

fn snapshot_list(
    frontmatter: Option<&yaml_serde::Mapping>,
    key: &str,
) -> Result<Vec<ExistingAnnotation>, String> {
    if let Some(value) = frontmatter.and_then(|mapping| mapping.get(key)) {
        if !(value.is_string() || value.is_sequence() || value.is_null()) {
            return Err(format!("`{key}` is not a list of snapshot URLs"));
        }
    }
    frontmatter_snapshots(frontmatter, key)
        .into_iter()
        .map(|value| {
            parse_snapshot_url(&value)
                .map(|snapshot| ExistingAnnotation {
                    span: 0..0,
                    snapshot,
                })
                .ok_or_else(|| format!("`{key}` holds `{value}`, which is not an archive snapshot"))
        })
        .collect()
}

fn plan_item(
    candidate: &ArchiveCandidate,
    target: &str,
    frontmatter: Option<&yaml_serde::Mapping>,
    profile: &ArchiveProfile,
    refresh: bool,
    now: chrono::DateTime<chrono::Utc>,
) -> Plan {
    let body_replace =
        profile.record == ArchiveRecord::Replace && candidate.kind != ArchiveLinkKind::Property;
    if body_replace && candidate.url_span.is_none() {
        return Plan::Done(
            ArchiveItemStatus::Conflict,
            None,
            Some(match candidate.kind {
                ArchiveLinkKind::ReferenceLink => {
                    "replace mode cannot change a reference link's definition".to_string()
                }
                _ => "replace mode needs the destination spelled verbatim".to_string(),
            }),
        );
    }
    let (existing, adjacent) = match existing_for(candidate, frontmatter, profile) {
        Ok(existing) => existing,
        Err(detail) => return Plan::Done(ArchiveItemStatus::Conflict, None, Some(detail)),
    };
    let matching = existing
        .iter()
        .filter(|annotation| snapshot_matches(&annotation.snapshot, &candidate.url, &[target]))
        .cloned()
        .collect::<Vec<_>>();
    if matching.is_empty() {
        if adjacent && !existing.is_empty() {
            let shown = existing
                .iter()
                .filter_map(|annotation| annotation.snapshot.target.clone())
                .collect::<Vec<_>>();
            return Plan::Done(
                ArchiveItemStatus::Mismatched,
                existing
                    .first()
                    .map(|annotation| annotation.snapshot.url.clone()),
                Some(if shown.is_empty() {
                    "the annotation next to this link does not say which page it archived"
                        .to_string()
                } else {
                    format!(
                        "the annotation next to this link archived {}",
                        shown.join(", ")
                    )
                }),
            );
        }
        return Plan::Resolve { replacing: None };
    }
    let newest = matching
        .iter()
        .max_by(|left, right| left.snapshot.timestamp.cmp(&right.snapshot.timestamp))
        .expect("matching is not empty");
    let fresh = snapshot_is_fresh(
        newest.snapshot.timestamp.as_deref(),
        profile.freshness_days,
        now,
    );
    let stale_for_refresh = refresh && (profile.freshness_days == 0 || !fresh);
    if stale_for_refresh {
        if matching.len() > 1 {
            return Plan::Done(
                ArchiveItemStatus::Ambiguous,
                Some(newest.snapshot.url.clone()),
                Some(format!(
                    "{} recorded snapshots match; remove all but one to refresh",
                    matching.len()
                )),
            );
        }
        return Plan::Resolve {
            replacing: Some(newest.clone()),
        };
    }
    if body_replace {
        if matching.len() > 1 || matching.len() != existing.len() {
            return Plan::Done(
                ArchiveItemStatus::Ambiguous,
                Some(newest.snapshot.url.clone()),
                Some("several annotations follow this link; replace mode leaves them".to_string()),
            );
        }
        return Plan::UseExisting(newest.snapshot.clone());
    }
    if !fresh {
        return Plan::Done(
            ArchiveItemStatus::Stale,
            Some(newest.snapshot.url.clone()),
            Some(format!(
                "older than {} days; --recapture recaptures it",
                profile.freshness_days
            )),
        );
    }
    Plan::Done(
        ArchiveItemStatus::Current,
        Some(newest.snapshot.url.clone()),
        None,
    )
}

/// The annotation text for `snapshot`.
fn label(
    profile: &ArchiveProfile,
    snapshot: &ArchiveSnapshot,
    now: chrono::DateTime<chrono::Utc>,
) -> String {
    let date = snapshot
        .timestamp
        .as_deref()
        .and_then(|stamp| chrono::NaiveDateTime::parse_from_str(stamp, "%Y%m%d%H%M%S").ok())
        .unwrap_or_else(|| now.naive_utc());
    let mut formatted = String::new();
    if std::fmt::Write::write_fmt(
        &mut formatted,
        format_args!("{}", date.format(&profile.date_format)),
    )
    .is_err()
    {
        formatted = date.format("%Y-%m-%d").to_string();
    }
    let provider = snapshot
        .provider
        .map_or("Web Gyotaku", ArchiveProviderId::display_name);
    profile
        .link_text
        .replace("{date}", &formatted)
        .replace("{provider}", provider)
}

/// Each item's status and, when anything is recorded, the note's new text.
#[allow(clippy::too_many_lines)]
fn record_note(
    note: &NoteWork,
    profile: &ArchiveProfile,
    resolver: &Resolver<'_>,
    dry_run: bool,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<(Vec<ArchiveItem>, Option<String>), AppError> {
    let mut items = Vec::new();
    let mut edits: Vec<(std::ops::Range<usize>, String, String)> = Vec::new();
    // Frontmatter key to its new list of snapshot URLs, and whether a
    // single value stays a scalar.
    let mut frontmatter: BTreeMap<String, (Vec<String>, bool)> = BTreeMap::new();
    for item in &note.items {
        let candidate = &item.candidate;
        let mut report = ArchiveItem {
            line: candidate.line,
            kind: candidate.kind,
            url: candidate.url.clone(),
            target: (item.target != candidate.url).then(|| item.target.clone()),
            property: candidate.property.clone(),
            status: ArchiveItemStatus::Planned,
            snapshot: None,
            detail: None,
        };
        let (snapshot, replacing) = match &item.plan {
            Plan::Done(status, snapshot, detail) => {
                report.status = *status;
                report.snapshot.clone_from(snapshot);
                report.detail.clone_from(detail);
                items.push(report);
                continue;
            }
            Plan::UseExisting(snapshot) => (snapshot.clone(), None),
            Plan::Resolve { replacing } => {
                if dry_run {
                    report.detail = replacing
                        .as_ref()
                        .map(|annotation| format!("refreshes {}", annotation.snapshot.url));
                    items.push(report);
                    continue;
                }
                match resolver.outcomes.get(&item.target) {
                    Some(outcome) if outcome.status != ArchiveUrlStatus::Failed => {
                        let url = outcome.snapshot.clone().expect("a snapshot");
                        let snapshot = parse_snapshot_url(&url).unwrap_or(ArchiveSnapshot {
                            provider: outcome.provider,
                            url,
                            timestamp: None,
                            target: Some(item.target.clone()),
                        });
                        (snapshot, replacing.clone())
                    }
                    Some(outcome) => {
                        report.status = ArchiveItemStatus::Failed;
                        report.detail = outcome
                            .attempts
                            .last()
                            .and_then(|attempt| attempt.message.clone())
                            .or_else(|| Some("no snapshot found".to_string()));
                        items.push(report);
                        continue;
                    }
                    None => {
                        report.status = ArchiveItemStatus::Deferred;
                        report.detail = Some("over this run's URL budget".to_string());
                        items.push(report);
                        continue;
                    }
                }
            }
        };
        report.status = ArchiveItemStatus::Recorded;
        report.snapshot = Some(snapshot.url.clone());
        let key = if candidate.kind == ArchiveLinkKind::Property {
            Some((
                format!("archive_{}", candidate.property.as_deref().unwrap_or("")),
                candidate.property_list,
            ))
        } else if profile.record == ArchiveRecord::Frontmatter {
            Some((profile.frontmatter_key.clone(), true))
        } else {
            None
        };
        if let Some((key, list)) = key {
            let entry = frontmatter
                .entry(key.clone())
                .or_insert_with(|| (frontmatter_snapshots(note.frontmatter.as_ref(), &key), list));
            if let Some(old) = &replacing {
                entry.0.retain(|value| *value != old.snapshot.url);
            }
            if !entry.0.contains(&snapshot.url) {
                entry.0.push(snapshot.url.clone());
            }
            items.push(report);
            continue;
        }
        match profile.record {
            ArchiveRecord::Replace => {
                let url_span = candidate.url_span.clone().expect("planned with a span");
                let written = &note.text[url_span.clone()];
                let bracketed = url_span.start > 0
                    && note.text.as_bytes()[url_span.start - 1] == b'<'
                    && candidate.kind != ArchiveLinkKind::Autolink;
                let replacement = match candidate.kind {
                    ArchiveLinkKind::HtmlLink | ArchiveLinkKind::HtmlImage => {
                        snapshot.url.replace('&', "&amp;").replace('"', "&quot;")
                    }
                    ArchiveLinkKind::Link | ArchiveLinkKind::Image if !bracketed => {
                        vulcan_core::web_archive::markdown_destination(&snapshot.url)
                    }
                    _ => snapshot.url.clone(),
                };
                edits.push((url_span, written.to_string(), replacement));
                // Annotations of the same page after the link go: the link
                // now is the archive.
                let all_match = candidate.annotations.iter().all(|annotation| {
                    snapshot_matches(&annotation.snapshot, &candidate.url, &[&item.target])
                });
                if let Some(last) = candidate.annotations.last().filter(|_| all_match) {
                    let span = candidate.span.end..last.span.end;
                    edits.push((span.clone(), note.text[span].to_string(), String::new()));
                }
            }
            ArchiveRecord::Append | ArchiveRecord::Frontmatter => {
                let text = annotation_text(
                    candidate.kind,
                    &snapshot.url,
                    &label(profile, &snapshot, now),
                );
                if let Some(old) = replacing.filter(|old| !old.span.is_empty()) {
                    let written = note.text[old.span.clone()].to_string();
                    edits.push((old.span, written, text.trim_start().to_string()));
                } else {
                    edits.push((candidate.span.end..candidate.span.end, String::new(), text));
                }
            }
        }
        items.push(report);
    }
    if edits.is_empty() && frontmatter.is_empty() {
        return Ok((items, None));
    }
    let borrowed = edits
        .iter()
        .map(|(span, expected, replacement)| (span.clone(), expected.as_str(), replacement.clone()))
        .collect::<Vec<_>>();
    let mut updated = apply_archive_edits(&note.text, &borrowed)
        .map_err(|error| AppError::operation(format!("{}: {error}", note.path)))?;
    if !frontmatter.is_empty() {
        let changes = frontmatter
            .into_iter()
            .map(|(key, (values, list))| {
                let value = if values.len() == 1 && !list {
                    yaml_serde::Value::String(values[0].clone())
                } else {
                    yaml_serde::Value::Sequence(
                        values.into_iter().map(yaml_serde::Value::String).collect(),
                    )
                };
                (key, Some(value))
            })
            .collect::<Vec<_>>();
        updated = vulcan_core::refactor::patch_frontmatter_source(&updated, &note.path, &changes)
            .map_err(|error| AppError::operation(format!("{}: {error}", note.path)))?;
    }
    Ok((items, (updated != note.text).then_some(updated)))
}

/// Resolves distinct URLs against the providers, within the URL budget,
/// remembering every outcome for the rest of the run.
struct Resolver<'a> {
    providers: &'a [&'a dyn ArchiveProvider],
    profile: &'a ArchiveProfile,
    now: chrono::DateTime<chrono::Utc>,
    order: Vec<String>,
    outcomes: BTreeMap<String, ArchiveUrlOutcome>,
    disabled: BTreeMap<ArchiveProviderId, ProviderRunState>,
    /// The first retry waits this long, doubling after each attempt.
    retry_delay: Duration,
}

impl<'a> Resolver<'a> {
    fn new(
        providers: &'a [&'a dyn ArchiveProvider],
        profile: &'a ArchiveProfile,
        now: chrono::DateTime<chrono::Utc>,
    ) -> Self {
        Self {
            providers,
            profile,
            now,
            order: Vec::new(),
            outcomes: BTreeMap::new(),
            disabled: BTreeMap::new(),
            retry_delay: retry_delay(),
        }
    }

    /// Resolve the targets not resolved yet, as far as the budget allows.
    fn resolve(&mut self, targets: &[String]) {
        let mut pending = Vec::new();
        for target in targets {
            if self.outcomes.contains_key(target) || pending.contains(target) {
                continue;
            }
            if self.order.len() + pending.len() >= self.profile.max_urls {
                break;
            }
            pending.push(target.clone());
        }
        if pending.is_empty() {
            return;
        }
        let disabled = Mutex::new(std::mem::take(&mut self.disabled));
        let results: Vec<Mutex<Option<ArchiveUrlOutcome>>> =
            pending.iter().map(|_| Mutex::new(None)).collect();
        let next = AtomicUsize::new(0);
        let workers = self.profile.concurrency.clamp(1, pending.len());
        let this = &*self;
        std::thread::scope(|scope| {
            for _ in 0..workers {
                scope.spawn(|| loop {
                    let index = next.fetch_add(1, Ordering::SeqCst);
                    let Some(url) = pending.get(index) else {
                        break;
                    };
                    let outcome = this.resolve_one(url, &disabled);
                    *results[index].lock().expect("result slot") = Some(outcome);
                });
            }
        });
        self.disabled = disabled.into_inner().expect("disabled providers");
        for (url, slot) in pending.into_iter().zip(results) {
            let outcome = slot
                .into_inner()
                .expect("result slot")
                .expect("every URL is resolved");
            self.order.push(url.clone());
            self.outcomes.insert(url, outcome);
        }
    }

    #[allow(clippy::too_many_lines)]
    fn resolve_one(
        &self,
        url: &str,
        disabled: &Mutex<BTreeMap<ArchiveProviderId, ProviderRunState>>,
    ) -> ArchiveUrlOutcome {
        let mut attempts = Vec::new();
        let profile = self.profile;
        let capture_mode = profile.mode == ArchiveMode::Capture;
        for provider in self.providers {
            let id = provider.id();
            let capabilities = provider.capabilities();
            let off = disabled
                .lock()
                .expect("disabled providers")
                .get(&id)
                .copied();
            // With captures allowed and no freshness window, a capable
            // provider captures straight away; otherwise look first.
            let capture_first = capture_mode && capabilities.capture && profile.freshness_days == 0;
            if capabilities.lookup && !capture_first {
                if off == Some(ProviderRunState::RateLimited) {
                    attempts.push(skipped(id, ProviderOperation::Lookup));
                } else {
                    let (result, requests) = self.with_retries(*provider, |p| {
                        p.lookup(url)?
                            .map(|snapshot| Self::checked(url, snapshot))
                            .transpose()
                    });
                    match result {
                        Ok(Some(snapshot))
                            if !capture_mode
                                || !capabilities.capture
                                || snapshot_is_fresh(
                                    snapshot.timestamp.as_deref(),
                                    profile.freshness_days,
                                    self.now,
                                ) =>
                        {
                            attempts.push(attempt(
                                id,
                                ProviderOperation::Lookup,
                                AttemptOutcome::Snapshot,
                                None,
                                requests,
                            ));
                            return found(url, ArchiveUrlStatus::Found, id, snapshot, attempts);
                        }
                        Ok(Some(_)) => attempts.push(attempt(
                            id,
                            ProviderOperation::Lookup,
                            AttemptOutcome::Stale,
                            None,
                            requests,
                        )),
                        Ok(None) => attempts.push(attempt(
                            id,
                            ProviderOperation::Lookup,
                            AttemptOutcome::NotFound,
                            None,
                            requests,
                        )),
                        Err(error) => {
                            Self::note_failure(id, &error, disabled);
                            attempts.push(attempt(
                                id,
                                ProviderOperation::Lookup,
                                AttemptOutcome::Error,
                                Some(error),
                                requests,
                            ));
                        }
                    }
                }
            }
            if capture_mode && capabilities.capture {
                let off = disabled
                    .lock()
                    .expect("disabled providers")
                    .get(&id)
                    .copied();
                if off.is_some() {
                    attempts.push(skipped(id, ProviderOperation::Capture));
                    continue;
                }
                let (result, requests) =
                    self.with_retries(*provider, |p| Self::checked(url, p.capture(url)?));
                match result {
                    Ok(snapshot) => {
                        attempts.push(attempt(
                            id,
                            ProviderOperation::Capture,
                            AttemptOutcome::Snapshot,
                            None,
                            requests,
                        ));
                        return found(url, ArchiveUrlStatus::Captured, id, snapshot, attempts);
                    }
                    Err(error) => {
                        Self::note_failure(id, &error, disabled);
                        attempts.push(attempt(
                            id,
                            ProviderOperation::Capture,
                            AttemptOutcome::Error,
                            Some(error),
                            requests,
                        ));
                    }
                }
            }
        }
        ArchiveUrlOutcome {
            url: url.to_string(),
            status: ArchiveUrlStatus::Failed,
            provider: None,
            snapshot: None,
            attempts,
        }
    }

    /// A provider answer is only used when it archived the URL asked for.
    fn checked(url: &str, snapshot: ArchiveSnapshot) -> Result<ArchiveSnapshot, ProviderError> {
        match snapshot.target.as_deref() {
            Some(target) if !snapshot_matches(&snapshot, url, &[]) => Err(ProviderError::new(
                ProviderErrorKind::Malformed,
                format!("the provider answered with a snapshot of {target}"),
            )),
            _ => Ok(snapshot),
        }
    }

    fn with_retries<T>(
        &self,
        provider: &dyn ArchiveProvider,
        call: impl Fn(&dyn ArchiveProvider) -> Result<T, ProviderError>,
    ) -> (Result<T, ProviderError>, u32) {
        let mut requests = 0;
        loop {
            requests += 1;
            match call(provider) {
                Err(error) if error.kind.retryable() && requests <= provider.retries() => {
                    std::thread::sleep(self.retry_delay * 2_u32.saturating_pow(requests - 1));
                }
                result => return (result, requests),
            }
        }
    }

    fn note_failure(
        id: ArchiveProviderId,
        error: &ProviderError,
        disabled: &Mutex<BTreeMap<ArchiveProviderId, ProviderRunState>>,
    ) {
        let state = match error.kind {
            ProviderErrorKind::Auth => ProviderRunState::AuthFailed,
            ProviderErrorKind::RateLimited => ProviderRunState::RateLimited,
            _ => return,
        };
        disabled
            .lock()
            .expect("disabled providers")
            .entry(id)
            .or_insert(state);
    }
}

#[cfg(not(test))]
fn retry_delay() -> Duration {
    Duration::from_secs(2)
}

#[cfg(test)]
fn retry_delay() -> Duration {
    Duration::from_millis(1)
}

fn attempt(
    provider: ArchiveProviderId,
    operation: ProviderOperation,
    outcome: AttemptOutcome,
    error: Option<ProviderError>,
    requests: u32,
) -> ProviderAttempt {
    ProviderAttempt {
        provider,
        operation,
        outcome,
        error_kind: error.as_ref().map(|error| error.kind),
        message: error.map(|error| error.message),
        requests,
    }
}

fn skipped(provider: ArchiveProviderId, operation: ProviderOperation) -> ProviderAttempt {
    attempt(provider, operation, AttemptOutcome::SkippedForRun, None, 0)
}

fn found(
    url: &str,
    status: ArchiveUrlStatus,
    provider: ArchiveProviderId,
    snapshot: ArchiveSnapshot,
    attempts: Vec<ProviderAttempt>,
) -> ArchiveUrlOutcome {
    ArchiveUrlOutcome {
        url: url.to_string(),
        status,
        provider: Some(provider),
        snapshot: Some(snapshot.url),
        attempts,
    }
}

#[cfg(test)]
mod tests;
