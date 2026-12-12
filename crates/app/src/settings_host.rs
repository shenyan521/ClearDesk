//! Native Fluent Settings window built with Win32, Direct2D/DirectWrite, and 60fps motion.
//!
//! All controls except inline text fields (`EDIT`) are rendered on an anti-aliased Direct2D surface
//! backed by dynamic Windows accent colors and `pecofence_render::motion` tweens.

mod controls;
mod fences;
mod layout;
mod pages;
mod painter;
mod state;
mod city_picker;
mod style;
mod widget_options;

use self::controls::InlineEditPool;
use self::fences::FenceDrafts;
use self::fences::options::TransparencyLifecycle;
use self::painter::{Canvas, HitBox, Painter};
pub use self::state::{
    BackupViewItem, FenceViewState, HotkeySummary, MonitorViewItem, PeekHotkeyState,
    SettingsState, SnapshotViewItem, WidgetViewState,
};
use self::state::{
    DropdownAction, DropdownOption, DropdownState, InlineEditSpec, SliderDrag, SliderTarget,
    UiSessionState, build_custom_rule, mutate_ruleset, setting_bool, setting_f32, setting_i64,
    setting_str,
};
use self::style::{
    AnimState, CTRL_RADIUS, HitId, HotkeyTarget, NAV_W, PAGE_MAX_W, PAGE_PAD_X, Page, Palette,
    TOPBAR_H, ToastKind, accent_from_state, mix, with_alpha,
};
use crate::commands::{Command, CommandQueue};
use pecofence_platform::{
    HWND, RECT, Result, dwm, monitors, msg, window,
    window::{ClassOptions, Window, WindowBuilder, WindowClass, style as win_style},
};
use pecofence_render::RenderStack;
use pecofence_render::offscreen::dpi_scale;
use pecofence_render::theme::ThemeMode;
use serde_json::{Value, json};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Instant;
use windows_sys::Win32::Foundation::RECT as WinRect;
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, CreateBitmap, DeleteObject, EndPaint, InvalidateRect, PAINTSTRUCT, UpdateWindow,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, VK_CONTROL, VK_ESCAPE, VK_RETURN,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateIconIndirect, DestroyIcon, DestroyWindow, GetClientRect, HICON, ICONINFO, KillTimer,
    LoadCursorW, SetCursor, SetTimer, ShowWindow, SW_SHOWNORMAL, WM_CTLCOLOREDIT, WM_SETICON,
};

const SETTINGS_CLASS: &str = "ClearDesk.SettingsHost";
const TIMER_ANIM: usize = 1;
const MIN_W_DIPS: f32 = 860.0;
const MIN_H_DIPS: f32 = 580.0;
const NAV_TOP_DIPS: f32 = 64.0;
const NAV_ROW_H: f32 = 34.0;

unsafe extern "C" {
    fn cleardesk_capture_settings_layout(
        parent: *mut std::ffi::c_void,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        visible: i32,
        dark_mode: i32,
    ) -> windows_core::HRESULT;
}

#[inline]
fn sys_hwnd(h: HWND) -> windows_sys::Win32::Foundation::HWND {
    h.0.cast()
}

fn client_size_px(hwnd: HWND) -> (i32, i32) {
    let mut rc = WinRect::default();
    if unsafe { GetClientRect(sys_hwnd(hwnd), &mut rc) } != 0 {
        ((rc.right - rc.left).max(0), (rc.bottom - rc.top).max(0))
    } else {
        (0, 0)
    }
}

pub enum HostMessage {
    State(SettingsState),
    WorkspaceSummary { fence_count: usize, item_count: usize },
    ShowDock,
    ShowWidgets,
    EditWidget(uuid::Uuid),
    ShowFence(uuid::Uuid),
    HotkeyRecorded { mods: u32, vk: u32 },
    PeekHotkeyResult { ok: bool, text: Option<String> },
    ClipboardHotkeyResult { ok: bool, text: Option<String> },
    Toast { text: String, error: bool },
}

struct HostState {
    hwnd: HWND,
    queue: CommandQueue,
    mode: ThemeMode,
    dpi: u32,
    state: SettingsState,
    ui: UiSessionState,
    fence_drafts: FenceDrafts,
    tr_lifecycle: TransparencyLifecycle,
    painter: Painter,
    edits: InlineEditPool,
    city_picker: city_picker::CityPicker,
    anim: AnimState,
    hits: Vec<HitBox>,
    hover_hit: Option<HitId>,
    press_hit: Option<HitId>,
    max_scroll: f32,
    viewport_h: f32,
    timer_running: bool,
    capture_requested: bool,
    small_icon: Option<HICON>,
    big_icon: Option<HICON>,
}

impl HostState {
    fn palette(&self) -> Palette {
        Palette::resolve(self.mode, accent_from_state(&self.state))
    }

    fn patch_local_setting(&mut self, path: &str, value: Value) {
        if let Ok(next) = crate::app::ipc::patch_settings_path(&self.state.settings, path, value) {
            self.state.settings = next;
        }
    }

    fn sync_theme_chrome(&mut self) {
        let dark = self.mode == ThemeMode::Dark;
        let _ = dwm::set_immersive_dark_mode(self.hwnd, dark);
        let pal = self.palette();
        self.edits.update_theme(self.dpi, &pal);
    }

    fn send(&self, v: Value) {
        self.queue.push(Command::SettingsMessage(v.to_string()));
    }

    fn request_paint(&self) {
        unsafe {
            InvalidateRect(sys_hwnd(self.hwnd), std::ptr::null(), 0);
        }
    }

    fn ensure_anim_timer(&mut self, now: Instant) {
        if self.anim.is_busy(now) && !self.timer_running {
            unsafe {
                SetTimer(sys_hwnd(self.hwnd), TIMER_ANIM, 16, None);
            }
            self.timer_running = true;
        }
    }

    fn stop_anim_timer_if_idle(&mut self, now: Instant) {
        if self.timer_running && !self.anim.is_busy(now) {
            unsafe {
                KillTimer(sys_hwnd(self.hwnd), TIMER_ANIM);
            }
            self.timer_running = false;
        }
    }

    fn nav_target_y(page: Page) -> f32 {
        let idx = Page::ALL.iter().position(|(p, _, _)| *p == page).unwrap_or(0);
        NAV_TOP_DIPS + idx as f32 * NAV_ROW_H
    }

    fn dismiss_dropdown(&mut self, now: Instant) -> bool {
        if self.ui.dropdown.take().is_some() {
            self.city_picker.dismiss();
            self.anim.open_dropdown(false, now);
            self.ensure_anim_timer(now);
            true
        } else {
            false
        }
    }

    fn cancel_active_drags(&mut self, now: Instant) {
        let mut changed = self.dismiss_dropdown(now);
        if self.ui.scroll_drag.take().is_some() {
            changed = true;
        }
        if let Some(drag) = self.ui.drag_slider.take() {
            if matches!(drag.kind, SliderTarget::GlobalTransparency) {
                if let Some(cancel_msg) = self.tr_lifecycle.cancel() {
                    self.send(cancel_msg);
                }
            }
            changed = true;
        }
        if self.press_hit.take().is_some() {
            self.anim.update_pointer(self.hover_hit.as_ref(), None, now);
            self.ensure_anim_timer(now);
            changed = true;
        }
        if changed {
            self.request_paint();
        }
    }

    fn set_page(&mut self, page: Page) {
        let now = Instant::now();
        if self.tr_lifecycle.previewing && page != Page::Appearance {
            if let Some(cancel_msg) = self.tr_lifecycle.cancel() {
                self.send(cancel_msg);
            }
        }
        if self.ui.active_page != page {
            if self.ui.active_page == Page::Widgets && self.ui.weather_city_dirty {
                self.commit_default_weather_city();
            }
            if page != Page::Widgets { self.ui.widget_editor = None; }
            self.ui.active_page = page;
            self.dismiss_dropdown(now);
            self.anim.snap_scroll(0.0, now);
            self.anim.trigger_page_enter(Self::nav_target_y(page), now);
        }
        self.ensure_anim_timer(now);
        self.request_paint();
    }

    fn show_toast(&mut self, msg: impl Into<String>, kind: ToastKind) {
        let now = Instant::now();
        self.anim.show_toast(msg, kind, now);
        self.ensure_anim_timer(now);
        self.request_paint();
    }

    fn begin_hotkey_recording(&mut self, target: HotkeyTarget) {
        let already = self.ui.recording_hotkey == Some(target);
        self.cancel_hotkey_recording();
        if already {
            return;
        }
        self.ui.recording_hotkey = Some(target);
        match target {
            HotkeyTarget::Peek => {
                self.send(json!({ "type": "action", "name": "peekHotkeyRecording", "on": true }));
            }
            HotkeyTarget::Launcher | HotkeyTarget::Clipboard => {
                self.send(json!({ "type": "action", "name": "clipboardHotkeyRecording", "on": true }));
            }
            HotkeyTarget::ToolsCapture => {
                self.send(json!({ "type": "action", "name": "toolsHotkeyRecording", "on": true }));
            }
        }
        self.request_paint();
    }

    fn cancel_hotkey_recording(&mut self) {
        let Some(prev) = self.ui.recording_hotkey.take() else {
            return;
        };
        match prev {
            HotkeyTarget::Peek => {
                self.send(json!({ "type": "action", "name": "peekHotkeyRecording", "on": false }));
            }
            HotkeyTarget::Launcher | HotkeyTarget::Clipboard => {
                self.send(json!({ "type": "action", "name": "clipboardHotkeyRecording", "on": false }));
            }
            HotkeyTarget::ToolsCapture => {
                self.send(json!({ "type": "action", "name": "toolsHotkeyRecording", "on": false }));
            }
        }
    }

    fn render_frame_pass(
        &mut self,
        cw: u32,
        ch: u32,
        pal: &Palette,
        now: Instant,
        focused_edit: Option<&str>,
        edits_out: &mut Vec<InlineEditSpec>,
    ) -> (std::result::Result<Vec<HitBox>, String>, f32, f32) {
        edits_out.clear();
        let state = &self.state;
        let ui = &mut self.ui;
        let fence_drafts = &mut self.fence_drafts;
        let tr_lifecycle = &mut self.tr_lifecycle;
        let anim = &mut self.anim;
        let mut computed_max_scroll = 0.0f32;
        let mut computed_vp_h = 1.0f32;
        let hits = self.painter.render_with_hits(cw, ch, self.dpi, pal, |c| {
            let (ms, vph) = draw_complete_frame(
                c,
                state,
                ui,
                fence_drafts,
                tr_lifecycle,
                edits_out,
                anim,
                now,
                focused_edit,
            );
            computed_max_scroll = ms;
            computed_vp_h = vph;
        });
        (hits, computed_max_scroll, computed_vp_h)
    }

