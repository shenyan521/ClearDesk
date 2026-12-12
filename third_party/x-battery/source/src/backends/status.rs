//! 连接证据和电量采样分别保存；查询超时不等于设备断开。
use crate::device::{Battery, ReadingQuality};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, Default)]
pub struct Status {
    pub battery: Option<Battery>,
    pub measured_at: Option<Instant>,
    /// 最近一次在已连接状态下由系统缓存确认电量的时刻（如 Windows 蓝牙 PnP 电量属性）。
    pub confirmed_at: Option<Instant>,
    pub queried_at: Option<Instant>,
    pub connection_known: bool,
    pub connected: bool,
    pub quality: ReadingQuality,
}

impl Status {
    fn valid_battery(battery: Option<&Battery>) -> Option<&Battery> {
        battery.filter(|battery| {
            battery.percent.is_none_or(|percent| percent <= 100)
                && battery.estimated_percent.is_none_or(|percent| percent <= 100)
                && (battery.percent.is_some()
                    || battery.level.is_some()
                    || battery.estimated_percent.is_some()
                    || battery.charging.is_some()
                    || battery.voltage_mv.is_some())
        })
    }

    fn has_active_confirmation(&self, now: Instant, lifetime: Duration) -> bool {
        self.connected
            && self.battery.is_some()
            && self
                .confirmed_at
                .is_some_and(|confirmed| now.saturating_duration_since(confirmed) < lifetime)
    }

    pub fn clear_battery(&mut self) {
        self.battery = None;
        self.measured_at = None;
        self.confirmed_at = None;
        self.quality = ReadingQuality::Unknown;
    }

    /// 当系统明确确认蓝牙设备仍在线且系统缓存电量有效时，保留可见的缓存电量状态。
    pub fn confirm_cached(&mut self, now: Instant, battery: Option<&Battery>) {
        if self.connected && Self::valid_battery(battery).is_some() && self.battery.is_some() {
            self.confirmed_at = Some(now);
            if self.quality == ReadingQuality::Stale {
                self.quality = ReadingQuality::Cached;
            }
        }
    }

    pub fn expire(&mut self, now: Instant, lifetime: Duration) -> bool {
        let expired = self
            .measured_at
            .is_some_and(|measured| now.saturating_duration_since(measured) >= lifetime);
        if !expired {
            return false;
        }
        if self.has_active_confirmation(now, lifetime) {
            if self.quality == ReadingQuality::Live {
                self.quality = ReadingQuality::Cached;
                return true;
            }
            return false;
        }
        if self.quality != ReadingQuality::Stale {
            self.quality = ReadingQuality::Stale;
            return true;
        }
        false
    }

    pub fn observe(&mut self, connected: Option<bool>, battery: Option<&Battery>, now: Instant,
        lifetime: Duration) {
        self.observe_sample(connected, battery, Some(now), now, lifetime);
    }

