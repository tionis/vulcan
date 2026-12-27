//! Bases sources over calendar and contact replicas: `source: { type:
//! calendar }` gives one row per event occurrence in a window, `source: {
//! type: contacts }` one row per contact.
//!
//! Rows are synthesized at `pim://<source>/...` paths, never vault files.
//! Each source reads only the sources the request's scope allows, and a
//! report that used them is marked non-reproducible: it depends on this
//! device's replicas and when they were refreshed.

use jiff::civil::Date;
use jiff::tz::TimeZone;
use jiff::{Span, Timestamp};
use serde_json::{json, Map, Value};

use crate::bases::{BasesError, BasesSource, BasesSourceRequest};
use crate::config::IntegrationConnectorConfig;
use crate::pim::contentline::Document;
use crate::pim::ical::project;
use crate::pim::identity::disambiguate_uids;
use crate::pim::occurrences::{occurrences, OccurrenceTime, Window, DEFAULT_SERIES_LIMIT};
use crate::pim::replica::{replica_path, Replica};
use crate::pim::tz::ZoneResolver;
use crate::pim::vcard;
use crate::properties::NoteRecord;
use crate::{load_vault_config, VaultPaths};

/// Path prefix of every row these sources synthesize.
pub const PIM_ROW_PREFIX: &str = "pim://";
/// Days a calendar view covers when its config sets no `to`.
pub const DEFAULT_CALENDAR_DAYS: i64 = 30;

/// Whether `source_type` names one of these sources.
#[must_use]
pub fn is_pim_source_type(source_type: &str) -> bool {
    matches!(source_type, "calendar" | "contacts")
}

/// `source: { type: calendar, config: { from, to, zone, sources } }`.
pub struct CalendarSource;

/// `source: { type: contacts, config: { sources } }`.
pub struct ContactsSource;

impl BasesSource for CalendarSource {
    fn rows(
        &self,
        paths: &VaultPaths,
        request: &BasesSourceRequest,
    ) -> Result<Vec<NoteRecord>, BasesError> {
        let config = request.config.as_ref();
        let zone = match config
            .and_then(|config| config.get("zone"))
            .and_then(Value::as_str)
        {
            Some(name) => TimeZone::get(name)
                .map_err(|_| BasesError::Source(format!("unknown zone `{name}`")))?,
            None => TimeZone::system(),
        };
        let from = if let Some(text) = setting(config, "from") {
            parse_bound(&text, &zone)?
        } else {
            let today = Timestamp::from_millisecond(crate::current_utc_timestamp_ms())
                .map_err(|error| BasesError::Source(error.to_string()))?
                .to_zoned(zone.clone())
                .date();
            midnight(today, &zone)?
        };
        let to = match setting(config, "to") {
            Some(text) => parse_bound(&text, &zone)?,
            None => from
                .to_zoned(zone.clone())
                .checked_add(Span::new().days(DEFAULT_CALENDAR_DAYS))
                .map_err(|error| BasesError::Source(error.to_string()))?
                .timestamp(),
        };
        if to <= from {
            return Err(BasesError::Source(
                "the calendar source's `to` must be after `from`".to_string(),
            ));
        }
        let window = Window {
            from,
            to,
            zone,
            series_limit: DEFAULT_SERIES_LIMIT,
        };
        let mut rows = Vec::new();
        for (name, text) in source_texts(paths, request, false)? {
            let document = Document::parse(&text);
            let (mut calendar, roots) = project(&document);
            disambiguate_uids(&mut calendar);
            let (zones, _) = ZoneResolver::from_calendar(&document, &roots);
            for occurrence in occurrences(&calendar, &zones, &window).occurrences {
                let start = time_value(&occurrence.start);
                let uid = occurrence.uid.clone().unwrap_or_default();
                let title = occurrence
                    .summary
                    .clone()
                    .unwrap_or_else(|| "(untitled event)".to_string());
                let properties = json!({
                    "summary": occurrence.summary,
                    "start": start,
                    "end": time_value(&occurrence.end),
                    "all_day": occurrence.all_day,
                    "location": occurrence.location,
                    "status": occurrence.status,
                    "uid": occurrence.uid,
                    "recurrence_id": occurrence.recurrence_id,
                    "overridden": occurrence.overridden,
                    "source": name,
                });
                let path = format!("{PIM_ROW_PREFIX}{name}/{uid}@{start}");
                rows.push(row(path, title, "ics", properties));
            }
        }
        retain_matching(&mut rows, &request.filters)?;
        Ok(rows)
    }
}

