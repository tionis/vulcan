//! Audience-safe publication (9.41).
//!
//! A publication (an export profile, an Outline profile, or an integration
//! route) may be bound to a permission profile with `permissions = "..."`.
//! It then runs as that audience: the profile bounds the selection, links,
//! embeds, backlinks, evaluated content, and attachments, and the profile's
//! `publication` rules gate the run before anything is written or sent.
//!
//! The gate reads the notes as they are on disk at publish time, after an
//! incremental scan, so edits made outside Vulcan (an editor, file sync, or a
//! pulled commit) are checked like any other.

use crate::export::{ExportLinkRecord, LinkRedaction};
use crate::AppError;
use serde::Serialize;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;
use vulcan_core::config::{PluginEvent, PublicationRulesConfig};
use vulcan_core::permissions::{PermissionFilter, PermissionGuard, ProfilePermissionGuard};
use vulcan_core::{QueryReport, VaultPaths};

/// The permission profile a publication runs as, resolved once per run.
#[derive(Debug, Clone)]
pub struct PublicationAudience {
    profile: String,
    bound_profile: Option<String>,
    guard: ProfilePermissionGuard,
    filter: PermissionFilter,
    rules: PublicationRulesConfig,
}

/// What a report shows about the audience a publication ran as.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PublicationAudienceSummary {
    /// The profile the run used: the bound profile, or a narrower one given
    /// with `--permissions`.
    pub profile: String,
    /// The profile the publication's configuration binds, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bound_profile: Option<String>,
    /// Whether the effective profile declares publication rules.
    pub gated: bool,
}

impl PublicationAudience {
    /// Resolve the audience for a publication bound to `bound` (from its
    /// configuration) when the caller selected `selected` (`--permissions`).
    ///
    /// Returns `None` when neither restricts anything, so unbound,
    /// unrestricted publications keep their behavior. A selection may narrow
    /// a bound profile but never widen it: when neither profile's read rules
    /// contain the other's, the run is refused. Profiles with policy hooks
    /// are refused, since a hook's decisions cannot be proved for every
    /// publication surface.
    ///
    /// Resolving refreshes the index with an incremental scan first, so
    /// selection, tags, and links reflect the files on disk.
    pub fn resolve(
        paths: &VaultPaths,
        bound: Option<&str>,
        selected: Option<&str>,
    ) -> Result<Option<Self>, AppError> {
        let bound = bound.map(str::trim).filter(|name| !name.is_empty());
        let bound_profile = bound
            .map(|name| vulcan_core::resolve_permission_profile(paths, Some(name)))
            .transpose()
            .map_err(AppError::operation)?;
        let selected_profile = selected
            .map(|name| vulcan_core::resolve_selected_permission_profile(paths, Some(name)))
            .transpose()
            .map_err(AppError::operation)?;

        let (effective, extra_rules) = match (bound_profile, selected_profile) {
            (None, None) => return Ok(None),
            (None, Some(selected)) => {
                if selected.grant.read.is_unrestricted() {
                    return Ok(None);
                }
                (selected, None)
            }
            (Some(bound), None) => (bound, None),
            (Some(bound), Some(selected)) => {
                if selected.grant.read.is_subset_of(&bound.grant.read) {
                    let rules = bound.profile.publication.clone();
                    (selected, rules)
                } else if bound.grant.read.is_subset_of(&selected.grant.read) {
                    (bound, None)
                } else {
                    return Err(AppError::operation(format!(
                        "`--permissions {}` would widen the publication's bound profile `{}`; pass a profile whose read rules lie within it",
                        selected.name, bound.name
                    )));
                }
            }
        };
        if effective.profile.policy_hook.is_some() {
            return Err(AppError::operation(format!(
                "permission profile `{}` has a policy hook; publications cannot run as a profile whose decisions they cannot prove for every published surface",
                effective.name
            )));
        }

        vulcan_core::scan_vault(paths, vulcan_core::ScanMode::Incremental)
            .map_err(AppError::operation)?;

        let mut rules = effective.profile.publication.clone().unwrap_or_default();
        if let Some(extra) = extra_rules {
            merge_rules(&mut rules, extra);
        }
        let guard = ProfilePermissionGuard::without_policy_hooks(paths, effective.clone());
        let base_filter = guard.read_filter();
        let readable = vulcan_core::properties::load_readable_note_paths(paths, &base_filter)
            .map_err(AppError::operation)?;
        Ok(Some(Self {
            profile: effective.name.clone(),
            bound_profile: bound.map(str::to_string),
            guard,
            filter: base_filter.with_readable_notes(readable),
            rules,
        }))
    }

