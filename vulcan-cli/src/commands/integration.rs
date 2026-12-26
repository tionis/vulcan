//! Human output for `vulcan integration`. JSON output is the reports
//! themselves and is rendered elsewhere.

use crate::output::{render_table_for, Cell};
use crate::{AnsiPalette, OutputFormat};
use std::fmt::Write as _;
use vulcan_app::integrations::{
    connectors, IntegrationRouteView, RouteDiagnostic, RouteDiagnosticSeverity, RouteRunCounts,
    RouteRunRecord, RouteRuntimeState,
};
use vulcan_core::config::{
    IntegrationConnectorConfig, IntegrationRouteAuthorityConfig, IntegrationRouteConfig,
    IntegrationRouteDirectionConfig,
};

pub(crate) fn direction_label(direction: IntegrationRouteDirectionConfig) -> &'static str {
    match direction {
        IntegrationRouteDirectionConfig::Pull => "pull",
        IntegrationRouteDirectionConfig::Push => "push",
        IntegrationRouteDirectionConfig::Mirror => "mirror",
    }
}

fn direction_meaning(
    connector: IntegrationConnectorConfig,
    direction: IntegrationRouteDirectionConfig,
) -> String {
    let remote = connector_name(connector);
    match direction {
        IntegrationRouteDirectionConfig::Pull => format!("{remote} to the vault"),
        IntegrationRouteDirectionConfig::Push => format!("the vault to {remote}"),
        IntegrationRouteDirectionConfig::Mirror => "both ways".to_string(),
    }
}

pub(crate) fn authority_label(authority: IntegrationRouteAuthorityConfig) -> &'static str {
    match authority {
        IntegrationRouteAuthorityConfig::Local => "local",
        IntegrationRouteAuthorityConfig::Remote => "remote",
        IntegrationRouteAuthorityConfig::Review => "review",
    }
}

fn authority_meaning(
    connector: IntegrationConnectorConfig,
    authority: IntegrationRouteAuthorityConfig,
) -> String {
    match authority {
        IntegrationRouteAuthorityConfig::Local => "the vault wins conflicts".to_string(),
        IntegrationRouteAuthorityConfig::Remote => {
            format!("{} wins conflicts", connector_name(connector))
        }
        IntegrationRouteAuthorityConfig::Review => "conflicts stop for review".to_string(),
    }
}

fn connector_label(connector: IntegrationConnectorConfig) -> &'static str {
    connector.as_str()
}

fn connector_name(connector: IntegrationConnectorConfig) -> &'static str {
    match connector {
        IntegrationConnectorConfig::Outline => "Outline",
        IntegrationConnectorConfig::SilverBullet => "SilverBullet",
        IntegrationConnectorConfig::Webcal => "webcal",
        IntegrationConnectorConfig::Caldav => "CalDAV",
        IntegrationConnectorConfig::Carddav => "CardDAV",
        IntegrationConnectorConfig::GitWiki => "the Git wiki",
        IntegrationConnectorConfig::HedgeDoc => "HedgeDoc",
        IntegrationConnectorConfig::RpgEngine => "rpg-engine",
    }
}

fn local_root(route: &IntegrationRouteConfig) -> String {
    route
        .local_root
        .as_deref()
        .map_or_else(|| "-".to_string(), crate::slash_display_path)
}

/// "completed 2h ago", "failed 3d ago (dry run)".
fn run_label(run: &RouteRunRecord) -> String {
    let at = run
        .completed_unix_seconds
        .unwrap_or(run.started_unix_seconds);
    let mut label = format!(
        "{} {}",
        run.outcome,
        crate::commands::daemon::format_age(at.saturating_mul(1_000))
    );
    if run.dry_run {
        label.push_str(" (dry run)");
    }
    if let Some(origin) = run.origin.as_deref().filter(|origin| *origin != "cli") {
        label.push_str(" via ");
        label.push_str(origin);
    }
    if let Some(counts) = run
        .counts
        .filter(|counts| *counts != RouteRunCounts::default())
    {
        let mut parts = Vec::new();
        if counts.pull_changes > 0 {
            parts.push(format!("{} pulled", counts.pull_changes));
        }
        if counts.publish_changes > 0 {
            parts.push(format!("{} published", counts.publish_changes));
        }
        if counts.conflicts > 0 {
            parts.push(format!("{} conflict(s)", counts.conflicts));
        }
        label.push_str(", ");
        label.push_str(&parts.join(", "));
    }
    label
}

fn color_run(palette: AnsiPalette, run: &RouteRunRecord, label: &str) -> String {
    match run.outcome.as_str() {
        "completed" => palette.green(label),
        "failed" => palette.red(label),
        _ => palette.yellow(label),
    }
}

/// One route with what this device knows about its runs.
pub(crate) struct RouteRow<'a> {
    pub(crate) route: &'a IntegrationRouteView,
    pub(crate) runtime: Option<&'a RouteRuntimeState>,
    pub(crate) applies_here: bool,
}