    fn paint_now(&mut self) -> Vec<windows_sys::Win32::Foundation::HWND> {
        let (cw, ch) = client_size_px(self.hwnd);
        if cw <= 0 || ch <= 0 {
            let mut ps = unsafe { std::mem::zeroed::<PAINTSTRUCT>() };
            let _ = unsafe { BeginPaint(sys_hwnd(self.hwnd), &mut ps) };
            unsafe {
                EndPaint(sys_hwnd(self.hwnd), &ps);
            }
            return Vec::new();
        }

        let live_dpi = monitors::dpi_for_window(self.hwnd).max(96);
        if live_dpi != self.dpi {
            self.dpi = live_dpi;
            self.sync_theme_chrome();
        }

        let pal = self.palette();
        let now = Instant::now();
        self.anim.tick_toast(now);
        let scale = dpi_scale(self.dpi);
        let w = cw as f32 / scale;
        let h = ch as f32 / scale;
        let focused_edit = self.edits.focused_id();

        let capture_visible = self.ui.active_page == Page::Tools && self.ui.search_query.trim().is_empty();
        if capture_visible && !self.capture_requested {
            self.capture_requested = true;
            self.send(json!({ "type": "action", "name": "captureEmbed" }));
        }
        let raw_page_t = self.anim.page_enter.value_at(now);
        let enter_dy = (1.0 - raw_page_t) * 24.0;
        let scroll_y = self.anim.scroll.value_at(now).max(0.0);
        let capture_w = (w - NAV_W - PAGE_PAD_X * 2.0).min(PAGE_MAX_W).max(360.0);
        let capture_x = NAV_W + ((w - NAV_W - capture_w) * 0.5).max(PAGE_PAD_X);
        let capture_y = TOPBAR_H + 192.0 - scroll_y + enter_dy;
        let show_capture = capture_visible
            && self.ui.dropdown.is_none()
            && self.anim.page_enter.is_done(now)
            && enter_dy.abs() <= 0.25;
        if self.capture_requested {
            let result = unsafe {
                cleardesk_capture_settings_layout(
                    self.hwnd.0.cast(),
                    (capture_x * scale).round() as i32,
                    (capture_y * scale).round() as i32,
                    (capture_w * scale).round() as i32,
                    ((h - capture_y - 16.0).max(1.0) * scale).round() as i32,
                    i32::from(show_capture),
                    i32::from(self.mode == ThemeMode::Dark),
                )
            };
            if result.is_err() && result.0 != 0x8000_ffff_u32 as i32 {
                tracing::debug!(?result, "capture settings layout failed");
            }
        }

        let mut collected_edits = Vec::new();
        let (mut hits, mut computed_max_scroll, mut computed_vp_h) = self.render_frame_pass(
            cw as u32,
            ch as u32,
            &pal,
            now,
            focused_edit.as_deref(),
            &mut collected_edits,
        );

        // Clamp scroll immediately and re-render before presenting so shrinking content never
        // leaves the viewport or native EDIT controls stranded past the bottom.
        let target_scroll = self.anim.scroll.target().clamp(0.0, computed_max_scroll);
        let cur_scroll = self.anim.scroll.value_at(now);
        if (target_scroll - self.anim.scroll.target()).abs() > 0.5
            || cur_scroll > computed_max_scroll + 0.5
        {
            self.anim.snap_scroll(target_scroll, now);
            (hits, computed_max_scroll, computed_vp_h) = self.render_frame_pass(
                cw as u32,
                ch as u32,
                &pal,
                now,
                focused_edit.as_deref(),
                &mut collected_edits,
            );
        }

        self.max_scroll = computed_max_scroll;
        self.viewport_h = computed_vp_h;
        if let Ok(hits) = hits {
            self.hits = hits;
        }

        // Synchronize native child EDIT bounds *before* BeginPaint so WS_CLIPCHILDREN excludes
        // their new rectangles while BeginPaint repaints any exposed old rectangles in one pass.
        let dirty_edits =
            self.edits
                .sync_in_viewport(&collected_edits, self.dpi, NAV_W, TOPBAR_H, w, h);

        let mut ps = unsafe { std::mem::zeroed::<PAINTSTRUCT>() };
        let hdc = unsafe { BeginPaint(sys_hwnd(self.hwnd), &mut ps) };
        self.painter.present_hdc(hdc);
        unsafe {
            EndPaint(sys_hwnd(self.hwnd), &ps);
        }

        if self.anim.is_busy(now) {
            self.ensure_anim_timer(now);
        } else {
            self.stop_anim_timer_if_idle(now);
        }
        dirty_edits
    }

    fn hit_at(&self, x_px: i32, y_px: i32) -> Option<HitBox> {
        let scale = dpi_scale(self.dpi);
        let x = x_px as f32 / scale;
        let y = y_px as f32 / scale;
        self.hits.iter().rev().find(|h| h.contains(x, y)).cloned()
    }

    fn on_mouse_move(&mut self, x_px: i32, y_px: i32) {
        let now = Instant::now();
        let scale = dpi_scale(self.dpi);
        let x = x_px as f32 / scale;
        let y = y_px as f32 / scale;

        let live_update = if let Some(drag) = self.ui.drag_slider.as_mut() {
            let new_val = compute_slider_value(drag, x);
            if (new_val - drag.current).abs() > 0.01 {
                drag.current = new_val;
                Some(drag.clone())
            } else {
                None
            }
        } else {
            None
        };
        if let Some(drag) = live_update {
            if matches!(drag.kind, SliderTarget::GlobalTransparency) {
                let msg = self.tr_lifecycle.preview(drag.current.round() as u8);
                self.send(msg);
            } else {
                self.apply_slider_live(drag, false);
            }
        }
        if self.ui.drag_slider.is_some() {
            self.request_paint();
            return;
        }

        if let Some((start_y, start_scroll)) = self.ui.scroll_drag {
            let thumb_h = painter::scrollbar_thumb_height(self.viewport_h, self.viewport_h + self.max_scroll);
            let track_h = (self.viewport_h - thumb_h).max(1.0);
            let dy = y - start_y;
            let next = (start_scroll + (dy / track_h) * self.max_scroll).clamp(0.0, self.max_scroll);
            self.anim.snap_scroll(next, now);
            self.request_paint();
            return;
        }

        window::track_mouse_leave(self.hwnd);
        let hit = self.hit_at(x_px, y_px);
        let hand = hit.as_ref().is_some_and(|h| h.hand);
        let new_hover = hit.map(|h| h.id);
        if new_hover != self.hover_hit {
            self.hover_hit = new_hover;
            self.anim
                .update_pointer(self.hover_hit.as_ref(), self.press_hit.as_ref(), now);
            self.ensure_anim_timer(now);
            self.request_paint();
        }
        unsafe {
            let id = if hand { 32649usize } else { 32512usize }; // IDC_HAND : IDC_ARROW
            SetCursor(LoadCursorW(std::ptr::null_mut(), id as *const u16));
        }
    }

    fn on_mouse_down(&mut self, x_px: i32, y_px: i32) -> bool {
        let now = Instant::now();
        let scale = dpi_scale(self.dpi);
        let x = x_px as f32 / scale;
        let y = y_px as f32 / scale;
        let hit = self.hit_at(x_px, y_px);

        // Close open dropdown if user clicks anywhere except an option inside it
        if self.ui.dropdown.is_some()
            && !matches!(hit.as_ref().map(|h| &h.id), Some(HitId::DropdownItem(_)))
        {
            self.dismiss_dropdown(now);
            self.request_paint();
            return false;
        }

        if hit.is_none() && !self.anim.scroll.is_done(now) {
            let cur = self.anim.scroll.value_at(now).clamp(0.0, self.max_scroll);
            self.anim.snap_scroll(cur, now);
            self.request_paint();
        }

        let mut want_capture = false;
        if let Some(h) = &hit {
            self.press_hit = Some(h.id.clone());
            self.anim
                .update_pointer(self.hover_hit.as_ref(), self.press_hit.as_ref(), now);
            self.ensure_anim_timer(now);

            match &h.id {
                HitId::SettingSlider(_)
                | HitId::FenceSlider(_, _)
                | HitId::WidgetOpacitySlider => {
                    if let Some(mut drag) = self.build_slider_drag(&h.id, h.rect) {
                        drag.current = compute_slider_value(&drag, x);
                        if matches!(drag.kind, SliderTarget::GlobalTransparency) {
                            let msg = self.tr_lifecycle.preview(drag.current.round() as u8);
                            self.send(msg);
                        } else {
                            self.apply_slider_live(drag.clone(), false);
                        }
                        self.ui.drag_slider = Some(drag);
                        want_capture = true;
                    }
                }
                HitId::ScrollbarThumb => {
                    let cur = self.anim.scroll.value_at(now);
                    self.ui.scroll_drag = Some((y, cur));
                    want_capture = true;
                }
                _ => {}
            }
            self.request_paint();
        }
        want_capture
    }

    fn on_mouse_up(&mut self, x_px: i32, y_px: i32) -> bool {
        let now = Instant::now();
        if let Some(drag) = self.ui.drag_slider.take() {
            let scale = dpi_scale(self.dpi);
            let x = x_px as f32 / scale;
            let mut final_drag = drag;
            final_drag.current = compute_slider_value(&final_drag, x);
            if matches!(final_drag.kind, SliderTarget::GlobalTransparency) {
                let final_val = final_drag.current.round() as u8;
                self.patch_local_setting("backgroundTransparency", json!(final_val));
                let _ = self.tr_lifecycle.preview(final_val);
                if let Some(save_msg) = self.tr_lifecycle.save() {
                    self.send(save_msg);
                }
            } else {
                self.apply_slider_live(final_drag, true);
            }
            self.press_hit = None;
            self.anim
                .update_pointer(self.hover_hit.as_ref(), None, now);
            self.request_paint();
            return true;
        }

        if self.ui.scroll_drag.take().is_some() {
            self.press_hit = None;
            self.request_paint();
            return true;
        }

        let pressed = self.press_hit.take();
        self.anim
            .update_pointer(self.hover_hit.as_ref(), None, now);
        self.ensure_anim_timer(now);

        if let (Some(pid), Some(hit)) = (pressed, self.hit_at(x_px, y_px)) {
            if pid == hit.id {
                self.activate_hit(hit);
            }
        }
        self.request_paint();
        false
    }

    fn build_slider_drag(&self, id: &HitId, rect: [f32; 4]) -> Option<SliderDrag> {
        match id {
            HitId::SettingSlider(path) => {
                let (min, max, step, live_preview) =
                    layout::slider_spec_for(path).unwrap_or((0.0, 100.0, 1.0, false));
                let cur = setting_f32(&self.state.settings, path);
                Some(SliderDrag {
                    rect_x: rect[0],
                    rect_w: rect[2] - rect[0],
                    min,
                    max,
                    step,
                    current: cur,
                    kind: if live_preview && path == "backgroundTransparency" {
                        SliderTarget::GlobalTransparency
                    } else {
                        SliderTarget::Setting(path.clone())
                    },
                })
            }
            HitId::FenceSlider(fid, _) => {
                let current = fences::selected_fence(&self.state, fid)
                    .and_then(|f| f.background_transparency.map(|v| v as f32))
                    .unwrap_or_else(|| setting_f32(&self.state.settings, "backgroundTransparency"));
                Some(SliderDrag {
                    rect_x: rect[0],
                    rect_w: rect[2] - rect[0],
                    min: 0.0,
                    max: 100.0,
                    step: 1.0,
                    current,
                    kind: SliderTarget::FenceTransparency(fid.clone()),
                })
            }
            HitId::WidgetOpacitySlider => {
                let current = self
                    .ui
                    .widget_editor
                    .as_ref()
                    .and_then(|e| e.opacity)
                    .unwrap_or(self.state.settings.widgets.opacity) as f32;
                Some(SliderDrag {
                    rect_x: rect[0],
                    rect_w: rect[2] - rect[0],
                    min: 20.0,
                    max: 100.0,
                    step: 1.0,
                    current,
                    kind: SliderTarget::WidgetEditorOpacity,
                })
            }
            _ => None,
        }
    }

    fn apply_slider_live(&mut self, drag: SliderDrag, commit: bool) {
        let val = drag.current.round() as i64;
        match drag.kind {
            SliderTarget::Setting(path) => {
                self.patch_local_setting(&path, json!(val));
                if commit {
                    self.send(json!({ "type": "setSetting", "path": path, "value": val }));
                }
            }
            SliderTarget::FenceTransparency(fid) => {
                if let Some(f) = self.state.fences.iter_mut().find(|f| f.id == fid) {
                    f.background_transparency = Some(val as u8);
                }
                if commit {
                    self.send(json!({ "type": "setFence", "id": fid, "prop": "backgroundTransparency", "value": val }));
                }
            }
            SliderTarget::WidgetEditorOpacity => {
                if let Some(editor) = &mut self.ui.widget_editor {
                    editor.opacity = Some(val.clamp(20, 100) as u8);
                }
            }
            SliderTarget::GlobalTransparency => {}
        }
    }

    fn open_dropdown(&mut self, rect: [f32; 4], dd: DropdownState) {
        let now = Instant::now();
        let _ = rect;
        self.ui.dropdown = Some(dd);
        self.anim.open_dropdown(true, now);
        self.ensure_anim_timer(now);
    }