    #[must_use]
    pub fn profile(&self) -> &str {
        &self.profile
    }

    /// The read filter for selection, links, and backlinks. Tag rules are
    /// resolved, so a path check agrees with listings.
    #[must_use]
    pub fn filter(&self) -> &PermissionFilter {
        &self.filter
    }

    /// The guard evaluated content (Dataview, Tasks, Bases, embeds) runs as.
    #[must_use]
    pub fn guard(&self) -> &ProfilePermissionGuard {
        &self.guard
    }

    #[must_use]
    pub fn rules(&self) -> &PublicationRulesConfig {
        &self.rules
    }

    /// Whether the audience may read the note at `path`.
    #[must_use]
    pub fn can_read(&self, path: &str) -> bool {
        self.filter.is_allowed(path)
    }

    #[must_use]
    pub fn summary(&self) -> PublicationAudienceSummary {
        PublicationAudienceSummary {
            profile: self.profile.clone(),
            bound_profile: self.bound_profile.clone(),
            gated: !self.rules.is_empty(),
        }
    }
}

fn merge_rules(target: &mut PublicationRulesConfig, extra: PublicationRulesConfig) {
    for tag in extra.require_tags {
        if !target.require_tags.contains(&tag) {
            target.require_tags.push(tag);
        }
    }
    for tag in extra.forbid_tags {
        if !target.forbid_tags.contains(&tag) {
            target.forbid_tags.push(tag);
        }
    }
    for callout in extra.forbid_callouts {
        if !target.forbid_callouts.contains(&callout) {
            target.forbid_callouts.push(callout);
        }
    }
    for rule in extra.forbid_queries {
        if !target.forbid_queries.contains(&rule) {
            target.forbid_queries.push(rule);
        }
    }
    target.forbid_comments |= extra.forbid_comments;
    target.embeds_within_selection |= extra.embeds_within_selection;
    target.links_within_selection |= extra.links_within_selection;
}

/// The paths a query selects that the audience cannot read: they are left
/// out of the publication and reported.
#[must_use]
pub fn hidden_selected_paths(
    unrestricted: &QueryReport,
    audience: &PublicationAudience,
) -> Vec<String> {
    unrestricted
        .notes
        .iter()
        .map(|note| note.document_path.clone())
        .filter(|path| !audience.can_read(path))
        .collect()
}

/// Replace every link in `content` whose Markdown target the audience cannot
/// read with `redaction`'s text; embeds of such notes are dropped. `links`
/// are the note's indexed links, whose offsets refer to `content` as it is on
/// disk. A link whose recorded text no longer matches the content refuses
/// the run rather than risk publishing it.
pub fn redact_unreadable_links(
    content: &str,
    links: &[&ExportLinkRecord],
    audience: &PublicationAudience,
    redaction: &LinkRedaction,
) -> Result<String, AppError> {
    let replacements = unreadable_link_replacements(content, links, audience, redaction)?;
    Ok(apply_link_replacements(content, replacements))
}

/// The replacements [`redact_unreadable_links`] makes, as byte ranges of
/// `content`, so a caller can combine them with its own.
///
/// # Errors
///
/// When a link is no longer where the index recorded it.
pub fn unreadable_link_replacements(
    content: &str,
    links: &[&ExportLinkRecord],
    audience: &PublicationAudience,
    redaction: &LinkRedaction,
) -> Result<Vec<LinkReplacement>, AppError> {
    let mut replacements = Vec::new();
    for link in links {
        let Some(target) = link.resolved_target_path.as_deref() else {
            continue;
        };
        if !is_markdown_path(target) || audience.can_read(target) {
            continue;
        }
        let (start, end) = link_span(content, link)?;
        replacements.push(LinkReplacement {
            start,
            end,
            text: redaction.replacement(link, str::to_string),
        });
    }
    Ok(replacements)
}

/// One link's byte range in its note and the text that takes its place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkReplacement {
    pub start: usize,
    pub end: usize,
    pub text: String,
}