pub(crate) fn render_route_list(
    rows: &[RouteRow<'_>],
    output: OutputFormat,
    palette: AnsiPalette,
) -> String {
    let mut out = String::new();
    if rows.is_empty() {
        out.push_str(
            "No integration routes configured. Routes live under `[integrations.routes.<name>]`.\n",
        );
        return out;
    }
    let headers = [
        "ROUTE",
        "DIRECTION",
        "AUTHORITY",
        "PROFILE",
        "LAST RUN",
        "LOCAL ROOT",
    ];
    let cells = rows
        .iter()
        .map(|row| {
            let config = &row.route.config;
            let last_run = if !config.enabled {
                Cell::styled("disabled", |text| palette.dim(text))
            } else if !row.applies_here {
                let owner = config.owner_device.as_deref().unwrap_or("another device");
                Cell::styled(format!("runs on {owner}"), |text| palette.dim(text))
            } else {
                match row.runtime.and_then(|runtime| runtime.last_run.as_ref()) {
                    Some(run) => Cell::styled(run_label(run), |text| color_run(palette, run, text)),
                    None => Cell::plain("never"),
                }
            };
            vec![
                Cell::plain(row.route.name.as_str()),
                Cell::plain(direction_label(config.direction)),
                Cell::plain(authority_label(config.authority)),
                Cell::plain(config.profile.as_str()),
                last_run,
                Cell::plain(local_root(config)),
            ]
        })
        .collect::<Vec<_>>();
    render_table_for(output, &mut out, &headers, &cells, palette);
    let _ = writeln!(
        out,
        "\n{} route{}. Preview a run with `vulcan integration plan <route>`.",
        rows.len(),
        if rows.len() == 1 { "" } else { "s" }
    );
    out
}

/// `vulcan integration connectors`: the descriptors as JSON, the
/// compatibility matrix as Markdown, or a summary table.
pub(crate) fn print_connectors(output: OutputFormat) -> Result<(), crate::CliError> {
    match output {
        OutputFormat::Json => crate::output::print_json(&connectors::CONNECTORS),
        OutputFormat::Markdown => {
            print!("{}", connectors::render_matrix_markdown());
            Ok(())
        }
        OutputFormat::Human => {
            print!("{}", render_connector_summary());
            Ok(())
        }
    }
}

fn render_connector_summary() -> String {
    let headers = ["CONNECTOR", "FAMILY", "PULL", "PUSH", "MIRROR", "FORMATS"];
    let cells = connectors::CONNECTORS
        .iter()
        .map(|descriptor| {
            let authorities = |direction| {
                let list = descriptor.authorities(direction);
                if list.is_empty() {
                    "-".to_string()
                } else {
                    list.iter()
                        .map(|authority| connectors::authority_name(*authority))
                        .collect::<Vec<_>>()
                        .join(",")
                }
            };
            vec![
                Cell::plain(descriptor.connector.as_str()),
                Cell::plain(descriptor.family.as_str()),
                Cell::plain(authorities(IntegrationRouteDirectionConfig::Pull)),
                Cell::plain(authorities(IntegrationRouteDirectionConfig::Push)),
                Cell::plain(authorities(IntegrationRouteDirectionConfig::Mirror)),
                Cell::plain(descriptor.formats.join("; ")),
            ]
        })
        .collect::<Vec<_>>();
    let mut out = String::new();
    render_table_for(
        OutputFormat::Human,
        &mut out,
        &headers,
        &cells,
        AnsiPalette::new(false),
    );
    out.push_str(
        "\nDirections list the authorities a route may take. Capabilities and route fields: `vulcan integration connectors --output markdown`.\n",
    );
    out
}

fn render_fields(out: &mut String, fields: &[(&str, String)], palette: AnsiPalette) {
    let width = fields
        .iter()
        .map(|(label, _)| label.len())
        .max()
        .unwrap_or(0);
    for (label, value) in fields {
        let _ = writeln!(
            out,
            "  {}  {value}",
            palette.dim(&format!("{label:<width$}"))
        );
    }
}

pub(crate) fn render_route_show(row: &RouteRow<'_>, palette: AnsiPalette) -> String {
    let config = &row.route.config;
    let mut out = String::new();
    let _ = writeln!(out, "{}", palette.bold(&row.route.name));
    let mut fields = vec![
        ("connector", connector_label(config.connector).to_string()),
        ("profile", config.profile.clone()),
        (
            "direction",
            format!(
                "{} ({})",
                direction_label(config.direction),
                direction_meaning(config.connector, config.direction)
            ),
        ),
        (
            "authority",
            format!(
                "{} ({})",
                authority_label(config.authority),
                authority_meaning(config.connector, config.authority)
            ),
        ),
        ("local root", local_root(config)),
    ];
    if !config.remote_roots.is_empty() {
        fields.push(("remote roots", config.remote_roots.join(", ")));
    }
    if !config.document_bindings.is_empty() {
        fields.push((
            "bound documents",
            config.document_bindings.len().to_string(),
        ));
    }
    if !config.excluded_documents.is_empty() {
        fields.push((
            "excluded documents",
            config.excluded_documents.len().to_string(),
        ));
    }
    if let Some(permissions) = &config.permissions {
        fields.push(("permissions", permissions.clone()));
    }
    if !config.depends_on.is_empty() {
        let mut after = config.depends_on.join(", ");
        if !config.on_dependency_failure.is_block() {
            after.push_str(" (runs even if they fail)");
        }
        fields.push(("runs after", after));
    }
    fields.push((
        "schedule",
        config.schedule.clone().unwrap_or_else(|| "-".to_string()),
    ));
    fields.push((
        "device",
        config.owner_device.clone().map_or_else(
            || "any".to_string(),
            |owner| {
                if row.applies_here {
                    format!("{owner} (this device)")
                } else {
                    owner
                }
            },
        ),
    ));
    fields.push((
        "enabled",
        if config.enabled { "yes" } else { "no" }.to_string(),
    ));
    if let Some(run) = row.runtime.and_then(|runtime| runtime.last_run.as_ref()) {
        fields.push(("last run", color_run(palette, run, &run_label(run))));
    }
    render_fields(&mut out, &fields, palette);
    out
}

/// What `integration status` knows about one route.
pub(crate) struct RouteStatus<'a> {
    pub(crate) name: &'a str,
    pub(crate) config: &'a IntegrationRouteConfig,
    pub(crate) runtime: Option<&'a RouteRuntimeState>,
    pub(crate) binding_count: usize,
    pub(crate) conflict_files: Option<usize>,
    pub(crate) incomplete_operation: Option<&'a str>,
}