    fn activate_hit(&mut self, hit: HitBox) {
        let now = Instant::now();
        match hit.id {
            HitId::Nav(page) => {
                if page == Page::Widgets { self.ui.widget_editor = None; }
                self.ui.search_query.clear();
                self.edits.force_text("search", "");
                self.set_page(page);
            }
            HitId::SearchClear => {
                self.ui.search_query.clear();
                self.edits.force_text("search", "");
            }
            HitId::SearchJump(page, _) => {
                self.ui.search_query.clear();
                self.edits.force_text("search", "");
                self.set_page(page);
            }
            HitId::ToastClose => {
                self.anim.dismiss_toast(now);
                self.ensure_anim_timer(now);
            }
            HitId::SettingToggle(path) => {
                if path == "rules.keepUpdated" {
                    let rules = mutate_ruleset(&self.state.rules, |r| {
                        r.keep_updated = !r.keep_updated;
                    });
                    self.state.rules = rules.clone();
                    self.send(json!({ "type": "setRules", "rules": rules }));
                    return;
                }
                let next = !setting_bool(&self.state.settings, &path);
                self.patch_local_setting(&path, json!(next));
                self.send(json!({ "type": "setSetting", "path": path, "value": next }));
                self.ensure_anim_timer(now);
            }
            HitId::SettingButton(act, path) if act == "clipboardRemoveExclusion" => {
                self.send(json!({ "type": "action", "name": act, "path": path }));
            }
            HitId::SettingButton(act, _) => self.handle_setting_button(&act),
            HitId::SettingCombo(id) => self.handle_setting_combo(&id, hit.rect),
            HitId::DockFenceToggle(fid) => {
                if let Ok(uuid) = uuid::Uuid::parse_str(&fid) {
                    let list = &mut self.state.settings.dock.common_fence_ids;
                    if let Some(pos) = list.iter().position(|x| *x == uuid) {
                        list.remove(pos);
                    } else {
                        list.push(uuid);
                    }
                    self.send(json!({
                        "type": "setSetting",
                        "path": "dock.commonFenceIds",
                        "value": self.state.settings.dock.common_fence_ids,
                    }));
                }
            }
            HitId::WidgetToggle(kind) => {
                self.send(json!({ "type": "action", "name": "toggleWidget", "kind": kind }));
            }
            HitId::WidgetField(field) => {
                if let Some(editor) = &mut self.ui.widget_editor {
                    editor.content.toggle(field);
                }
                self.ensure_anim_timer(now);
            }
            HitId::WidgetEditorBack => self.close_widget_editor(),
            HitId::WidgetOpacityReset => {
                if let Some(editor) = &mut self.ui.widget_editor {
                    editor.opacity = None;
                }
            }
            HitId::WidgetSource(source) => self.set_widget_weather_source(source),
            HitId::CityDropdownToggle(id) => {
                if let Some(sid) = city_picker::static_id(&id) {
                    self.open_city_picker(sid);
                }
            }
            HitId::WidgetAction(act, id) if act == "editWidget" => self.edit_widget(&id),
            HitId::WidgetAction(act, _) if self.ui.widget_editor.is_some() => self.widget_editor_action(&act),
            HitId::WidgetAction(act, id) => {
                self.send(json!({ "type": "action", "name": act, "id": id }));
            }
            HitId::FenceSelect(fid) => {
                self.ui.selected_fence_id = fid;
                self.fence_drafts.fence_id.clear();
                self.anim.snap_scroll(self.anim.scroll.target(), now);
            }
            HitId::FenceTab(t) => {
                self.ui.fence_sub_tab = t;
            }
            HitId::FenceBool(fid, prop) => {
                let cur = fences::selected_fence(&self.state, &fid)
                    .map(|f| match prop.as_str() {
                        "portalNavigate" => f.portal_navigate,
                        "portalTitleIcon" => f.portal_title_icon,
                        "nativeEnabled" => f.native_enabled,
                        "locked" => f.locked,
                        "autoHeight" => f.auto_height,
                        "excludeFromQuickHide" => f.exclude_from_quick_hide,
                        "hideWhenEmpty" => f.hide_when_empty,
                        "tintTitleOnly" => f.tint_title_only,
                        "reverse" => f.reverse,
                        "groupByDate" => f.group_by_date,
                        _ => false,
                    })
                    .unwrap_or(false);
                let next = json!(!cur);
                if let Some(f) = self.state.fences.iter_mut().find(|x| x.id == fid) {
                    f.apply_ui_prop(&prop, &next);
                }
                self.send(json!({ "type": "setFence", "id": fid, "prop": prop, "value": next }));
                self.ensure_anim_timer(now);
            }
            HitId::FenceSwatch(fid, prop, col) => {
                let val = col.as_ref().map(|s| json!(s)).unwrap_or(Value::Null);
                if let Some(f) = self.state.fences.iter_mut().find(|x| x.id == fid) {
                    f.apply_ui_prop(&prop, &val);
                }
                if prop == "tint" {
                    self.fence_drafts.tint_hex = col.unwrap_or_default();
                    self.edits.force_text("fence_tint", &self.fence_drafts.tint_hex);
                }
                self.send(json!({ "type": "setFence", "id": fid, "prop": prop, "value": val }));
            }
            HitId::FenceCombo(fid, prop) => self.handle_fence_combo(&fid, &prop, hit.rect),
            HitId::FenceAction(act, fid) => self.handle_fence_action(&act, &fid),
            HitId::HotkeyRecord(slot) => self.begin_hotkey_recording(slot),
            HitId::HotkeyAction(slot, op) => match (slot, op) {
                (HotkeyTarget::Launcher, op) => {
                    self.cancel_hotkey_recording();
                    match op {
                        "folder" => self.send(json!({"type":"action","name":"launcherFolder"})),
                        "remove" => self.send(json!({"type":"setSetting","path":"launcher.folder","value":""})),
                        "reset" => self.send(json!({"type":"setSetting","path":"launcher.hotkey","value":"Alt+Space"})),
                        "clear" => self.send(json!({"type":"setSetting","path":"launcher.hotkey","value":""})),
                        _ => {}
                    }
                }
                (HotkeyTarget::Peek, "clear") => {
                    self.send(json!({ "type": "action", "name": "clearPeekHotkey" }));
                }
                (HotkeyTarget::Clipboard, "clear") => {
                    self.send(json!({ "type": "action", "name": "clearClipboardHotkey" }));
                }
                (t, "clear" | "reset") => {
                    if let Some(path) = t.tools_path() {
                        let name = if op == "reset" { "resetToolsHotkey" } else { "clearToolsHotkey" };
                        self.send(json!({ "type": "action", "name": name, "path": path }));
                    }
                }
                _ => {}
            },
            HitId::HotkeyPreset(mods, vk) => {
                self.cancel_hotkey_recording();
                self.send(json!({ "type": "action", "name": "setPeekHotkey", "mods": mods, "vk": vk }));
            }
            HitId::RuleTemplate(key) => {
                self.send(json!({ "type": "action", "name": "addTemplate", "template": key }));
            }
            HitId::RuleToggle(idx) => {
                let rules = mutate_ruleset(&self.state.rules, |r| {
                    if let Some(item) = r.list.get_mut(idx) {
                        item.enabled = !item.enabled;
                    }
                });
                self.state.rules = rules.clone();
                self.send(json!({ "type": "setRules", "rules": rules }));
            }
            HitId::RuleMove(idx, delta) => {
                let rules = mutate_ruleset(&self.state.rules, |r| {
                    let target = (idx as isize + delta as isize) as usize;
                    if idx < r.list.len() && target < r.list.len() {
                        r.list.swap(idx, target);
                    }
                });
                self.state.rules = rules.clone();
                self.send(json!({ "type": "setRules", "rules": rules }));
            }
            HitId::RuleDelete(idx) => {
                let rules = mutate_ruleset(&self.state.rules, |r| {
                    if idx < r.list.len() {
                        r.list.remove(idx);
                    }
                });
                self.state.rules = rules.clone();
                self.send(json!({ "type": "setRules", "rules": rules }));
            }
            HitId::SnapshotRestore(id) => {
                self.send(json!({ "type": "action", "name": "restoreSnapshot", "id": id }));
                self.show_toast("正在恢复布局快照", ToastKind::Info);
            }
            HitId::SnapshotDelete(id) => {
                self.send(json!({ "type": "action", "name": "deleteSnapshot", "id": id }));
            }
            HitId::BackupRestore(path) => {
                self.send(json!({ "type": "action", "name": "restoreBackup", "path": path }));
                self.show_toast("正在从备份恢复配置", ToastKind::Info);
            }
            HitId::DropdownItem(idx) => self.handle_dropdown_pick(idx),
            HitId::SettingSlider(_)
            | HitId::FenceSlider(_, _)
            | HitId::WidgetOpacitySlider
            | HitId::ScrollbarThumb => {}
        }
    }

    fn handle_setting_button(&mut self, act: &str) {
        match act {
            "dockAutoCommon" => {
                let auto: Vec<pecofence_core::FenceId> = self
                    .state
                    .fences
                    .iter()
                    .filter(|f| f.kind != "portal")
                    .take(4)
                    .filter_map(|f| uuid::Uuid::parse_str(&f.id).ok())
                    .collect();
                self.state.settings.dock.common_fence_ids = auto.clone();
                self.send(json!({ "type": "setSetting", "path": "dock.commonFenceIds", "value": auto }));
                self.show_toast("已自动识别并勾选常用桌面分区", ToastKind::Success);
            }
            "addCustomRule" => {
                let rule = match build_custom_rule(
                    &self.ui.rule_name_draft,
                    &self.ui.rule_pattern_draft,
                    &self.ui.rule_target_id,
                ) {
                    Ok(rule) => rule,
                    Err(message) => {
                        self.show_toast(message, ToastKind::Error);
                        return;
                    }
                };
                let rules = mutate_ruleset(&self.state.rules, |r| {
                    r.list.push(rule);
                });
                self.state.rules = rules.clone();
                self.send(json!({ "type": "setRules", "rules": rules }));
                self.ui.rule_name_draft.clear();
                self.ui.rule_pattern_draft.clear();
                self.edits.force_text("rule_name", "");
                self.edits.force_text("rule_pattern", "");
                self.show_toast("自定义归类规则已添加", ToastKind::Success);
            }
            "saveSnapshot" => {
                let name = self.ui.snapshot_name_draft.trim().to_string();
                self.send(json!({ "type": "action", "name": "saveSnapshot", "snapshotName": name }));
                self.ui.snapshot_name_draft.clear();
                self.edits.force_text("snapshot_name", "");
            }
            "swapMonitors" => {
                let mons = &self.state.monitors;
                let a = mons.get(self.ui.swap_monitor_a).map(|m| m.id.as_str()).unwrap_or("");
                let b = mons.get(self.ui.swap_monitor_b).map(|m| m.id.as_str()).unwrap_or("");
                if a == b || a.is_empty() || b.is_empty() {
                    self.show_toast("请选择两个不同的显示器", ToastKind::Error);
                    return;
                }
                self.send(json!({ "type": "action", "name": "swapMonitors", "a": a, "b": b }));
                self.show_toast("已完成双屏桌面布局互换", ToastKind::Success);
            }
            "applyWidgetCity" => self.commit_default_weather_city(),
            other => {
                self.send(json!({ "type": "action", "name": other }));
            }
        }
    }

    fn handle_fence_action(&mut self, act: &str, fid: &str) {
        if act == "toggleGlobalTr" {
            let cur_custom = fences::selected_fence(&self.state, fid)
                .is_some_and(|f| f.background_transparency.is_some());
            let next_val = if cur_custom {
                Value::Null
            } else {
                json!(self.state.settings.background_transparency)
            };
            if let Some(f) = self.state.fences.iter_mut().find(|x| x.id == fid) {
                f.apply_ui_prop("backgroundTransparency", &next_val);
            }
            self.send(json!({ "type": "setFence", "id": fid, "prop": "backgroundTransparency", "value": next_val }));
            return;
        }
        if let Some(msg) = fences::fence_action_json(act, fid, &self.fence_drafts) {
            self.send(msg);
            if act == "renameFence" || act == "applyBounds" {
                self.fence_drafts.dirty_title = false;
                self.fence_drafts.dirty_bounds = false;
                self.show_toast("分区更改已保存", ToastKind::Success);
            } else if act == "deleteFence" {
                self.show_toast("已删除分区", ToastKind::Info);
            }
        } else if act == "applyBounds" {
            self.show_toast("请输入有效的坐标和尺寸 (最小 120×80)", ToastKind::Error);
        }
    }