/// The byte range `link` occupies in `content`.
///
/// # Errors
///
/// When the note changed since it was indexed.
pub fn link_span(content: &str, link: &ExportLinkRecord) -> Result<(usize, usize), AppError> {
    let start = usize::try_from(link.byte_offset).map_err(AppError::operation)?;
    let end = start.saturating_add(link.raw_text.len());
    if content.get(start..end) != Some(link.raw_text.as_str()) {
        return Err(AppError::operation(format!(
            "cannot rewrite a link in `{}` at byte {start}: the note changed since it was indexed; run `vulcan scan` and publish again",
            link.source_document_path
        )));
    }
    Ok((start, end))
}

/// `content` with each replacement applied; ranges must not overlap.
#[must_use]
pub fn apply_link_replacements(content: &str, mut replacements: Vec<LinkReplacement>) -> String {
    replacements.sort_by_key(|replacement| std::cmp::Reverse(replacement.start));
    let mut rewritten = content.to_string();
    for replacement in replacements {
        rewritten.replace_range(replacement.start..replacement.end, &replacement.text);
    }
    rewritten
}

fn is_markdown_path(path: &str) -> bool {
    Path::new(path)
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("md"))
}

/// One reason a note may not be published.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PublicationViolation {
    pub path: String,
    pub rule: PublicationRule,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PublicationRule {
    /// The audience cannot read the note.
    NotReadable,
    MissingRequiredTag,
    ForbiddenTag,
    ForbiddenCallout,
    /// A `forbid_queries` rule matches the note.
    ForbiddenQuery,
    Comment,
    EmbedOutsideSelection,
    LinkOutsideSelection,
    /// A raw URL to a document on the publication's remote.
    RemoteDocumentLink,
    /// The `on_pre_publish` plugin hook refused the run.
    PluginHook,
}

/// The gate's verdict over one selection.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct PublicationGateReport {
    pub violations: Vec<PublicationViolation>,
    /// Notes left out because the gate's violations were skipped.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub skipped: Vec<String>,
    /// Notes the query selected that the audience cannot read; they are
    /// never published.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub hidden_by_permissions: Vec<String>,
}

impl PublicationGateReport {
    #[must_use]
    pub fn passed(&self) -> bool {
        self.violations.is_empty()
    }

    /// The notes with at least one violation.
    #[must_use]
    pub fn violating_paths(&self) -> BTreeSet<String> {
        self.violations
            .iter()
            .map(|violation| violation.path.clone())
            .collect()
    }

    /// A one-paragraph refusal listing every violation.
    #[must_use]
    pub fn refusal_message(&self, profile: &str) -> String {
        let mut message = format!(
            "publication gate for permission profile `{profile}` refused {} note(s); nothing was published:",
            self.violating_paths().len()
        );
        for violation in &self.violations {
            let _ = write!(message, "\n  {}: {}", violation.path, violation.message);
        }
        message.push_str(
            "\nFix the notes, or rerun with --skip-violations to leave them out of this run.",
        );
        message
    }
}

/// The note a gate check reads: its path and its content on disk.
pub struct GateNote<'a> {
    pub path: &'a str,
    pub content: &'a str,
}

/// Inputs to [`check_publication_rules`] beyond the notes themselves.
#[derive(Default)]
pub struct GateContext<'a> {
    /// Every note in the publication, so embeds and links can be checked
    /// against it.
    pub selected: Option<&'a BTreeSet<String>>,
    /// The publication's indexed links (unfiltered), grouped by source note.
    pub links: Option<&'a BTreeMap<String, Vec<&'a ExportLinkRecord>>>,
    /// A remote's base URL: raw links to its documents are refused.
    pub remote_base_url: Option<&'a str>,
    /// The notes `forbid_queries` rules match, each with its refusals (see
    /// [`forbidden_query_matches`]).
    pub forbidden: Option<&'a BTreeMap<String, Vec<String>>>,
}

/// The notes each of `rules`' `forbid_queries` matches, mapped to the
/// refusal message of every rule that matches them. Queries run over the
/// whole vault, so what they match does not depend on the audience.
///
/// # Errors
///
/// When a query does not parse or cannot run.
pub fn forbidden_query_matches(
    paths: &VaultPaths,
    rules: &PublicationRulesConfig,
) -> Result<BTreeMap<String, Vec<String>>, AppError> {
    let mut forbidden = BTreeMap::<String, Vec<String>>::new();
    for rule in &rules.forbid_queries {
        let report = crate::export::execute_export_query(paths, Some(rule.query()), None, None)
            .map_err(|error| {
                AppError::operation(format!(
                    "publication rule forbid_queries `{}`: {error}",
                    rule.query()
                ))
            })?;
        let message = match rule.reason() {
            Some(reason) => format!("{reason} (forbid_queries `{}`)", rule.query()),
            None => format!("matches forbid_queries `{}`", rule.query()),
        };
        for note in report.notes {
            forbidden
                .entry(note.document_path)
                .or_default()
                .push(message.clone());
        }
    }
    Ok(forbidden)
}

