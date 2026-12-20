//! Computations of the worldbuilding model (spec repository
//! `forge.tionis.dev/eric/worldbuilding-model`, `spec/algorithms.md`).
//!
//! Every result must agree bit for bit with the TypeScript library: the
//! arithmetic follows the order the algorithms write, with one correctly
//! rounded `+ − × ÷` or `sqrt` per step and no fused multiply-add
//! (algorithms A.0). The golden vectors in `tests/fixtures/wb_vectors` pin
//! them.
//!
//! - [`time`]: precision, calendars (`none`, `gregorian`, `linear`),
//!   resolution of time values to bounds, `before` and `holds`.
//! - [`correlate`]: converting values and durations between timelines.
//! - [`distance`]: distances within a plane, sphere or graph frame.
//!
//! Inputs deserialize from the model's YAML or JSON form. References to
//! calendars, timelines and eras are plain names here; callers resolve the
//! vault's wikilinks to those names.

// `(a + b) / 2` is the order the algorithms write; `f64::midpoint` rounds
// differently in edge cases and would break bit-for-bit agreement.
#![allow(clippy::manual_midpoint)]

pub mod check;
pub mod correlate;
pub mod distance;
pub mod explain;
mod js;
pub mod overlay;
pub mod position;
pub mod space;
pub mod time;