    fn handle_setting_combo(&mut self, id: &str, rect: [f32; 4]) {
        if id == "ruleTargetFence" {
            let mut opts = vec![DropdownOption::new(state::DEFAULT_RULE_TARGET, json!(""))];
            for f in &self.state.fences {
                if f.kind == "portal" {
                    continue;
                }
                opts.push(DropdownOption::new(f.title.clone(), json!(f.id)));
            }
            let sel = opts
                .iter()
                .position(|o| o.value.as_str() == Some(self.ui.rule_target_id.as_str()))
                .unwrap_or(0);
            self.open_dropdown(
                rect,
                DropdownState {
                    anchor_x: rect[0],
                    anchor_y: rect[3] + 4.0,
                    width: rect[2] - rect[0],
                    options: opts,
                    selected: sel,
                    on_select: DropdownAction::RuleTargetFence,
                },
            );
            return;
        }
        if id == "swapMonitorA" || id == "swapMonitorB" {
            let opts: Vec<DropdownOption> = self
                .state
                .monitors
                .iter()
                .enumerate()
                .map(|(i, m)| DropdownOption::new(m.label.clone(), json!(i)))
                .collect();
            let is_a = id == "swapMonitorA";
            self.open_dropdown(
                rect,
                DropdownState {
                    anchor_x: rect[0],
                    anchor_y: rect[3] + 4.0,
                    width: (rect[2] - rect[0]).max(180.0),
                    options: opts,
                    selected: if is_a { self.ui.swap_monitor_a } else { self.ui.swap_monitor_b },
                    on_select: if is_a {
                        DropdownAction::SwapMonitorA
                    } else {
                        DropdownAction::SwapMonitorB
                    },
                },
            );
            return;
        }

        let Some(pairs) = layout::combo_options_for(id) else {
            return;
        };
        let sel = if pairs.first().is_some_and(|(v, _)| v.is_i64()) {
            let cur = setting_i64(&self.state.settings, id);
            pairs.iter().position(|(v, _)| v.as_i64() == Some(cur)).unwrap_or(0)
        } else {
            let cur = setting_str(&self.state.settings, id);
            pairs.iter().position(|(v, _)| v.as_str() == Some(cur)).unwrap_or(0)
        };
        let opts = pairs
            .into_iter()
            .map(|(v, lbl)| DropdownOption::new(lbl, v))
            .collect();
        self.open_dropdown(
            rect,
            DropdownState {
                anchor_x: rect[0],
                anchor_y: rect[3] + 4.0,
                width: (rect[2] - rect[0]).max(156.0),
                options: opts,
                selected: sel,
                on_select: DropdownAction::SetSetting(id.to_string()),
            },
        );
    }

    fn handle_fence_combo(&mut self, fid: &str, prop: &str, rect: [f32; 4]) {
        let pairs = fences::fence_combo_options(prop);
        if pairs.is_empty() {
            return;
        }
        let is_int = prop == "iconSize";
        let cur = fences::selected_fence(&self.state, fid)
            .and_then(|f| f.combo_value(prop))
            .unwrap_or_default();
        let sel = pairs.iter().position(|(k, _)| *k == cur).unwrap_or(0);
        let opts = pairs
            .iter()
            .map(|&(k, lbl)| {
                DropdownOption::new(
                    lbl,
                    if is_int {
                        json!(k.parse::<u64>().unwrap_or(48))
                    } else {
                        json!(k)
                    },
                )
            })
            .collect();
        self.open_dropdown(
            rect,
            DropdownState {
                anchor_x: rect[0],
                anchor_y: rect[3] + 4.0,
                width: (rect[2] - rect[0]).max(176.0),
                options: opts,
                selected: sel,
                on_select: if is_int {
                    DropdownAction::SetFenceInt {
                        fence_id: fid.into(),
                        prop: prop.into(),
                    }
                } else {
                    DropdownAction::SetFenceProp {
                        fence_id: fid.into(),
                        prop: prop.into(),
                    }
                },
            },
        );
    }

    fn handle_dropdown_pick(&mut self, idx: usize) {
        let now = Instant::now();
        let Some(dd) = self.ui.dropdown.take() else {
            return;
        };
        self.anim.open_dropdown(false, now);
        self.ensure_anim_timer(now);
        let Some(opt) = dd.options.get(idx).cloned() else {
            return;
        };
        match dd.on_select {
            DropdownAction::SetSetting(path) => {
                self.patch_local_setting(&path, opt.value.clone());
                self.send(json!({ "type": "setSetting", "path": path, "value": opt.value }));
            }
            DropdownAction::SetFenceProp { fence_id, prop }
            | DropdownAction::SetFenceInt { fence_id, prop } => {
                if let Some(f) = self.state.fences.iter_mut().find(|x| x.id == fence_id) {
                    f.apply_ui_prop(&prop, &opt.value);
                }
                self.send(json!({ "type": "setFence", "id": fence_id, "prop": prop, "value": opt.value }));
            }
            DropdownAction::RuleTargetFence => {
                self.ui.rule_target_id = opt.value.as_str().unwrap_or("").to_string();
            }
            DropdownAction::SwapMonitorA => {
                self.ui.swap_monitor_a = opt.value.as_u64().unwrap_or(0) as usize;
            }
            DropdownAction::SwapMonitorB => {
                self.ui.swap_monitor_b = opt.value.as_u64().unwrap_or(1) as usize;
            }
            DropdownAction::PickCity(id) => {
                self.pick_city_row(&id, idx);
            }
        }
    }

    fn on_edit_changed(&mut self, hwnd: windows_sys::Win32::Foundation::HWND) {
        if self.edits.is_suppressing_change() {
            return;
        }
        let Some((id, text)) = self.edits.read_on_change(hwnd) else {
            return;
        };
        if let Some(sid) = city_picker::static_id(&id) {
            self.on_city_edit_changed(sid, text);
            return;
        }
        let now = Instant::now();
        self.dismiss_dropdown(now);
        match id.as_str() {
            "search" => {
                self.ui.search_query = text;
                self.anim.snap_scroll(0.0, now);
            }
            "fence_title" => {
                self.fence_drafts.title = text;
                self.fence_drafts.dirty_title = true;
            }
            "fence_x" => {
                self.fence_drafts.x = text;
                self.fence_drafts.dirty_bounds = true;
            }
            "fence_y" => {
                self.fence_drafts.y = text;
                self.fence_drafts.dirty_bounds = true;
            }
            "fence_w" => {
                self.fence_drafts.w = text;
                self.fence_drafts.dirty_bounds = true;
            }
            "fence_h" => {
                self.fence_drafts.h = text;
                self.fence_drafts.dirty_bounds = true;
            }
            "fence_tint" => {
                self.fence_drafts.tint_hex = text;
            }
            "rule_name" => self.ui.rule_name_draft = text,
            "rule_pattern" => self.ui.rule_pattern_draft = text,
            "snapshot_name" => self.ui.snapshot_name_draft = text,
            _ => {}
        }
        self.request_paint();
    }

    fn on_edit_key(&mut self, hwnd: windows_sys::Win32::Foundation::HWND, vk: u32) -> bool {
        let ctrl = unsafe { GetKeyState(VK_CONTROL as i32) < 0 };
        if ctrl && vk == b'F' as u32 {
            self.edits.focus_by_id("search");
            return true;
        }
        let Some(id) = self.edits.id_for_hwnd(hwnd) else {
            return false;
        };
        if let Some(sid) = city_picker::static_id(&id) {
            return self.on_city_key(sid, vk);
        }
        if id == "search" {
            if vk == VK_ESCAPE as u32 && !self.ui.search_query.is_empty() {
                self.ui.search_query.clear();
                self.edits.force_text("search", "");
                self.request_paint();
                return true;
            }
            if vk == VK_RETURN as u32 {
                return true;
            }
        }
        false
    }

    fn on_message(&mut self, msg: HostMessage) {
        match msg {
            HostMessage::State(state) => {
                self.state = state;
                if self.ui.widget_editor.as_ref().is_some_and(|e| !self.state.widgets.iter().any(|w| w.id == e.id)) {
                    self.ui.widget_editor = None;
                }
                self.tr_lifecycle
                    .sync_from_state(self.state.settings.background_transparency);
                if let Some(drag) = self.ui.drag_slider.clone() {
                    if !matches!(drag.kind, SliderTarget::GlobalTransparency) {
                        self.apply_slider_live(drag, false);
                    }
                }
                if self.ui.selected_fence_id.is_empty()
                    && let Some(first) = self.state.fences.first()
                {
                    self.ui.selected_fence_id = first.id.clone();
                }
                if !self.ui.weather_city_dirty {
                    self.ui.weather_city_draft = self.state.settings.widgets.default_weather();
                }
            }
            HostMessage::WorkspaceSummary {
                fence_count: _,
                item_count,
            } => {
                self.state.item_count = item_count;
            }
            HostMessage::ShowDock => self.set_page(Page::Dock),
            HostMessage::ShowWidgets => { self.ui.widget_editor = None; self.set_page(Page::Widgets); }
            HostMessage::EditWidget(id) => self.edit_widget(&id.to_string()),
            HostMessage::ShowFence(id) => {
                self.ui.selected_fence_id = id.to_string();
                self.fence_drafts.fence_id.clear();
                self.set_page(Page::Fences);
            }
            HostMessage::HotkeyRecorded { mods, vk } => {
                if let Some(slot) = self.ui.recording_hotkey.take() {
                    if vk == VK_ESCAPE as u32 {
                        self.ui.recording_hotkey = Some(slot);
                        self.cancel_hotkey_recording();
                        self.request_paint();
                        return;
                    }
                    match slot {
                        HotkeyTarget::Launcher => {
                            self.send(json!({ "type": "action", "name": "setLauncherHotkey", "mods": mods, "vk": vk }));
                        }
                        HotkeyTarget::Peek => {
                            self.send(json!({ "type": "action", "name": "peekHotkeyRecording", "on": false }));
                            self.send(json!({ "type": "action", "name": "setPeekHotkey", "mods": mods, "vk": vk }));
                        }
                        HotkeyTarget::Clipboard => {
                            self.send(json!({ "type": "action", "name": "clipboardHotkeyRecording", "on": false }));
                            self.send(json!({ "type": "action", "name": "setClipboardHotkey", "mods": mods, "vk": vk }));
                        }
                        t => {
                            if let Some(path) = t.tools_path() {
                                self.send(json!({ "type": "action", "name": "setToolsHotkey", "path": path, "mods": mods, "vk": vk }));
                            }
                        }
                    }
                }
            }
            HostMessage::PeekHotkeyResult { ok, text }
            | HostMessage::ClipboardHotkeyResult { ok, text } => {
                if ok {
                    self.show_toast("快捷键已更新并生效", ToastKind::Success);
                } else {
                    self.show_toast(
                        text.unwrap_or_else(|| "快捷键冲突或不受支持".into()),
                        ToastKind::Error,
                    );
                }
            }
            HostMessage::Toast { text, error } => {
                let kind = if error {
                    ToastKind::Error
                } else {
                    ToastKind::Success
                };
                self.show_toast(text, kind);
            }
        }
        self.request_paint();
    }
}

fn rects_overlap(a: [f32; 4], b: [f32; 4]) -> bool {
    a[2] > b[0] && a[0] < b[2] && a[3] > b[1] && a[1] < b[3]
}

