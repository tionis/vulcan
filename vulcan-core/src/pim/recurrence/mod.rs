//! Recurrence rules and their expansion, in civil (wall-clock) time.
//!
//! RFC 5545 computes recurrences in the local time of `DTSTART`. The rule
//! layer here works on civil date-times; mapping them to instants, including
//! DST gaps and repeated hours, is the job of the set layer.

pub mod expand;
pub mod rule;

#[cfg(test)]
mod corpus_tests;

pub use expand::{expand, expand_matching, Bounds, Expansion, Truncation};
pub use rule::{Frequency, Rule, WeekdayNum};
