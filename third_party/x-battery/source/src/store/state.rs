use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};

pub const MAX_AUTO_ATTEMPTS: u8 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Unsupported,
    Idle,
    Checking,
    Available,
    Current,
    CheckFailed,
    Downloading,
    AwaitingPreparation,
    Preparing,
    Installing,
    Installed,
    Restarting,
    RestartFailed,
    Canceled,
    UpdateFailed,
}

impl Phase {
    pub fn busy(self) -> bool {
        matches!(
            self,
            Self::Checking
                | Self::Downloading
                | Self::AwaitingPreparation
                | Self::Preparing
                | Self::Installing
                | Self::Installed
                | Self::Restarting
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    Windows(i32),
    TimedOut,
    LowBattery,
    WifiRecommended,
    WifiRequired,
    Unexpected,
}

impl Failure {
    pub fn diagnostic(self) -> String {
        match self {
            Self::Windows(code) => format!("HRESULT=0x{:08X}", code as u32),
            _ => format!("{self:?}"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstallStage {
    Pending,
    Downloading,
    Deploying,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InstallProgress {
    pub stage: InstallStage,
    /// 0..=100 的百分比进度。
    pub percent: u8,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct View {
    pub phase: Phase,
    pub available: bool,
    pub mandatory: bool,
    pub home_visible: bool,
    pub failure: Option<Failure>,
    pub last_checked_day: Option<u32>,
    pub progress: Option<InstallProgress>,
    pub downloaded: bool,
    pub restart_wait_secs: Option<u8>,
    pub portable: bool,
    pub latest_version: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct Record {
    pub schema: u8,
    pub app_version: String,
    pub auto_check_day: Option<u32>,
    pub last_checked_day: Option<u32>,
    pub available: bool,
    pub mandatory: bool,
    pub dismissed_day: Option<u32>,
    pub prompted_day: Option<u32>,
    pub notified_day: Option<u32>,
    pub latest_version: Option<String>,
}

impl Record {
    pub fn for_version(self, version: &str) -> Self {
        if self.schema == 1 && self.app_version == version {
            self
        } else {
            Self {
                schema: 1,
                app_version: version.into(),
                ..Default::default()
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckKind {
    Automatic,
    Manual,
    BeforeUpdate,
}

pub struct State {
    pub record: Record,
    pub phase: Phase,
    pub failure: Option<Failure>,
    pub progress: Option<InstallProgress>,
    pub downloaded: bool,
    pub check_kind: CheckKind,
    pub retry_at: Option<Instant>,
    pub pending_update: bool,
    /// 当前是否正处于由 `Mandatory` 自动触发的后台静默更新流程中（只允许静默安装，绝不意外弹系统 UAC）。
    pub auto_mandatory_active: bool,
    /// 单次进程运行期间是否已自动尝试过强制更新，防止失败或取消后进入重试死循环。
    mandatory_auto_attempted: bool,
    automatic_attempts: u8,
}

impl State {
    pub fn new(record: Record, supported: bool) -> Self {
        let phase = if !supported {
            Phase::Unsupported
        } else if record.available {
            Phase::Available
        } else {
            Phase::Idle
        };
        Self {
            record,
            phase,
            failure: None,
            progress: None,
            downloaded: false,
            check_kind: CheckKind::Automatic,
            retry_at: None,
            pending_update: false,
            auto_mandatory_active: false,
            mandatory_auto_attempted: false,
            automatic_attempts: 0,
        }
    }

    pub fn begin_check(&mut self, kind: CheckKind, day: u32) -> bool {
        if self.phase == Phase::Unsupported || self.phase.busy() {
            return false;
        }
        if kind == CheckKind::Automatic {
            // 跨自然日后重置当日自动重试计数，支持软件长期常驻后台跨天检查。
            if self.record.auto_check_day != Some(day) {
                self.automatic_attempts = 0;
            }
            // 若缓存已标记存在强制热修，新进程首次启动允许当天再次复查以便重新尝试静默安装。
            if self.automatic_attempts == 0
                && self.record.auto_check_day == Some(day)
                && !self.record.mandatory
            {
                return false;
            }
            if self.automatic_attempts >= MAX_AUTO_ATTEMPTS {
                return false;
            }
            self.automatic_attempts += 1;
        }
        self.record.auto_check_day = Some(day);
        self.check_kind = kind;
        if kind == CheckKind::BeforeUpdate {
            self.pending_update = false;
            self.auto_mandatory_active = false;
        }
        if kind == CheckKind::Manual {
            // 在手动检查发起时清除旧的抑制记录，确保检查进行期间用户新点的“稍后”不会被检查完成覆盖。
            self.record.dismissed_day = None;
            self.record.prompted_day = None;
            self.record.notified_day = None;
        }
        self.retry_at = None;
        self.phase = Phase::Checking;
        self.failure = None;
        self.progress = None;
        self.downloaded = false;
        true
    }

    /// 登记来自通知按钮或冷启动的「立即更新」意图：
    /// 若当前正在检查更新，则直接将本次检查升级为 `BeforeUpdate` 并在检查完成后衔接安装；
    /// 若当前空闲，返回 `true` 提示调用方立即发起更新前检查。
    pub fn request_update(&mut self) -> bool {
        if self.phase == Phase::Unsupported {
            return false;
        }
        self.auto_mandatory_active = false;
        if matches!(
            self.phase,
            Phase::AwaitingPreparation
                | Phase::Downloading
                | Phase::Preparing
                | Phase::Installing
                | Phase::Installed
                | Phase::Restarting
        ) {
            self.pending_update = false;
            return false;
        }
        if self.phase == Phase::Checking {
            self.pending_update = true;
            self.check_kind = CheckKind::BeforeUpdate;
            return false;
        }
        self.pending_update = true;
        true
    }

    pub fn take_pending_update(&mut self) -> bool {
        if !self.pending_update || self.phase == Phase::Unsupported || self.phase.busy() {
            return false;
        }
        self.pending_update = false;
        true
    }

    #[cfg(test)]
    pub fn checked(&mut self, available: bool, day: u32) {
        self.checked_with_mandatory(available, false, false, day);
    }

    /// 处理商店检查结果，并在检测到 `Mandatory` 强制更新且允许静默下载时自动衔接安装准备阶段。
    /// 返回 `true` 表示本次由强制更新自动触发了后台静默更新流程。
    pub fn checked_with_mandatory(
        &mut self,
        available: bool,
        mandatory: bool,
        can_silent: bool,
        day: u32,
    ) -> bool {
        let mandatory = available && mandatory;
        let escalated = mandatory && !self.record.mandatory;
        self.record.available = available;
        self.record.mandatory = mandatory;
        if mandatory {
            self.record.dismissed_day = None;
            if escalated {
                self.record.prompted_day = None;
                self.record.notified_day = None;
            }
        }
        self.record.last_checked_day = Some(day);
        self.retry_at = None;
        self.failure = None;
        self.progress = None;
        self.downloaded = false;
        let upgrade = std::mem::take(&mut self.pending_update);
        if !available {
            self.auto_mandatory_active = false;
            self.phase = Phase::Current;
            return false;
        }
        if self.check_kind == CheckKind::BeforeUpdate || upgrade {
            self.auto_mandatory_active = false;
            self.phase = Phase::AwaitingPreparation;
            return false;
        }
        if mandatory && can_silent && !self.mandatory_auto_attempted {
            self.mandatory_auto_attempted = true;
            self.auto_mandatory_active = true;
            self.phase = Phase::AwaitingPreparation;
            return true;
        }
        self.auto_mandatory_active = false;
        self.phase = Phase::Available;
        false
    }

    /// 自动静默强制更新期间若系统静默能力退化（如切到按流量计费网络），平滑退回可见提示态，
    /// 避免在后台意外弹出交互式商店权限窗口打扰用户。
    pub fn fallback_mandatory_to_prompt(&mut self) {
        self.auto_mandatory_active = false;
        self.phase = Phase::Available;
        self.failure = None;
        self.progress = None;
        self.downloaded = false;
    }

    pub fn check_failed(&mut self, failure: Failure, now: Instant) {
        self.phase = Phase::CheckFailed;
        self.failure = Some(failure);
        self.progress = None;
        self.pending_update = false;
        self.retry_at = if self.check_kind == CheckKind::Automatic
            && self.automatic_attempts < MAX_AUTO_ATTEMPTS
        {
            Some(
                now + Duration::from_secs(if self.automatic_attempts == 1 {
                    30
                } else {
                    120
                }),
            )
        } else {
            None
        };
    }

    pub fn retry_due(&self, now: Instant) -> bool {
        !self.phase.busy() && self.retry_at.is_some_and(|deadline| now >= deadline)
    }

    pub fn daily_auto_check_due(&self, day: u32) -> bool {
        self.phase != Phase::Unsupported
            && !self.phase.busy()
            && self.record.auto_check_day != Some(day)
    }

    pub fn dismiss(&mut self, day: u32) {
        self.pending_update = false;
        if !self.record.mandatory {
            self.record.dismissed_day = Some(day);
        }
    }

    pub fn take_prompt(&mut self, home_active: bool, day: u32) -> bool {
        if !home_active || self.phase != Phase::Available || !self.view(day).home_visible
            || self.record.prompted_day == Some(day) {
            return false;
        }
        self.record.prompted_day = Some(day);
        true
    }

    /// 后台静默检测到新版本且主窗口不在前台时，每天最多触发一次 Windows 系统通知。
    pub fn take_notification(&mut self, main_active: bool, day: u32) -> bool {
        if main_active
            || self.phase != Phase::Available
            || !self.view(day).home_visible
            || self.record.notified_day == Some(day)
        {
            return false;
        }
        self.record.notified_day = Some(day);
        true
    }

    pub fn view(&self, day: u32) -> View {
        let home_visible = (self.record.available || self.phase == Phase::RestartFailed)
            && (self.record.mandatory || self.record.dismissed_day != Some(day))
            && self.phase != Phase::Unsupported
            && self.phase != Phase::Installed;
        View {
            phase: self.phase,
            available: self.record.available,
            mandatory: self.record.mandatory,
            home_visible,
            failure: self.failure,
            last_checked_day: self.record.last_checked_day,
            progress: self.progress,
            downloaded: self.downloaded,
            restart_wait_secs: None,
            portable: false,
            latest_version: self.record.latest_version.clone(),
        }
    }
}

pub fn local_day() -> u32 {
    let mut time = crate::win32::SystemTime::default();
    unsafe { crate::win32::GetLocalTime(&mut time) };
    u32::from(time.year) * 10_000 + u32::from(time.month) * 100 + u32::from(time.day)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record() -> Record {
        Record::default().for_version("1.4.8")
    }

    #[test]
    fn automatic_check_runs_once_per_local_day_across_restarts() {
        let mut state = State::new(record(), true);
        assert!(state.begin_check(CheckKind::Automatic, 20261125));
        state.checked(false, 20261125);
        let mut restarted = State::new(state.record.clone(), true);
        assert!(!restarted.begin_check(CheckKind::Automatic, 20261125));
        assert!(restarted.begin_check(CheckKind::Automatic, 20261126));
    }

    #[test]
    fn a_failed_startup_attempt_is_also_remembered() {
        let mut state = State::new(record(), true);
        assert!(state.begin_check(CheckKind::Automatic, 20261125));
        state.check_failed(Failure::TimedOut, Instant::now());
        let mut restarted = State::new(state.record, true);
        assert!(!restarted.begin_check(CheckKind::Automatic, 20261125));
    }

    #[test]
    fn automatic_retry_is_delayed_and_bounded() {
        let mut state = State::new(record(), true);
        let now = Instant::now();
        assert!(state.begin_check(CheckKind::Automatic, 20261125));
        state.check_failed(Failure::TimedOut, now);
        assert!(!state.retry_due(now + Duration::from_secs(29)));
        assert!(state.retry_due(now + Duration::from_secs(30)));
        assert!(state.begin_check(CheckKind::Automatic, 20261125));
        state.check_failed(Failure::TimedOut, now);
        assert!(!state.retry_due(now + Duration::from_secs(119)));
        assert!(state.retry_due(now + Duration::from_secs(120)));
        assert!(state.begin_check(CheckKind::Automatic, 20261125));
        state.check_failed(Failure::TimedOut, now);
        assert!(state.retry_at.is_none());
        assert!(!state.begin_check(CheckKind::Automatic, 20261125));
    }

    #[test]
    fn manual_checks_are_not_limited_by_the_daily_record() {
        let mut state = State::new(record(), true);
        assert!(state.begin_check(CheckKind::Automatic, 20261125));
        state.checked(false, 20261125);
        assert!(state.begin_check(CheckKind::Manual, 20261125));
        state.checked(false, 20261125);
        assert!(state.begin_check(CheckKind::Manual, 20261125));
    }

    #[test]
    fn manual_failure_does_not_schedule_background_retries() {
        let mut state = State::new(record(), true);
        assert!(state.begin_check(CheckKind::Manual, 20261125));
        state.check_failed(Failure::TimedOut, Instant::now());
        assert!(state.retry_at.is_none());
        assert_ne!(state.phase, Phase::Current);
        assert!(state.record.last_checked_day.is_none());
    }

    #[test]
    fn installed_version_changes_invalidate_cached_updates() {
        let mut cached = record();
        cached.available = true;
        cached.auto_check_day = Some(20261125);
        cached.last_checked_day = Some(20261125);
        cached.dismissed_day = Some(20261125);
        let changed = cached.for_version("1.4.9");
        assert!(!changed.available);
        assert!(changed.auto_check_day.is_none());
        assert!(changed.last_checked_day.is_none());
        assert!(changed.dismissed_day.is_none());
    }

    #[test]
    fn unknown_cache_schema_is_reset() {
        let mut cached = record();
        cached.schema = 2;
        cached.available = true;
        assert!(!cached.for_version("1.4.8").available);
    }

    #[test]
    fn package_revision_changes_also_invalidate_cached_updates() {
        let mut cached = Record::default().for_version("1.4.8|revision-1");
        cached.available = true;
        cached.auto_check_day = Some(20261125);
        let updated = cached.for_version("1.4.8|revision-2");
        assert!(!updated.available);
        assert!(updated.auto_check_day.is_none());
    }

    #[test]
    fn postponing_hides_home_card_for_the_current_day_only() {
        let mut state = State::new(record(), true);
        state.record.available = true;
        state.phase = Phase::Available;
        assert!(state.view(20261125).home_visible);
        state.dismiss(20261125);
        assert!(!state.view(20261125).home_visible);
        assert!(state.view(20261126).home_visible);
        assert!(state.view(20261125).available);
    }

    #[test]
    fn portable_and_mock_modes_never_start_checks_or_show_update_cards() {
        let mut cached = record();
        cached.available = true;
        let mut state = State::new(cached, false);
        assert!(!state.begin_check(CheckKind::Automatic, 20261125));
        assert!(!state.begin_check(CheckKind::Manual, 20261125));
        assert!(!state.view(20261125).home_visible);
    }

    #[test]
    fn automatic_discovery_never_starts_a_download() {
        let mut state = State::new(record(), true);
        assert!(state.begin_check(CheckKind::Automatic, 20261125));
        state.checked(true, 20261125);
        assert_eq!(state.phase, Phase::Available);
    }

    #[test]
    fn update_intent_requires_a_fresh_successful_query() {
        let mut state = State::new(record(), true);
        assert!(state.begin_check(CheckKind::BeforeUpdate, 20261125));
        state.checked(true, 20261125);
        assert_eq!(state.phase, Phase::AwaitingPreparation);
    }

    #[test]
    fn no_update_clears_previously_available_results() {
        let mut state = State::new(record(), true);
        state.record.available = true;
        state.phase = Phase::Available;
        assert!(state.begin_check(CheckKind::BeforeUpdate, 20261125));
        state.checked(false, 20261125);
        assert!(!state.view(20261125).home_visible);
        assert_eq!(state.phase, Phase::Current);
    }

    #[test]
    fn simultaneous_queries_are_rejected() {
        let mut state = State::new(record(), true);
        assert!(state.begin_check(CheckKind::Automatic, 20261125));
        assert!(!state.begin_check(CheckKind::Manual, 20261125));
    }

    #[test]
    fn transfer_and_install_phases_are_busy() {
        for phase in [
            Phase::Downloading,
            Phase::Preparing,
            Phase::Installing,
            Phase::Installed,
            Phase::Restarting,
            Phase::AwaitingPreparation,
        ] {
            let mut state = State::new(record(), true);
            state.phase = phase;
            assert!(!state.begin_check(CheckKind::Manual, 20261125));
        }
    }

    #[test]
    fn cache_roundtrips_without_secrets_or_device_data() {
        let mut cached = record();
        cached.auto_check_day = Some(20261125);
        cached.last_checked_day = Some(20261125);
        cached.available = true;
        let json = serde_json::to_string(&cached).unwrap();
        assert_eq!(serde_json::from_str::<Record>(&json).unwrap(), cached);
        assert!(!json.contains("device"));
        assert!(!json.contains("token"));
    }

    #[test]
    fn prompt_waits_for_home_and_is_consumed_before_reentry_or_restart() {
        let mut state = State::new(record(), true);
        state.checked(true, 20261126);
        assert!(!state.take_prompt(false, 20261126));
        assert!(state.take_prompt(true, 20261126));
        assert!(!state.take_prompt(true, 20261126));
        let mut restarted = State::new(state.record.clone(), true);
        assert!(!restarted.take_prompt(true, 20261126));
        assert!(restarted.take_prompt(true, 20261127));
    }

    #[test]
    fn later_suppresses_automatic_prompts_but_manual_check_can_offer_again() {
        let mut state = State::new(record(), true);
        state.checked(true, 20261126);
        state.dismiss(20261126);
        assert!(!state.take_prompt(true, 20261126));
        assert!(state.begin_check(CheckKind::Manual, 20261126));
        state.checked(true, 20261126);
        assert!(state.take_prompt(true, 20261126));
        for phase in [Phase::Checking, Phase::Downloading, Phase::AwaitingPreparation, Phase::Preparing,
            Phase::Installing, Phase::Installed, Phase::Canceled, Phase::UpdateFailed] {
            state.phase = phase;
            assert!(!state.take_prompt(true, 20261127));
        }
    }

    #[test]
    fn background_notification_fires_once_per_day_only_when_window_not_active() {
        let mut state = State::new(record(), true);
        state.checked(true, 20261207);
        // 主窗口在前台时不重复发系统通知
        assert!(!state.take_notification(true, 20261207));
        // 后台态当天仅发一次，重启后当天不再重复
        assert!(state.take_notification(false, 20261207));
        assert!(!state.take_notification(false, 20261207));
        let mut restarted = State::new(state.record.clone(), true);
        assert!(!restarted.take_notification(false, 20261207));
        // 次日可再次提醒，但点过“稍后”当天静默
        restarted.dismiss(20261208);
        assert!(!restarted.take_notification(false, 20261208));
        assert!(restarted.take_notification(false, 20261209));
    }

    #[test]
    fn daily_auto_check_rolls_over_and_resets_attempts_without_restart() {
        let mut state = State::new(record(), true);
        let now = Instant::now();
        assert!(state.daily_auto_check_due(20261207));
        for _ in 0..MAX_AUTO_ATTEMPTS {
            assert!(state.begin_check(CheckKind::Automatic, 20261207));
            state.check_failed(Failure::TimedOut, now);
        }
        assert!(!state.daily_auto_check_due(20261207));
        assert!(!state.begin_check(CheckKind::Automatic, 20261207));
        // 软件常驻后台跨到次日，无需重启即可重新触发当日自动检查并重置重试计数
        assert!(state.daily_auto_check_due(20261208));
        assert!(state.begin_check(CheckKind::Automatic, 20261208));
        state.checked(false, 20261208);
        assert!(!state.daily_auto_check_due(20261208));
    }

    #[test]
    fn request_update_upgrades_inflight_check_and_consumes_pending_intent() {
        // 自动检查进行中收到“立即更新”请求，不应丢弃，应在本次检查结束时直接进入安装准备阶段。
        let mut state = State::new(record(), true);
        assert!(state.begin_check(CheckKind::Automatic, 20261207));
        assert!(!state.request_update());
        assert_eq!(state.check_kind, CheckKind::BeforeUpdate);
        assert!(state.pending_update);
        state.checked(true, 20261207);
        assert_eq!(state.phase, Phase::AwaitingPreparation);
        assert!(!state.pending_update);

        // 空闲态冷启动或尚未缓存 available 时收到“立即更新”，应要求立即发起 BeforeUpdate 检查。
        let mut cold = State::new(record(), true);
        assert!(cold.request_update());
        assert!(cold.take_pending_update());
        assert!(cold.begin_check(CheckKind::BeforeUpdate, 20261207));
        cold.checked(false, 20261207);
        assert_eq!(cold.phase, Phase::Current);
        assert!(!cold.pending_update);
    }

    #[test]
    fn dismiss_during_inflight_manual_check_is_preserved_on_completion() {
        let mut state = State::new(record(), true);
        assert!(state.begin_check(CheckKind::Manual, 20261207));
        // 手动检查尚未返回时用户点了“稍后”，检查完成后必须保留当天抑制。
        state.dismiss(20261207);
        state.checked(true, 20261207);
        assert_eq!(state.record.dismissed_day, Some(20261207));
        assert!(!state.view(20261207).home_visible);
        assert!(!state.take_prompt(true, 20261207));
        assert!(!state.take_notification(false, 20261207));
    }

    #[test]
    fn mandatory_update_auto_starts_silent_once_and_never_loops() {
        let mut state = State::new(record(), true);
        assert!(state.begin_check(CheckKind::Automatic, 20261207));
        assert!(state.checked_with_mandatory(true, true, true, 20261207));
        assert_eq!(state.phase, Phase::AwaitingPreparation);
        assert!(state.auto_mandatory_active);
        assert!(state.view(20261207).mandatory);

        // 若静默安装中途失败，本进程内再次手动/自动检查不应反复自动拉起造成重试死循环。
        state.phase = Phase::UpdateFailed;
        state.auto_mandatory_active = false;
        assert!(state.begin_check(CheckKind::Manual, 20261207));
        assert!(!state.checked_with_mandatory(true, true, true, 20261207));
        assert_eq!(state.phase, Phase::Available);
        assert!(!state.auto_mandatory_active);
        assert!(state.view(20261207).mandatory);
    }

    #[test]
    fn mandatory_update_without_silent_falls_back_to_non_dismissible_prompt() {
        let mut state = State::new(record(), true);
        // 当天早些时候普通更新已被通知且用户点了“稍后”。
        assert!(state.begin_check(CheckKind::Automatic, 20261207));
        state.checked(true, 20261207);
        assert!(state.take_notification(false, 20261207));
        state.dismiss(20261207);
        assert!(!state.view(20261207).home_visible);

        // 随后升级为强制更新且系统不支持静默下载：清除当日抑制并恢复可见提醒。
        assert!(state.begin_check(CheckKind::Manual, 20261207));
        assert!(!state.checked_with_mandatory(true, true, false, 20261207));
        assert_eq!(state.phase, Phase::Available);
        assert!(!state.auto_mandatory_active);
        assert!(state.view(20261207).mandatory);
        assert!(state.view(20261207).home_visible);
        assert!(state.take_notification(false, 20261207));
        assert!(state.take_prompt(true, 20261207));

        // 强制更新不能被“稍后”隐藏。
        state.dismiss(20261207);
        assert!(state.view(20261207).home_visible);
        assert!(state.record.dismissed_day.is_none());
    }

    #[test]
    fn mandatory_fallback_and_restart_recheck_work_cleanly() {
        let mut state = State::new(record(), true);
        assert!(state.begin_check(CheckKind::Automatic, 20261207));
        assert!(state.checked_with_mandatory(true, true, true, 20261207));
        assert!(state.auto_mandatory_active);

        // 静默能力中途退化：平滑回到 Available 提示态，不弹交互 UAC。
        state.fallback_mandatory_to_prompt();
        assert_eq!(state.phase, Phase::Available);
        assert!(!state.auto_mandatory_active);
        assert!(state.view(20261207).mandatory);

        // 用户主动点击“立即更新”应清除 auto_mandatory_active，允许交互安装。
        assert!(state.request_update());
        assert!(!state.auto_mandatory_active);

        // 进程重启后若缓存仍有 mandatory 标记，即使当天检查过也允许启动首次自动复查。
        let mut restarted = State::new(state.record.clone(), true);
        assert_eq!(restarted.phase, Phase::Available);
        assert!(restarted.view(20261207).mandatory);
        assert!(restarted.begin_check(CheckKind::Automatic, 20261207));
        assert!(restarted.checked_with_mandatory(true, true, true, 20261207));
        assert_eq!(restarted.phase, Phase::AwaitingPreparation);
    }
}