/// Pure Direct2D frame pass (also reused by offscreen unit-test preview rendering).
pub fn draw_complete_frame(
    c: &Canvas<'_>,
    state: &SettingsState,
    ui: &mut UiSessionState,
    fence_drafts: &mut FenceDrafts,
    tr_lifecycle: &mut TransparencyLifecycle,
    edits: &mut Vec<InlineEditSpec>,
    anim: &mut AnimState,
    now: Instant,
    focused_edit: Option<&str>,
) -> (f32, f32) {
    let w = c.width;
    let h = c.height;
    let vp = [NAV_W, TOPBAR_H, w, h];
    let scroll_y = anim.scroll.value_at(now).max(0.0);
    let raw_page_t = anim.page_enter.value_at(now);
    let page_t = raw_page_t.clamp(0.0, 1.0);
    let enter_dy = (1.0 - raw_page_t) * 24.0;
    let body_moving = !anim.page_enter.is_done(now)
        || enter_dy.abs() > 0.25
        || !anim.scroll.is_done(now)
        || ui.scroll_drag.is_some();
    let menu_rect = ui
        .dropdown
        .as_ref()
        .and_then(|dd| c.dropdown_overlay_rect(dd, anim, now))
        .map(|(rect, _, _)| rect);

    let content_w = (w - NAV_W - PAGE_PAD_X * 2.0).min(PAGE_MAX_W).max(360.0);
    let x0 = NAV_W + ((w - NAV_W - content_w) * 0.5).max(PAGE_PAD_X);
    let y0 = TOPBAR_H + 16.0 - scroll_y + enter_dy;
    ui.city_field_rect = None;

    c.set_hit_clip(Some(vp));
    let end_y = pages::draw_active_page(
        c,
        state,
        ui,
        fence_drafts,
        tr_lifecycle,
        edits,
        anim,
        now,
        x0,
        y0,
        content_w,
        focused_edit,
    );
    let content_h = (end_y - y0).max(0.0);
    let vp_h = (h - TOPBAR_H).max(1.0);
    let max_scroll = (content_h + 44.0 - vp_h).max(0.0);

    // Draw Direct2D text for any body input that will not mount a native EDIT HWND this frame
    // (while scrolling, during page-enter slide/fade, partial top/bottom viewport clip, or
    // dropdown overlap) so inputs never drift, leave smear trails, or float over overlays.
    let active_city_dropdown = match ui.dropdown.as_ref().map(|d| &d.on_select) {
        Some(DropdownAction::PickCity(id)) => Some(id.as_str()),
        _ => None,
    };
    edits.retain(|edit| {
        let occluded = active_city_dropdown != Some(edit.id.as_str())
            && menu_rect.is_some_and(|menu| rects_overlap(edit.rect_dips, menu));
        let mount = !body_moving
            && !occluded
            && controls::edit_fits_layer(edit, c.dpi, NAV_W, TOPBAR_H, w, h);
        if !mount {
            c.draw_input_fallback_text(edit);
        }
        mount
    });

    // Subtle page cross-fade curtain
    if page_t < 0.99 {
        c.fill_rect(vp, with_alpha(c.pal.bg, (1.0 - page_t) * 0.72));
    }

    c.draw_scrollbar(vp, scroll_y, max_scroll, content_h + 44.0, anim, now);
    c.set_hit_clip(None);

    // Opaque Fixed Top Bar (single-line calm title or clickable breadcrumb + quiet search)
    c.fill_rect([NAV_W, 0.0, w, TOPBAR_H], c.pal.bg);
    c.line([NAV_W, TOPBAR_H - 1.0], [w, TOPBAR_H - 1.0], c.pal.divider, 1.0);
    let search_w = (w * 0.24).clamp(180.0, 240.0);
    let sx1 = w - PAGE_PAD_X;
    let sx0 = sx1 - search_w;
    let title_x = NAV_W + PAGE_PAD_X;
    if ui.search_query.trim().is_empty()
        && let Some(editor) = &ui.widget_editor
    {
        let back_rect = [title_x - 6.0, 10.0, title_x + 70.0, TOPBAR_H - 10.0];
        let back_hit = HitId::WidgetEditorBack;
        let ht = anim.hover_t(&back_hit, now);
        if ht > 0.01 {
            c.fill_rounded(back_rect, CTRL_RADIUS, with_alpha(c.pal.nav_hover, ht * 1.4));
        }
        let back_fg = mix(c.pal.muted, c.pal.text, ht);
        c.text([title_x, 0.0, title_x + 16.0, TOPBAR_H], "\u{E76B}", &c.fonts.icon_sm, back_fg);
        c.text([title_x + 18.0, 0.0, title_x + 68.0, TOPBAR_H], "小组件", &c.fonts.title, back_fg);
        c.add_hit(back_rect, back_hit, true);
        c.text([title_x + 70.0, 0.0, title_x + 86.0, TOPBAR_H], "/", &c.fonts.title, c.pal.subtle_text);
        c.text([title_x + 88.0, 0.0, sx0 - 16.0, TOPBAR_H], editor.kind.title(), &c.fonts.title, c.pal.text);
    } else {
        let header_title = if !ui.search_query.trim().is_empty() {
            "搜索"
        } else {
            ui.active_page.title()
        };
        c.text([title_x, 0.0, sx0 - 16.0, TOPBAR_H], header_title, &c.fonts.title, c.pal.text);
    }

    let sbox = [sx0, 11.0, sx1, 41.0];
    c.draw_input_frame(sbox, focused_edit == Some("search"));
    c.text([sbox[0] + 8.0, sbox[1], sbox[0] + 26.0, sbox[3]], "\u{E721}", &c.fonts.icon_sm, c.pal.subtle_text);
    let search_spec = InlineEditSpec {
        id: "search".into(),
        rect_dips: [sbox[0] + 20.0, sbox[1], if ui.search_query.is_empty() { sbox[2] - 4.0 } else { sbox[2] - 24.0 }, sbox[3]],
        text: ui.search_query.clone(),
        placeholder: "搜索",
        numeric: false,
    };
    let search_occluded = menu_rect.is_some_and(|menu| rects_overlap(search_spec.rect_dips, menu));
    if !search_occluded && controls::edit_fits_layer(&search_spec, c.dpi, NAV_W, TOPBAR_H, w, h) {
        edits.push(search_spec);
    } else {
        c.draw_input_fallback_text(&search_spec);
    }
    if !ui.search_query.is_empty() {
        let cr = [sbox[2] - 26.0, sbox[1] + 3.0, sbox[2] - 4.0, sbox[3] - 3.0];
        c.text(cr, "\u{E711}", &c.fonts.icon_sm, c.pal.muted);
        c.add_hit(cr, HitId::SearchClear, true);
    }

    // Opaque Fixed Left Navigation Rail
    c.fill_rect([0.0, 0.0, NAV_W, h], c.pal.nav_bg);
    c.line([NAV_W - 1.0, 0.0], [NAV_W - 1.0, h], c.pal.divider, 1.0);
    c.text([16.0, 0.0, 36.0, TOPBAR_H], "\u{E8A9}", &c.fonts.icon_md, c.pal.accent);
    c.text([42.0, 0.0, NAV_W - 14.0, TOPBAR_H], "ClearDesk", &c.fonts.brand, c.pal.text);
    c.line([14.0, TOPBAR_H - 1.0], [NAV_W - 14.0, TOPBAR_H - 1.0], c.pal.divider, 1.0);

    // Gliding active nav highlight + Windows 11 elastic left accent pill
    let ind_y = anim.nav_y.value_at(now);
    if ui.search_query.trim().is_empty() {
        let row_h = NAV_ROW_H - 4.0;
        c.fill_rounded([10.0, ind_y, NAV_W - 10.0, ind_y + row_h], CTRL_RADIUS, c.pal.nav_active);
        let stretch = (anim.nav_y.target() - ind_y).abs().min(36.0) * 0.25;
        let cy = ind_y + row_h * 0.5;
        let half = (8.0 + stretch).min(row_h * 0.5 - 2.0);
        c.fill_rounded([12.0, cy - half, 15.2, cy + half], 1.6, c.pal.accent);
    }

    for (i, (page, label, glyph)) in Page::ALL.iter().enumerate() {
        let ny = NAV_TOP_DIPS + i as f32 * NAV_ROW_H;
        let nr = [10.0, ny, NAV_W - 10.0, ny + NAV_ROW_H - 4.0];
        let active = *page == ui.active_page && ui.search_query.trim().is_empty();
        let hit = HitId::Nav(*page);
        let ht = anim.hover_t(&hit, now);
        if !active && ht > 0.01 {
            c.fill_rounded(nr, CTRL_RADIUS, mix(c.pal.nav_bg, c.pal.nav_hover, ht));
        }
        let col = if active { c.pal.accent } else { c.pal.muted };
        let fg = if active { c.pal.text } else { c.pal.muted };
        c.text([nr[0] + 8.0, nr[1], nr[0] + 30.0, nr[3]], glyph, &c.fonts.icon_sm, col);
        c.text(
            [nr[0] + 34.0, nr[1], nr[2] - 8.0, nr[3]],
            label,
            if active { &c.fonts.body_bold } else { &c.fonts.body },
            fg,
        );
        c.add_hit(nr, hit, true);
    }

    if let Some(dd) = &ui.dropdown {
        c.draw_dropdown_overlay(dd, anim, now);
    }
    c.draw_toast(anim, now);

    (max_scroll, vp_h)
}

pub struct SettingsHost {
    window: Window,
    shared: Rc<RefCell<HostState>>,
    pub ready: bool,
}

