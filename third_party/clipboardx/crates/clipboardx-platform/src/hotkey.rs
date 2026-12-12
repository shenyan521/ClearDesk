#![forbid(unsafe_code)]

use std::time::Instant;

use clipboardx_model::{HotkeyEventKind, HotkeyTriggerMode, PlatformError};

const VK_DELETE: u32 = 0x2E;
const VK_L: u32 = 0x4C;

/// Modifier bit-set used for hotkey parsing and validation.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct HotkeyModifiers {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub win: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParsedHotkey {
    pub modifiers: HotkeyModifiers,
    pub vk: u32,
}

/// Events emitted by hotkey capture (no-op in embedded ClearDesk where ClearDesk Settings owns global hotkeys).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CapturedHotkeyEvent {
    Cancelled,
    MissingModifier,
    ReservedBlocked(String),
    Unsupported(String),
    Captured(String),
}

pub struct HotkeyCaptureGuard;

impl HotkeyCaptureGuard {
    pub fn try_recv(&self) -> Option<CapturedHotkeyEvent> {
        None
    }
}

pub fn start_hotkey_capture() -> Result<Option<HotkeyCaptureGuard>, PlatformError> {
    Ok(None)
}

/// Host-managed stub: ClearDesk owns global hotkey registration (`RegisterHotKey` + `Win+V` hook),
/// avoiding duplicate hooks or extra keyboard hook threads.
pub struct HotkeyService;

impl HotkeyService {
    pub fn register(
        _toggle_spec: &str,
        _compact_spec: &str,
        _pause_spec: &str,
    ) -> Result<Self, PlatformError> {
        Ok(Self)
    }

    pub fn register_for_slot(
        _toggle_spec: &str,
        _compact_spec: &str,
        _pause_spec: &str,
        _required_slot: HotkeyEventKind,
    ) -> Result<Self, PlatformError> {
        Ok(Self)
    }

    pub const fn is_system_hook_active(&self) -> bool {
        false
    }

    pub fn poll_event(&self) -> Option<HotkeyEventKind> {
        None
    }
}

/// Pure state machine driving `Toggle`, `HoldToPeek`, and `SmartHybrid` window visibility.
#[derive(Debug, Clone)]
pub struct HotkeyTriggerStateMachine {
    visible: bool,
    pressed_at: Option<Instant>,
    hold_session_active: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TriggerOutcome {
    None,
    Show,
    Hide,
}

impl Default for HotkeyTriggerStateMachine {
    fn default() -> Self {
        Self::new()
    }
}

impl HotkeyTriggerStateMachine {
    pub const fn new() -> Self {
        Self {
            visible: false,
            pressed_at: None,
            hold_session_active: false,
        }
    }

    pub const fn is_visible(&self) -> bool {
        self.visible
    }

    pub const fn needs_modifier_polling(&self) -> bool {
        self.visible && self.hold_session_active
    }

    pub fn on_hotkey_pressed(&mut self, mode: HotkeyTriggerMode, now: Instant) -> TriggerOutcome {
        if self.visible {
            if self.hold_session_active {
                return TriggerOutcome::None;
            }
            self.visible = false;
            self.pressed_at = None;
            self.hold_session_active = false;
            return TriggerOutcome::Hide;
        }

        self.visible = true;
        self.pressed_at = Some(now);
        self.hold_session_active = matches!(
            mode,
            HotkeyTriggerMode::HoldToPeek | HotkeyTriggerMode::SmartHybrid
        );
        TriggerOutcome::Show
    }

    pub fn on_modifier_tick(
        &mut self,
        mode: HotkeyTriggerMode,
        modifier_still_held: bool,
        hold_threshold_ms: u64,
        now: Instant,
    ) -> TriggerOutcome {
        if !self.visible || !self.hold_session_active {
            return TriggerOutcome::None;
        }
        if modifier_still_held {
            return TriggerOutcome::None;
        }

        match mode {
            HotkeyTriggerMode::Toggle => {
                self.hold_session_active = false;
                TriggerOutcome::None
            }
            HotkeyTriggerMode::HoldToPeek => {
                self.visible = false;
                self.hold_session_active = false;
                self.pressed_at = None;
                TriggerOutcome::Hide
            }
            HotkeyTriggerMode::SmartHybrid => {
                let held_ms = self
                    .pressed_at
                    .map(|t| now.saturating_duration_since(t).as_millis() as u64)
                    .unwrap_or(0);
                self.hold_session_active = false;
                if held_ms >= hold_threshold_ms {
                    self.visible = false;
                    self.pressed_at = None;
                    TriggerOutcome::Hide
                } else {
                    TriggerOutcome::None
                }
            }
        }
    }

