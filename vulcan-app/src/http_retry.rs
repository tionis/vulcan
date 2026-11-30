//! Retry pacing shared by the HTTP connectors (Outline, SilverBullet).

use reqwest::header::RETRY_AFTER;
use std::time::Duration;

/// The longest `Retry-After` the client honors; a server asking for more is
/// waited on this long, and the run's own time limit still applies.
pub(crate) const MAX_RETRY_AFTER: Duration = Duration::from_secs(60);

/// Exponential backoff with jitter: 100 ms doubling to 1.6 s, plus up to the
/// same again at random, so several runners retrying one server spread out.
pub(crate) fn exponential_backoff(attempt: u32) -> Duration {
    let base = 100_u64.saturating_mul(1_u64 << attempt.min(4));
    Duration::from_millis(base + jitter_millis(base))
}

/// A pseudo-random delay below `bound` milliseconds, from the clock's
/// sub-second nanoseconds: enough to spread retries, with no RNG dependency.
fn jitter_millis(bound: u64) -> u64 {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| u64::from(elapsed.subsec_nanos()));
    if bound == 0 {
        0
    } else {
        nanos.wrapping_mul(0x9E37_79B9_7F4A_7C15) % bound
    }
}

pub(crate) fn retry_after_delay(headers: &reqwest::header::HeaderMap) -> Option<Duration> {
    let seconds = headers
        .get(RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim()
        .parse::<f64>()
        .ok()?;
    if !seconds.is_finite() || seconds < 0.0 {
        return None;
    }
    Duration::try_from_secs_f64(seconds)
        .ok()
        .map(|delay| delay.min(MAX_RETRY_AFTER))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_after_accepts_outline_fractional_seconds_and_rejects_invalid_values() {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(RETRY_AFTER, "59.693".parse().expect("header"));
        assert_eq!(
            retry_after_delay(&headers),
            Some(Duration::from_millis(59_693))
        );
        headers.insert(RETRY_AFTER, "not-a-delay".parse().expect("header"));
        assert_eq!(retry_after_delay(&headers), None);
        headers.insert(RETRY_AFTER, "1e300".parse().expect("header"));
        assert_eq!(retry_after_delay(&headers), None);
    }

    #[test]
    fn retries_back_off_with_bounded_jitter_and_cap_retry_after() {
        for attempt in 0..8 {
            let base = 100_u64 << attempt.min(4);
            let delay = exponential_backoff(attempt).as_millis();
            assert!(
                (u128::from(base)..u128::from(base * 2)).contains(&delay),
                "attempt {attempt}: {delay} ms"
            );
        }
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(RETRY_AFTER, "86400".parse().expect("header"));
        assert_eq!(retry_after_delay(&headers), Some(MAX_RETRY_AFTER));
    }
}