impl SettingsHost {
    pub fn register_class() -> Result<WindowClass> {
        WindowClass::register(SETTINGS_CLASS, ClassOptions::default())
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn open(
        class: &WindowClass,
        mode: ThemeMode,
        queue: CommandQueue,
    ) -> Result<Self> {
        Self::open_inner(class, mode, queue, None)
    }

    pub fn open_with_stack(
        class: &WindowClass,
        mode: ThemeMode,
        queue: CommandQueue,
        stack: Rc<RenderStack>,
    ) -> Result<Self> {
        Self::open_inner(class, mode, queue, Some(stack))
    }

    fn open_inner(
        class: &WindowClass,
        mode: ThemeMode,
        queue: CommandQueue,
        stack: Option<Rc<RenderStack>>,
    ) -> Result<Self> {
        let now = Instant::now();
        let list = monitors::enumerate();
        let monitor = list.iter().find(|m| m.primary).or_else(|| list.first()).cloned();
        let dpi = monitor.as_ref().map(|m| m.dpi.max(96)).unwrap_or(96);
        let (x, y, w_px, h_px) = monitor
            .as_ref()
            .map(|m| fit_window_bounds(m.work_area, dpi))
            .unwrap_or((120, 80, 1020, 700));

        let shared_slot: Rc<RefCell<Option<Rc<RefCell<HostState>>>>> = Rc::new(RefCell::new(None));
        let slot_for_handler = shared_slot.clone();

        let window = WindowBuilder::new(class)
            .title("ClearDesk 设置")
            .allow_ime(true)
            .style(win_style::OVERLAPPEDWINDOW | win_style::CLIPCHILDREN)
            .bounds(x, y, w_px, h_px)
            .create(Box::new(move |hwnd, message, wp, lp| {
                let Some(rc) = slot_for_handler.borrow().as_ref().cloned() else {
                    return None;
                };
                match message {
                    msg::WM_ERASEBKGND => Some(1),
                    msg::WM_PAINT => {
                        let dirty_edits = rc.borrow_mut().paint_now();
                        for edit_hwnd in dirty_edits {
                            unsafe {
                                UpdateWindow(edit_hwnd);
                            }
                        }
                        Some(0)
                    }
                    msg::WM_SIZE => {
                        let should_update = {
                            let mut s = rc.borrow_mut();
                            s.dismiss_dropdown(Instant::now());
                            s.request_paint();
                            wp != 1 // SIZE_MINIMIZED
                        };
                        if should_update {
                            unsafe {
                                UpdateWindow(sys_hwnd(hwnd));
                            }
                        }
                        Some(0)
                    }
                    msg::WM_GETMINMAXINFO => {
                        let sc = dpi_scale(rc.borrow().dpi);
                        let mmi = unsafe {
                            &mut *(lp as *mut windows_sys::Win32::UI::WindowsAndMessaging::MINMAXINFO)
                        };
                        mmi.ptMinTrackSize.x = (MIN_W_DIPS * sc).round() as i32;
                        mmi.ptMinTrackSize.y = (MIN_H_DIPS * sc).round() as i32;
                        Some(0)
                    }
                    msg::WM_DPICHANGED => {
                        let new_dpi = (wp & 0xffff) as u32;
                        let r = unsafe { *(lp as *const RECT) };
                        {
                            let mut s = rc.borrow_mut();
                            s.dpi = new_dpi.max(96);
                            s.dismiss_dropdown(Instant::now());
                            s.sync_theme_chrome();
                        }
                        let _ = window::set_window_bounds(
                            hwnd,
                            r.left,
                            r.top,
                            r.right - r.left,
                            r.bottom - r.top,
                        );
                        rc.borrow().request_paint();
                        Some(0)
                    }
                    msg::WM_SETTINGCHANGE | msg::WM_DWMCOLORIZATIONCOLORCHANGED => {
                        let mut s = rc.borrow_mut();
                        s.anim.refresh_system_setting();
                        s.request_paint();
                        None
                    }
                    msg::WM_TIMER if wp == TIMER_ANIM => {
                        let mut s = rc.borrow_mut();
                        let now = Instant::now();
                        s.anim.tick_toast(now);
                        s.request_paint();
                        s.stop_anim_timer_if_idle(now);
                        Some(0)
                    }
                    msg::WM_MOUSEMOVE => {
                        rc.borrow_mut()
                            .on_mouse_move(msg::lo_i16(lp), msg::hi_i16(lp));
                        Some(0)
                    }
                    msg::WM_MOUSELEAVE => {
                        let mut s = rc.borrow_mut();
                        let now = Instant::now();
                        let st = &mut *s;
                        st.hover_hit = None;
                        st.anim.update_pointer(None, st.press_hit.as_ref(), now);
                        st.ensure_anim_timer(now);
                        st.request_paint();
                        Some(0)
                    }
                    msg::WM_LBUTTONDOWN => {
                        let capture = rc
                            .borrow_mut()
                            .on_mouse_down(msg::lo_i16(lp), msg::hi_i16(lp));
                        if capture {
                            window::set_capture(hwnd);
                        }
                        Some(0)
                    }
                    msg::WM_LBUTTONUP => {
                        let release = rc
                            .borrow_mut()
                            .on_mouse_up(msg::lo_i16(lp), msg::hi_i16(lp));
                        if release && window::get_capture() == hwnd {
                            window::release_capture();
                        }
                        Some(0)
                    }
                    msg::WM_CAPTURECHANGED | msg::WM_CANCELMODE => {
                        rc.borrow_mut().cancel_active_drags(Instant::now());
                        Some(0)
                    }
                    msg::WM_MOUSEWHEEL => {
                        let mut s = rc.borrow_mut();
                        let delta = msg::hi_i16(wp as isize) as f32 / 120.0;
                        let now = Instant::now();
                        s.dismiss_dropdown(now);
                        let next = (s.anim.scroll.target() - delta * 76.0)
                            .clamp(0.0, s.max_scroll);
                        s.anim.set_scroll_target(next, now);
                        s.ensure_anim_timer(now);
                        s.request_paint();
                        Some(0)
                    }
                    city_picker::RESULTS_READY => {
                        rc.borrow_mut().city_results();
                        Some(0)
                    }
                    controls::EDIT_KEY_MSG => {
                        let handled = rc
                            .try_borrow_mut()
                            .ok()
                            .is_some_and(|mut state| state.on_edit_key(lp as _, wp as u32));
                        Some(if handled { 1 } else { 0 })
                    }
                    msg::WM_COMMAND if msg::hi_u16(wp) == 0x0300 => {
                        // EN_CHANGE
                        if let Ok(mut state) = rc.try_borrow_mut() {
                            state.on_edit_changed(lp as _);
                        }
                        Some(0)
                    }
                    msg::WM_COMMAND if msg::hi_u16(wp) == 0x0100 => {
                        // EN_SETFOCUS: repaint Direct2D focus border immediately.
                        if let Ok(state) = rc.try_borrow() {
                            state.request_paint();
                        }
                        Some(0)
                    }
                    msg::WM_COMMAND if msg::hi_u16(wp) == 0x0200 => {
                        // EN_KILLFOCUS: commit custom default city if user typed and tabbed away.
                        if let Ok(mut state) = rc.try_borrow_mut() {
                            if state.edits.id_for_hwnd(lp as _).as_deref()
                                == Some(city_picker::DEFAULT_INPUT)
                                && state.ui.weather_city_dirty
                                && !state.is_city_dropdown_open(city_picker::DEFAULT_INPUT)
                            {
                                state.commit_default_weather_city();
                            }
                            state.request_paint();
                        }
                        Some(0)
                    }
                    m if m == WM_CTLCOLOREDIT => {
                        let s = rc.try_borrow().ok()?;
                        let pal = s.palette();
                        Some(s.edits.ctl_color(wp as _, &pal))
                    }
                    msg::WM_KEYDOWN => {
                        let vk = wp as u32;
                        let ctrl = unsafe { GetKeyState(VK_CONTROL as i32) < 0 };
                        if ctrl && (vk == b'F' as u32) {
                            rc.borrow().edits.focus_by_id("search");
                            return Some(0);
                        }
                        if vk == VK_ESCAPE as u32 {
                            let mut s = rc.borrow_mut();
                            if s.ui.recording_hotkey.is_some() {
                                s.cancel_hotkey_recording();
                            } else if s.dismiss_dropdown(Instant::now()) {
                            } else if !s.ui.search_query.is_empty() {
                                s.ui.search_query.clear();
                                s.edits.force_text("search", "");
                            }
                            s.request_paint();
                            return Some(0);
                        }
                        if vk == VK_RETURN as u32
                            && rc.borrow().edits.focused_id().as_deref() == Some("search")
                        {
                            return Some(0);
                        }
                        None
                    }
                    msg::WM_ACTIVATE => {
                        if wp & 0xffff != 0 {
                            rc.borrow().queue.push(Command::SettingsActivated);
                        } else {
                            let mut s = rc.borrow_mut();
                            if s.dismiss_dropdown(Instant::now()) {
                                s.request_paint();
                            }
                        }
                        None
                    }
                    msg::WM_CLOSE => {
                        {
                            let mut s = rc.borrow_mut();
                            if s.ui.weather_city_dirty {
                                s.commit_default_weather_city();
                            }
                            if s.tr_lifecycle.previewing {
                                if let Some(c) = s.tr_lifecycle.cancel() {
                                    s.send(c);
                                }
                            }
                            s.cancel_hotkey_recording();
                        }
                        unsafe {
                            DestroyWindow(sys_hwnd(hwnd));
                        }
                        Some(0)
                    }
                    msg::WM_NCDESTROY => {
                        let mut s = rc.borrow_mut();
                        if let Some(h) = s.small_icon.take() {
                            unsafe {
                                DestroyIcon(h);
                            }
                        }
                        if let Some(h) = s.big_icon.take() {
                            unsafe {
                                DestroyIcon(h);
                            }
                        }
                        if s.timer_running {
                            unsafe {
                                KillTimer(sys_hwnd(hwnd), TIMER_ANIM);
                            }
                            s.timer_running = false;
                        }
                        s.queue.push(Command::WindowGone(hwnd));
                        Some(0)
                    }
                    _ => None,
                }
            }))?;

        let hwnd = window.hwnd();
        let dpi = monitors::dpi_for_window(hwnd).max(dpi).max(96);
        let mut anim = AnimState::new(now);
        anim.nav_y = pecofence_render::motion::Tween::at(NAV_TOP_DIPS, now);
        anim.trigger_page_enter(NAV_TOP_DIPS, now);
        let painter = match stack {
            Some(stack) => Painter::with_stack(stack),
            None => Painter::new(),
        }
        .map_err(|_| windows_core::Error::empty())?;
        let pal = Palette::resolve(mode, None);
        let edits = InlineEditPool::new(sys_hwnd(hwnd), dpi, &pal);

        let shared = Rc::new(RefCell::new(HostState {
            hwnd,
            queue: queue.clone(),
            mode,
            dpi,
            state: SettingsState::default(),
            ui: UiSessionState::default(),
            fence_drafts: FenceDrafts::default(),
            tr_lifecycle: TransparencyLifecycle::default(),
            painter,
            edits,
            city_picker: Default::default(),
            anim,
            hits: Vec::new(),
            hover_hit: None,
            press_hit: None,
            max_scroll: 0.0,
            viewport_h: 500.0,
            timer_running: false,
            capture_requested: false,
            small_icon: None,
            big_icon: None,
        }));
        *shared_slot.borrow_mut() = Some(shared.clone());

        let _ = dwm::set_corner_preference(hwnd, dwm::CornerPreference::Round);
        shared.borrow_mut().sync_theme_chrome();
        unsafe {
            ShowWindow(sys_hwnd(hwnd), SW_SHOWNORMAL);
        }
        window::bring_to_front(hwnd);
        queue.push(Command::SettingsMessage(json!({ "type": "ready" }).to_string()));

        Ok(Self {
            window,
            shared,
            ready: false,
        })
    }

    pub fn hwnd(&self) -> HWND {
        self.window.hwnd()
    }

    pub fn update_language(&self) {
        self.shared.borrow().request_paint();
    }


    pub fn navigate_manual(&self) {
        self.shared.borrow_mut().set_page(Page::About);
    }

    pub fn navigate_capture(&self) {
        let mut state = self.shared.borrow_mut();
        state.ui.search_query.clear();
        state.set_page(Page::Tools);
    }

    pub fn navigate_clipboard(&self) {
        let mut state = self.shared.borrow_mut();
        state.ui.search_query.clear();
        state.edits.force_text("search", "");
        state.set_page(Page::Clipboard);
    }

    pub fn page_ready(&self) {
        self.shared.borrow().request_paint();
    }

    pub fn set_icons(&mut self, small: (i32, Vec<u8>), big: (i32, Vec<u8>)) {
        let mut s = self.shared.borrow_mut();
        if let Some(h) = s.small_icon.take() {
            unsafe {
                DestroyIcon(h);
            }
        }
        if let Some(h) = s.big_icon.take() {
            unsafe {
                DestroyIcon(h);
            }
        }
        s.small_icon = create_hicon(&small.1, small.0);
        s.big_icon = create_hicon(&big.1, big.0);
        if let Some(h) = s.small_icon {
            unsafe {
                windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW(
                    sys_hwnd(s.hwnd),
                    WM_SETICON,
                    0,
                    h as isize,
                );
            }
        }
        if let Some(h) = s.big_icon {
            unsafe {
                windows_sys::Win32::UI::WindowsAndMessaging::SendMessageW(
                    sys_hwnd(s.hwnd),
                    WM_SETICON,
                    1,
                    h as isize,
                );
            }
        }
    }

    pub fn set_theme(&self, mode: ThemeMode) {
        let mut s = self.shared.borrow_mut();
        if s.mode != mode {
            s.mode = mode;
            s.sync_theme_chrome();
            s.request_paint();
        }
    }

    pub fn post(&self, msg: HostMessage) {
        self.shared.borrow_mut().on_message(msg);
    }

    #[cfg(test)]
    pub fn close(self) {
        let h = sys_hwnd(self.window.hwnd());
        unsafe {
            DestroyWindow(h);
        }
    }
}

fn create_hicon(bgra: &[u8], size: i32) -> Option<HICON> {
    if size <= 0 || bgra.len() != (size as usize) * (size as usize) * 4 {
        return None;
    }
    unsafe {
        let color = CreateBitmap(size, size, 1, 32, bgra.as_ptr().cast());
        let mask = CreateBitmap(size, size, 1, 1, std::ptr::null());
        if color.is_null() || mask.is_null() {
            if !color.is_null() {
                DeleteObject(color.cast());
            }
            if !mask.is_null() {
                DeleteObject(mask.cast());
            }
            return None;
        }
        let info = ICONINFO {
            fIcon: 1,
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: mask,
            hbmColor: color,
        };
        let icon = CreateIconIndirect(&info);
        DeleteObject(color.cast());
        DeleteObject(mask.cast());
        (!icon.is_null()).then_some(icon)
    }
}

pub fn fit_window_bounds(work: pecofence_platform::RECT, dpi: u32) -> (i32, i32, i32, i32) {
    let scale = dpi_scale(dpi);
    let ww = (work.right - work.left).max(640);
    let wh = (work.bottom - work.top).max(480);
    let want_w = (1040.0 * scale).round() as i32;
    let want_h = (720.0 * scale).round() as i32;
    let w = want_w.min(ww - 32).max((MIN_W_DIPS * scale).round() as i32).min(ww);
    let h = want_h.min(wh - 32).max((MIN_H_DIPS * scale).round() as i32).min(wh);
    let x = work.left + ((ww - w) / 2).max(0);
    let y = work.top + ((wh - h) / 2).max(0);
    (x, y, w, h)
}

fn compute_slider_value(drag: &SliderDrag, cursor_x: f32) -> f32 {
    let track_l = drag.rect_x + 8.0;
    let track_r = (drag.rect_x + drag.rect_w - 8.0).max(track_l + 4.0);
    let t = ((cursor_x - track_l) / (track_r - track_l)).clamp(0.0, 1.0);
    let raw = drag.min + t * (drag.max - drag.min);
    let step = drag.step.max(0.1);
    let snapped = (raw / step).round() * step;
    snapped.clamp(drag.min, drag.max)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pecofence_platform::RECT as Rect;
    use pecofence_core::{
        Rule, Settings,
        rules::{Cond, RuleSet, Target, TypeCategory},
    };
    use std::collections::HashSet;

    fn sample_state() -> SettingsState {
        let mut settings = Settings::default();
        settings.tools.capture_enabled = true;
        settings.clipboard.excluded_apps = vec!["KeePass.exe".into(), "1Password.exe".into()];
        let f1_id = uuid::Uuid::parse_str("11111111-1111-1111-1111-111111111111").unwrap();
        SettingsState {
            settings,
            desktop_icons_hidden: true,
            memory_mb: 42,
            item_count: 28,
            config_path: "C:\\Users\\demo\\AppData\\Roaming\\ClearDesk\\config.json".into(),
            peek_hotkey: PeekHotkeyState {
                chosen: Some(HotkeySummary {
                    mods: 3,
                    vk: 0x20,
                    label: "Ctrl+Alt+Space".into(),
                }),
                active: None,
                presets: vec![
                    HotkeySummary { label: "Alt+Space".into(), mods: 1, vk: 0x20 },
                    HotkeySummary { label: "Ctrl+Shift+Space".into(), mods: 6, vk: 0x20 },
                    HotkeySummary { label: "Ctrl+Alt+Space".into(), mods: 3, vk: 0x20 },
                ],
            },
            fences: vec![
                FenceViewState {
                    id: f1_id.to_string(),
                    title: "开发与工具".into(),
                    kind: "virtual",
                    item_count: 12,
                    auto_height: true,
                    tint: Some("#0067C0".into()),
                    tab_color: Some("#0E7490".into()),
                    background_transparency: Some(80),
                    rect: Rect { left: 40, top: 40, right: 420, bottom: 360 },
                    ..Default::default()
                },
                FenceViewState {
                    id: "22222222-2222-2222-2222-222222222222".into(),
                    title: "工作文档映射".into(),
                    kind: "portal",
                    item_count: 9,
                    source_path: Some("D:\\Work\\Docs".into()),
                    sort: "name",
                    rect: Rect { left: 440, top: 40, right: 820, bottom: 360 },
                    ..Default::default()
                },
                FenceViewState {
                    id: "33333333-3333-3333-3333-333333333333".into(),
                    title: "桌面".into(),
                    kind: "inbox",
                    item_count: 7,
                    rect: Rect { left: 40, top: 380, right: 420, bottom: 620 },
                    ..Default::default()
                },
            ],
            widgets: vec![
                WidgetViewState {
                    id: "66666666-6666-6666-6666-666666666661".into(),
                    kind: "battery24g",
                    title: "2.4G / 蓝牙电量".into(),
                    locked: false,
                    opacity: None, weather: None, content: Default::default(),
                    status: "显示中",
                    overlapping_fence: false,
                    visible: true,
                },
                WidgetViewState {
                    id: "66666666-6666-6666-6666-666666666662".into(),
                    kind: "performance",
                    title: "性能监控".into(),
                    locked: false,
                    opacity: None, weather: None, content: Default::default(),
                    status: "与分区重叠（已暂隐）",
                    overlapping_fence: true,
                    visible: false,
                },
            ],
            tint_palette: vec![
                "E74856", "F7630C", "FFB900", "10893E", "00B7C3", "0078D4", "8764B8", "E3008C",
                "7A7574",
            ]
            .into_iter()
            .map(str::to_string)
            .collect(),
            rules: RuleSet {
                default_target: Target::Inbox,
                keep_updated: true,
                unmatched: pecofence_core::rules::Unmatched::DefaultTarget,
                list: vec![Rule::new(
                    "图片归类",
                    Target::Fence(f1_id),
                    vec![Cond::Type(vec![TypeCategory::Images])],
                )],
            },
            snapshots: vec![SnapshotViewItem {
                id: "55555555-5555-5555-5555-555555555555".into(),
                name: "双屏日常办公".into(),
                date: "2026-11-18 09:30".into(),
                fence_count: 3,
            }],
            backups: vec![BackupViewItem {
                path: "C:\\Users\\demo\\backup-20261118.json".into(),
                name: "backup-20261118".into(),
            }],
            monitors: vec![
                MonitorViewItem { id: "\\\\.\\DISPLAY1".into(), label: "主显示器 (2560×1440)".into() },
                MonitorViewItem { id: "\\\\.\\DISPLAY2".into(), label: "副屏 (1920×1080)".into() },
            ],
            accent: "#0067C0".into(),
            ..Default::default()
        }
    }

    #[test]
    fn settings_window_fits_small_high_dpi_screens() {
        let small = pecofence_platform::RECT {
            left: 0,
            top: 0,
            right: 1280,
            bottom: 720,
        };
        for dpi in [96u32, 120, 144, 192] {
            let (x, y, w, h) = fit_window_bounds(small, dpi);
            assert!(x >= small.left && y >= small.top);
            assert!(x + w <= small.right && y + h <= small.bottom);
        }
    }

    #[test]
    fn page_rows_have_unique_paths_and_valid_combo_values() {
        let base = Settings::default();
        for (page, _, _) in Page::ALL {
            let mut paths = HashSet::new();
            for sec in layout::sections_for(*page) {
                for row in sec.rows {
                    assert!(paths.insert(row.path), "duplicate path {} on {:?}", row.path, page);
                    if let Some(opts) = layout::combo_options_for(row.path) {
                        for (val, _) in opts {
                            crate::app::ipc::patch_settings_path(&base, row.path, val.clone())
                                .unwrap_or_else(|e| {
                                    panic!("invalid combo option {val} for {}: {e:?}", row.path)
                                });
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn widgets_page_controls_and_fences_appearance_render() {
        assert_eq!(
            layout::slider_spec_for("widgets.pollIntervalSecs"),
            Some((5.0, 10.0, 1.0, false))
        );
        // Bare 6-char hex strings from `tint_palette_hexes()` (no leading `#`) must parse cleanly.
        assert_eq!(style::parse_hex_rgb(Some("E74856")), Some([0xE7, 0x48, 0x56]));
        assert_eq!(style::parse_hex_rgb(Some("#0078D4")), Some([0x00, 0x78, 0xD4]));
        assert_eq!(style::parse_hex_rgb(None), None);

        let mut painter = Painter::new().unwrap();
        let state = sample_state();
        let pal = Palette::resolve(ThemeMode::Dark, Some("#0067C0"));
        let now = Instant::now();
        let mut ui = UiSessionState::default();
        ui.active_page = Page::Widgets;
        let mut drafts = FenceDrafts::default();
        let mut tr_lc = TransparencyLifecycle::default();
        let mut anim = AnimState::new(now);
        anim.nav_y = pecofence_render::motion::Tween::at(HostState::nav_target_y(Page::Widgets), now);
        let mut edits = Vec::new();
        let hits = painter
            .render_with_hits(1040, 1400, 96, &pal, |c| {
                draw_complete_frame(c, &state, &mut ui, &mut drafts, &mut tr_lc, &mut edits, &mut anim, now, None);
            })
            .unwrap();
        assert!(hits.iter().any(|h| h.id == HitId::SettingSlider("widgets.pollIntervalSecs".into())));
        assert!(hits.iter().any(|h| h.id == HitId::SettingToggle("widgets.pauseWhenMaximized".into())));
        assert!(hits.iter().any(|h| h.id == HitId::SettingToggle("widgets.showInDockMode".into())));
        assert!(hits.iter().any(|h| h.id == HitId::SettingToggle("widgets.hideOnFenceOverlap".into())));
        assert_eq!(
            hits.iter().filter(|h| matches!(h.id, HitId::WidgetToggle(_))).count(),
            pecofence_core::widgets::WidgetKind::ALL.len()
        );
        assert!(edits.iter().any(|e| e.id == "widget_weather_city"));

        // Verify Fences -> Appearance renders real RGB swatches (not slashed grey) for bare-hex tintPalette.
        ui.active_page = Page::Fences;
        ui.selected_fence_id = "11111111-1111-1111-1111-111111111111".into();
        ui.fence_sub_tab = style::FenceSubTab::Appearance;
        let pal_light = Palette::resolve(ThemeMode::Light, Some("#0067C0"));
        let mut f_edits = Vec::new();
        let f_hits = painter
            .render_with_hits(1040, 720, 96, &pal_light, |c| {
                draw_complete_frame(c, &state, &mut ui, &mut drafts, &mut tr_lc, &mut f_edits, &mut anim, now, None);
            })
            .unwrap();
        let red_swatch = f_hits
            .iter()
            .find(|h| h.id == HitId::FenceSwatch("11111111-1111-1111-1111-111111111111".into(), "tint".into(), Some("#E74856".into())))
            .expect("red tint swatch hit");
        let cx = ((red_swatch.rect[0] + red_swatch.rect[2]) * 0.5).round() as usize;
        let cy = ((red_swatch.rect[1] + red_swatch.rect[3]) * 0.5).round() as usize;
        let idx = (cy * 1040 + cx) * 4;
        let px = painter.pixels();
        let (b, g, r) = (px[idx], px[idx + 1], px[idx + 2]);
        assert!(
            r > 200 && g < 110 && b < 110,
            "expected red swatch pixel (#E74856), got rgb=({r},{g},{b})"
        );
    }

    #[test]
    fn layout_rules_fit_narrow_scrolled_settings() {
        const WIDTH: u32 = 740;
        const HEIGHT: u32 = 660;
        let mut painter = Painter::new().unwrap();
        let state = sample_state();
        let pal = Palette::resolve(ThemeMode::Light, None);
        let now = Instant::now();
        let mut ui = UiSessionState::default();
        ui.active_page = Page::Layout;
        let mut drafts = FenceDrafts::default();
        let mut transparency = TransparencyLifecycle::default();
        let mut anim = AnimState::new(now);
        anim.nav_y = pecofence_render::motion::Tween::at(HostState::nav_target_y(Page::Layout), now);
        for (name, offset) in [("rules", 260.0), ("snapshots", 560.0)] {
            anim.snap_scroll(offset, now);
            let mut edits = Vec::new();
            let hits = painter.render_with_hits(WIDTH, HEIGHT, 96, &pal, |c| {
                draw_complete_frame(c, &state, &mut ui, &mut drafts, &mut transparency,
                    &mut edits, &mut anim, now, None);
            }).unwrap();
            if name == "rules" {
                let templates: Vec<_> = hits.iter().filter(|hit| matches!(hit.id, HitId::RuleTemplate(_))).collect();
                assert_eq!(templates.len(), 6);
                assert!(templates.iter().all(|hit| hit.rect[2] <= WIDTH as f32 - PAGE_PAD_X));
                assert!(templates[0].rect[1] < templates[5].rect[1]);
                let field = edits.iter().find(|edit| edit.id == "rule_pattern").unwrap().rect_dips;
                assert!(field[2] - field[0] >= 140.0);
                let target = hits.iter().find(|hit| hit.id == HitId::SettingCombo("ruleTargetFence".into())).unwrap();
                assert!(target.rect[1] > field[3]);
            } else {
                let picker = |name: &str| hits.iter().find(|hit| hit.id == HitId::SettingCombo(name.into())).unwrap().rect;
                let a = picker("swapMonitorA");
                let b = picker("swapMonitorB");
                assert!(a[2] < b[0]);
                assert!(((a[2] - a[0]) - (b[2] - b[0])).abs() < 1.0);
            }
        }
    }

    #[test]
    fn page_transition_defers_body_edits_and_mounts_after_settling() {
        let mut painter = Painter::new().expect("Direct2D painter");
        let state = sample_state();
        let pal = Palette::resolve(ThemeMode::Light, None);
        let now = Instant::now();
        let mut ui = UiSessionState::default();
        ui.active_page = Page::Fences;
        ui.selected_fence_id = "11111111-1111-1111-1111-111111111111".into();
        let mut drafts = FenceDrafts::default();
        let mut tr_lc = TransparencyLifecycle::default();
        let mut anim = AnimState::new(now);
        anim.enabled = true;
        anim.trigger_page_enter(HostState::nav_target_y(Page::Fences), now);

        let mut mid_edits = Vec::new();
        painter
            .render_with_hits(1040, 720, 128, &pal, |c| {
                draw_complete_frame(
                    c,
                    &state,
                    &mut ui,
                    &mut drafts,
                    &mut tr_lc,
                    &mut mid_edits,
                    &mut anim,
                    now + std::time::Duration::from_millis(20),
                    None,
                );
            })
            .unwrap();
        assert!(mid_edits.iter().any(|e| e.id == "search"));
        assert!(
            mid_edits.iter().all(|e| e.id == "search"),
            "body EDITs must stay unmounted during page_enter slide: {mid_edits:?}"
        );

        let mut settled_edits = Vec::new();
        painter
            .render_with_hits(1040, 720, 128, &pal, |c| {
                draw_complete_frame(
                    c,
                    &state,
                    &mut ui,
                    &mut drafts,
                    &mut tr_lc,
                    &mut settled_edits,
                    &mut anim,
                    now + std::time::Duration::from_millis(400),
                    None,
                );
            })
            .unwrap();
        assert!(settled_edits.iter().any(|e| e.id == "fence_title"));
    }

    #[test]
    fn snapping_slider_uses_real_range_and_prevents_2x_drift() {
        let spec = layout::slider_spec_for("snapping.gapPx").expect("snapping.gapPx spec");
        assert_eq!(spec, (0.0, 48.0, 1.0, false));
        let drag = SliderDrag {
            rect_x: 100.0,
            rect_w: 216.0, // track 108..308 (width 200)
            min: spec.0,
            max: spec.1,
            step: spec.2,
            current: 12.0,
            kind: SliderTarget::Setting("snapping.gapPx".into()),
        };
        assert_eq!(compute_slider_value(&drag, 208.0), 24.0);
    }

    #[test]
    fn widget_editor_saves_only_the_selected_cards_content_and_source() {
        use pecofence_core::widgets::{WeatherSource, WidgetField, WidgetKind};
        let class = WindowClass::register("ClearDesk.Tests.WidgetOptions", ClassOptions::default()).unwrap();
        let queue = CommandQueue::new();
        let host = SettingsHost::open(&class, ThemeMode::Light, queue.clone()).unwrap();
        let mut sample = sample_state();
        for widget in &mut sample.widgets { widget.kind = "weather"; widget.title = "当前天气"; }
        let id = sample.widgets[1].id.clone();
        host.post(HostMessage::State(sample));
        host.post(HostMessage::EditWidget(id.parse().unwrap()));
        queue.drain();
        let mut s = host.shared.borrow_mut();
        s.anim.page_enter = pecofence_render::motion::Tween::at(1.0, Instant::now());
        s.paint_now();
        let click = |s: &mut HostState, target: HitId| {
            let hit = s.hits.iter().find(|h| h.id == target).expect("visible control").clone();
            s.activate_hit(hit);
        };
        let action = |name: &str| HitId::WidgetAction(name.into(), id.clone());
        assert!(WidgetKind::Weather.display_fields().iter().all(|(field, _)| s.hits.iter().any(|h| h.id == HitId::WidgetField(*field))));
        click(&mut s, HitId::WidgetField(WidgetField::Wind));
        click(&mut s, HitId::WidgetSource(WeatherSource::WttrIn));
        click(&mut s, action("defaultWidget"));
        assert!(s.ui.widget_editor.as_ref().unwrap().content.shows(WidgetField::Wind));
        click(&mut s, HitId::WidgetEditorBack);
        assert!(s.ui.widget_editor.is_none());
        assert!(queue.drain().is_empty());

        s.edit_widget(&id);
        s.paint_now();
        click(&mut s, HitId::WidgetField(WidgetField::Humidity));
        click(&mut s, HitId::WidgetSource(WeatherSource::WttrIn));
        assert_eq!(s.ui.widget_editor.as_ref().unwrap().weather.as_ref().unwrap().source, WeatherSource::WttrIn);

        // Open Direct2D searchable city dropdown via chevron button, then search by pinyin & pick via keyboard.
        click(&mut s, HitId::CityDropdownToggle(city_picker::INPUT.into()));
        assert!(s.is_city_dropdown_open(city_picker::INPUT));
        assert!(s.ui.dropdown.as_ref().unwrap().options.len() >= 8);
        assert_eq!(s.ui.dropdown.as_ref().unwrap().options[0].label, "未设置");

        let edit = s.edits.visible_control(city_picker::INPUT).unwrap();
        s.on_city_edit_changed(city_picker::INPUT, "cd".into());
        assert_eq!(s.ui.dropdown.as_ref().unwrap().options[0].label, "成都");
        assert_eq!(s.ui.dropdown.as_ref().unwrap().options[0].detail, "四川");
        assert!(s.on_edit_key(edit, VK_RETURN as u32));
        assert!(!s.is_city_dropdown_open(city_picker::INPUT));
        assert_eq!(controls::get_edit_text(edit), "成都");

        // Selecting 未设置 clears the edit box cleanly back to placeholder.
        click(&mut s, HitId::CityDropdownToggle(city_picker::INPUT.into()));
        s.handle_dropdown_pick(0);
        assert_eq!(controls::get_edit_text(edit), "");

        // Re-pick 成都 and test opacity slider + save.
        s.on_city_edit_changed(city_picker::INPUT, "chengdu".into());
        assert!(s.on_edit_key(edit, VK_RETURN as u32));
        let slider = s.hits.iter().find(|h| h.id == HitId::WidgetOpacitySlider).unwrap().rect;
        let drag = s.build_slider_drag(&HitId::WidgetOpacitySlider, slider).unwrap();
        s.apply_slider_live(SliderDrag { current: 70.0, ..drag }, true);
        assert_eq!(s.ui.widget_editor.as_ref().unwrap().opacity, Some(70));
        click(&mut s, action("saveWidget"));
        let sent: Vec<Value> = queue.drain().into_iter().filter_map(|cmd| match cmd {
            Command::SettingsMessage(raw) => serde_json::from_str(&raw).ok(), _ => None,
        }).collect();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["id"], id);
        assert_eq!(sent[0]["opacity"], 70);
        assert_eq!(sent[0]["content"], json!(["humidity"]));
        assert_eq!(sent[0]["weather"]["source"], "wttrIn");
        assert_eq!(sent[0]["weather"]["city"], "成都");
        assert!(s.state.widgets[0].content.is_default());
        drop(s);
        host.close();
    }

    #[test]
    fn clipboard_page_renders_native_controls_without_a_settings_launcher() {
        let mut painter = Painter::new().unwrap();
        let state = sample_state();
        let now = Instant::now();
        let mut anim = AnimState::new(now);
        anim.page_enter = pecofence_render::motion::Tween::at(1.0, now);
        let mut ui = UiSessionState { active_page: Page::Clipboard, ..Default::default() };
        anim.nav_y = pecofence_render::motion::Tween::at(HostState::nav_target_y(Page::Clipboard), now);
        let pal = Palette::resolve(ThemeMode::Light, None);
        let hits = painter.render_with_hits(880, 1160, 96, &pal, |c| {
            draw_complete_frame(c, &state, &mut ui, &mut FenceDrafts::default(),
                &mut TransparencyLifecycle::default(), &mut Vec::new(), &mut anim, now, None);
        }).unwrap();
        for id in [HitId::HotkeyRecord(HotkeyTarget::Clipboard),
            HitId::SettingToggle("clipboard.paused".into()),
            HitId::SettingCombo("clipboard.maxHistory".into()),
            HitId::SettingButton("clipboardExport".into(), String::new()),
            HitId::SettingButton("clipboardRemoveExclusion".into(), "KeePass.exe".into())] {
            assert!(hits.iter().any(|hit| hit.id == id), "missing clipboard control: {id:?}");
        }
        assert!(!hits.iter().any(|hit| matches!(&hit.id, HitId::SettingButton(action, _) if action == "clipboardSettings")));
        if let Some(path) = std::env::var_os("CLEARDESK_CLIPBOARD_PREVIEW") {
            std::fs::write(path, painter.pixels()).unwrap();
        }
    }

    #[test]
    fn host_scroll_clamp_dropdown_dismiss_and_slider_release_keep_state_stable() {
        window::set_process_dpi_awareness_v2();
        let class = WindowClass::register("ClearDesk.Tests.SettingsDrift", ClassOptions::default())
            .unwrap();
        let queue = CommandQueue::new();
        let host = SettingsHost::open(&class, ThemeMode::Light, queue.clone()).unwrap();
        host.post(HostMessage::State(sample_state()));

        {
            let mut s = host.shared.borrow_mut();
            let now = Instant::now();
            s.handle_setting_combo("itemFlow", [400.0, 120.0, 600.0, 152.0]);
            assert!(s.ui.dropdown.is_some());
            assert!(s.dismiss_dropdown(now));
            assert!(s.ui.dropdown.is_none());

            s.handle_setting_combo("clipboard.positionMode", [400.0, 220.0, 600.0, 252.0]);
            assert!(s.ui.dropdown.is_some());
            s.dismiss_dropdown(now);

            s.ui.active_page = Page::Tools;
            s.anim.snap_scroll(999.0, now);
            let _ = s.paint_now();
            assert!(s.anim.scroll.value_at(Instant::now()) <= s.max_scroll + 0.5);

            s.ui.active_page = Page::Appearance;
            let drag = SliderDrag {
                rect_x: 100.0,
                rect_w: 216.0,
                min: 0.0,
                max: 100.0,
                step: 1.0,
                current: 100.0,
                kind: SliderTarget::GlobalTransparency,
            };
            s.ui.drag_slider = Some(drag);
            let scale = dpi_scale(s.dpi);
            let mid_x_px = (208.0 * scale).round() as i32;
            s.on_mouse_up(mid_x_px, 200);
            assert_eq!(setting_f32(&s.state.settings, "backgroundTransparency"), 50.0);

            // Real scrolled Layout page: native EDIT rects must align with painted D2D input frames.
            s.ui.active_page = Page::Layout;
            s.anim.page_enter = pecofence_render::motion::Tween::at(1.0, Instant::now());
            s.anim.snap_scroll(180.0, Instant::now());
            let _ = s.paint_now();
            let scale = dpi_scale(s.dpi);
            let (cw, ch) = client_size_px(s.hwnd);
            let mut check_edits = Vec::new();
            let pal = s.palette();
            let _ = s.render_frame_pass(cw as u32, ch as u32, &pal, Instant::now(), None, &mut check_edits);
            let pat_spec = check_edits.iter().find(|e| e.id == "rule_pattern").expect("rule_pattern mounted");
            let pat_win = s.edits.slot_client_rect("rule_pattern").expect("rule_pattern HWND visible");
            let expected_top = (pat_spec.rect_dips[1] * scale).round() as i32;
            let expected_bottom = (pat_spec.rect_dips[3] * scale).round() as i32;
            let expected_mid = (expected_top + expected_bottom) / 2;
            let actual_mid = (pat_win[1] + pat_win[3]) / 2;
            let mid_x = (((pat_spec.rect_dips[0] + pat_spec.rect_dips[2]) * 0.5) * scale).round() as usize;
            let px = s.painter.pixels();
            let stride = (cw as usize) * 4;
            let mut border_ys = Vec::new();
            for y in (expected_top - 60).max(0) as usize..(expected_bottom + 60).min(ch) as usize {
                let idx = y * stride + mid_x * 4;
                if px[idx] < 245 && px[idx + 1] < 245 && px[idx + 2] < 245 {
                    border_ys.push(y as i32);
                }
            }
            assert!(
                (actual_mid - expected_mid).abs() <= 2,
                "rule_pattern EDIT vertical drift: expected_mid={expected_mid}, actual_mid={actual_mid}, hwnd={pat_win:?}"
            );
            assert!(
                border_ys.iter().any(|&y| (y - expected_top).abs() <= 2)
                    && border_ys.iter().any(|&y| (y - expected_bottom).abs() <= 2),
                "D2D painted border did not land at expected_px=[{expected_top},{expected_bottom}]; got {border_ys:?}"
            );
        }

        host.close();
    }
}