/// Check `notes` against the audience's read rules and `rules`. Used by the
/// publication gate and, with every note a profile could publish, by
/// `doctor`.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn check_publication_rules(
    notes: &[GateNote<'_>],
    audience_can_read: &dyn Fn(&str) -> bool,
    rules: &PublicationRulesConfig,
    context: &GateContext<'_>,
    config: &vulcan_core::VaultConfig,
) -> Vec<PublicationViolation> {
    let mut violations = Vec::new();
    for note in notes {
        let mut push = |rule: PublicationRule, message: String| {
            violations.push(PublicationViolation {
                path: note.path.to_string(),
                rule,
                message,
            });
        };
        if !audience_can_read(note.path) {
            push(
                PublicationRule::NotReadable,
                "the bound permission profile cannot read this note".to_string(),
            );
        }
        let parsed = vulcan_core::parse_document(note.content, config);
        let tags = parsed
            .tags
            .iter()
            .map(|tag| tag.tag_text.trim_start_matches('#').to_string())
            .collect::<BTreeSet<_>>();
        if !rules.require_tags.is_empty()
            && !rules
                .require_tags
                .iter()
                .any(|required| tags.iter().any(|tag| tag_matches(required, tag)))
        {
            push(
                PublicationRule::MissingRequiredTag,
                format!(
                    "carries none of the required tags {}",
                    rules.require_tags.join(", ")
                ),
            );
        }
        for forbidden in &rules.forbid_tags {
            if let Some(tag) = tags.iter().find(|tag| tag_matches(forbidden, tag)) {
                push(
                    PublicationRule::ForbiddenTag,
                    format!("carries the forbidden tag {tag}"),
                );
            }
        }
        if !rules.forbid_callouts.is_empty() {
            for (line, callout) in callout_types(note.content) {
                if rules
                    .forbid_callouts
                    .iter()
                    .any(|forbidden| forbidden.eq_ignore_ascii_case(&callout))
                {
                    push(
                        PublicationRule::ForbiddenCallout,
                        format!("line {line}: a `[!{callout}]` callout"),
                    );
                }
            }
        }
        if let Some(messages) = context
            .forbidden
            .and_then(|forbidden| forbidden.get(note.path))
        {
            for message in messages {
                push(PublicationRule::ForbiddenQuery, message.clone());
            }
        }
        if rules.forbid_comments && !parsed.comment_regions.is_empty() {
            let line = line_of(note.content, parsed.comment_regions[0].start);
            push(
                PublicationRule::Comment,
                format!("line {line}: an Obsidian %%comment%%"),
            );
        }
        if let (Some(selected), Some(links)) = (context.selected, context.links) {
            for link in links.get(note.path).map_or(&[][..], Vec::as_slice) {
                let Some(target) = link.resolved_target_path.as_deref() else {
                    continue;
                };
                if !is_markdown_path(target) || selected.contains(target) {
                    continue;
                }
                let line = line_of(note.content, usize::try_from(link.byte_offset).unwrap_or(0));
                let is_embed = link.link_kind.eq_ignore_ascii_case("embed");
                if is_embed && rules.embeds_within_selection {
                    push(
                        PublicationRule::EmbedOutsideSelection,
                        format!("line {line}: embeds a note outside the publication"),
                    );
                } else if !is_embed && rules.links_within_selection {
                    push(
                        PublicationRule::LinkOutsideSelection,
                        format!(
                            "line {line}: links a note outside the publication; the link would be redacted"
                        ),
                    );
                }
            }
        }
        if let Some(base_url) = context.remote_base_url {
            if let Some(line) = remote_document_link_line(note.content, base_url) {
                push(
                    PublicationRule::RemoteDocumentLink,
                    format!(
                        "line {line}: a raw link to a document on {base_url}; link the note instead"
                    ),
                );
            }
        }
    }
    violations
}