pub(crate) fn render_route_status(status: &RouteStatus<'_>, palette: AnsiPalette) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "{}  {}, {} authority{}",
        palette.bold(status.name),
        direction_label(status.config.direction),
        authority_label(status.config.authority),
        if status.config.enabled {
            ""
        } else {
            ", disabled"
        }
    );
    let mut fields = vec![(
        "bindings",
        format!(
            "{} note{}",
            status.binding_count,
            if status.binding_count == 1 { "" } else { "s" }
        ),
    )];
    let last_run = status.runtime.and_then(|runtime| runtime.last_run.as_ref());
    fields.push((
        "last run",
        last_run.map_or_else(
            || "never".to_string(),
            |run| {
                format!(
                    "{} {}",
                    color_run(palette, run, &run_label(run)),
                    palette.dim(&format!("({})", run.operation_id))
                )
            },
        ),
    ));
    if let Some(message) = last_run.and_then(|run| run.message.as_deref()) {
        fields.push(("error", message.to_string()));
    }
    if let Some(seconds) = status
        .runtime
        .and_then(|runtime| runtime.last_successful_unix_seconds)
        .filter(|_| last_run.is_some_and(|run| run.outcome != "completed"))
    {
        fields.push((
            "last success",
            crate::commands::daemon::format_age(seconds.saturating_mul(1_000)),
        ));
    }
    if let Some(conflicts) = status.conflict_files {
        fields.push((
            "conflicts",
            if conflicts == 0 {
                "none".to_string()
            } else {
                palette.yellow(&format!(
                    "{conflicts} file{} with conflict markers",
                    if conflicts == 1 { "" } else { "s" }
                ))
            },
        ));
    }
    if let Some(operation) = status.incomplete_operation {
        fields.push((
            "incomplete pull",
            palette.yellow(&format!("{operation}; the next run resumes it")),
        ));
    }
    render_fields(&mut out, &fields, palette);
    out
}

/// `integration conflicts`: one line per file waiting for review, then what
/// the operation did and what to do next.
pub(crate) fn render_route_conflicts(
    report: &vulcan_app::integrations::RouteConflictReport,
    palette: AnsiPalette,
) -> String {
    use vulcan_app::integrations::RouteConflictReport;
    use vulcan_app::silverbullet::SpaceConflictOperation as Operation;
    let mut out = String::new();
    let plural = |count: usize| if count == 1 { "" } else { "s" };
    match report {
        RouteConflictReport::Folder(report) => {
            for file in &report.files {
                let (state, detail) = if file.malformed {
                    (
                        palette.red("malformed"),
                        "broken markers; repair by hand".to_string(),
                    )
                } else if file.missing {
                    ("missing".to_string(), "deleted locally".to_string())
                } else if file.marker_blocks > 0 {
                    (
                        palette.yellow("markers"),
                        format!("{} block{}", file.marker_blocks, plural(file.marker_blocks)),
                    )
                } else {
                    (palette.green("resolved"), "no markers left".to_string())
                };
                let _ = writeln!(
                    out,
                    "{state}\t{}\t{} ({detail})",
                    file.local_path, file.remote_path
                );
            }
            let suffix = if report.dry_run { " (dry run)" } else { "" };
            let label = report.system.label();
            let summary = match report.operation {
                Operation::Status if report.pending == 0 => {
                    format!("Route `{}` has no {label} conflicts waiting for review.", report.route)
                }
                Operation::Status => format!(
                    "Route `{}`: {} {label} conflict{} waiting for review, {} still with markers. Resolve them, then run `vulcan integration conflicts {} continue`, or `abort` to restore the local versions.",
                    report.route,
                    report.pending,
                    plural(report.pending),
                    report.unresolved,
                    report.route
                ),
                Operation::Continue => format!(
                    "Continued {} file{}{suffix}: the {label} versions are agreed and the resolutions are local edits the next run keeps.",
                    report.continued,
                    plural(report.continued)
                ),
                Operation::Abort => format!(
                    "Aborted {} conflict{}{suffix}: restored the local side of {} file{}; the next run meets the conflicts again.",
                    report.pending,
                    plural(report.pending),
                    report.restored,
                    plural(report.restored)
                ),
            };
            let _ = writeln!(out, "{summary}");
        }
        RouteConflictReport::Outline(report) => {
            for file in &report.files {
                let _ = writeln!(
                    out,
                    "{}\t{}\t{} ({} block{})",
                    if file.malformed {
                        palette.red("malformed")
                    } else {
                        palette.yellow("markers")
                    },
                    file.local_path,
                    file.remote_document_id,
                    file.marker_blocks,
                    plural(file.marker_blocks)
                );
            }
            let _ = writeln!(
                out,
                "{} Outline file{} with conflict markers{}{}",
                report.found_conflict_files,
                plural(report.found_conflict_files),
                if report.restored_local_files > 0 {
                    format!("; restored {}", report.restored_local_files)
                } else {
                    String::new()
                },
                if report.dry_run { " (dry run)" } else { "" }
            );
        }
    }
    out
}

/// A SilverBullet push: one line per change, then a summary and what the
/// outbound transforms converted or kept.
#[cfg(feature = "web")]
pub(crate) fn render_silverbullet_push(
    report: &vulcan_app::silverbullet::SpacePushReport,
    palette: AnsiPalette,
) -> String {
    use vulcan_app::silverbullet::SpacePushActionKind as Kind;
    let mut out = String::new();
    if let Some(permissions) = &report.permissions {
        let _ = writeln!(
            out,
            "publishing as permission profile `{}`",
            permissions.profile
        );
    }
    for action in &report.actions {
        let (verb, done) = match action.kind {
            Kind::Create => ("create", "created"),
            Kind::Update => ("update", "updated"),
            Kind::Adopt => ("adopt", "adopted"),
            Kind::Overwrite => ("overwrite", "overwrote"),
            Kind::Conflict => ("conflict", "conflict"),
            Kind::Archive => ("archive", "archived"),
            Kind::Retain => ("retain", "retained"),
        };
        let label = if action.kind == Kind::Conflict {
            palette.red(verb)
        } else if report.applied {
            done.to_string()
        } else {
            format!("would {verb}")
        };
        let target = match &action.to_remote_path {
            Some(to) => format!("{} -> {to}", action.remote_path),
            None => action.remote_path.clone(),
        };
        let _ = write!(out, "{label}\t{}\t{target}", action.local_path);
        if let Some(reason) = &action.reason {
            let _ = write!(out, "\t{reason}");
        }
        out.push('\n');
    }
    let _ = writeln!(
        out,
        "{} {} at {}: {} file(s) selected, {} unchanged, {} created, {} updated, {} archived, {} retained, {} conflict(s){}",
        report.system.label(),
        report.server_version,
        report.space_url,
        report.selected,
        report.unchanged,
        report.created,
        report.updated + report.overwritten,
        report.archived,
        report.retained,
        report.conflicts,
        if report.dry_run { " (dry run)" } else { "" },
    );
    if let Some(gate) = &report.gate {
        for hidden in &gate.hidden_by_permissions {
            let _ = writeln!(
                out,
                "{}\t{hidden}\tthe audience cannot read it; not published",
                palette.dim("hidden")
            );
        }
    }
    for diagnostic in &report.diagnostics {
        let _ = writeln!(
            out,
            "{}\t{}\t{}",
            palette.dim(&diagnostic.kind),
            diagnostic.path,
            diagnostic.message
        );
    }
    out
}