impl BasesSource for ContactsSource {
    fn rows(
        &self,
        paths: &VaultPaths,
        request: &BasesSourceRequest,
    ) -> Result<Vec<NoteRecord>, BasesError> {
        let mut rows = Vec::new();
        for (name, text) in source_texts(paths, request, true)? {
            for (index, contact) in vcard::project(&Document::parse(&text))
                .contacts
                .into_iter()
                .enumerate()
            {
                let display = contact
                    .display_name()
                    .unwrap_or_else(|| "(unnamed contact)".to_string());
                let values = |items: &[vcard::TypedValue]| {
                    items
                        .iter()
                        .map(|item| item.value.clone())
                        .collect::<Vec<_>>()
                };
                let birthday = contact.birthday.map(|birthday| {
                    let month_day = format!(
                        "{:02}-{:02}",
                        birthday.month.unwrap_or(0),
                        birthday.day.unwrap_or(0)
                    );
                    birthday.year.map_or_else(
                        || format!("--{month_day}"),
                        |year| format!("{year:04}-{month_day}"),
                    )
                });
                let emails = values(&contact.emails);
                let phones = values(&contact.phones);
                let properties = json!({
                    "name": display,
                    "email": emails.first(),
                    "emails": emails,
                    "phone": phones.first(),
                    "phones": phones,
                    "organization": contact.organization.first(),
                    "title": contact.title,
                    "birthday": birthday,
                    "nicknames": contact.nicknames,
                    "categories": contact.categories,
                    "kind": contact.kind,
                    "uid": contact.uid,
                    "source": name,
                });
                let key = contact.uid.clone().unwrap_or_else(|| index.to_string());
                rows.push(row(
                    format!("{PIM_ROW_PREFIX}{name}/{key}"),
                    display,
                    "vcf",
                    properties,
                ));
            }
        }
        retain_matching(&mut rows, &request.filters)?;
        Ok(rows)
    }
}

/// The resource texts of every enabled source of the wanted kind that the
/// request's scope allows, or of the sources the config names.
fn source_texts(
    paths: &VaultPaths,
    request: &BasesSourceRequest,
    contacts: bool,
) -> Result<Vec<(String, String)>, BasesError> {
    let requested: Option<Vec<String>> = request
        .config
        .as_ref()
        .and_then(|config| config.get("sources"))
        .and_then(Value::as_array)
        .map(|names| {
            names
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        });
    let config = load_vault_config(paths).config;
    let mut texts = Vec::new();
    for (name, route) in &config.integrations.routes {
        let of_kind = route.connector.is_reference_source()
            && (route.connector == IntegrationConnectorConfig::Carddav) == contacts;
        let wanted = match &requested {
            Some(names) => names.contains(name),
            None => route.enabled,
        };
        let allowed = request
            .sources_read
            .as_ref()
            .is_none_or(|scope| scope.allows(name));
        if !(of_kind && wanted && allowed) {
            continue;
        }
        let Some(replica) = Replica::open_read_only(&replica_path(paths, name)) else {
            continue;
        };
        let resources = replica
            .resources()
            .map_err(|error| BasesError::Source(error.to_string()))?;
        texts.extend(
            resources
                .into_iter()
                .filter_map(|resource| String::from_utf8(resource.body).ok())
                .map(|text| (name.clone(), text)),
        );
    }
    Ok(texts)
}

/// Keeps the rows every view filter accepts. Note sources filter through
/// the cache; these rows exist only in memory, so their filters are
/// evaluated here with the same expression engine.
fn retain_matching(rows: &mut Vec<NoteRecord>, filters: &[String]) -> Result<(), BasesError> {
    let mut parsed = Vec::with_capacity(filters.len());
    for filter in filters {
        let source = crate::properties::note_filter_expression_source(filter)
            .map_err(BasesError::Property)?;
        let expression = crate::expression::parse_expression(&source).map_err(|_| {
            BasesError::Property(crate::properties::PropertyError::InvalidFilter(
                filter.clone(),
            ))
        })?;
        parsed.push(expression);
    }
    let formulas = std::collections::BTreeMap::new();
    rows.retain(|row| {
        let context = crate::expression::eval::EvalContext::new(row, &formulas);
        parsed.iter().all(|expression| {
            crate::expression::eval::evaluate(expression, &context)
                .is_ok_and(|value| crate::expression::eval::is_truthy(&value))
        })
    });
    Ok(())
}