    pub fn observe_sample(&mut self, connected: Option<bool>, battery: Option<&Battery>,
        measured: Option<Instant>, now: Instant, lifetime: Duration) {
        self.queried_at = Some(now);
        self.connection_known = connected.is_some();
        if let Some(connected) = connected {
            self.connected = connected;
            if !connected {
                self.confirmed_at = None;
            }
        }
        let valid = Self::valid_battery(battery);
        if connected == Some(true) {
            if let Some(battery) = valid {
                // A fresh charge-only report replaces the whole sample. Its
                // missing percentage must clear the old number, not renew it.
                if battery.percent.is_some() || battery.level.is_some()
                    || battery.estimated_percent.is_some() || battery.charging.is_some() {
                    let measured = measured.unwrap_or(now).min(now);
                    if self.measured_at.is_none_or(|previous| measured > previous) {
                        self.measured_at = Some(measured);
                        self.confirmed_at = None;
                        self.battery = Some(battery.clone());
                    }
                    // 持续监听器重复发布仍然新鲜的同一采样，不延长测量时间，也不切成“上次电量”。
                    if self.measured_at == Some(measured) && now.saturating_duration_since(measured) < lifetime {
                        self.quality = ReadingQuality::Live;
                        return;
                    }
                }
            }
        }
        self.quality = match self.measured_at {
            Some(measured) if self.connected && now.saturating_duration_since(measured) < lifetime => ReadingQuality::Cached,
            Some(_) if self.has_active_confirmation(now, lifetime) => ReadingQuality::Cached,
            Some(_) => ReadingQuality::Stale,
            None => ReadingQuality::Unknown,
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn battery(percent: u8) -> Battery {
        Battery { estimated_percent: None, percent: Some(percent), charging: Some(false), voltage_mv: None,
            approximate: false, level: None }
    }

    #[test]
    fn silence_retains_connection_and_valid_sample_without_extending_its_age() {
        let now = Instant::now();
        let mut state = Status::default();
        state.observe(Some(true), Some(&battery(75)), now, Duration::from_secs(10));
        state.observe(None, None, now + Duration::from_secs(3), Duration::from_secs(10));
        assert!(state.connected);
        assert!(!state.connection_known);
        assert_eq!(state.quality, ReadingQuality::Cached);
        assert_eq!(state.measured_at, Some(now));
        state.observe(None, None, now + Duration::from_secs(10), Duration::from_secs(10));
        assert_eq!(state.quality, ReadingQuality::Stale);
        assert_eq!(state.battery.unwrap().percent, Some(75));
    }

    #[test]
    fn invalid_percent_does_not_replace_a_valid_sample() {
        let now = Instant::now();
        let mut state = Status::default();
        state.observe(Some(true), Some(&battery(75)), now, Duration::from_secs(10));
        state.observe(Some(true), Some(&battery(255)), now + Duration::from_secs(1), Duration::from_secs(10));
        assert_eq!(state.battery.unwrap().percent, Some(75));
        assert_eq!(state.measured_at, Some(now));
        assert_eq!(state.quality, ReadingQuality::Cached);
    }

    #[test]
    fn explicit_disconnect_preserves_history_and_wake_replaces_it() {
        let now = Instant::now();
        let mut state = Status::default();
        state.observe(Some(true), Some(&battery(75)), now, Duration::from_secs(10));
        state.observe(Some(false), None, now, Duration::from_secs(10));
        assert!(!state.connected);
        assert!(state.connection_known);
        assert_eq!(state.quality, ReadingQuality::Stale);
        state.observe(Some(true), Some(&battery(74)), now + Duration::from_secs(1), Duration::from_secs(10));
        assert!(state.connected);
        assert_eq!(state.quality, ReadingQuality::Live);
        assert_eq!(state.battery.unwrap().percent, Some(74));
    }

    #[test]
    fn repeatedly_querying_a_passive_sample_does_not_extend_its_measurement_time() {
        let now = Instant::now();
        let mut state = Status::default();
        state.observe_sample(Some(true), Some(&battery(75)), Some(now), now, Duration::from_secs(8));
        state.observe_sample(Some(true), Some(&battery(75)), Some(now), now + Duration::from_secs(5), Duration::from_secs(8));
        assert_eq!(state.quality, ReadingQuality::Live);
        state.observe_sample(Some(true), Some(&battery(75)), Some(now), now + Duration::from_secs(8), Duration::from_secs(8));
        assert_eq!(state.measured_at, Some(now));
        assert_eq!(state.quality, ReadingQuality::Stale);
    }

    #[test]
    fn sample_expires_without_a_new_poll_or_a_false_connection_change() {
        let now = Instant::now();
        let mut state = Status::default();
        state.observe(Some(true), Some(&battery(75)), now, Duration::from_secs(8));
        assert!(state.expire(now + Duration::from_secs(8), Duration::from_secs(8)));
        assert_eq!(state.quality, ReadingQuality::Stale);
        assert_eq!(state.queried_at, Some(now));
        assert!(state.connected);
    }

    #[test]
    fn charging_without_percentage_replaces_the_old_number_and_expires_normally() {
        let now = Instant::now();
        let lifetime = Duration::from_secs(120);
        let charge_only = Battery { percent: None, estimated_percent: None,
            charging: Some(true), voltage_mv: None, approximate: false, level: None };
        for prior in [false, true] {
            let mut state = Status::default();
            if prior { state.observe(Some(true), Some(&battery(47)), now, lifetime); }
            let measured = now + Duration::from_secs(10);
            state.observe_sample(Some(true), Some(&charge_only), Some(measured), measured, lifetime);
            assert_eq!(state.quality, ReadingQuality::Live);
            assert_eq!(state.battery.as_ref().unwrap().percent, None);
            assert_eq!(state.battery.as_ref().unwrap().charging, Some(true));
            state.observe_sample(None, None, None, measured + lifetime, lifetime);
            assert_eq!(state.measured_at, Some(measured));
            assert_eq!(state.quality, ReadingQuality::Stale);
            state.observe_sample(Some(true), Some(&battery(48)), Some(measured + lifetime), measured + lifetime, lifetime);
            assert_eq!(state.quality, ReadingQuality::Live);
            assert_eq!(state.battery.as_ref().unwrap().percent, Some(48));
        }
    }

    #[test]
    fn confirmed_os_cache_stays_visible_while_connected_and_expires_on_disconnect_or_silence() {
        let now = Instant::now();
        let lifetime = Duration::from_secs(120);
        let sample = battery(90);
        let mut state = Status::default();

        state.observe_sample(Some(true), Some(&sample), Some(now), now, lifetime);
        state.confirm_cached(now, Some(&sample));
        assert_eq!(state.quality, ReadingQuality::Live);
        assert_eq!(state.battery.as_ref().and_then(|b| b.percent), Some(90));

        // 超过样本寿命前仍为 Live，确认时刻随轮询推进。
        let t90 = now + Duration::from_secs(90);
        state.observe_sample(Some(true), Some(&sample), Some(now), t90, lifetime);
        state.confirm_cached(t90, Some(&sample));
        assert_eq!(state.quality, ReadingQuality::Live);

        // 到达样本寿命边界时即使后台轮询尚未回包，也仅过渡为 Cached 而不丢失电量显示。
        let t120 = now + lifetime;
        assert!(state.expire(t120, lifetime));
        assert_eq!(state.quality, ReadingQuality::Cached);
        assert_eq!(state.measured_at, Some(now));

        // 持续轮询确认设备在线与缓存电量有效时，长期保持 Cached。
        let t300 = now + Duration::from_secs(300);
        state.observe_sample(None, None, None, t300, lifetime);
        state.observe_sample(Some(true), Some(&sample), Some(now), t300, lifetime);
        state.confirm_cached(t300, Some(&sample));
        assert_eq!(state.quality, ReadingQuality::Cached);
        assert!(!state.expire(t300 + Duration::from_secs(30), lifetime));
        assert_eq!(state.battery.as_ref().and_then(|b| b.percent), Some(90));

        // 一旦电量真正变化并带来更新的采样时刻，立刻恢复为 Live。
        let t360 = now + Duration::from_secs(360);
        let drop = battery(89);
        state.observe_sample(Some(true), Some(&drop), Some(t360), t360, lifetime);
        state.confirm_cached(t360, Some(&drop));
        assert_eq!(state.quality, ReadingQuality::Live);
        assert_eq!(state.battery.as_ref().and_then(|b| b.percent), Some(89));

        // 断开连接时立刻清理确认状态并标为过期。
        state.observe(Some(false), None, t360 + Duration::from_secs(5), lifetime);
        assert!(!state.connected);
        assert_eq!(state.quality, ReadingQuality::Stale);
        assert!(state.confirmed_at.is_none());

        // 若已确认的在线状态后续完全失联超时，也会在 confirmation 寿命到期后转为 Stale。
        let mut silent = Status::default();
        silent.observe_sample(Some(true), Some(&sample), Some(now), now, lifetime);
        silent.confirm_cached(now, Some(&sample));
        let t150 = now + Duration::from_secs(150);
        silent.observe_sample(Some(true), Some(&sample), Some(now), t150, lifetime);
        silent.confirm_cached(t150, Some(&sample));
        assert!(silent.expire(t150 + lifetime, lifetime));
        assert_eq!(silent.quality, ReadingQuality::Stale);
    }
}