/// Run the blocking `on_pre_publish` plugin hook over the selection. A
/// refusal becomes a violation of every selected note, so dry runs report it
/// and live runs stop.
#[must_use]
pub fn run_pre_publish_hook(
    paths: &VaultPaths,
    audience: &PublicationAudience,
    target: &str,
    profile: &str,
    selected: &[String],
    dry_run: bool,
) -> Vec<PublicationViolation> {
    let payload = json!({
        "kind": PluginEvent::OnPrePublish,
        "target": target,
        "profile": profile,
        "permissions": audience.profile(),
        "dry_run": dry_run,
        "notes": selected,
    });
    match crate::plugins::dispatch_plugin_event(
        paths,
        Some(audience.profile()),
        PluginEvent::OnPrePublish,
        &payload,
        vulcan_core::Verbosity::default(),
    ) {
        Ok(()) => Vec::new(),
        Err(error) => selected
            .iter()
            .map(|path| PublicationViolation {
                path: path.clone(),
                rule: PublicationRule::PluginHook,
                message: format!("on_pre_publish refused the publication: {error}"),
            })
            .collect(),
    }
}

/// Where a publication's notes come from: exactly one of a query DSL, a
/// JSON query, or a selection plan, as in its profile.
#[derive(Debug, Clone, Copy, Default)]
pub struct PublicationSource<'a> {
    pub query: Option<&'a str>,
    pub query_json: Option<&'a str>,
    pub selection: Option<&'a vulcan_core::SelectionPlan>,
}

/// What a gated publication runs over.
#[derive(Debug, Clone)]
pub struct GatedSelection {
    /// The notes to publish: selected, readable by the audience, and (with
    /// `skip_violations`) free of violations.
    pub report: QueryReport,
    pub gate: PublicationGateReport,
}

/// Options for [`gate_publication_selection`].
#[derive(Debug, Clone, Copy, Default)]
pub struct GateOptions<'a> {
    /// `outline`, `export`, or another publication kind, for the hook.
    pub target: &'a str,
    /// The publication profile's name, for the hook.
    pub profile: &'a str,
    /// Raw links to documents under this URL are refused.
    pub remote_base_url: Option<&'a str>,
    /// Leave violating notes out instead of refusing the run.
    pub skip_violations: bool,
    pub dry_run: bool,
}

/// Select a publication's notes as `audience` and run the publication gate
/// over them before anything is planned, written, or sent. The selection is
/// intersected with what the audience can read (notes it hides are reported,
/// never published); the gate then checks every selected note as it is on
/// disk against the profile's `publication` rules and the `on_pre_publish`
/// hook. With violations the run is refused unless `skip_violations` is set,
/// in which case the violating notes are left out and reported.
pub fn gate_publication_selection(
    paths: &VaultPaths,
    audience: &PublicationAudience,
    source: PublicationSource<'_>,
    options: GateOptions<'_>,
) -> Result<GatedSelection, AppError> {
    let mut report = crate::export::execute_export_selection(
        paths,
        source.query,
        source.query_json,
        source.selection,
        Some(audience.filter()),
    )?;
    let unrestricted = crate::export::execute_export_selection(
        paths,
        source.query,
        source.query_json,
        source.selection,
        None,
    )?;
    let mut gate = PublicationGateReport {
        hidden_by_permissions: hidden_selected_paths(&unrestricted, audience),
        ..PublicationGateReport::default()
    };
    let notes = crate::export::load_exported_notes(paths, &report)?;
    let links = crate::export::load_export_links(paths, &notes)?;
    let grouped = links_by_source(&links);
    let selected = notes
        .iter()
        .map(|note| note.note.document_path.clone())
        .collect::<BTreeSet<_>>();
    let gate_notes = notes
        .iter()
        .map(|note| GateNote {
            path: &note.note.document_path,
            content: &note.content,
        })
        .collect::<Vec<_>>();
    let config = vulcan_core::load_vault_config(paths).config;
    let forbidden = forbidden_query_matches(paths, audience.rules())?;
    let mut violations = check_publication_rules(
        &gate_notes,
        &|path| audience.can_read(path),
        audience.rules(),
        &GateContext {
            selected: Some(&selected),
            links: Some(&grouped),
            remote_base_url: options.remote_base_url,
            forbidden: Some(&forbidden),
        },
        &config,
    );
    violations.extend(run_pre_publish_hook(
        paths,
        audience,
        options.target,
        options.profile,
        &selected.iter().cloned().collect::<Vec<_>>(),
        options.dry_run,
    ));
    violations.sort_by(|left, right| {
        left.path
            .cmp(&right.path)
            .then(left.rule.cmp(&right.rule))
            .then(left.message.cmp(&right.message))
    });
    gate.violations = violations;
    if !gate.passed() {
        if !options.skip_violations {
            return Err(AppError::operation(
                gate.refusal_message(audience.profile()),
            ));
        }
        let violating = gate.violating_paths();
        report
            .notes
            .retain(|note| !violating.contains(&note.document_path));
        gate.skipped = violating.into_iter().collect();
    }
    Ok(GatedSelection { report, gate })
}

