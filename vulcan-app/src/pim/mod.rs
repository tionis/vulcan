//! Calendar and contact reference sources: read-only remote collections held
//! in a derived device-local replica (design document §4.2,
//! `docs/specs/calendars-and-contacts.md`).
//!
//! A source is an `[integrations.routes.<name>]` with a `webcal`, `caldav` or
//! `carddav` connector. Nothing here writes to the vault, and nothing outbound
//! selects from a replica.

#[cfg(feature = "web")]
mod dav;
pub mod feed;
pub mod full_calendar;
pub mod meeting;
pub mod query;
pub mod replica;
pub mod sources;
pub mod types;
#[cfg(feature = "web")]
mod webcal;

pub use query::{
    birthdays_on, find_contact, find_events, search_contacts, source_agenda, SourceAgenda,
    SourceBirthday, SourceContact, SourceEvent, SourceOccurrence,
};
pub use sources::{
    list_sources, reference_routes, refresh_route, refresh_source, resolve_endpoint,
    RefreshOutcome, RefreshReport, SourceStatus,
};
