//! Windows SMTC (System Media Transport Controls) reader and playback controls.
//! Runs on background worker threads using a process-lived MTA (`CoIncrementMTAUsage`) so it
//! never blocks the UI thread.

use crate::media_bindings::{
    GlobalSystemMediaTransportControlsSession, GlobalSystemMediaTransportControlsSessionManager,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus,
};
use std::sync::Once;
use windows_core::HRESULT;

/// Current UTC timestamp in Windows 100-nanosecond ticks since 1601-01-01 (matches WinRT `DateTime`).
fn now_utc_filetime_ticks() -> i64 {
    #[repr(C)]
    #[derive(Default)]
    struct FILETIME {
        low: u32,
        high: u32,
    }
    windows_core::link!("kernel32.dll" "system" fn GetSystemTimeAsFileTime(ft: *mut FILETIME));
    let mut ft = FILETIME::default();
    // SAFETY: out-pointer to a valid stack local.
    unsafe {
        GetSystemTimeAsFileTime(&mut ft);
    }
    ((u64::from(ft.high) << 32) | u64::from(ft.low)) as i64
}

/// Computes `(position_secs, duration_secs)` from SMTC timeline properties.
/// Because SMTC only updates `Position` on play/pause/seek events, live playback progress must
/// advance by `(now_utc - last_updated_utc)` while `playing` is true.
pub fn effective_position_secs(
    start_ticks: i64,
    end_ticks: i64,
    pos_ticks: i64,
    last_updated_utc_ticks: i64,
    now_utc_ticks: i64,
    playing: bool,
) -> (u64, u64) {
    let dur_ticks = end_ticks.saturating_sub(start_ticks).max(0) as u64;
    if dur_ticks == 0 {
        return (0, 0);
    }
    let mut rel_pos = pos_ticks.saturating_sub(start_ticks).max(0) as u64;
    if playing && last_updated_utc_ticks > 0 && now_utc_ticks > last_updated_utc_ticks {
        let elapsed = (now_utc_ticks - last_updated_utc_ticks) as u64;
        rel_pos = rel_pos.saturating_add(elapsed);
    }
    let dur_secs = dur_ticks / 10_000_000;
    let pos_secs = (rel_pos / 10_000_000).min(dur_secs);
    (pos_secs, dur_secs)
}

fn is_session_playing(session: &GlobalSystemMediaTransportControlsSession) -> bool {
    session
        .GetPlaybackInfo()
        .and_then(|info| info.PlaybackStatus())
        .is_ok_and(|s| s == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing)
}