#[cfg(feature = "web")]
/// A HedgeDoc route run: one line per bound note that changed or needs
/// attention, then a summary.
pub(crate) fn render_hedgedoc_route(
    report: &vulcan_app::hedgedoc::HedgeDocRouteReport,
    palette: AnsiPalette,
) -> String {
    use vulcan_app::hedgedoc::HedgeDocActionKind as Kind;
    let mut out = String::new();
    let planned = !report.applied;
    for action in &report.actions {
        let (verb, done) = match action.kind {
            Kind::Unchanged => continue,
            Kind::Adopt => ("adopt", "adopted"),
            Kind::Pull => ("pull", "pulled"),
            Kind::Push => ("push", "pushed"),
            Kind::Merge => ("merge", "merged"),
            Kind::Conflict => ("conflict", "conflict"),
            Kind::Unavailable => ("unavailable", "unavailable"),
            Kind::Skipped => ("skip", "skipped"),
            Kind::Forget => ("forget", "forgot"),
            Kind::Import => ("import", "imported"),
            Kind::Create => ("create", "created"),
        };
        let label = match action.kind {
            Kind::Conflict | Kind::Unavailable => palette.red(verb),
            Kind::Skipped => palette.yellow(verb),
            _ if planned => format!("would {verb}"),
            _ => done.to_string(),
        };
        let _ = write!(
            out,
            "{label}\t{}\t{}",
            action.path,
            action.note_url.as_deref().unwrap_or("-")
        );
        if let Some(message) = &action.message {
            let _ = write!(out, "\t{message}");
        }
        out.push('\n');
    }
    for transfer in &report.transfers {
        use vulcan_app::hedgedoc::HedgeDocTransferKind as Transfer;
        let (verb, done) = match transfer.kind {
            Transfer::Download => ("download", report.applied || report.counterparts_written),
            Transfer::Upload => ("upload", transfer.url.is_some()),
        };
        let label = match (&transfer.message, done) {
            (Some(_), _) => palette.yellow(verb),
            (None, true) => format!("{verb}ed"),
            (None, false) => format!("would {verb}"),
        };
        let _ = write!(
            out,
            "{label}\t{}\t{}",
            if transfer.path.is_empty() {
                "-"
            } else {
                &transfer.path
            },
            transfer.url.as_deref().unwrap_or("-")
        );
        if let Some(message) = &transfer.message {
            let _ = write!(out, "\t{message}");
        }
        out.push('\n');
    }
    let _ = writeln!(
        out,
        "HedgeDoc at {}: {} bound note(s), {} pulled, {} pushed, {} merged, {} imported, {} created, {} conflict(s), {} unavailable, {} skipped{}",
        report.server_url,
        report.bound,
        report.pulled,
        report.pushed,
        report.merged,
        report.imported,
        report.created,
        report.conflicts,
        report.unavailable,
        report.skipped,
        if report.dry_run { " (dry run)" } else { "" }
    );
    out
}

#[cfg(feature = "web")]
/// An rpg-engine pull: one line per change, the diagnostics, then a summary.
pub(crate) fn render_rpgengine_pull(
    report: &vulcan_app::rpgengine::RpgPullReport,
    palette: AnsiPalette,
) -> String {
    use vulcan_app::rpgengine::RpgPullActionKind as Kind;
    let mut out = String::new();
    let planned = !report.applied;
    for action in &report.actions {
        let (verb, done) = match action.kind {
            Kind::Create => ("create", "created"),
            Kind::Update => ("update", "updated"),
            Kind::Merge => ("merge", "merged"),
            Kind::Adopt => ("adopt", "adopted"),
            Kind::Move => ("move", "moved"),
            Kind::Conflict => ("conflict", "conflict"),
            Kind::Overwrite => ("overwrite", "overwrote"),
            Kind::Retain => ("retain", "retained"),
            Kind::Archive => ("archive", "archived"),
            Kind::Detach => ("detach", "detached"),
            Kind::File => ("pull file", "pulled file"),
        };
        let label = if action.kind == Kind::Conflict {
            palette.red(verb)
        } else if planned {
            format!("would {verb}")
        } else {
            done.to_string()
        };
        let _ = write!(out, "{label}\t{}", action.local_path);
        if let Some(from) = &action.from_local_path {
            let _ = write!(out, "\t(from {from})");
        }
        if let Some(reason) = &action.reason {
            let _ = write!(out, "\t{reason}");
        }
        out.push('\n');
    }
    for diagnostic in &report.diagnostics {
        let _ = writeln!(
            out,
            "{}\t{}\t{}",
            palette.yellow(&diagnostic.kind),
            diagnostic.page,
            diagnostic.message
        );
    }
    let _ = writeln!(
        out,
        "rpg-engine wiki {} at {}: {} page(s), {} unchanged, {} created, {} updated, {} merged, {} moved, {} conflict(s), {} overwritten, {} retained, {} archived, {} detached, {} file(s); {} event(s) ({} echo(es)), {} fetched{}{}",
        report.wiki,
        report.base_url,
        report.remote_pages,
        report.unchanged,
        report.created,
        report.updated,
        report.merged,
        report.moved,
        report.conflicts,
        report.overwritten,
        report.retained,
        report.archived,
        report.detached,
        report.files,
        report.events,
        report.echoes,
        report.fetched,
        if report.relisted { ", listed" } else { "" },
        if report.dry_run { " (dry run)" } else { "" }
    );
    out
}

