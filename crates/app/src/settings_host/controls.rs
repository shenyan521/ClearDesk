//! Native borderless single-line `EDIT` controls positioned inside Direct2D input frames.

use super::state::InlineEditSpec;
use super::style::Palette;
use pecofence_platform::{fonts, wide::to_wide};
use pecofence_render::offscreen::dpi_scale;
use std::collections::{HashMap, HashSet};
use windows_sys::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    CreateFontW, CreateSolidBrush, DeleteObject, HBRUSH, HDC, HFONT, InvalidateRect, SetBkColor,
    SetTextColor,
};
use windows_sys::Win32::UI::Controls::EM_SETCUEBANNER;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetFocus, SetFocus};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    BeginDeferWindowPos, CreateWindowExW, DeferWindowPos, DestroyWindow, ES_AUTOHSCROLL,
    ES_NUMBER, EndDeferWindowPos, GetWindowTextLengthW, GetWindowTextW, HDWP, HWND_TOP,
    SWP_HIDEWINDOW, SWP_NOACTIVATE, SWP_NOCOPYBITS, SWP_NOMOVE, SWP_NOREDRAW, SWP_NOSIZE,
    SWP_NOZORDER, SWP_SHOWWINDOW, SendMessageW, SetWindowPos, SetWindowTextW, WM_APP, WM_SETFONT,
    WS_CHILD, WS_TABSTOP,
};

pub const EDIT_KEY_MSG: u32 = WM_APP + 84;
const EDIT_ID_BASE: usize = 7000;

fn edit_bounds(rect: [f32; 4], scale: f32) -> [i32; 4] {
    let [left, top, right, bottom] = rect.map(|edge| (edge * scale).round() as i32);
    let inset = (10.0 * scale).round() as i32;
    let height = ((18.0 * scale).round() as i32).min(bottom - top);
    let y = top + (bottom - top - height) / 2;
    [left + inset, y, right - inset, y + height]
}

pub fn edit_fits_layer(
    spec: &InlineEditSpec,
    dpi: u32,
    nav_right: f32,
    clip_top: f32,
    clip_right: f32,
    clip_bottom: f32,
) -> bool {
    let [left, top, right, bottom] = spec.rect_dips;
    let (min_y, max_y) = if spec.id == "search" {
        (0.0, clip_top)
    } else {
        (clip_top, clip_bottom)
    };
    if left < nav_right || right > clip_right || top < min_y || bottom > max_y {
        return false;
    }
    let scale = dpi_scale(dpi);
    let [bl, bt, br, bb] = edit_bounds(spec.rect_dips, scale);
    bl < br && bt < bb
}

fn to_win_rect(r: [i32; 4]) -> RECT {
    RECT {
        left: r[0],
        top: r[1],
        right: r[2],
        bottom: r[3],
    }
}

struct WindowPosOp {
    hwnd: HWND,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    flags: u32,
}

struct EditSlot {
    hwnd: HWND,
    last_synced: String,
    last_placeholder: &'static str,
    last_numeric: bool,
    last_rect: Option<[i32; 4]>,
    visible: bool,
}

pub struct InlineEditPool {
    parent: HWND,
    next_id: usize,
    slots: HashMap<String, EditSlot>,
    font: HFONT,
    font_dpi: u32,
    brush: HBRUSH,
    brush_color: u32,
    theme_dirty: bool,
    suppress_change: bool,
}

impl InlineEditPool {
    pub fn new(parent: HWND, dpi: u32, pal: &Palette) -> Self {
        Self {
            parent,
            next_id: EDIT_ID_BASE,
            slots: HashMap::new(),
            font: make_font(dpi),
            font_dpi: dpi,
            brush: unsafe { CreateSolidBrush(pal.input_bg_u32) },
            brush_color: pal.input_bg_u32,
            theme_dirty: false,
            suppress_change: false,
        }
    }

    pub fn update_theme(&mut self, dpi: u32, pal: &Palette) {
        if self.font_dpi != dpi {
            let new_font = make_font(dpi);
            for slot in self.slots.values() {
                unsafe {
                    SendMessageW(slot.hwnd, WM_SETFONT, new_font as usize, 0);
                }
            }
            if !self.font.is_null() {
                unsafe {
                    DeleteObject(self.font.cast());
                }
            }
            self.font = new_font;
            self.font_dpi = dpi;
            self.theme_dirty = true;
        }
        if self.brush_color != pal.input_bg_u32 {
            if !self.brush.is_null() {
                unsafe {
                    DeleteObject(self.brush.cast());
                }
            }
            self.brush = unsafe { CreateSolidBrush(pal.input_bg_u32) };
            self.brush_color = pal.input_bg_u32;
            self.theme_dirty = true;
        }
    }