/// Check every note each permission profile's `publication` rules would
/// judge, for `doctor`. A profile with `require_tags` judges the notes that
/// carry one of them (whether or not it can read them, so an explicit note
/// that also carries an audience tag shows up); a profile without judges the
/// notes it can read. Notes selected by a publication bound to the profile
/// are judged too. Embeds and links are checked against that same set, so a
/// note embedding a note of a narrower audience is reported. Profiles with
/// policy hooks are skipped, as publications refuse them.
pub fn audience_diagnostics(
    paths: &VaultPaths,
) -> Result<Vec<vulcan_core::DoctorAudienceIssue>, AppError> {
    use vulcan_core::permissions::{PathPermission, PermissionGrant, ResourceSpecifier};

    let loaded = vulcan_core::config::load_permission_profiles(paths);
    let config = vulcan_core::load_vault_config(paths).config;
    let mut issues = Vec::new();
    let mut all_notes = None;
    for (name, profile) in &loaded.profiles {
        let Some(rules) = profile
            .publication
            .as_ref()
            .filter(|rules| !rules.is_empty())
        else {
            continue;
        };
        if profile.policy_hook.is_some() {
            continue;
        }
        let read = PermissionFilter::new(PermissionGrant::from_profile(profile).read);
        let readable = vulcan_core::properties::load_readable_note_paths(paths, &read)
            .map_err(AppError::operation)?;
        let mut judged = if rules.require_tags.is_empty() {
            readable.clone()
        } else {
            let tagged = PermissionFilter::new(PathPermission {
                allow: rules
                    .require_tags
                    .iter()
                    .map(|tag| ResourceSpecifier::Tag(tag.trim_start_matches('#').to_string()))
                    .collect(),
                deny: Vec::new(),
            });
            vulcan_core::properties::load_readable_note_paths(paths, &tagged)
                .map_err(AppError::operation)?
        };
        let readable_filter = read.with_readable_notes(readable.clone());
        for source in bound_publication_sources(&config, name) {
            let selected = crate::export::execute_export_selection(
                paths,
                source.query.as_deref(),
                source.query_json.as_deref(),
                source.selection.as_ref(),
                Some(&readable_filter),
            )?;
            judged.extend(selected.notes.into_iter().map(|note| note.document_path));
        }
        if judged.is_empty() {
            continue;
        }
        if all_notes.is_none() {
            all_notes = Some(crate::export::execute_export_query(paths, None, None, None)?.notes);
        }
        let notes = all_notes.as_deref().unwrap_or_default();
        let judged_notes = notes
            .iter()
            .filter(|note| judged.contains(&note.document_path))
            .cloned()
            .collect::<Vec<_>>();
        let links = crate::export::load_export_links_for_notes(paths, &judged_notes)?;
        let grouped = links_by_source(&links);
        let contents = judged_notes
            .iter()
            .filter_map(|note| {
                vulcan_core::paths::secure_read_to_string(
                    paths.vault_root(),
                    Path::new(&note.document_path),
                )
                .ok()
                .map(|content| (note.document_path.clone(), content))
            })
            .collect::<Vec<_>>();
        let gate_notes = contents
            .iter()
            .map(|(path, content)| GateNote { path, content })
            .collect::<Vec<_>>();
        let forbidden = forbidden_query_matches(paths, rules)?;
        let violations = check_publication_rules(
            &gate_notes,
            &|path| readable.contains(path),
            rules,
            &GateContext {
                selected: Some(&judged),
                links: Some(&grouped),
                remote_base_url: None,
                forbidden: Some(&forbidden),
            },
            &config,
        );
        issues.extend(violations.into_iter().map(|violation| {
            vulcan_core::DoctorAudienceIssue {
                profile: name.clone(),
                document_path: violation.path,
                rule: serde_json::to_value(violation.rule)
                    .ok()
                    .and_then(|value| value.as_str().map(str::to_string))
                    .unwrap_or_default(),
                message: violation.message,
            }
        }));
    }
    Ok(issues)
}