#[cfg(feature = "web")]
/// An rpg-engine push: one line per change, the diagnostics, then a summary.
pub(crate) fn render_rpgengine_push(
    report: &vulcan_app::rpgengine::RpgPushReport,
    palette: AnsiPalette,
) -> String {
    use vulcan_app::rpgengine::RpgPushActionKind as Kind;
    let mut out = String::new();
    let planned = !report.applied;
    for action in &report.actions {
        let (verb, done) = match action.kind {
            Kind::Create => ("create", "created"),
            Kind::Update => ("update", "updated"),
            Kind::Replace => ("replace", "replaced"),
            Kind::Link => ("link", "linked"),
            Kind::Tighten => ("tighten", "tightened"),
            Kind::Delete => ("delete", "deleted"),
            Kind::Retain => ("retain", "retained"),
            Kind::Rebind => ("rebind", "rebound"),
            Kind::Conflict => ("conflict", "conflict"),
            Kind::Refused => ("refused", "refused"),
            Kind::Skip => ("skip", "skipped"),
        };
        let label = match action.kind {
            Kind::Conflict | Kind::Refused => palette.red(verb),
            _ if planned => format!("would {verb}"),
            _ => done.to_string(),
        };
        let _ = write!(out, "{label}\t{}", action.local_path);
        if !action.page.is_empty() {
            let _ = write!(out, "\t{}", action.page);
        }
        if let Some(old) = &action.replaced {
            let _ = write!(out, "\t(replaces {old})");
        }
        if let Some(reason) = &action.reason {
            let _ = write!(out, "\t{reason}");
        }
        out.push('\n');
        for diagnostic in &action.diagnostics {
            let _ = writeln!(out, "\t{diagnostic}");
        }
    }
    for diagnostic in &report.diagnostics {
        let _ = writeln!(
            out,
            "{}\t{}\t{}",
            palette.yellow(&diagnostic.kind),
            diagnostic.path,
            diagnostic.message
        );
    }
    let _ = writeln!(
        out,
        "rpg-engine wiki {} at {}: {} note(s), {} unchanged, {} created, {} updated, {} replaced, {} linked, {} deleted, {} retained, {} conflict(s), {} refused, {} skipped, {} file(s) uploaded; {} event(s) ({} echo(es), {} agreed){}{}",
        report.wiki,
        report.base_url,
        report.selected,
        report.unchanged,
        report.created,
        report.updated,
        report.replaced,
        report.linked,
        report.deleted,
        report.retained,
        report.conflicts,
        report.refused,
        report.skipped,
        report.uploaded,
        report.events,
        report.echoes,
        report.rebased,
        if report.relisted { ", listed" } else { "" },
        if report.dry_run { " (dry run)" } else { "" }
    );
    out
}

#[cfg(feature = "web")]
/// A SilverBullet pull: one line per change, then a summary and what the
/// inbound transforms converted or kept.
pub(crate) fn render_silverbullet_pull(
    report: &vulcan_app::silverbullet::SpacePullReport,
    palette: AnsiPalette,
) -> String {
    use vulcan_app::silverbullet::SpacePullActionKind as Kind;
    let mut out = String::new();
    let planned = !report.applied;
    for action in &report.actions {
        let (verb, done) = match action.kind {
            Kind::Create => ("create", "created"),
            Kind::Update => ("update", "updated"),
            Kind::Merge => ("merge", "merged"),
            Kind::Adopt => ("adopt", "adopted"),
            Kind::Move => ("move", "moved"),
            Kind::Conflict => ("conflict", "conflict"),
            Kind::ConflictMarkers => ("mark", "marked"),
            Kind::Overwrite => ("overwrite", "overwrote"),
            Kind::Retain => ("retain", "retained"),
            Kind::Archive => ("archive", "archived"),
        };
        let label = if action.kind == Kind::Conflict {
            palette.red(verb)
        } else if action.kind == Kind::ConflictMarkers {
            palette.yellow(&if planned {
                format!("would {verb}")
            } else {
                done.to_string()
            })
        } else if planned {
            format!("would {verb}")
        } else {
            done.to_string()
        };
        let target = match &action.from_local_path {
            Some(from) => format!("{from} -> {}", action.local_path),
            None => action.local_path.clone(),
        };
        let _ = write!(out, "{label}\t{}\t{target}", action.remote_path);
        if let Some(reason) = &action.reason {
            let _ = write!(out, "\t{reason}");
        }
        out.push('\n');
    }
    let _ = writeln!(
        out,
        "{} {} at {}: {} file(s), {} unchanged, {} created, {} updated, {} merged, {} moved, {} archived, {} retained, {} conflict(s){}{}",
        report.system.label(),
        report.server_version,
        report.space_url,
        report.remote_files,
        report.unchanged,
        report.created,
        report.updated + report.overwritten,
        report.merged,
        report.moved,
        report.archived,
        report.retained,
        report.conflicts,
        if report.conflict_markers > 0 {
            format!(", {} marked for review", report.conflict_markers)
        } else {
            String::new()
        },
        if report.dry_run { " (dry run)" } else { "" },
    );
    for diagnostic in &report.diagnostics {
        let _ = writeln!(
            out,
            "{}\t{}\t{}",
            palette.dim(&diagnostic.kind),
            diagnostic.path,
            diagnostic.message
        );
    }
    out
}

pub(crate) fn render_route_validation(
    diagnostics: &[RouteDiagnostic],
    route_count: usize,
    palette: AnsiPalette,
) -> String {
    let mut out = String::new();
    let routes = format!(
        "{route_count} route{}",
        if route_count == 1 { "" } else { "s" }
    );
    if diagnostics.is_empty() {
        let _ = writeln!(out, "{routes} checked; {}", palette.green("all valid."));
        return out;
    }
    let mut errors = 0;
    for diagnostic in diagnostics {
        let severity = match diagnostic.severity {
            RouteDiagnosticSeverity::Error => {
                errors += 1;
                palette.red("error")
            }
            RouteDiagnosticSeverity::Warning => palette.yellow("warning"),
        };
        let _ = writeln!(
            out,
            "{severity}: {} `{}`: {}",
            diagnostic.route, diagnostic.field, diagnostic.message
        );
    }
    let warnings = diagnostics.len() - errors;
    let _ = writeln!(
        out,
        "\n{routes} checked: {errors} error{}, {warnings} warning{}.",
        if errors == 1 { "" } else { "s" },
        if warnings == 1 { "" } else { "s" },
    );
    out
}