fn row(path: String, file_name: String, file_ext: &str, properties: Value) -> NoteRecord {
    let property_order = properties
        .as_object()
        .map_or_else(Vec::new, |map: &Map<String, Value>| {
            map.keys().cloned().collect()
        });
    NoteRecord {
        bindings: Vec::new(),
        relationships: Vec::new(),
        derived: crate::properties::NoteDerived::default(),
        document_id: path.clone(),
        document_path: path,
        file_name,
        file_ext: file_ext.to_string(),
        file_mtime: 0,
        file_ctime: 0,
        file_size: 0,
        properties,
        tags: Vec::new(),
        links: Vec::new(),
        body_links: Vec::new(),
        starred: false,
        inlinks: Vec::new(),
        aliases: Vec::new(),
        frontmatter: Value::Null,
        periodic_type: None,
        periodic_date: None,
        list_items: Vec::new(),
        tasks: Vec::new(),
        raw_inline_expressions: Vec::new(),
        inline_expressions: Vec::new(),
        property_order,
    }
}

/// An occurrence time as Bases compares it: `YYYY-MM-DD` for dates,
/// `YYYY-MM-DDTHH:MM:SS` local time otherwise.
fn time_value(time: &OccurrenceTime) -> String {
    match time {
        OccurrenceTime::Date(date) => date.to_string(),
        OccurrenceTime::Floating(local) | OccurrenceTime::Instant { local, .. } => {
            local.to_string()
        }
    }
}

fn setting(config: Option<&Value>, key: &str) -> Option<String> {
    config?.get(key).map(|value| match value {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    })
}

fn midnight(date: Date, zone: &TimeZone) -> Result<Timestamp, BasesError> {
    zone.to_ambiguous_timestamp(date.to_datetime(jiff::civil::Time::midnight()))
        .compatible()
        .map_err(|error| BasesError::Source(error.to_string()))
}