struct BoundSource {
    query: Option<String>,
    query_json: Option<String>,
    selection: Option<vulcan_core::SelectionPlan>,
}

/// The selections of every export and Outline profile bound to `profile`.
fn bound_publication_sources(config: &vulcan_core::VaultConfig, profile: &str) -> Vec<BoundSource> {
    let bound = |permissions: Option<&String>| {
        permissions.is_some_and(|permissions| permissions.trim() == profile)
    };
    let mut sources = config
        .export
        .profiles
        .values()
        .filter(|export| bound(export.permissions.as_ref()))
        .map(|export| BoundSource {
            query: export.query.clone(),
            query_json: export.query_json.clone(),
            selection: export.selection.clone(),
        })
        .collect::<Vec<_>>();
    let route_bound = config
        .integrations
        .routes
        .values()
        .filter(|route| bound(route.permissions.as_ref()))
        .map(|route| route.profile.clone())
        .collect::<BTreeSet<_>>();
    sources.extend(
        config
            .publish
            .outline
            .profiles
            .iter()
            .filter(|(name, outline)| {
                bound(outline.permissions.as_ref()) || route_bound.contains(*name)
            })
            .map(|(_, outline)| BoundSource {
                query: outline.query.clone(),
                query_json: outline.query_json.clone(),
                selection: outline.selection.clone(),
            }),
    );
    sources
}

/// Group links by their source note.
#[must_use]
pub fn links_by_source(links: &[ExportLinkRecord]) -> BTreeMap<String, Vec<&ExportLinkRecord>> {
    let mut grouped = BTreeMap::<String, Vec<&ExportLinkRecord>>::new();
    for link in links {
        grouped
            .entry(link.source_document_path.clone())
            .or_default()
            .push(link);
    }
    grouped
}

fn tag_matches(expected: &str, candidate: &str) -> bool {
    let expected = expected.trim_start_matches('#');
    let candidate = candidate.trim_start_matches('#');
    candidate.eq_ignore_ascii_case(expected)
        || candidate
            .to_ascii_lowercase()
            .starts_with(&format!("{}/", expected.to_ascii_lowercase()))
}

fn line_of(content: &str, offset: usize) -> usize {
    content
        .get(..offset.min(content.len()))
        .map_or(1, |prefix| prefix.matches('\n').count() + 1)
}

/// The type and line of every callout (`> [!type]`) outside fenced code.
fn callout_types(content: &str) -> Vec<(usize, String)> {
    let mut found = Vec::new();
    let mut fence: Option<String> = None;
    for (index, line) in content.lines().enumerate() {
        let trimmed = line.trim_start();
        if let Some(marker) = fence.as_deref() {
            if trimmed.starts_with(marker) {
                fence = None;
            }
            continue;
        }
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            fence = Some(trimmed[..3].to_string());
            continue;
        }
        let mut rest = trimmed;
        let mut quoted = false;
        while let Some(stripped) = rest.strip_prefix('>') {
            rest = stripped.trim_start();
            quoted = true;
        }
        if !quoted {
            continue;
        }
        let Some(body) = rest.strip_prefix("[!") else {
            continue;
        };
        let Some(end) = body.find(']') else {
            continue;
        };
        let kind = body[..end].trim();
        if !kind.is_empty() {
            found.push((index + 1, kind.to_string()));
        }
    }
    found
}