    #[cfg(test)]
    pub fn sync(&mut self, specs: &[InlineEditSpec], dpi: u32, clip_top: f32, clip_bottom: f32) -> Vec<HWND> {
        self.sync_in_viewport(specs, dpi, 0.0, clip_top, f32::INFINITY, clip_bottom)
    }

    /// Synchronizes child `EDIT` windows against the Direct2D layout **before** `BeginPaint`.
    ///
    /// Moving and hiding children atomically with `SWP_NOREDRAW | SWP_NOCOPYBITS` prior to
    /// `BeginPaint` lets `WS_CLIPCHILDREN` clip against the *new* edit rects while the parent
    /// paints the newly exposed old rects in the same frame. Returns the child `HWND`s that need
    /// `UpdateWindow` immediately after `EndPaint` (once the parent's `RefCell` borrow is dropped
    /// so `WM_CTLCOLOREDIT` resolves cleanly).
    pub fn sync_in_viewport(
        &mut self,
        specs: &[InlineEditSpec],
        dpi: u32,
        nav_right: f32,
        clip_top: f32,
        clip_right: f32,
        clip_bottom: f32,
    ) -> Vec<HWND> {
        let scale = dpi_scale(dpi);
        let theme_dirty = std::mem::take(&mut self.theme_dirty);
        let mut active_ids = HashSet::new();
        let mut ops: Vec<WindowPosOp> = Vec::new();
        let mut dirty_edits: Vec<HWND> = Vec::new();
        let mut expose_parent_rects: Vec<[i32; 4]> = Vec::new();

        for spec in specs {
            if !edit_fits_layer(spec, dpi, nav_right, clip_top, clip_right, clip_bottom) {
                continue;
            }
            let rect = edit_bounds(spec.rect_dips, scale);
            active_ids.insert(spec.id.clone());
            let slot = self.ensure_slot(spec);
            let focused = unsafe { GetFocus() } == slot.hwnd;
            let mut content_changed = false;
            if !focused && slot.last_synced != spec.text {
                let hwnd = slot.hwnd;
                slot.last_synced = spec.text.clone();
                self.suppress_change = true;
                set_edit_text(hwnd, &spec.text);
                self.suppress_change = false;
                content_changed = true;
            }
            let slot = self.slots.get_mut(&spec.id).expect("present");
            if slot.last_placeholder != spec.placeholder {
                set_cue_banner(slot.hwnd, spec.placeholder);
                slot.last_placeholder = spec.placeholder;
                content_changed = true;
            }
            let geometry_changed = !slot.visible || slot.last_rect != Some(rect);
            if geometry_changed {
                if slot.visible {
                    if let Some(old_rect) = slot.last_rect {
                        expose_parent_rects.push(old_rect);
                    }
                }
                let mut flags = SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOCOPYBITS | SWP_NOREDRAW;
                if !slot.visible {
                    flags |= SWP_SHOWWINDOW;
                }
                ops.push(WindowPosOp {
                    hwnd: slot.hwnd,
                    x: rect[0],
                    y: rect[1],
                    w: rect[2] - rect[0],
                    h: rect[3] - rect[1],
                    flags,
                });
                slot.last_rect = Some(rect);
                slot.visible = true;
                dirty_edits.push(slot.hwnd);
            } else if theme_dirty || content_changed {
                dirty_edits.push(slot.hwnd);
            }
        }

        let focused_hwnd = unsafe { GetFocus() };
        let mut lost_focus = false;
        for (id, slot) in self.slots.iter_mut() {
            if !active_ids.contains(id) && slot.visible {
                if slot.hwnd == focused_hwnd {
                    lost_focus = true;
                }
                if let Some(old_rect) = slot.last_rect.take() {
                    expose_parent_rects.push(old_rect);
                }
                ops.push(WindowPosOp {
                    hwnd: slot.hwnd,
                    x: 0,
                    y: 0,
                    w: 0,
                    h: 0,
                    flags: SWP_NOMOVE
                        | SWP_NOSIZE
                        | SWP_NOZORDER
                        | SWP_NOACTIVATE
                        | SWP_NOREDRAW
                        | SWP_HIDEWINDOW,
                });
                slot.visible = false;
            }
        }

        if lost_focus {
            unsafe {
                SetFocus(self.parent);
            }
        }

        if !ops.is_empty() {
            let mut hdwp: HDWP = unsafe { BeginDeferWindowPos(ops.len() as i32) };
            for op in &ops {
                if !hdwp.is_null() {
                    hdwp = unsafe {
                        DeferWindowPos(hdwp, op.hwnd, HWND_TOP, op.x, op.y, op.w, op.h, op.flags)
                    };
                }
                if hdwp.is_null() {
                    unsafe {
                        SetWindowPos(op.hwnd, HWND_TOP, op.x, op.y, op.w, op.h, op.flags);
                    }
                }
            }
            if !hdwp.is_null() {
                unsafe {
                    EndDeferWindowPos(hdwp);
                }
            }
        }

        for r in expose_parent_rects {
            let wr = to_win_rect(r);
            unsafe {
                InvalidateRect(self.parent, &wr, 0);
            }
        }
        for &hwnd in &dirty_edits {
            unsafe {
                InvalidateRect(hwnd, std::ptr::null(), 1);
            }
        }
        dirty_edits
    }

