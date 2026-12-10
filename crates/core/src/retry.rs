use std::time::Duration;

const MAX_ATTEMPTS: u32 = 8;
const MAX_DELAY: Duration = Duration::from_secs(15 * 60);

pub trait JitterRng: Send + Sync {
    /// Returns a duration in the inclusive range from zero to `max`.
    fn jitter(&self, max: Duration) -> Duration;
}

#[derive(Debug, Default, Clone, Copy)]
pub struct ZeroJitter;

impl JitterRng for ZeroJitter {
    fn jitter(&self, _max: Duration) -> Duration {
        Duration::ZERO
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct RandomJitter;

impl JitterRng for RandomJitter {
    fn jitter(&self, max: Duration) -> Duration {
        rand::random_range(Duration::ZERO..=max)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct RetryPolicy<R> {
    rng: R,
}

impl<R: JitterRng> RetryPolicy<R> {
    pub const fn new(rng: R) -> Self {
        Self { rng }
    }

    /// Returns the backoff for a zero-based attempt, with additive jitter up to the base delay.
    pub fn next_delay(&self, attempt: u32) -> Option<Duration> {
        if attempt >= MAX_ATTEMPTS {
            return None;
        }
        let base = Duration::from_secs(2 << attempt).min(MAX_DELAY);
        let jitter = self.rng.jitter(base);
        Some(base.saturating_add(jitter).min(MAX_DELAY))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exponential_backoff_stops_after_eight_attempts() {
        let policy = RetryPolicy::new(ZeroJitter);
        for (attempt, seconds) in (0..8).zip([2, 4, 8, 16, 32, 64, 128, 256]) {
            let expected = Duration::from_secs(seconds);
            assert!(expected <= MAX_DELAY);
            assert_eq!(policy.next_delay(attempt), Some(expected));
        }
        assert_eq!(policy.next_delay(8), None);
        assert_eq!(policy.next_delay(u32::MAX), None);
    }

    #[test]
    fn applies_injected_jitter_to_the_delay() {
        struct MaxJitter;

        impl JitterRng for MaxJitter {
            fn jitter(&self, max: Duration) -> Duration {
                max
            }
        }

        let policy = RetryPolicy::new(MaxJitter);
        assert_eq!(policy.next_delay(0), Some(Duration::from_secs(4)));
        assert_eq!(policy.next_delay(7), Some(Duration::from_secs(512)));
    }
}
