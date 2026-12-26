//! Human output for `publish outline` and `pull outline` reports (and the
//! route runs that wrap them). JSON output is the reports themselves.

use crate::AnsiPalette;
use std::fmt::Write as _;
use vulcan_app::publication::{PublicationAudienceSummary, PublicationGateReport};
use vulcan_core::Verbosity;

fn plural(count: usize, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

/// Who a publication ran as and what its gate left out.
pub(crate) fn render_audience(
    out: &mut String,
    permissions: &PublicationAudienceSummary,
    gate: Option<&PublicationGateReport>,
    verbosity: Verbosity,
    palette: AnsiPalette,
) {
    let profile = palette.bold(&permissions.profile);
    match permissions.bound_profile.as_deref() {
        Some(bound) if bound != permissions.profile => {
            let _ = writeln!(
                out,
                "Audience: permission profile {profile}, narrowed from the bound profile `{bound}`."
            );
        }
        Some(_) => {
            let _ = writeln!(
                out,
                "Audience: permission profile {profile}, bound to this publication."
            );
        }
        None => {
            let _ = writeln!(out, "Audience: permission profile {profile}.");
        }
    }
    let Some(gate) = gate else {
        return;
    };
    if !gate.hidden_by_permissions.is_empty() {
        let count = gate.hidden_by_permissions.len();
        if verbosity.is_verbose() {
            let _ = writeln!(
                out,
                "{} hidden from this audience and never published:",
                plural(count, "selected note is", "selected notes are")
            );
            for path in &gate.hidden_by_permissions {
                let _ = writeln!(out, "  {}", palette.dim(path));
            }
        } else {
            let _ = writeln!(
                out,
                "{} hidden from this audience and never published (-v lists them).",
                plural(count, "selected note is", "selected notes are")
            );
        }
    }
    if !gate.violations.is_empty() {
        let _ = writeln!(out, "Left out by the publication gate:");
        for violation in &gate.violations {
            let _ = writeln!(
                out,
                "  {}  {}",
                palette.yellow(&violation.path),
                violation.message
            );
        }
    }
}

#[cfg(feature = "web")]
mod reports {
    use super::{plural, render_audience};
    use crate::output::{render_table_for, Cell};
    use crate::{AnsiPalette, OutputFormat};
    use std::fmt::Write as _;
    use vulcan_app::publish::outline::{
        OutlineConflictDetail, OutlineConflictField, OutlineConflictKind, OutlineConflictSide,
        OutlineConflictSideState, OutlinePublishActionKind, OutlinePublishReport,
    };
    use vulcan_app::pull::outline::{OutlinePullActionKind, OutlinePullReport};
    use vulcan_core::Verbosity;

    /// "a", "a and b", "a, b and c".
    fn join_and(parts: &[String]) -> String {
        match parts {
            [] => String::new(),
            [one] => one.clone(),
            [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
        }
    }

    fn quote_path(path: &str) -> String {
        if path
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || "/._-".contains(character))
        {
            path.to_string()
        } else {
            format!("'{}'", path.replace('\'', r"'\''"))
        }
    }

    fn publish_kind_label(kind: OutlinePublishActionKind) -> &'static str {
        match kind {
            OutlinePublishActionKind::Create => "create",
            OutlinePublishActionKind::Update => "update",
            OutlinePublishActionKind::Move => "move",
            OutlinePublishActionKind::UpdateAndMove => "update, move",
            OutlinePublishActionKind::UploadAttachment => "upload",
            OutlinePublishActionKind::Archive => "archive",
            OutlinePublishActionKind::AdoptRemoteResult => "adopt remote",
            OutlinePublishActionKind::Conflict => "conflict",
            OutlinePublishActionKind::Unchanged => "unchanged",
        }
    }

    fn side_summary(side: &OutlineConflictSide) -> String {
        match side.state {
            OutlineConflictSideState::Unchanged => "nothing".to_string(),
            OutlineConflictSideState::Missing => "the document is missing".to_string(),
            OutlineConflictSideState::Removed => "the note was removed".to_string(),
            OutlineConflictSideState::Changed => join_and(
                &side
                    .changed_fields
                    .iter()
                    .map(|field| {
                        match field {
                            OutlineConflictField::Content => "content",
                            OutlineConflictField::Title => "title",
                            OutlineConflictField::Parent => "place",
                        }
                        .to_string()
                    })
                    .collect::<Vec<_>>(),
            ),
        }
    }

    fn render_publish_conflict(
        out: &mut String,
        path: &str,
        reason: &str,
        conflict: Option<&OutlineConflictDetail>,
        palette: AnsiPalette,
    ) {
        let _ = writeln!(out, "  {}", palette.yellow(path));
        match conflict {
            Some(detail) if detail.kind == OutlineConflictKind::UnmanagedRemoteDuplicate => {
                let _ = writeln!(out, "    {reason}.");
                let _ = writeln!(
                    out,
                    "    Adopt it with --adopt-unmanaged, or create a second document with --overwrite-conflict {}.",
                    quote_path(path)
                );
            }
            Some(detail) => {
                let _ = writeln!(
                    out,
                    "    Since the last publish, Outline changed {}; the vault changed {}.",
                    side_summary(&detail.remote),
                    side_summary(&detail.local)
                );
                let _ = writeln!(
                    out,
                    "    Review it in Outline, then replace it with --overwrite-conflict {}.",
                    quote_path(path)
                );
            }
            None => {
                let _ = writeln!(out, "    {reason}.");
            }
        }
    }

    #[derive(Default)]
    struct PublishCounts {
        created: usize,
        updated: usize,
        moved: usize,
        updated_and_moved: usize,
        uploaded: usize,
        archived: usize,
        adopted_remote: usize,
        unchanged: usize,
        conflicts: usize,
    }

    fn count_publish_actions(report: &OutlinePublishReport) -> PublishCounts {
        let mut counts = PublishCounts::default();
        for action in &report.plan.actions {
            match action.kind {
                OutlinePublishActionKind::Create => counts.created += 1,
                OutlinePublishActionKind::Update => counts.updated += 1,
                OutlinePublishActionKind::Move => counts.moved += 1,
                OutlinePublishActionKind::UpdateAndMove => counts.updated_and_moved += 1,
                OutlinePublishActionKind::UploadAttachment => counts.uploaded += 1,
                OutlinePublishActionKind::Archive => counts.archived += 1,
                OutlinePublishActionKind::AdoptRemoteResult => counts.adopted_remote += 1,
                OutlinePublishActionKind::Unchanged => counts.unchanged += 1,
                OutlinePublishActionKind::Conflict => counts.conflicts += 1,
            }
        }
        counts
    }

    /// "create 1, update 3 and archive 1", in the given tense.
    fn publish_changes(counts: &PublishCounts, past: bool) -> Vec<String> {
        let verb = |present: &str, past_tense: &str| {
            if past {
                past_tense.to_string()
            } else {
                present.to_string()
            }
        };
        let mut parts = Vec::new();
        for (count, present, past_tense, noun) in [
            (counts.created, "create", "created", ""),
            (counts.updated, "update", "updated", ""),
            (counts.moved, "move", "moved", ""),
            (
                counts.updated_and_moved,
                "update and move",
                "updated and moved",
                "",
            ),
            (counts.archived, "archive", "archived", ""),
            (counts.uploaded, "upload", "uploaded", " attachment"),
            (counts.adopted_remote, "adopt", "adopted", " remote result"),
        ] {
            if count > 0 {
                let noun = if noun.is_empty() {
                    String::new()
                } else if count == 1 {
                    noun.to_string()
                } else {
                    format!("{noun}s")
                };
                parts.push(format!("{} {count}{noun}", verb(present, past_tense)));
            }
        }
        parts
    }

    pub(crate) fn render_publish_report(
        report: &OutlinePublishReport,
        output: OutputFormat,
        verbosity: Verbosity,
        palette: AnsiPalette,
    ) -> String {
        let mut out = String::new();
        if report.dry_run {
            let _ = writeln!(
                out,
                "{}",
                palette.bold("Dry run: nothing in Outline or the mapping state changes.")
            );
        }
        if let Some(permissions) = &report.permissions {
            render_audience(
                &mut out,
                permissions,
                report.gate.as_ref(),
                verbosity,
                palette,
            );
        }
        let rows = publish_rows(report, verbosity, palette);
        if !rows.is_empty() {
            out.push('\n');
            render_table_for(
                output,
                &mut out,
                &["ACTION", "NOTE", "DETAIL"],
                &rows,
                palette,
            );
        }
        let conflicts = report
            .plan
            .actions
            .iter()
            .filter(|action| action.kind == OutlinePublishActionKind::Conflict)
            .collect::<Vec<_>>();
        if !conflicts.is_empty() {
            let _ = writeln!(out, "\n{}:", palette.yellow("Conflicts"));
            for action in &conflicts {
                render_publish_conflict(
                    &mut out,
                    action.source_path.as_deref().unwrap_or("-"),
                    &action.reason,
                    action.conflict.as_ref(),
                    palette,
                );
            }
        }
        render_publish_summary(&mut out, report);
        out
    }

    fn publish_rows(
        report: &OutlinePublishReport,
        verbosity: Verbosity,
        palette: AnsiPalette,
    ) -> Vec<Vec<Cell>> {
        let mut rows = Vec::new();
        for adopted in &report.adopted_unmanaged_documents {
            let detail = if adopted.attachments.is_empty() {
                adopted.remote_document_id.clone()
            } else {
                format!(
                    "{}, reusing {}",
                    adopted.remote_document_id,
                    plural(adopted.attachments.len(), "attachment", "attachments")
                )
            };
            rows.push(vec![
                Cell::styled("adopt", |text| palette.cyan(text)),
                Cell::plain(adopted.source_path.as_str()),
                Cell::styled(detail, |text| palette.dim(text)),
            ]);
        }
        for action in &report.plan.actions {
            match action.kind {
                OutlinePublishActionKind::Conflict => continue,
                OutlinePublishActionKind::Unchanged if !verbosity.is_verbose() => continue,
                _ => {}
            }
            let detail = match (&action.title, &action.remote_title) {
                (Some(title), Some(remote_title)) => {
                    format!("renamed {remote_title:?} -> {title:?}")
                }
                _ if verbosity.is_verbose() => action.reason.clone(),
                _ => String::new(),
            };
            let label = publish_kind_label(action.kind);
            rows.push(vec![
                match action.kind {
                    OutlinePublishActionKind::Create => {
                        Cell::styled(label, |text| palette.green(text))
                    }
                    OutlinePublishActionKind::Archive => {
                        Cell::styled(label, |text| palette.yellow(text))
                    }
                    OutlinePublishActionKind::Unchanged => {
                        Cell::styled(label, |text| palette.dim(text))
                    }
                    _ => Cell::styled(label, |text| palette.cyan(text)),
                },
                Cell::plain(action.source_path.as_deref().unwrap_or("-")),
                Cell::plain(detail),
            ]);
        }
        rows
    }

    /// How a run went, in one sentence without its full stop: "Dry run: would
    /// create 1; 3 unchanged", "Pulled: updated 2; 5 unchanged", "Nothing to
    /// publish; 3 documents up to date", or "Stopped before changing anything".
    fn summary_sentence(
        dry_run: bool,
        applied: bool,
        changes: &[String],
        unchanged: usize,
        nouns: (&str, &str),
        (nothing_to, done): (&str, &str),
    ) -> String {
        let up_to_date = plural(unchanged, nouns.0, nouns.1);
        match (dry_run, applied, changes.is_empty()) {
            (true, _, true) => format!("Dry run: nothing to {nothing_to}; {up_to_date} up to date"),
            (true, _, false) => format!(
                "Dry run: would {}; {unchanged} unchanged",
                join_and(changes)
            ),
            (false, true, true) => format!("Nothing to {nothing_to}; {up_to_date} up to date"),
            (false, true, false) => format!("{done}: {}; {unchanged} unchanged", join_and(changes)),
            (false, false, _) => "Stopped before changing anything".to_string(),
        }
    }

    fn render_publish_summary(out: &mut String, report: &OutlinePublishReport) {
        let counts = count_publish_actions(report);
        let applied = report.applied && !report.dry_run;
        let changes = publish_changes(&counts, applied);
        let mut summary = if counts.conflicts > 0 && changes.is_empty() && counts.unchanged == 0 {
            if report.dry_run {
                "Dry run"
            } else {
                "Stopped before changing anything"
            }
            .to_string()
        } else {
            summary_sentence(
                report.dry_run,
                applied,
                &changes,
                counts.unchanged,
                ("document", "documents"),
                ("publish", "Published"),
            )
        };
        if counts.conflicts > 0 {
            let separator = if summary == "Dry run" { ": " } else { "; " };
            let _ = write!(
                summary,
                "{separator}{} to resolve first",
                plural(counts.conflicts, "conflict", "conflicts")
            );
        }
        if report.plan.overwritten_conflicts > 0 {
            let _ = write!(
                summary,
                "; {} overwritten as asked",
                plural(report.plan.overwritten_conflicts, "conflict", "conflicts")
            );
        }
        let _ = writeln!(out, "\n{summary}.");
        if report.adopted_pull_bindings > 0 {
            let _ = writeln!(
                out,
                "Adopted {} from earlier pulls.",
                plural(
                    report.adopted_pull_bindings,
                    "pulled document",
                    "pulled documents"
                )
            );
        }
        if let Some(shared) = &report.shared_bindings {
            render_shared_bindings(out, shared, "publish the same documents");
        }
        let unmanaged = report.plan.unmanaged_remote_documents;
        if unmanaged > 0 {
            let verb = if unmanaged == 1 { "is" } else { "are" };
            let _ = writeln!(
                out,
                "{} in the collection {verb} not managed by this profile and {verb} left alone.",
                plural(unmanaged, "document", "documents"),
            );
        }
    }

    fn pull_kind_label(kind: OutlinePullActionKind) -> &'static str {
        match kind {
            OutlinePullActionKind::Create => "create",
            OutlinePullActionKind::Update => "update",
            OutlinePullActionKind::Move => "move",
            OutlinePullActionKind::Unchanged => "unchanged",
            OutlinePullActionKind::Conflict => "conflict",
            OutlinePullActionKind::WriteConflictMarkers => "conflict markers",
            OutlinePullActionKind::AutoMerge => "merge",
            OutlinePullActionKind::RemoteMissing => "missing in Outline",
            OutlinePullActionKind::ArchiveMissing => "archive",
            OutlinePullActionKind::DeleteMissing => "delete",
            OutlinePullActionKind::OutOfScope => "out of scope",
            OutlinePullActionKind::StaleAttachment => "stale attachment",
            OutlinePullActionKind::ArchiveStaleAttachment => "archive attachment",
            OutlinePullActionKind::DeleteStaleAttachment => "delete attachment",
        }
    }

    pub(crate) fn render_pull_report(
        report: &OutlinePullReport,
        output: OutputFormat,
        verbosity: Verbosity,
        palette: AnsiPalette,
    ) -> String {
        let mut out = String::new();
        if report.dry_run {
            let _ = writeln!(
                out,
                "{}",
                palette.bold("Dry run: nothing in the vault or the pull state changes.")
            );
        }
        let rows = pull_rows(report, verbosity, palette);
        if !rows.is_empty() {
            out.push('\n');
            render_table_for(
                output,
                &mut out,
                &["ACTION", "NOTE", "DETAIL"],
                &rows,
                palette,
            );
        }
        for diagnostic in &report.diagnostics {
            let _ = writeln!(
                out,
                "{}: Outline document `{}`: {}",
                palette.yellow("warning"),
                diagnostic.remote_document_id,
                diagnostic.message
            );
        }
        let past = report.applied && !report.dry_run;
        let mut summary = summary_sentence(
            report.dry_run,
            past,
            &pull_changes(report, past),
            report.unchanged,
            ("note", "notes"),
            ("pull", "Pulled"),
        );
        if report.conflicts > 0 {
            let _ = write!(
                summary,
                "; {} to resolve first",
                plural(report.conflicts, "conflict", "conflicts")
            );
        }
        let _ = writeln!(out, "\n{summary}.");
        render_pull_notes(&mut out, report, verbosity);
        out
    }

    fn pull_rows(
        report: &OutlinePullReport,
        verbosity: Verbosity,
        palette: AnsiPalette,
    ) -> Vec<Vec<Cell>> {
        report
            .actions
            .iter()
            .filter(|action| {
                verbosity.is_verbose()
                    || !matches!(
                        action.kind,
                        OutlinePullActionKind::Unchanged | OutlinePullActionKind::OutOfScope
                    )
            })
            .map(|action| {
                let detail = match (action.kind, action.source_local_path.as_deref()) {
                    (OutlinePullActionKind::Move, Some(source)) => format!("from {source}"),
                    (OutlinePullActionKind::Conflict | OutlinePullActionKind::RemoteMissing, _) => {
                        action.reason.clone()
                    }
                    _ if verbosity.is_verbose() => action.reason.clone(),
                    _ => String::new(),
                };
                let label = pull_kind_label(action.kind);
                vec![
                    match action.kind {
                        OutlinePullActionKind::Create => {
                            Cell::styled(label, |text| palette.green(text))
                        }
                        OutlinePullActionKind::Conflict
                        | OutlinePullActionKind::WriteConflictMarkers
                        | OutlinePullActionKind::DeleteMissing
                        | OutlinePullActionKind::DeleteStaleAttachment => {
                            Cell::styled(label, |text| palette.yellow(text))
                        }
                        OutlinePullActionKind::Unchanged | OutlinePullActionKind::OutOfScope => {
                            Cell::styled(label, |text| palette.dim(text))
                        }
                        _ => Cell::styled(label, |text| palette.cyan(text)),
                    },
                    Cell::plain(action.local_path.as_str()),
                    Cell::plain(detail),
                ]
            })
            .collect()
    }

    /// What a pull changes or would change, in the given tense.
    fn pull_changes(report: &OutlinePullReport, past: bool) -> Vec<String> {
        let tense = |present: &'static str, past_tense: &'static str| {
            if past {
                past_tense
            } else {
                present
            }
        };
        let mut changes = Vec::new();
        for (count, present, past_tense) in [
            (report.created, "create", "created"),
            (report.updated, "update", "updated"),
            (report.moved, "move", "moved"),
            (report.auto_merged, "merge", "merged"),
            (
                report.conflict_markers_written,
                "write conflict markers into",
                "wrote conflict markers into",
            ),
            (report.archived_missing, "archive", "archived"),
            (report.deleted_missing, "delete", "deleted"),
        ] {
            if count > 0 {
                changes.push(format!("{} {count}", tense(present, past_tense)));
            }
        }
        let downloads = if past {
            report.attachments_downloaded
        } else {
            report.attachments_planned
        };
        if downloads > 0 {
            changes.push(format!(
                "{} {}",
                tense("download", "downloaded"),
                plural(downloads, "attachment", "attachments")
            ));
        }
        for (count, present, past_tense) in [
            (report.archived_stale_attachments, "archive", "archived"),
            (report.deleted_stale_attachments, "delete", "deleted"),
        ] {
            if count > 0 {
                changes.push(format!(
                    "{} {}",
                    tense(present, past_tense),
                    plural(count, "stale attachment", "stale attachments")
                ));
            }
        }
        changes
    }

    /// What a pull kept or skipped, and its operation when it matters.
    /// What a run did with its shared bindings file, and what `purpose` the
    /// commit serves.
    fn render_shared_bindings(
        out: &mut String,
        shared: &vulcan_app::publish::outline::OutlineSharedBindingsReport,
        purpose: &str,
    ) {
        if let Some(reason) = &shared.not_loaded_reason {
            let _ = writeln!(out, "Shared bindings {} not loaded: {reason}.", shared.path);
        }
        if shared.written {
            let _ = writeln!(
                out,
                "Wrote shared bindings to {}; commit it so other devices and CI {purpose}.",
                shared.path
            );
        }
        if shared.ignored_by_git == Some(true) {
            let _ = writeln!(
                out,
                "warning: Git ignores {}; add `!bindings/` and `!bindings/**` to .vulcan/.gitignore.",
                shared.path
            );
        }
    }

    fn render_pull_notes(out: &mut String, report: &OutlinePullReport, verbosity: Verbosity) {
        let kept = report
            .remote_missing
            .saturating_sub(report.archived_missing + report.deleted_missing);
        if kept > 0 {
            let _ = writeln!(
                out,
                "{} no longer in Outline {} kept (see --archive-missing).",
                plural(kept, "note", "notes"),
                if kept == 1 { "is" } else { "are" }
            );
        }
        let stale = report
            .stale_attachments
            .saturating_sub(report.archived_stale_attachments + report.deleted_stale_attachments);
        if stale > 0 {
            let _ = writeln!(
                out,
                "{} no longer referenced by Outline {} kept (see --archive-stale-attachments).",
                plural(stale, "attachment", "attachments"),
                if stale == 1 { "is" } else { "are" }
            );
        }
        if report.out_of_scope > 0 && !verbosity.is_verbose() {
            let _ = writeln!(
                out,
                "{} outside this pull's scope {} skipped (-v lists them).",
                plural(report.out_of_scope, "document", "documents"),
                if report.out_of_scope == 1 {
                    "was"
                } else {
                    "were"
                }
            );
        }
        if let Some(shared) = &report.shared_bindings {
            render_shared_bindings(out, shared, "continue from the same pulled notes");
        }
        if let Some(operation) = report.operation_id.as_deref() {
            if report.resumed_operation || report.conflicts > 0 || verbosity.is_verbose() {
                let _ = writeln!(
                    out,
                    "Operation {operation}{}.",
                    if report.resumed_operation {
                        ", resumed from an interrupted run"
                    } else {
                        ""
                    }
                );
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use vulcan_app::publication::{PublicationAudienceSummary, PublicationGateReport};

        #[test]
        fn lists_join_with_and() {
            assert_eq!(join_and(&[]), "");
            assert_eq!(join_and(&["a".to_string()]), "a");
            assert_eq!(join_and(&["a".to_string(), "b".to_string()]), "a and b");
            assert_eq!(
                join_and(&["a".to_string(), "b".to_string(), "c".to_string()]),
                "a, b and c"
            );
        }

        #[test]
        fn paths_are_quoted_for_the_shell_when_needed() {
            assert_eq!(quote_path("Worlds/Home.md"), "Worlds/Home.md");
            assert_eq!(quote_path("Worlds/Star Wars.md"), "'Worlds/Star Wars.md'");
            assert_eq!(quote_path("It's.md"), r"'It'\''s.md'");
        }

        use vulcan_app::publish::outline::{OutlinePublishAction, OutlinePublishPlan};
        use vulcan_app::pull::outline::{
            OutlinePullAction, OutlinePullMetadataCoverage, OutlinePullRemoteCapabilities,
        };

        fn plain() -> AnsiPalette {
            AnsiPalette::new(false)
        }

        fn publish_action(kind: OutlinePublishActionKind, path: &str) -> OutlinePublishAction {
            OutlinePublishAction {
                kind,
                source_identity: None,
                source_path: Some(path.to_string()),
                remote_document_id: None,
                parent_source_path: None,
                desired_parent_remote_id: None,
                reason: format!("reason for {path}"),
                conflict: None,
                title: None,
                remote_title: None,
                requested_remote_document_id: None,
            }
        }

        fn publish_report(
            actions: Vec<OutlinePublishAction>,
            dry_run: bool,
        ) -> OutlinePublishReport {
            let conflicts = actions
                .iter()
                .filter(|action| action.kind == OutlinePublishActionKind::Conflict)
                .count();
            OutlinePublishReport {
                dry_run,
                applied: !dry_run && conflicts == 0,
                conflicts,
                adopted_pull_bindings: 0,
                adopted_unmanaged_documents: Vec::new(),
                diagnostics: Vec::new(),
                link_transform: None,
                projections: Vec::new(),
                plan: OutlinePublishPlan {
                    profile: "wiki".to_string(),
                    collection_id: "collection".to_string(),
                    dry_run,
                    unmanaged_remote_documents: 0,
                    overwritten_conflicts: 0,
                    actions,
                },
                collection_provision: None,
                permissions: None,
                gate: None,
                shared_bindings: None,
            }
        }

        #[test]
        fn a_publish_dry_run_says_so_lists_changes_and_summarizes_in_words() {
            let mut renamed = publish_action(OutlinePublishActionKind::Update, "Home.md");
            renamed.title = Some("Home".to_string());
            renamed.remote_title = Some("Start".to_string());
            let mut report = publish_report(
                vec![
                    publish_action(OutlinePublishActionKind::Create, "New.md"),
                    renamed,
                    publish_action(OutlinePublishActionKind::Unchanged, "Same.md"),
                ],
                true,
            );
            report.plan.unmanaged_remote_documents = 2;
            report.permissions = Some(PublicationAudienceSummary {
                profile: "player".to_string(),
                bound_profile: Some("player".to_string()),
                gated: true,
            });
            report.gate = Some(PublicationGateReport {
                violations: Vec::new(),
                skipped: Vec::new(),
                hidden_by_permissions: vec!["GM.md".to_string(), "Secret.md".to_string()],
            });
            assert_eq!(
                render_publish_report(&report, OutputFormat::Human, Verbosity::Normal, plain()),
                "Dry run: nothing in Outline or the mapping state changes.\n\
                 Audience: permission profile player, bound to this publication.\n\
                 2 selected notes are hidden from this audience and never published (-v lists them).\n\
                 \n\
                 ACTION  NOTE     DETAIL\n\
                 create  New.md\n\
                 update  Home.md  renamed \"Start\" -> \"Home\"\n\
                 \n\
                 Dry run: would create 1 and update 1; 1 unchanged.\n\
                 2 documents in the collection are not managed by this profile and are left alone.\n"
            );
            let verbose =
                render_publish_report(&report, OutputFormat::Human, Verbosity::Verbose, plain());
            assert!(verbose.contains("  GM.md\n  Secret.md\n"), "{verbose}");
            assert!(
                verbose.contains("unchanged  Same.md  reason for Same.md"),
                "{verbose}"
            );
        }

        #[test]
        fn adopt_rows_say_how_many_attachments_they_reuse() {
            let mut report = publish_report(Vec::new(), true);
            report.adopted_unmanaged_documents = vec![
                vulcan_app::publish::outline::OutlineAdoptedDocument {
                    source_path: "Home.md".to_string(),
                    remote_document_id: "remote-home".to_string(),
                    attachments: vec!["a.png".to_string(), "b.png".to_string()],
                },
                vulcan_app::publish::outline::OutlineAdoptedDocument {
                    source_path: "Plain.md".to_string(),
                    remote_document_id: "remote-plain".to_string(),
                    attachments: Vec::new(),
                },
            ];
            let rendered =
                render_publish_report(&report, OutputFormat::Human, Verbosity::Normal, plain());
            assert!(
                rendered.contains("adopt   Home.md   remote-home, reusing 2 attachments\n"),
                "{rendered}"
            );
            assert!(
                rendered.contains("adopt   Plain.md  remote-plain\n"),
                "{rendered}"
            );
        }

        #[test]
        fn a_publish_with_nothing_to_do_is_one_line() {
            let report = publish_report(
                vec![publish_action(
                    OutlinePublishActionKind::Unchanged,
                    "Same.md",
                )],
                false,
            );
            assert_eq!(
                render_publish_report(&report, OutputFormat::Human, Verbosity::Normal, plain()),
                "\nNothing to publish; 1 document up to date.\n"
            );
        }

        #[test]
        fn publish_conflicts_say_what_changed_and_how_to_resolve_them() {
            let mut drift = publish_action(OutlinePublishActionKind::Conflict, "Star Wars.md");
            drift.conflict = Some(OutlineConflictDetail {
                kind: OutlineConflictKind::RemoteDocumentDrift,
                local: OutlineConflictSide {
                    state: OutlineConflictSideState::Changed,
                    changed_fields: vec![OutlineConflictField::Content],
                },
                remote: OutlineConflictSide {
                    state: OutlineConflictSideState::Changed,
                    changed_fields: vec![
                        OutlineConflictField::Content,
                        OutlineConflictField::Title,
                    ],
                },
                base_content_hash: String::new(),
                local_content_hash: None,
                remote_content_hash: None,
                base_title: String::new(),
                local_title: None,
                remote_title: None,
                base_parent_remote_id: None,
                local_parent_remote_id: None,
                remote_parent_remote_id: None,
            });
            let mut duplicate = drift.clone();
            duplicate.source_path = Some("Home.md".to_string());
            duplicate.reason = "Outline already has an unmanaged document `x`".to_string();
            if let Some(detail) = duplicate.conflict.as_mut() {
                detail.kind = OutlineConflictKind::UnmanagedRemoteDuplicate;
            }
            let report = publish_report(vec![drift, duplicate], false);
            let out =
                render_publish_report(&report, OutputFormat::Human, Verbosity::Normal, plain());
            assert_eq!(
                out,
                "\nConflicts:\n\
                 \x20 Star Wars.md\n\
                 \x20   Since the last publish, Outline changed content and title; the vault changed content.\n\
                 \x20   Review it in Outline, then replace it with --overwrite-conflict 'Star Wars.md'.\n\
                 \x20 Home.md\n\
                 \x20   Outline already has an unmanaged document `x`.\n\
                 \x20   Adopt it with --adopt-unmanaged, or create a second document with --overwrite-conflict Home.md.\n\
                 \n\
                 Stopped before changing anything; 2 conflicts to resolve first.\n"
            );
            let mut dry = report.clone();
            dry.dry_run = true;
            let out = render_publish_report(&dry, OutputFormat::Human, Verbosity::Normal, plain());
            assert!(
                out.ends_with("\nDry run: 2 conflicts to resolve first.\n"),
                "{out}"
            );
        }

        fn pull_report(actions: Vec<OutlinePullAction>) -> OutlinePullReport {
            OutlinePullReport {
                profile: "logs".to_string(),
                collection_id: "collection".to_string(),
                destination: "Logs".to_string(),
                dry_run: true,
                applied: false,
                operation_id: Some("01OP".to_string()),
                resumed_operation: false,
                conflicts: 0,
                created: 1,
                updated: 0,
                moved: 0,
                unchanged: 2,
                conflict_markers_written: 0,
                auto_merged: 0,
                remote_missing: 1,
                archived_missing: 0,
                deleted_missing: 0,
                out_of_scope: 0,
                attachments_planned: 0,
                attachments_downloaded: 0,
                stale_attachments: 0,
                archived_stale_attachments: 0,
                deleted_stale_attachments: 0,
                diagnostics: Vec::new(),
                remote_capabilities: OutlinePullRemoteCapabilities {
                    contract: "outline".to_string(),
                    markdown_documents: true,
                    complete_hierarchy: true,
                    revision_metadata: OutlinePullMetadataCoverage::Complete,
                    updated_at_metadata: OutlinePullMetadataCoverage::Complete,
                    snapshot_relisted: true,
                },
                actions,
                shared_bindings: None,
                live_editors: std::collections::BTreeMap::new(),
            }
        }

        #[test]
        fn a_pull_says_when_it_wrote_shared_bindings() {
            let mut report = pull_report(Vec::new());
            report.dry_run = false;
            report.applied = true;
            report.shared_bindings =
                Some(vulcan_app::publish::outline::OutlineSharedBindingsReport {
                    path: ".vulcan/bindings/outline-pull/logs.json".to_string(),
                    loaded: true,
                    written: true,
                    not_loaded_reason: None,
                    ignored_by_git: Some(true),
                });
            let rendered =
                render_pull_report(&report, OutputFormat::Human, Verbosity::Normal, plain());
            assert!(
                rendered.contains(
                    "Wrote shared bindings to .vulcan/bindings/outline-pull/logs.json; commit it so other devices and CI continue from the same pulled notes.\n"
                ),
                "{rendered}"
            );
            assert!(
                rendered.contains("warning: Git ignores .vulcan/bindings/outline-pull/logs.json;"),
                "{rendered}"
            );
        }

        #[test]
        fn a_pull_dry_run_hides_unchanged_notes_and_names_what_it_keeps() {
            let report = pull_report(Vec::new());
            assert_eq!(
                render_pull_report(&report, OutputFormat::Human, Verbosity::Normal, plain()),
                "Dry run: nothing in the vault or the pull state changes.\n\
                 \n\
                 Dry run: would create 1; 2 unchanged.\n\
                 1 note no longer in Outline is kept (see --archive-missing).\n"
            );
            let verbose =
                render_pull_report(&report, OutputFormat::Human, Verbosity::Verbose, plain());
            assert!(verbose.ends_with("Operation 01OP.\n"), "{verbose}");
        }

        #[test]
        fn publish_counts_read_as_sentences() {
            let counts = PublishCounts {
                created: 1,
                updated: 3,
                uploaded: 2,
                ..PublishCounts::default()
            };
            assert_eq!(
                join_and(&publish_changes(&counts, false)),
                "create 1, update 3 and upload 2 attachments"
            );
            assert_eq!(
                join_and(&publish_changes(&counts, true)),
                "created 1, updated 3 and uploaded 2 attachments"
            );
        }
    }
}

#[cfg(feature = "web")]
pub(crate) use reports::{render_publish_report, render_pull_report};