    pub fn focused_id(&self) -> Option<String> {
        let fg = unsafe { GetFocus() };
        self.slots
            .iter()
            .find(|(_, s)| s.visible && s.hwnd == fg)
            .map(|(k, _)| k.clone())
    }

    pub fn focus_by_id(&self, id: &str) {
        if let Some(slot) = self.slots.get(id) {
            if slot.visible {
                unsafe {
                    SetFocus(slot.hwnd);
                }
            }
        }
    }

    pub fn id_for_hwnd(&self, hwnd: HWND) -> Option<String> {
        self.slots
            .iter()
            .find(|(_, s)| s.hwnd == hwnd)
            .map(|(k, _)| k.clone())
    }

    pub fn is_suppressing_change(&self) -> bool {
        self.suppress_change
    }

    #[cfg(test)]
    pub fn visible_control(&self, id: &str) -> Option<HWND> {
        self.slots.get(id).filter(|s| s.visible).map(|s| s.hwnd)
    }

    #[cfg(test)]
    pub fn slot_client_rect(&self, id: &str) -> Option<[i32; 4]> {
        let slot = self.slots.get(id)?;
        if !slot.visible {
            return None;
        }
        let mut rc = RECT::default();
        if unsafe { windows_sys::Win32::UI::WindowsAndMessaging::GetWindowRect(slot.hwnd, &mut rc) }
            == 0
        {
            return None;
        }
        let mut tl = windows_sys::Win32::Foundation::POINT {
            x: rc.left,
            y: rc.top,
        };
        let mut br = windows_sys::Win32::Foundation::POINT {
            x: rc.right,
            y: rc.bottom,
        };
        unsafe {
            windows_sys::Win32::Graphics::Gdi::ScreenToClient(self.parent, &mut tl);
            windows_sys::Win32::Graphics::Gdi::ScreenToClient(self.parent, &mut br);
        }
        Some([tl.x, tl.y, br.x, br.y])
    }

    pub fn read_on_change(&mut self, hwnd: HWND) -> Option<(String, String)> {
        let id = self.id_for_hwnd(hwnd)?;
        let text = get_edit_text(hwnd);
        if let Some(slot) = self.slots.get_mut(&id) {
            slot.last_synced = text.clone();
        }
        Some((id, text))
    }

    pub fn force_text(&mut self, id: &str, text: &str) {
        if let Some(slot) = self.slots.get_mut(id) {
            let hwnd = slot.hwnd;
            slot.last_synced = text.to_string();
            self.suppress_change = true;
            set_edit_text(hwnd, text);
            self.suppress_change = false;
        }
    }

    pub fn ctl_color(&self, hdc: HDC, pal: &Palette) -> isize {
        unsafe {
            SetTextColor(hdc, pal.input_text_u32);
            SetBkColor(hdc, pal.input_bg_u32);
        }
        self.brush as isize
    }

