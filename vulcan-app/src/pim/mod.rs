//! Calendar and contact reference sources: read-only remote collections held
//! in a derived device-local replica (design document §4.2,
//! `docs/specs/calendars-and-contacts.md`).
//!
//! A source is an `[integrations.routes.<name>]` with a `webcal`, `caldav` or
//! `carddav` connector. Nothing here writes to the vault, and nothing outbound
//! selects from a replica.

#[cfg(feature = "web")]
mod dav;
pub mod delta;
pub mod doctor;
pub mod fanout;
pub mod feed;
pub mod free;
pub mod full_calendar;
pub mod inbox;
#[cfg(feature = "web")]
pub mod jmap;
pub mod js;
pub mod meeting;
pub mod person;
pub mod query;
pub mod reminders;
pub mod replica;
pub mod sources;
pub mod tasks;
pub mod types;
#[cfg(feature = "web")]
mod webcal;

pub use delta::{ItemKey, SourceDelta};
pub use fanout::{fan_out_source_change, SourceFanOut};
pub use free::{free_slots, source_free, FreeOptions, FreeSlot, SourceFree};
pub use query::{
    birthdays_on, find_contact, find_events, search_contacts, source_agenda, source_generations,
    SourceAgenda, SourceBirthday, SourceContact, SourceEvent, SourceFreshness, SourceOccurrence,
    SourceTask,
};
pub use sources::{
    list_sources, reference_routes, refresh_for_read, refresh_route, refresh_route_with,
    refresh_source, resolve_endpoint, route_max_age_seconds, route_poll_bounds_seconds,
    ReadRefresh, ReadScope, RefreshOutcome, RefreshReport, SourceStatus, StaleSource,
};
pub use tasks::{source_tasks, SourceTasks, TaskStatusFilter};

/// The zone calendar views use: the vault's reminder timezone
/// (`tasks.reminders.timezone`), else the device's.
pub fn vault_time_zone(
    config: &vulcan_core::VaultConfig,
) -> Result<jiff::tz::TimeZone, crate::AppError> {
    Ok(
        crate::tasks::reminders::ReminderTimezone::from_config(&config.tasks.reminders)?
            .time_zone()
            .clone(),
    )
}