    pub fn mark_hidden(&mut self) {
        self.visible = false;
        self.pressed_at = None;
        self.hold_session_active = false;
    }

    pub fn mark_shown(&mut self) {
        self.visible = true;
    }
}

pub fn is_reserved_system_hotkey(spec: &str) -> bool {
    parse_hotkey_spec(spec)
        .map(|parsed| (parsed.modifiers.win && parsed.vk == VK_L) || (parsed.modifiers.ctrl && parsed.modifiers.alt && parsed.vk == VK_DELETE))
        .unwrap_or(false)
}

pub fn parse_hotkey(spec: &str) -> Result<ParsedHotkey, PlatformError> {
    parse_hotkey_spec(spec)
}

pub fn parse_hotkey_spec(spec: &str) -> Result<ParsedHotkey, PlatformError> {
    let mut modifiers = HotkeyModifiers::default();
    let mut vk: Option<u32> = None;

    for raw in spec.split('+') {
        let token = raw.trim();
        let upper = token.to_ascii_uppercase();
        match upper.as_str() {
            "CTRL" | "CONTROL" => modifiers.ctrl = true,
            "ALT" | "OPTION" => modifiers.alt = true,
            "SHIFT" => modifiers.shift = true,
            "CMD" | "META" | "SUPER" | "WIN" => modifiers.win = true,
            _ => {
                vk = Some(parse_vk(&upper).ok_or_else(|| {
                    PlatformError::Hotkey(format!("unsupported key '{token}' in '{spec}'"))
                })?);
            }
        }
    }

    let vk = vk.ok_or_else(|| PlatformError::Hotkey(format!("missing key code in '{spec}'")))?;
    Ok(ParsedHotkey { modifiers, vk })
}

fn parse_vk(upper: &str) -> Option<u32> {
    if upper.len() == 1 {
        let b = upper.as_bytes()[0];
        if b.is_ascii_uppercase() || b.is_ascii_digit() {
            return Some(u32::from(b));
        }
    }
    match upper {
        "F1" => Some(0x70),
        "F2" => Some(0x71),
        "F3" => Some(0x72),
        "F4" => Some(0x73),
        "F5" => Some(0x74),
        "F6" => Some(0x75),
        "F7" => Some(0x76),
        "F8" => Some(0x77),
        "F9" => Some(0x78),
        "F10" => Some(0x79),
        "F11" => Some(0x7A),
        "F12" => Some(0x7B),
        "SPACE" => Some(0x20),
        "TAB" => Some(0x09),
        "ENTER" | "RETURN" => Some(0x0D),
        "BACKSPACE" => Some(0x08),
        "INSERT" => Some(0x2D),
        "DELETE" => Some(0x2E),
        "\\" | "BACKSLASH" => Some(0xDC),
        "`" | "BACKQUOTE" => Some(0xC0),
        "-" | "MINUS" => Some(0xBD),
        "=" | "EQUAL" => Some(0xBB),
        "[" | "BRACKETLEFT" => Some(0xDB),
        "]" | "BRACKETRIGHT" => Some(0xDD),
        ";" | "SEMICOLON" => Some(0xBA),
        "'" | "QUOTE" => Some(0xDE),
        "," | "COMMA" => Some(0xBC),
        "." | "PERIOD" => Some(0xBE),
        "/" | "SLASH" => Some(0xBF),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn smart_hybrid_toggles_on_quick_tap_and_hides_on_long_hold() {
        let mut sm = HotkeyTriggerStateMachine::new();
        let t0 = Instant::now();
        assert_eq!(sm.on_hotkey_pressed(HotkeyTriggerMode::SmartHybrid, t0), TriggerOutcome::Show);
        assert_eq!(
            sm.on_modifier_tick(HotkeyTriggerMode::SmartHybrid, false, 260, t0 + Duration::from_millis(80)),
            TriggerOutcome::None
        );
        assert!(sm.is_visible());
        assert_eq!(
            sm.on_hotkey_pressed(HotkeyTriggerMode::SmartHybrid, t0 + Duration::from_millis(300)),
            TriggerOutcome::Hide
        );

        let t1 = t0 + Duration::from_secs(1);
        assert_eq!(sm.on_hotkey_pressed(HotkeyTriggerMode::SmartHybrid, t1), TriggerOutcome::Show);
        assert_eq!(
            sm.on_modifier_tick(HotkeyTriggerMode::SmartHybrid, false, 260, t1 + Duration::from_millis(400)),
            TriggerOutcome::Hide
        );
        assert!(!sm.is_visible());
    }
}
