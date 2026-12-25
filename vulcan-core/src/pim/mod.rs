//! Calendars and contacts: lossless iCalendar and vCard handling, typed
//! projections, and recurrence expansion.
//!
//! See `docs/specs/calendars-and-contacts.md`. Everything here is
//! synchronous and network-free; `replica` stores what `vulcan-app` fetches.

pub mod bases;
pub mod contentline;
pub mod full_calendar;
pub mod ical;
pub mod identity;
pub mod occurrences;
pub mod plugin_settings;
pub mod recurrence;
pub mod replica;
pub mod report;
pub mod todos;
pub mod tz;
pub mod vcard;
mod windows_zones;

#[cfg(test)]
mod vendor_tests;