fn remote_document_link_line(content: &str, base_url: &str) -> Option<usize> {
    let base = base_url.trim_end_matches('/');
    if base.is_empty() {
        return None;
    }
    let needle = format!("{base}/doc/");
    content.find(&needle).map(|offset| line_of(content, offset))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules() -> PublicationRulesConfig {
        PublicationRulesConfig {
            require_tags: vec!["audience/players".to_string()],
            forbid_tags: vec!["rating/explicit".to_string(), "audience/gm".to_string()],
            forbid_callouts: vec!["gm".to_string(), "secret".to_string()],
            forbid_comments: true,
            embeds_within_selection: true,
            links_within_selection: false,
            forbid_queries: Vec::new(),
        }
    }

    fn check(path: &str, content: &str) -> Vec<PublicationRule> {
        let config = vulcan_core::VaultConfig::default();
        check_publication_rules(
            &[GateNote { path, content }],
            &|_| true,
            &rules(),
            &GateContext {
                remote_base_url: Some("https://wiki.example.org/"),
                ..GateContext::default()
            },
            &config,
        )
        .into_iter()
        .map(|violation| violation.rule)
        .collect()
    }

    #[test]
    fn gate_reads_flow_block_inline_and_nested_tags() {
        assert!(check("a.md", "---\ntags: [audience/players]\n---\nBody\n").is_empty());
        assert!(check("a.md", "---\ntags:\n  - audience/players\n---\nBody\n").is_empty());
        assert!(check("a.md", "Body #audience/players\n").is_empty());
        assert!(check("a.md", "---\ntags: [audience/players/shadowrun]\n---\n").is_empty());
        assert_eq!(
            check("a.md", "---\ntags: [audience/gm]\n---\n"),
            vec![
                PublicationRule::MissingRequiredTag,
                PublicationRule::ForbiddenTag
            ]
        );
        assert_eq!(
            check(
                "a.md",
                "---\ntags:\n  - audience/players\n  - rating/explicit\n---\n"
            ),
            vec![PublicationRule::ForbiddenTag]
        );
    }

    #[test]
    fn gate_flags_gm_callouts_comments_and_remote_document_links() {
        let tagged = "---\ntags: [audience/players]\n---\n";
        assert_eq!(
            check("a.md", &format!("{tagged}> [!GM]- Secret\n> hidden\n")),
            vec![PublicationRule::ForbiddenCallout]
        );
        assert!(check("a.md", &format!("{tagged}```\n> [!gm]\n```\n")).is_empty());
        assert!(check("a.md", &format!("{tagged}> [!note] fine\n")).is_empty());
        assert_eq!(
            check("a.md", &format!("{tagged}Text %%not for players%%\n")),
            vec![PublicationRule::Comment]
        );
        assert_eq!(
            check(
                "a.md",
                &format!("{tagged}See [it](https://wiki.example.org/doc/secret-abc123)\n")
            ),
            vec![PublicationRule::RemoteDocumentLink]
        );
    }

    #[test]
    fn gate_flags_embeds_and_links_outside_the_selection() {
        let config = vulcan_core::VaultConfig::default();
        let record = |kind: &str, target: &str| ExportLinkRecord {
            source_document_path: "a.md".to_string(),
            raw_text: format!("[[{target}]]"),
            link_kind: kind.to_string(),
            display_text: None,
            target_path_candidate: Some(target.to_string()),
            target_heading: None,
            target_block: None,
            resolved_target_path: Some(format!("{target}.md")),
            origin_context: "body".to_string(),
            byte_offset: 0,
            resolved_target_extension: Some("md".to_string()),
        };
        let links = [
            record("embed", "gm"),
            record("wikilink", "other"),
            record("embed", "b"),
        ];
        let grouped = links_by_source(&links);
        let selected = BTreeSet::from(["a.md".to_string(), "b.md".to_string()]);
        let rules = PublicationRulesConfig {
            embeds_within_selection: true,
            links_within_selection: true,
            ..PublicationRulesConfig::default()
        };
        let violations = check_publication_rules(
            &[GateNote {
                path: "a.md",
                content: "body",
            }],
            &|_| true,
            &rules,
            &GateContext {
                selected: Some(&selected),
                links: Some(&grouped),
                remote_base_url: None,
                forbidden: None,
            },
            &config,
        );
        assert_eq!(
            violations
                .iter()
                .map(|violation| violation.rule)
                .collect::<Vec<_>>(),
            vec![
                PublicationRule::EmbedOutsideSelection,
                PublicationRule::LinkOutsideSelection
            ]
        );
    }

    #[test]
    fn gate_reports_unreadable_notes() {
        let config = vulcan_core::VaultConfig::default();
        let violations = check_publication_rules(
            &[GateNote {
                path: "gm.md",
                content: "---\ntags: [audience/players]\n---\n",
            }],
            &|_| false,
            &PublicationRulesConfig::default(),
            &GateContext::default(),
            &config,
        );
        assert_eq!(violations.len(), 1);
        assert_eq!(violations[0].rule, PublicationRule::NotReadable);
    }
}