/// Bindings as (Outline document ID, vault path).
pub(crate) fn render_route_bindings(
    name: &str,
    local_root: Option<&str>,
    bindings: &[(String, String)],
    output: OutputFormat,
    palette: AnsiPalette,
) -> String {
    let mut out = String::new();
    if bindings.is_empty() {
        let _ = writeln!(
            out,
            "Route `{name}` has no bindings yet; its first run creates them."
        );
        return out;
    }
    let prefix = local_root.map(|root| format!("{}/", root.trim_end_matches('/')));
    let _ = writeln!(
        out,
        "Route `{name}` binds {} note{}{}:\n",
        bindings.len(),
        if bindings.len() == 1 { "" } else { "s" },
        local_root.map_or_else(String::new, |root| format!(" under `{root}`"))
    );
    let rows = bindings
        .iter()
        .map(|(remote, path)| {
            let shown = prefix
                .as_deref()
                .and_then(|prefix| path.strip_prefix(prefix))
                .unwrap_or(path);
            vec![
                Cell::plain(shown),
                Cell::styled(remote.as_str(), |text| palette.dim(text)),
            ]
        })
        .collect::<Vec<_>>();
    render_table_for(
        output,
        &mut out,
        &["NOTE", "OUTLINE DOCUMENT"],
        &rows,
        palette,
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn route(name: &str) -> IntegrationRouteView {
        let config: IntegrationRouteConfig = toml::from_str(
            "profile = \"players_logs\"\ndirection = \"pull\"\nauthority = \"remote\"\nlocal_root = \"Worlds/Logs\"\n",
        )
        .expect("route config");
        IntegrationRouteView {
            name: name.to_string(),
            config,
        }
    }

    fn runtime(outcome: &str, dry_run: bool) -> RouteRuntimeState {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_secs();
        let run = RouteRunRecord {
            operation_id: "01OP".to_string(),
            started_unix_seconds: now - 7_300,
            completed_unix_seconds: Some(now - 7_200),
            dry_run,
            outcome: outcome.to_string(),
            message: (outcome == "failed").then(|| "Outline refused the token".to_string()),
            counts: None,
            origin: None,
        };
        RouteRuntimeState {
            version: 1,
            route: "logs".to_string(),
            last_run: Some(run),
            last_successful_unix_seconds: Some(now - 90_000),
            history: Vec::new(),
        }
    }

    #[test]
    fn run_labels_say_what_the_run_changed() {
        let mut state = runtime("completed", false);
        let run = state.last_run.as_mut().expect("run");
        run.counts = Some(RouteRunCounts {
            pull_changes: 3,
            publish_changes: 1,
            conflicts: 0,
        });
        let label = run_label(run);
        assert!(label.starts_with("completed "), "{label}");
        assert!(label.ends_with(", 3 pulled, 1 published"), "{label}");
        run.counts = Some(RouteRunCounts::default());
        assert!(!run_label(run).contains(','));
        run.origin = Some("webhook".to_string());
        assert!(
            run_label(run).contains(" via webhook"),
            "{}",
            run_label(run)
        );
        run.origin = Some("cli".to_string());
        assert!(!run_label(run).contains(" via "));
    }

    fn plain() -> AnsiPalette {
        AnsiPalette::new(false)
    }

    #[test]
    fn route_lists_are_tables_with_last_runs_and_a_hint() {
        let logs = route("logs");
        let mut disabled = route("old");
        disabled.config.enabled = false;
        let state = runtime("completed", false);
        let out = render_route_list(
            &[
                RouteRow {
                    route: &logs,
                    runtime: Some(&state),
                    applies_here: true,
                },
                RouteRow {
                    route: &disabled,
                    runtime: None,
                    applies_here: true,
                },
            ],
            OutputFormat::Human,
            plain(),
        );
        assert_eq!(
            out,
            "ROUTE  DIRECTION  AUTHORITY  PROFILE       LAST RUN          LOCAL ROOT\n\
             logs   pull       remote     players_logs  completed 2h ago  Worlds/Logs\n\
             old    pull       remote     players_logs  disabled          Worlds/Logs\n\
             \n2 routes. Preview a run with `vulcan integration plan <route>`.\n"
        );
        let markdown = render_route_list(
            &[RouteRow {
                route: &logs,
                runtime: None,
                applies_here: false,
            }],
            OutputFormat::Markdown,
            plain(),
        );
        assert!(markdown.starts_with("| ROUTE | DIRECTION |"), "{markdown}");
        assert!(
            markdown.contains("| runs on another device |"),
            "{markdown}"
        );
        assert!(
            render_route_list(&[], OutputFormat::Human, plain()).contains("No integration routes")
        );
    }

    #[test]
    fn route_show_explains_direction_and_authority() {
        let mut logs = route("logs");
        logs.config.permissions = Some("player".to_string());
        logs.config
            .document_bindings
            .insert("doc".to_string(), PathBuf::from("Worlds/Logs/Index.md"));
        let out = render_route_show(
            &RouteRow {
                route: &logs,
                runtime: None,
                applies_here: true,
            },
            plain(),
        );
        assert!(out.starts_with("logs\n"), "{out}");
        assert!(
            out.contains("direction        pull (Outline to the vault)"),
            "{out}"
        );
        assert!(
            out.contains("authority        remote (Outline wins conflicts)"),
            "{out}"
        );
        assert!(out.contains("bound documents  1"), "{out}");
        assert!(out.contains("permissions      player"), "{out}");
        assert!(out.contains("device           any"), "{out}");
        assert!(!out.contains("last run"), "{out}");
    }

    #[test]
    fn route_status_names_the_last_run_its_error_and_the_last_success() {
        let logs = route("logs");
        let state = runtime("failed", false);
        let out = render_route_status(
            &RouteStatus {
                name: "logs",
                config: &logs.config,
                runtime: Some(&state),
                binding_count: 1,
                conflict_files: Some(2),
                incomplete_operation: None,
            },
            plain(),
        );
        assert_eq!(
            out,
            "logs  pull, remote authority\n  \
             bindings      1 note\n  \
             last run      failed 2h ago (01OP)\n  \
             error         Outline refused the token\n  \
             last success  1d ago\n  \
             conflicts     2 files with conflict markers\n"
        );
        let never = render_route_status(
            &RouteStatus {
                name: "logs",
                config: &logs.config,
                runtime: None,
                binding_count: 0,
                conflict_files: Some(0),
                incomplete_operation: Some("01INC"),
            },
            plain(),
        );
        assert!(never.contains("last run         never"), "{never}");
        assert!(never.contains("conflicts        none"), "{never}");
        assert!(
            never.contains("incomplete pull  01INC; the next run resumes it"),
            "{never}"
        );
    }

    #[test]
    fn route_conflicts_list_files_and_say_what_comes_next() {
        use vulcan_app::integrations::RouteConflictReport;
        use vulcan_app::silverbullet::{
            SpaceConflictFile, SpaceConflictOperation, SpaceConflictReport, SpaceKind,
        };
        let file = |local: &str, blocks, malformed, missing| SpaceConflictFile {
            remote_path: format!("Garden/{local}"),
            local_path: format!("Imported/{local}"),
            marker_blocks: blocks,
            malformed,
            missing,
        };
        let mut report = SpaceConflictReport {
            route: "garden".into(),
            system: SpaceKind::SilverBullet,
            operation: SpaceConflictOperation::Status,
            dry_run: false,
            applied: false,
            pending: 3,
            unresolved: 1,
            malformed: 1,
            continued: 0,
            restored: 0,
            files: vec![
                file("A.md", 2, false, false),
                file("B.md", 0, true, false),
                file("C.md", 0, false, false),
            ],
        };
        assert_eq!(
            render_route_conflicts(&RouteConflictReport::Folder(report.clone()), plain()),
            "markers\tImported/A.md\tGarden/A.md (2 blocks)\n\
             malformed\tImported/B.md\tGarden/B.md (broken markers; repair by hand)\n\
             resolved\tImported/C.md\tGarden/C.md (no markers left)\n\
             Route `garden`: 3 SilverBullet conflicts waiting for review, 1 still with markers. Resolve them, then run `vulcan integration conflicts garden continue`, or `abort` to restore the local versions.\n"
        );
        report.operation = SpaceConflictOperation::Continue;
        report.files = vec![file("C.md", 0, false, true)];
        report.continued = 1;
        report.dry_run = true;
        assert_eq!(
            render_route_conflicts(&RouteConflictReport::Folder(report.clone()), plain()),
            "missing\tImported/C.md\tGarden/C.md (deleted locally)\n\
             Continued 1 file (dry run): the SilverBullet versions are agreed and the resolutions are local edits the next run keeps.\n"
        );
        report.operation = SpaceConflictOperation::Status;
        report.files.clear();
        report.pending = 0;
        assert_eq!(
            render_route_conflicts(&RouteConflictReport::Folder(report), plain()),
            "Route `garden` has no SilverBullet conflicts waiting for review.\n"
        );
    }

    #[cfg(feature = "web")]
    #[test]
    fn silverbullet_pulls_list_changes_then_a_summary_and_diagnostics() {
        use vulcan_app::silverbullet::{
            SpaceDiagnostic, SpacePullAction, SpacePullActionKind, SpacePullReport,
        };
        let action = |kind, remote: &str, local: &str, from: Option<&str>| SpacePullAction {
            kind,
            remote_path: remote.to_string(),
            local_path: local.to_string(),
            from_local_path: from.map(str::to_string),
            reason: None,
        };
        let mut report = SpacePullReport {
            system: vulcan_app::silverbullet::SpaceKind::SilverBullet,
            route: "garden".into(),
            space_url: "https://sb.example/notes/".into(),
            server_version: "3.0.0".into(),
            dry_run: true,
            applied: false,
            remote_files: 3,
            unchanged: 1,
            created: 1,
            updated: 0,
            merged: 0,
            adopted: 0,
            moved: 1,
            conflicts: 0,
            conflict_markers: 0,
            overwritten: 0,
            retained: 0,
            archived: 0,
            actions: vec![
                action(SpacePullActionKind::Create, "Garden/A.md", "In/A.md", None),
                action(
                    SpacePullActionKind::Move,
                    "Garden/B.md",
                    "In/C.md",
                    Some("In/B.md"),
                ),
            ],
            diagnostics: vec![SpaceDiagnostic {
                path: "Garden/A.md".into(),
                kind: "admonition".into(),
                message: "converted 1 SilverBullet admonition(s) to callouts".into(),
            }],
            live_editors: std::collections::BTreeMap::new(),
        };
        let out = render_silverbullet_pull(&report, plain());
        assert_eq!(
            out,
            "would create\tGarden/A.md\tIn/A.md\n\
             would move\tGarden/B.md\tIn/B.md -> In/C.md\n\
             SilverBullet 3.0.0 at https://sb.example/notes/: 3 file(s), 1 unchanged, 1 created, 0 updated, 0 merged, 1 moved, 0 archived, 0 retained, 0 conflict(s) (dry run)\n\
             admonition\tGarden/A.md\tconverted 1 SilverBullet admonition(s) to callouts\n"
        );
        report.applied = true;
        report.dry_run = false;
        assert!(render_silverbullet_pull(&report, plain()).starts_with("created\tGarden/A.md"));
    }

    #[cfg(feature = "web")]
    #[test]
    fn rpgengine_pulls_list_changes_diagnostics_and_a_summary() {
        use vulcan_app::rpgengine::{RpgDiagnostic, RpgPullAction, RpgPullActionKind};
        let action = |kind, local: &str, from: Option<&str>, reason: Option<&str>| RpgPullAction {
            kind,
            page: "p1".into(),
            local_path: local.to_string(),
            from_local_path: from.map(str::to_string),
            reason: reason.map(str::to_string),
        };
        let mut report = vulcan_app::rpgengine::RpgPullReport {
            caused: 0,
            hidden_references: 0,
            note_names: 0,
            route: "campaign".into(),
            base_url: "https://rpg.example".into(),
            wiki: "w1".into(),
            integration: "int_1".into(),
            dry_run: true,
            applied: false,
            relisted: true,
            events: 0,
            echoes: 0,
            fetched: 2,
            remote_pages: 2,
            unchanged: 0,
            created: 1,
            updated: 0,
            merged: 0,
            adopted: 0,
            moved: 0,
            conflicts: 1,
            overwritten: 0,
            retained: 0,
            archived: 0,
            detached: 0,
            files: 1,
            actions: vec![
                action(RpgPullActionKind::Create, "In/People/A.md", None, None),
                action(RpgPullActionKind::File, "In/_files/map.jpg", None, None),
                action(
                    RpgPullActionKind::Conflict,
                    "In/People/B.md",
                    None,
                    Some("local and remote edits overlap"),
                ),
            ],
            diagnostics: vec![RpgDiagnostic {
                page: "p1".into(),
                kind: "file-missing".into(),
                message: "rpg-engine has no bytes for `plan.png` yet; pulled by a later run".into(),
            }],
            live_editors: std::collections::BTreeMap::new(),
        };
        assert_eq!(
            render_rpgengine_pull(&report, plain()),
            "would create\tIn/People/A.md\n\
             would pull file\tIn/_files/map.jpg\n\
             conflict\tIn/People/B.md\tlocal and remote edits overlap\n\
             file-missing\tp1\trpg-engine has no bytes for `plan.png` yet; pulled by a later run\n\
             rpg-engine wiki w1 at https://rpg.example: 2 page(s), 0 unchanged, 1 created, 0 updated, 0 merged, 0 moved, 1 conflict(s), 0 overwritten, 0 retained, 0 archived, 0 detached, 1 file(s); 0 event(s) (0 echo(es)), 2 fetched, listed (dry run)\n"
        );
        report.applied = true;
        report.dry_run = false;
        assert!(render_rpgengine_pull(&report, plain()).starts_with("created\tIn/People/A.md"));
    }

    #[cfg(feature = "web")]
    #[test]
    fn rpgengine_pushes_list_writes_refusals_and_a_summary() {
        use vulcan_app::rpgengine::{RpgPushAction, RpgPushActionKind, RpgPushDiagnostic};
        let mut report = vulcan_app::rpgengine::RpgPushReport {
            route: "lore".into(),
            base_url: "https://rpg.example".into(),
            wiki: "w1".into(),
            integration: "int_1".into(),
            dry_run: false,
            applied: true,
            relisted: false,
            events: 3,
            echoes: 2,
            rebased: 1,
            selected: 3,
            unchanged: 1,
            created: 0,
            updated: 0,
            replaced: 1,
            linked: 0,
            deleted: 0,
            retained: 0,
            conflicts: 0,
            refused: 1,
            skipped: 0,
            uploaded: 0,
            actions: vec![
                RpgPushAction {
                    kind: RpgPushActionKind::Replace,
                    local_path: "Lore/Hidden.md".into(),
                    page: "p2".into(),
                    replaced: Some("p1".into()),
                    reason: None,
                    diagnostics: Vec::new(),
                },
                RpgPushAction {
                    kind: RpgPushActionKind::Refused,
                    local_path: "Lore/Alpha.md".into(),
                    page: "p3".into(),
                    replaced: None,
                    reason: Some("rpg-engine refused the write (422 sync.diagnostics)".into()),
                    diagnostics: vec!["line 1: embed.note notes are not embedded".into()],
                },
            ],
            diagnostics: vec![RpgPushDiagnostic {
                path: "Lore/Alpha.md".into(),
                kind: "link-dropped".into(),
                message: "sent as its text".into(),
            }],
            permissions: None,
            gate: None,
        };
        assert_eq!(
            render_rpgengine_push(&report, plain()),
            "replaced\tLore/Hidden.md\tp2\t(replaces p1)\n\
             refused\tLore/Alpha.md\tp3\trpg-engine refused the write (422 sync.diagnostics)\n\
             \tline 1: embed.note notes are not embedded\n\
             link-dropped\tLore/Alpha.md\tsent as its text\n\
             rpg-engine wiki w1 at https://rpg.example: 3 note(s), 1 unchanged, 0 created, 0 updated, 1 replaced, 0 linked, 0 deleted, 0 retained, 0 conflict(s), 1 refused, 0 skipped, 0 file(s) uploaded; 3 event(s) (2 echo(es), 1 agreed)\n"
        );
        report.applied = false;
        report.dry_run = true;
        assert!(render_rpgengine_push(&report, plain()).starts_with("would replace\t"));
    }

    #[test]
    fn validation_counts_errors_and_warnings() {
        assert_eq!(
            render_route_validation(&[], 1, plain()),
            "1 route checked; all valid.\n"
        );
        let out = render_route_validation(
            &[RouteDiagnostic {
                severity: RouteDiagnosticSeverity::Error,
                route: "logs".to_string(),
                field: "profile".to_string(),
                message: "profile does not exist".to_string(),
            }],
            2,
            plain(),
        );
        assert_eq!(
            out,
            "error: logs `profile`: profile does not exist\n\n2 routes checked: 1 error, 0 warnings.\n"
        );
    }

    #[test]
    fn bindings_show_notes_relative_to_the_local_root() {
        let out = render_route_bindings(
            "logs",
            Some("Worlds/Logs"),
            &[
                ("doc-1".to_string(), "Worlds/Logs/Index.md".to_string()),
                ("doc-2".to_string(), "Elsewhere/Note.md".to_string()),
            ],
            OutputFormat::Human,
            plain(),
        );
        assert_eq!(
            out,
            "Route `logs` binds 2 notes under `Worlds/Logs`:\n\n\
             NOTE               OUTLINE DOCUMENT\n\
             Index.md           doc-1\n\
             Elsewhere/Note.md  doc-2\n"
        );
        assert!(
            render_route_bindings("logs", None, &[], OutputFormat::Human, plain())
                .contains("no bindings yet")
        );
    }
}
