//! Helpers shared by the tests of every Vulcan crate. Only ever a
//! dev-dependency.

use std::sync::OnceLock;
use std::time::Duration;

/// The factor `VULCAN_TEST_TIME_SCALE` sets (a number of at least 1, default
/// 1). CI raises it on runners that start processes and serve sockets
/// several times slower than the others under the suite's parallel load.
#[must_use]
pub fn time_scale() -> f64 {
    static SCALE: OnceLock<f64> = OnceLock::new();
    *SCALE.get_or_init(|| parse_scale(std::env::var("VULCAN_TEST_TIME_SCALE").ok().as_deref()))
}

/// `duration` stretched by [`time_scale`]. Every deadline, read timeout and
/// "returns well before" cap a test waits on goes through this, so a slow
/// runner gets more patience without slowing a test that succeeds: waits
/// poll and return as soon as their condition holds. Sleeps and limits that
/// measure the product's own windows (a 5 s retract window, a debounce)
/// must not be scaled.
#[must_use]
pub fn patient(duration: Duration) -> Duration {
    duration.mul_f64(time_scale())
}

fn parse_scale(value: Option<&str>) -> f64 {
    value
        .and_then(|value| value.trim().parse::<f64>().ok())
        .filter(|scale| scale.is_finite() && *scale >= 1.0)
        .unwrap_or(1.0)
}

#[cfg(test)]
mod tests {
    use super::parse_scale;

    #[test]
    fn the_scale_defaults_to_one_and_never_shrinks() {
        assert!((parse_scale(None) - 1.0).abs() < f64::EPSILON);
        assert!((parse_scale(Some(" 3 ")) - 3.0).abs() < f64::EPSILON);
        assert!((parse_scale(Some("2.5")) - 2.5).abs() < f64::EPSILON);
        for ignored in ["0.5", "0", "-2", "inf", "NaN", "fast", ""] {
            assert!(
                (parse_scale(Some(ignored)) - 1.0).abs() < f64::EPSILON,
                "{ignored}"
            );
        }
    }
}
