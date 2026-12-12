//! Short idle reuse after actual use; never preloads a feature at application startup.
use std::time::{Duration, Instant};

const REPEAT_WINDOW: Duration = Duration::from_secs(10 * 60);
const SINGLE_IDLE: Duration = Duration::from_secs(60);
const FREQUENT_IDLE: Duration = Duration::from_secs(5 * 60);

#[derive(Default)]
pub struct RecentUse {
    last_used: Option<Instant>,
    idle_since: Option<Instant>,
    frequent: bool,
}

impl RecentUse {
    pub fn begin(&mut self, now: Instant) {
        self.frequent = self
            .last_used
            .is_some_and(|last| now.saturating_duration_since(last) <= REPEAT_WINDOW);
        self.last_used = Some(now);
        self.idle_since = None;
    }

    pub fn active(&mut self) {
        self.idle_since = None;
    }

    pub fn finish(&mut self, now: Instant) {
        self.idle_since.get_or_insert(now);
    }

    pub fn idle_limit(&self) -> Duration {
        if self.frequent {
            FREQUENT_IDLE
        } else {
            SINGLE_IDLE
        }
    }

    pub fn expired(&self, now: Instant) -> bool {
        self.idle_since
            .is_some_and(|idle| now.saturating_duration_since(idle) >= self.idle_limit())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cold_features_stay_cold_and_inflight_work_never_expires() {
        let mut usage = RecentUse::default();
        let now = Instant::now();
        assert!(!usage.expired(now + Duration::from_secs(3600)));
        usage.begin(now);
        assert!(!usage.expired(now + Duration::from_secs(3600)));
        usage.finish(now + Duration::from_secs(5));
        assert!(!usage.expired(now + Duration::from_secs(64)));
        assert!(usage.expired(now + Duration::from_secs(65)));
    }
    #[test]
    fn repeated_use_stays_warm_temporarily_and_long_gaps_reset_it() {
        let mut usage = RecentUse::default();
        let now = Instant::now();
        usage.begin(now);
        usage.finish(now);
        usage.begin(now + Duration::from_secs(30));
        usage.finish(now + Duration::from_secs(40));
        assert_eq!(usage.idle_limit(), FREQUENT_IDLE);
        assert!(!usage.expired(now + Duration::from_secs(339)));
        assert!(usage.expired(now + Duration::from_secs(340)));
        usage.active();
        assert!(!usage.expired(now + Duration::from_secs(3600)));
        usage.begin(now + Duration::from_secs(1200));
        usage.finish(now + Duration::from_secs(1200));
        assert_eq!(usage.idle_limit(), SINGLE_IDLE);
    }
}