fn is_rpc_disconnect(hr: HRESULT) -> bool {
    matches!(
        hr.0 as u32,
        0x8007_06BA | 0x8007_06BE | 0x8001_0108 | 0x8001_010E
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaAction {
    PlayPause,
    Next,
    Previous,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct MediaSnapshot {
    pub has_session: bool,
    pub playing: bool,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub source_app: String,
    pub position_secs: u64,
    pub duration_secs: u64,
}

fn ensure_mta() {
    static MTA: Once = Once::new();
    MTA.call_once(|| {
        windows_core::link!("ole32.dll" "system" fn CoIncrementMTAUsage(cookie: *mut *mut core::ffi::c_void) -> HRESULT);
        let mut cookie = core::ptr::null_mut();
        // SAFETY: out-pointer to a stack local; usage stays active for process lifetime.
        let _ = unsafe { CoIncrementMTAUsage(&mut cookie) };
    });
}

fn friendly_app_name(aumid: &str) -> String {
    let lower = aumid.to_ascii_lowercase();
    if lower.contains("cloudmusic") || lower.contains("netease") {
        return "网易云音乐".into();
    }
    if lower.contains("qqmusic") {
        return "QQ 音乐".into();
    }
    if lower.contains("kugou") {
        return "酷狗音乐".into();
    }
    if lower.contains("kuwo") {
        return "酷我音乐".into();
    }
    if lower.contains("spotify") {
        return "Spotify".into();
    }
    if lower.contains("applemusic") || lower.contains("appleinc.applemusic") {
        return "Apple Music".into();
    }
    if lower.contains("chrome") {
        return "Chrome".into();
    }
    if lower.contains("msedge") || lower.contains("edge") {
        return "Edge".into();
    }
    if lower.contains("firefox") {
        return "Firefox".into();
    }
    if lower.contains("bilibili") {
        return "哔哩哔哩".into();
    }
    if lower.contains("foobar") {
        return "foobar2000".into();
    }
    if lower.contains("potplayer") {
        return "PotPlayer".into();
    }
    if lower.contains("vlc") {
        return "VLC".into();
    }
    if lower.contains("zunemusic") || lower.contains("mediaplayer") {
        return "媒体播放器".into();
    }
    let clean = aumid
        .rsplit(['\\', '/', '!'])
        .next()
        .unwrap_or(aumid)
        .trim();
    clean
        .strip_suffix(".exe")
        .or_else(|| clean.strip_suffix(".EXE"))
        .unwrap_or(clean)
        .to_string()
}

pub struct MediaReader {
    manager: Option<GlobalSystemMediaTransportControlsSessionManager>,
}

impl Default for MediaReader {
    fn default() -> Self {
        Self::new()
    }
}

impl MediaReader {
    pub fn new() -> Self {
        Self { manager: None }
    }

    fn ensure_manager(&mut self) -> Option<&GlobalSystemMediaTransportControlsSessionManager> {
        ensure_mta();
        if self.manager.is_none() {
            if let Ok(op) = GlobalSystemMediaTransportControlsSessionManager::RequestAsync() {
                if let Ok(mgr) = op.join() {
                    self.manager = Some(mgr);
                }
            }
        }
        self.manager.as_ref()
    }

    fn pick_session(&mut self) -> Option<GlobalSystemMediaTransportControlsSession> {
        let mgr = self.ensure_manager()?;
        let current = match mgr.GetCurrentSession() {
            Ok(s) => Some(s),
            Err(e) => {
                if is_rpc_disconnect(e.code()) {
                    self.manager = None;
                    return None;
                }
                None
            }
        };
        if let Some(ref cur) = current
            && is_session_playing(cur)
        {
            return current;
        }
        // If the current session is paused/idle or missing, prefer any actively playing session.
        let mut fallback: Option<GlobalSystemMediaTransportControlsSession> = None;
        match mgr.GetSessions() {
            Ok(list) => {
                let count = list.size().unwrap_or(0).min(16);
                for idx in 0..count {
                    if let Ok(sess) = list.get_at(idx) {
                        if is_session_playing(&sess) {
                            return Some(sess);
                        }
                        if fallback.is_none() {
                            fallback = Some(sess);
                        }
                    }
                }
            }
            Err(e) if is_rpc_disconnect(e.code()) => {
                self.manager = None;
                return None;
            }
            Err(_) => {}
        }
        current.or(fallback)
    }

    pub fn poll(&mut self) -> MediaSnapshot {
        let Some(session) = self.pick_session() else {
            return MediaSnapshot::default();
        };

        let playing = is_session_playing(&session);

        let source_app = session
            .SourceAppUserModelId()
            .map(|h| friendly_app_name(&h.to_string_lossy()))
            .unwrap_or_default();

        let (title, artist, album) = session
            .TryGetMediaPropertiesAsync()
            .and_then(|op| op.join())
            .map(|props| {
                (
                    props
                        .Title()
                        .map(|s| s.to_string_lossy().trim().to_string())
                        .unwrap_or_default(),
                    props
                        .Artist()
                        .map(|s| s.to_string_lossy().trim().to_string())
                        .unwrap_or_default(),
                    props
                        .AlbumTitle()
                        .map(|s| s.to_string_lossy().trim().to_string())
                        .unwrap_or_default(),
                )
            })
            .unwrap_or_default();

        let now_utc = now_utc_filetime_ticks();
        let (position_secs, duration_secs) = session
            .GetTimelineProperties()
            .map(|tl| {
                let start = tl.StartTime().map(|t| t.Duration).unwrap_or(0);
                let end = tl.EndTime().map(|t| t.Duration).unwrap_or(0);
                let pos = tl.Position().map(|t| t.Duration).unwrap_or(0);
                let updated = tl.LastUpdatedTime().map(|t| t.UniversalTime).unwrap_or(0);
                effective_position_secs(start, end, pos, updated, now_utc, playing)
            })
            .unwrap_or((0, 0));

        if title.is_empty() && artist.is_empty() && source_app.is_empty() {
            return MediaSnapshot::default();
        }

        MediaSnapshot {
            has_session: true,
            playing,
            title,
            artist,
            album,
            source_app,
            position_secs,
            duration_secs,
        }
    }

    pub fn send_action(&mut self, action: MediaAction) -> bool {
        let Some(session) = self.pick_session() else {
            return false;
        };
        let op = match action {
            MediaAction::PlayPause => session.TryTogglePlayPauseAsync(),
            MediaAction::Next => session.TrySkipNextAsync(),
            MediaAction::Previous => session.TrySkipPreviousAsync(),
        };
        op.and_then(|o| o.join()).unwrap_or(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn friendly_app_name_recognizes_common_players() {
        assert_eq!(friendly_app_name("cloudmusic.exe"), "网易云音乐");
        assert_eq!(friendly_app_name("QQMusic.exe"), "QQ 音乐");
        assert_eq!(friendly_app_name("SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify"), "Spotify");
        assert_eq!(friendly_app_name("msedge.exe"), "Edge");
    }

    #[test]
    fn timeline_advances_while_playing_and_holds_when_paused() {
        let tick = 10_000_000i64;
        let base_utc = 133_000_000_000_000_000i64;
        // Playing: position=30s at base_utc, now=base_utc+12s, duration=200s => 42s
        assert_eq!(
            effective_position_secs(0, 200 * tick, 30 * tick, base_utc, base_utc + 12 * tick, true),
            (42, 200)
        );
        // Playing clamped to duration
        assert_eq!(
            effective_position_secs(0, 200 * tick, 190 * tick, base_utc, base_utc + 30 * tick, true),
            (200, 200)
        );
        // Paused: stays at 30s regardless of elapsed wall time
        assert_eq!(
            effective_position_secs(0, 200 * tick, 30 * tick, base_utc, base_utc + 60 * tick, false),
            (30, 200)
        );
        // Missing LastUpdatedTime (0): falls back to reported Position
        assert_eq!(
            effective_position_secs(0, 200 * tick, 45 * tick, 0, base_utc, true),
            (45, 200)
        );
    }
}
