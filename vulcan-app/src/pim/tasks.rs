//! Task lists: the `VTODO`s of calendar sources (`CalDAV` task lists), once
//! per task or series (`calendar tasks`, MCP `calendar_tasks`, JS
//! `vault.calendar.tasks()`).
//!
//! They are remote-authority data like events: read from the device-local
//! replicas, never merged with the vault's `TaskNotes`.

use jiff::tz::TimeZone;
use jiff::{Span, Timestamp};
use serde::Serialize;
use vulcan_core::config::{IntegrationConnectorConfig, VaultConfig};
use vulcan_core::pim::contentline::Document;
use vulcan_core::pim::ical::project;
use vulcan_core::pim::occurrences::Window;
use vulcan_core::pim::todos::current_tasks;
use vulcan_core::pim::tz::ZoneResolver;
use vulcan_core::{PermissionGuard, VaultPaths};

use super::query::{open_source, source_diagnostic, SourceDiagnostic, SourceFreshness, SourceTask};
use super::sources::reference_routes;
use crate::AppError;

/// How far ahead a recurring task's next open instance is looked for.
pub const TASK_HORIZON_DAYS: i64 = 366;

/// Which tasks to list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatusFilter {
    /// Neither completed nor cancelled.
    #[default]
    Open,
    /// Completed or cancelled.
    Done,
    All,
}

impl TaskStatusFilter {
    /// Parse `open`, `done` or `all`.
    pub fn parse(text: &str) -> Result<Self, AppError> {
        match text.trim().to_ascii_lowercase().as_str() {
            "open" => Ok(Self::Open),
            "done" | "completed" => Ok(Self::Done),
            "all" => Ok(Self::All),
            other => Err(AppError::operation(format!(
                "unknown task status `{other}`; use open, done or all"
            ))),
        }
    }