    fn ensure_slot(&mut self, spec: &InlineEditSpec) -> &mut EditSlot {
        let needs_recreate = self
            .slots
            .get(&spec.id)
            .is_some_and(|s| s.last_numeric != spec.numeric);
        if needs_recreate {
            if let Some(old) = self.slots.remove(&spec.id) {
                unsafe {
                    DestroyWindow(old.hwnd);
                }
            }
        }
        if !self.slots.contains_key(&spec.id) {
            let ctl_id = self.next_id;
            self.next_id += 1;
            let mut st = WS_CHILD | WS_TABSTOP | ES_AUTOHSCROLL as u32;
            if spec.numeric {
                st |= ES_NUMBER as u32;
            }
            let class = to_wide("EDIT");
            let text_w = to_wide(&spec.text);
            let hwnd = unsafe {
                CreateWindowExW(
                    0,
                    class.as_ptr(),
                    text_w.as_ptr(),
                    st,
                    0,
                    0,
                    120,
                    20,
                    self.parent,
                    ctl_id as _,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            };
            unsafe {
                SendMessageW(hwnd, WM_SETFONT, self.font as usize, 1);
            }
            pecofence_platform::edit::install_key_forwarder(hwnd.cast(), EDIT_KEY_MSG);
            set_cue_banner(hwnd, spec.placeholder);
            self.slots.insert(
                spec.id.clone(),
                EditSlot {
                    hwnd,
                    last_synced: spec.text.clone(),
                    last_placeholder: spec.placeholder,
                    last_numeric: spec.numeric,
                    last_rect: None,
                    visible: false,
                },
            );
        }
        self.slots.get_mut(&spec.id).expect("inserted")
    }
}

impl Drop for InlineEditPool {
    fn drop(&mut self) {
        for slot in self.slots.values() {
            unsafe {
                DestroyWindow(slot.hwnd);
            }
        }
        if !self.font.is_null() {
            unsafe {
                DeleteObject(self.font.cast());
            }
        }
        if !self.brush.is_null() {
            unsafe {
                DeleteObject(self.brush.cast());
            }
        }
    }
}

fn make_font(dpi: u32) -> HFONT {
    let px = (13.0 * dpi_scale(dpi)).round() as i32;
    let face = to_wide(fonts::cjk_ui_face());
    unsafe { CreateFontW(-px, 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0, face.as_ptr()) }
}

fn set_edit_text(hwnd: HWND, text: &str) {
    let w = to_wide(text);
    unsafe {
        SetWindowTextW(hwnd, w.as_ptr());
    }
}

fn set_cue_banner(hwnd: HWND, text: &str) {
    let w = to_wide(text);
    unsafe {
        SendMessageW(hwnd, EM_SETCUEBANNER, 1 as WPARAM, w.as_ptr() as LPARAM);
    }
}

pub fn get_edit_text(hwnd: HWND) -> String {
    let len = unsafe { GetWindowTextLengthW(hwnd) };
    if len <= 0 {
        return String::new();
    }
    let mut buf = vec![0u16; len as usize + 1];
    let n = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

#[cfg(test)]
mod tests {
    use super::*;
    use pecofence_platform::window::{ClassOptions, WindowBuilder, WindowClass};
    use pecofence_render::theme::ThemeMode;
    use windows_sys::Win32::UI::WindowsAndMessaging::{GWL_STYLE, GetWindowLongW, WS_VISIBLE};

    #[test]
    fn fixed_search_stays_visible_while_scrolled_edits_respect_viewport() {
        let class = WindowClass::register("ClearDesk.Tests.SettingsEdits", ClassOptions::default())
            .unwrap();
        let window = WindowBuilder::new(&class).create(Box::new(|_, _, _, _| None)).unwrap();
        let palette = Palette::resolve(ThemeMode::Light, None);
        let mut edits = InlineEditPool::new(window.hwnd().0.cast(), 96, &palette);
        let spec = |id: &str, y| InlineEditSpec {
            id: id.into(),
            rect_dips: [250.0, y, 450.0, y + 32.0],
            text: "sample".into(),
            placeholder: "",
            numeric: false,
        };
        let visible = |edits: &InlineEditPool, id: &str| {
            let hwnd = edits.slots[id].hwnd;
            (unsafe { GetWindowLongW(hwnd, GWL_STYLE) } as u32 & WS_VISIBLE) != 0
        };
        for dpi in [96, 120, 128, 144] {
            edits.update_theme(dpi, &palette);
            let dirty = edits.sync(&[spec("search", 14.0), spec("body", 80.0)], dpi, 60.0, 300.0);
            assert!(!dirty.is_empty());
            assert!(visible(&edits, "search"));
            assert!(visible(&edits, "body"));
            let steady = edits.sync(&[spec("search", 14.0), spec("body", 80.0)], dpi, 60.0, 300.0);
            assert!(steady.is_empty(), "unchanged edits should not churn Win32 positioning");
            for y in [48.0, 54.0, 272.0, 278.0] {
                edits.sync(&[spec("search", 14.0), spec("body", y)], dpi, 60.0, 300.0);
                assert!(visible(&edits, "search"));
                assert!(!visible(&edits, "body"), "partially clipped body at y={y} must hide");
            }
        }
    }
}
