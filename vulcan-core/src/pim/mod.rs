//! Calendars and contacts: lossless iCalendar and vCard handling, typed
//! projections, and recurrence expansion.
//!
//! See `docs/specs/calendars-and-contacts.md`. Everything here is
//! synchronous and network-free; sources and replicas live in `vulcan-app`.

pub mod contentline;
pub mod ical;
pub mod identity;
pub mod occurrences;
pub mod recurrence;
pub mod report;
pub mod tz;
pub mod vcard;
mod windows_zones;

#[cfg(test)]
mod vendor_tests;