    fn keeps(self, open: bool) -> bool {
        match self {
            Self::Open => open,
            Self::Done => !open,
            Self::All => true,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct SourceTasks {
    pub status: TaskStatusFilter,
    pub zone: String,
    /// Always `false`: replicas are device-local and refreshed at different times.
    pub reproducible: bool,
    pub sources: Vec<SourceFreshness>,
    pub tasks: Vec<SourceTask>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<SourceDiagnostic>,
}

/// The tasks of every enabled calendar source `guard` may read (or of
/// `source` alone, an error if it is not readable), once per task: a
/// recurring task as its earliest open instance up to [`TASK_HORIZON_DAYS`]
/// after `now`. Dated tasks come first, by due (else start) time.
#[allow(clippy::too_many_arguments)]
pub fn source_tasks(
    paths: &VaultPaths,
    config: &VaultConfig,
    guard: &impl PermissionGuard,
    source: Option<&str>,
    status: TaskStatusFilter,
    now: Timestamp,
    zone: &TimeZone,
    series_limit: usize,
) -> Result<SourceTasks, AppError> {
    let names: Vec<&String> = match source {
        Some(source) => {
            let (name, _) = reference_routes(config)
                .find(|(name, route)| {
                    name.as_str() == source
                        && route.connector != IntegrationConnectorConfig::Carddav
                })
                .ok_or_else(|| {
                    AppError::operation(format!("no calendar source named `{source}`"))
                })?;
            guard.check_source_read(name).map_err(AppError::operation)?;
            vec![name]
        }
        None => reference_routes(config)
            .filter(|(name, route)| {
                route.enabled
                    && route.connector != IntegrationConnectorConfig::Carddav
                    && guard.check_source_read(name).is_ok()
            })
            .map(|(name, _)| name)
            .collect(),
    };
    let window = Window {
        from: Timestamp::UNIX_EPOCH,
        to: now
            .to_zoned(zone.clone())
            .checked_add(Span::new().days(TASK_HORIZON_DAYS))
            .map_err(AppError::operation)?
            .timestamp(),
        zone: zone.clone(),
        series_limit: series_limit.max(1),
    };
    let mut report = SourceTasks {
        status,
        zone: zone.iana_name().unwrap_or("local").to_string(),
        reproducible: false,
        sources: Vec::new(),
        tasks: Vec::new(),
        diagnostics: Vec::new(),
    };
    for name in names {
        let (freshness, replica) = open_source(paths, name)?;
        report.sources.push(freshness);
        let Some(replica) = replica else {
            continue;
        };
        for resource in replica.resources()? {
            let Ok(text) = std::str::from_utf8(&resource.body) else {
                continue;
            };
            let document = Document::parse(text);
            let (calendar, roots) = project(&document);
            if calendar.todos.is_empty() {
                continue;
            }
            let (zones, _) = ZoneResolver::from_calendar(&document, &roots);
            let found = current_tasks(&calendar, &zones, &window);
            for diagnostic in calendar.diagnostics.iter().chain(&found.diagnostics) {
                let entry = source_diagnostic(name, diagnostic);
                if !report.diagnostics.contains(&entry) {
                    report.diagnostics.push(entry);
                }
            }
            report.tasks.extend(
                found
                    .tasks
                    .into_iter()
                    .filter(|task| status.keeps(task.is_open()))
                    .map(|task| SourceTask {
                        source: name.clone(),
                        task,
                    }),
            );
        }
    }
    report.tasks.sort_by(|left, right| {
        match (left.task.at, right.task.at) {
            (Some(a), Some(b)) => a.cmp(&b),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => std::cmp::Ordering::Equal,
        }
        .then_with(|| left.task.summary.cmp(&right.task.summary))
        .then_with(|| left.source.cmp(&right.source))
    });
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pim::replica::{meta, replica_path, Replica, Resource};

    pub(crate) const LIST: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VTODO\r\nUID:milk\r\nSUMMARY:Milk\r\nEND:VTODO\r\nBEGIN:VTODO\r\nUID:bins\r\nSUMMARY:Bins\r\nDUE;VALUE=DATE:20261202\r\nRRULE:FREQ=WEEKLY\r\nEND:VTODO\r\nBEGIN:VTODO\r\nUID:bins\r\nRECURRENCE-ID;VALUE=DATE:20261202\r\nDUE;VALUE=DATE:20261202\r\nSUMMARY:Bins\r\nSTATUS:COMPLETED\r\nEND:VTODO\r\nBEGIN:VTODO\r\nUID:taxes\r\nSUMMARY:Taxes\r\nDUE;VALUE=DATE:20261101\r\nSTATUS:COMPLETED\r\nEND:VTODO\r\nEND:VCALENDAR\r\n";

    fn vault() -> (tempfile::TempDir, VaultPaths) {
        let dir = tempfile::tempdir().unwrap();
        let paths = VaultPaths::new(dir.path());
        std::fs::create_dir_all(paths.vulcan_dir()).unwrap();
        std::fs::write(
            paths.config_file(),
            "[integrations.routes.home]\nconnector = \"caldav\"\nprofile = \"home\"\ndirection = \"pull\"\nauthority = \"remote\"\n",
        )
        .unwrap();
        Replica::open(&replica_path(&paths, "home"))
            .unwrap()
            .replace_all(
                &[Resource {
                    href: "list".into(),
                    etag: None,
                    body: LIST.as_bytes().to_vec(),
                }],
                &[(meta::REFRESHED, Some("1"))],
            )
            .unwrap();
        (dir, paths)
    }

    fn tasks(paths: &VaultPaths, profile: &str, status: TaskStatusFilter) -> Vec<String> {
        let config = vulcan_core::load_vault_config(paths).config;
        let guard = vulcan_core::ProfilePermissionGuard::new(
            paths,
            vulcan_core::resolve_permission_profile(paths, Some(profile)).unwrap(),
        );
        source_tasks(
            paths,
            &config,
            &guard,
            None,
            status,
            "2026-12-05T12:00:00Z".parse().unwrap(),
            &TimeZone::UTC,
            1000,
        )
        .unwrap()
        .tasks
        .into_iter()
        .map(|row| {
            format!(
                "{}:{}",
                row.task.summary.unwrap_or_default(),
                row.task.recurrence_id.unwrap_or_default()
            )
        })
        .collect()
    }

    #[test]
    fn tasks_are_listed_once_per_series_by_status() {
        let (_dir, paths) = vault();
        assert_eq!(
            tasks(&paths, "unrestricted", TaskStatusFilter::Open),
            ["Bins:2026-12-09T00:00:00", "Milk:"]
        );
        assert_eq!(
            tasks(&paths, "unrestricted", TaskStatusFilter::Done),
            ["Taxes:"]
        );
        assert_eq!(
            tasks(&paths, "unrestricted", TaskStatusFilter::All).len(),
            3
        );
        assert!(tasks(&paths, "readonly", TaskStatusFilter::All).is_empty());
        assert!(TaskStatusFilter::parse("later").is_err());
    }
}