fn parse_bound(text: &str, zone: &TimeZone) -> Result<Timestamp, BasesError> {
    let text = text.trim();
    if let Ok(instant) = text.parse::<Timestamp>() {
        return Ok(instant);
    }
    if let Ok(local) = text.parse::<jiff::civil::DateTime>() {
        return zone
            .to_ambiguous_timestamp(local)
            .compatible()
            .map_err(|error| BasesError::Source(error.to_string()));
    }
    let date = text.parse::<Date>().map_err(|_| {
        BasesError::Source(format!(
            "`{text}` is not a date (YYYY-MM-DD), local date-time, or RFC 3339 instant"
        ))
    })?;
    midnight(date, zone)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::bases::{evaluate_base_file, evaluate_base_file_with_guard};
    use crate::pim::replica::{meta, Resource};
    use crate::{resolve_permission_profile, scan_vault, ProfilePermissionGuard, ScanMode};

    fn vault() -> (tempfile::TempDir, VaultPaths) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("vault");
        fs::create_dir_all(root.join(".vulcan")).unwrap();
        fs::write(
            root.join(".vulcan/config.toml"),
            "[integrations.routes.team]\nconnector = \"webcal\"\nprofile = \"team\"\ndirection = \"pull\"\nauthority = \"remote\"\n\
             [integrations.routes.people]\nconnector = \"carddav\"\nprofile = \"people\"\ndirection = \"pull\"\nauthority = \"remote\"\n\
             [permissions.profiles.team-reader]\nread = \"all\"\nsources = { read = [\"team\"] }\n",
        )
        .unwrap();
        fs::write(
            root.join("events.base"),
            "source:\n  type: calendar\n  config:\n    from: '2026-12-01'\n    to: '2026-12-31'\n    zone: UTC\nviews:\n  - type: table\n    name: Upcoming\n    filters:\n      - 'location == \"Room 1\"'\n    order: [file.name, start]\n",
        )
        .unwrap();
        fs::write(
            root.join("people.base"),
            "source:\n  type: contacts\nviews:\n  - type: table\n    name: People\n    order: [name, email, birthday]\n",
        )
        .unwrap();
        let paths = VaultPaths::new(&root);
        for (name, body) in [
            (
                "team",
                "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:standup\r\nDTSTART:20261201T090000Z\r\nRRULE:FREQ=WEEKLY;COUNT=3\r\nSUMMARY:Standup\r\nLOCATION:Room 1\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nUID:lunch\r\nDTSTART:20261202T120000Z\r\nSUMMARY:Lunch\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n",
            ),
            (
                "people",
                "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:kim\r\nFN:Kim\r\nEMAIL:kim@example.invalid\r\nBDAY:--0301\r\nEND:VCARD\r\n",
            ),
        ] {
            Replica::open(&replica_path(&paths, name))
                .unwrap()
                .replace_all(
                    &[Resource {
                        href: "item".into(),
                        etag: None,
                        body: body.as_bytes().to_vec(),
                    }],
                    &[(meta::REFRESHED, Some("1"))],
                )
                .unwrap();
        }
        scan_vault(&paths, ScanMode::Full).unwrap();
        (dir, paths)
    }

    fn guard(paths: &VaultPaths, profile: &str) -> ProfilePermissionGuard {
        ProfilePermissionGuard::new(
            paths,
            resolve_permission_profile(paths, Some(profile)).unwrap(),
        )
    }

    #[test]
    fn calendar_bases_list_occurrences_with_view_filters() {
        let (_dir, paths) = vault();
        let report = evaluate_base_file(&paths, "events.base").unwrap();
        assert!(report.non_reproducible);
        assert!(report.diagnostics.is_empty(), "{:?}", report.diagnostics);
        let rows = &report.views[0].rows;
        let starts: Vec<&Value> = rows.iter().map(|row| &row.properties["start"]).collect();
        assert_eq!(
            starts,
            [
                "2026-12-01T09:00:00",
                "2026-12-08T09:00:00",
                "2026-12-15T09:00:00"
            ]
        );
        assert_eq!(rows[0].file_name, "Standup");
        assert!(rows[0].document_path.starts_with("pim://team/standup@"));
        assert_eq!(rows[0].properties["source"], "team");
    }

    #[test]
    fn reproducible_renders_leave_sources_out_unless_named() {
        use crate::{render_evaluated_markdown, EvaluatedMarkdownOptions};
        let (_dir, paths) = vault();
        let render = |deterministic: bool, guard: Option<&ProfilePermissionGuard>| {
            render_evaluated_markdown(
                &paths,
                "![[events.base]]\n",
                &EvaluatedMarkdownOptions {
                    source_path: Some("Note.md"),
                    guard: guard.map(|guard| guard as &dyn crate::PermissionGuard),
                    deterministic,
                    ..EvaluatedMarkdownOptions::default()
                },
            )
            .markdown
        };
        assert!(render(false, None).contains("Standup"));
        let published = render(true, None);
        assert!(!published.contains("Standup"), "{published}");
        assert!(
            published.contains("reproducible output leaves out"),
            "{published}"
        );
        let all = guard(&paths, "unrestricted");
        assert!(!render(true, Some(&all)).contains("Standup"));
        let team = guard(&paths, "team-reader");
        assert!(render(true, Some(&team)).contains("Standup"));
    }

    #[test]
    fn bases_sources_follow_the_guard_source_scope() {
        let (_dir, paths) = vault();
        let readonly = guard(&paths, "readonly");
        let hidden = evaluate_base_file_with_guard(&paths, "events.base", &readonly).unwrap();
        assert!(hidden.views[0].rows.is_empty());

        let team = guard(&paths, "team-reader");
        let events = evaluate_base_file_with_guard(&paths, "events.base", &team).unwrap();
        assert_eq!(events.views[0].rows.len(), 3);
        let people = evaluate_base_file_with_guard(&paths, "people.base", &team).unwrap();
        assert!(people.views[0].rows.is_empty(), "`people` is not named");

        let all = guard(&paths, "unrestricted");
        let people = evaluate_base_file_with_guard(&paths, "people.base", &all).unwrap();
        let row = &people.views[0].rows[0];
        assert_eq!(row.file_name, "Kim");
        assert_eq!(row.properties["email"], "kim@example.invalid");
        assert_eq!(row.properties["birthday"], "--03-01");
        assert!(people.non_reproducible);
    }
}
