//! Native Peek search with an immediately available input and a paged result list.
//! The EDIT keeps Windows IME, selection and clipboard behaviour; result data comes
//! from the app's existing in-memory fence items, without filesystem work on input.

use crate::commands::{Command, CommandQueue};
use crate::icons::{IconCache, Lookup, WM_APP_ICON_READY};
use pecofence_platform::paint::{self, Font};
use pecofence_platform::popup_paint::{Bitmap, Canvas, mix_color as blend_colorref};
use pecofence_platform::window::{
    self, ClassOptions, MessageHandler, Window, WindowBuilder, WindowClass, style,
};
use pecofence_platform::{HWND, RECT, desktop, dwm, edit, fonts, monitors, msg, sysparams};
use pecofence_render::motion::{Curve, Fades, Tween};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};

const fn colorref(r: u8, g: u8, b: u8) -> u32 {
    (r as u32) | ((g as u32) << 8) | ((b as u32) << 16)
}

fn system_accent_colorref(dark: bool) -> u32 {
    if let Some(pal) = pecofence_platform::theme::accent_palette() {
        let rgb = if dark { pal.light1 } else { pal.accent };
        return colorref(rgb[0], rgb[1], rgb[2]);
    }
    if dark {
        colorref(0x5E, 0x9E, 0xFF)
    } else {
        colorref(0x00, 0x67, 0xC0)
    }
}

/// Shared native search colours (COLORREF), aligned with Linear Dark / Apple Notes Light.
struct SearchPalette {
    pub background: u32,
    pub text: u32,
    pub muted: u32,
    pub accent: u32,
    pub border: u32,
    pub selected: u32,
    pub hover: u32,
    pub selected_border: u32,
}

impl SearchPalette {
    pub fn new(dark: bool) -> Self {
        let accent = system_accent_colorref(dark);
        if dark {
            Self {
                background: colorref(0x16, 0x17, 0x1C),
                text: colorref(0xF2, 0xF3, 0xF5),
                muted: colorref(0x8A, 0x8F, 0x98),
                accent,
                border: colorref(0x28, 0x2A, 0x32),
                selected: blend_colorref(colorref(0x20, 0x22, 0x2A), accent, 0.16),
                hover: colorref(0x1E, 0x20, 0x27),
                selected_border: blend_colorref(colorref(0x32, 0x35, 0x40), accent, 0.42),
            }
        } else {
            Self {
                background: colorref(0xFF, 0xFF, 0xFF),
                text: colorref(0x17, 0x18, 0x1C),
                muted: colorref(0x6E, 0x74, 0x80),
                accent,
                border: colorref(0xE4, 0xE6, 0xEB),
                selected: blend_colorref(colorref(0xF3, 0xF4, 0xF6), accent, 0.10),
                hover: colorref(0xF6, 0xF7, 0xF9),
                selected_border: blend_colorref(colorref(0xD5, 0xD8, 0xE0), accent, 0.36),
            }
        }
    }
}

pub const SEARCH_CLASS: &str = "ClearDesk.PeekSearch";
const ANIM_TIMER: usize = 9;
const WIDTH: f32 = 600.0;
const HEIGHT: f32 = 54.0;
const LIST_PAD: f32 = 8.0;
const ROW: f32 = 54.0;
const EMPTY_H: f32 = 60.0;
const LIMIT: usize = 6;
const TOP_FRACTION: f32 = 0.18;
const PAD: f32 = 18.0;
const GLYPH_W: f32 = 28.0;
const STATUS_W: f32 = 128.0;
const TEXT_SIZE: f32 = 17.0;
const EDIT_H: f32 = 26.0;

pub struct SearchResult {
    pub name: String,
    pub detail: String,
    pub icon_path: Option<PathBuf>,
}

const ICON_DIP: f32 = 26.0;
const ICON_RETRY_TIMER: usize = 26;

struct PageIcons {
    cache: IconCache,
    bitmaps: HashMap<PathBuf, Bitmap>,
    size: u32,
}

impl PageIcons {
    fn new(hwnd: HWND) -> Self {
        Self {
            cache: IconCache::transient(hwnd),
            bitmaps: HashMap::new(),
            size: 0,
        }
    }

    fn update(&mut self, rows: &[SearchResult], dpi: u32) {
        let size = px(ICON_DIP, dpi) as u32;
        if self.size != size {
            self.size = size;
            self.bitmaps.clear();
        }
        self.bitmaps
            .retain(|path, _| rows.iter().any(|r| r.icon_path.as_ref() == Some(path)));
        let mut needed = HashSet::new();
        for path in rows.iter().filter_map(|r| r.icon_path.as_ref()) {
            // A shortcut and its containing folder may have identical display labels.
            let key = pecofence_core::IconKey::ByContent {
                path: path.to_string_lossy().to_lowercase(),
                mtime: 0,
            };
            needed.insert(self.cache.draw_key(&key, size));
            if !self.bitmaps.contains_key(path)
                && let Lookup::Ready(Some(image)) = self.cache.get(&key, path, size, dpi, true)
                && let Ok(bitmap) = Bitmap::from_bgra(&image.bgra, image.width, image.height)
            {
                self.bitmaps.insert(path.clone(), bitmap);
            }
        }
        self.cache.retain_needed(&needed);
    }
}

fn px(dip: f32, dpi: u32) -> i32 {
    (dip * pecofence_render::offscreen::dpi_scale(dpi)).round() as i32
}

#[cfg(test)]
fn placement(work: RECT, dpi: u32, height: f32) -> Option<RECT> {
    place(work,dpi,height,WIDTH)
}
fn place(work: RECT, dpi: u32, height: f32, width:f32) -> Option<RECT> {
    let (area_w, area_h) = (work.right - work.left, work.bottom - work.top);
    if area_w <= 0 || area_h <= 0 {
        return None;
    }
    let (w, h) = (px(width, dpi).min(area_w), px(height, dpi).min(area_h));
    let x = work.left + (area_w - w) / 2;
    // Keep the input in place as results expand beneath it.
    let y = (work.top + ((area_h - px(HEIGHT, dpi).min(area_h)) as f32 * TOP_FRACTION) as i32)
        .min(work.bottom - h);
    Some(RECT {
        left: x,
        top: y,
        right: x + w,
        bottom: y + h,
    })
}

struct Contents {
    edit: RECT,
    glyph: Option<RECT>,
    status: Option<RECT>,
}

fn contents(w: i32, h: i32, dpi: u32) -> Contents {
    let (w, h) = (w.max(0), h.max(0).min(px(HEIGHT, dpi)));
    let pad = px(PAD, dpi).min(w / 8);
    let glyph = (w >= px(240.0, dpi)).then(|| RECT {
        left: pad,
        top: 0,
        right: pad + px(GLYPH_W, dpi),
        bottom: h,
    });
    let left = glyph.map_or(pad, |glyph| glyph.right + px(8.0, dpi));
    let available = (w - pad - left).max(0);
    let status_w = px(STATUS_W, dpi).min((available - px(168.0, dpi)).max(0));
    let status = (status_w >= px(80.0, dpi)).then(|| RECT {
        left: w - pad - status_w,
        top: 0,
        right: w - pad,
        bottom: h,
    });
    let edit_h = px(EDIT_H, dpi).min(h);
    Contents {
        edit: RECT {
            left,
            top: (h - edit_h) / 2,
            right: status.map_or(w - pad, |status| status.left - px(8.0, dpi)),
            bottom: (h + edit_h) / 2,
        },
        glyph,
        status,
    }
}

/// Keep the current result visible when keyboard navigation crosses a page boundary.
fn result_page(count: usize, selected: usize, capacity: usize) -> std::ops::Range<usize> {
    if capacity == 0 || count == 0 {
        return 0..0;
    }
    let first = selected.min(count - 1) / capacity * capacity;
    first..(first + capacity).min(count)
}

thread_local! {
    static ACTIVE: RefCell<Option<Session>> = const { RefCell::new(None) };
    static CLASS: RefCell<Option<WindowClass>> = const { RefCell::new(None) };
}

const FILTER_H:f32 = 42.0;
const FOOTER:f32 = 36.0;
struct Session {
    launcher: bool,
    scope: usize,
    status: &'static str,
    width:f32,
    limit:usize,
    // Destroy the child before its parent HWND.
    edit: edit::EditControl,
    window: Window,
    queue: CommandQueue,
    dpi: u32,
    dark: bool,
    glyph_font: Font,
    name_font: Font,
    small_font: Font,
    results: Vec<SearchResult>,
    icons: PageIcons,
    selected: usize,
    hover: Option<usize>,
    capacity: usize,
    searching: bool,
    animate: bool,
    alpha_tween: Tween,
    slide_y: Tween,
    height_tween: Tween,
    selected_tween: Tween,
    hover_fades: Fades<usize>,
    anim_timer: bool,
    monitor: monitors::MonitorInfo,
}

impl Session {
    fn page(&self) -> std::ops::Range<usize> {
        result_page(self.results.len(), self.selected, self.capacity)
    }

    fn header(&self) -> f32 { HEIGHT + if self.launcher { FILTER_H } else { 0.0 } }
    fn height(&self) -> f32 {
        self.header() + if self.launcher { FOOTER } else { 0.0 }
            + if !self.searching {
                0.0
            } else if self.results.is_empty() {
                EMPTY_H
            } else {
                LIST_PAD * 2.0 + ROW * self.page().len() as f32
            }
    }

    fn dur(&self, d: Duration) -> Duration {
        if self.animate { d } else { Duration::ZERO }
    }

    fn anim_busy(&self, now: Instant) -> bool {
        !self.alpha_tween.is_done(now)
            || !self.slide_y.is_done(now)
            || !self.height_tween.is_done(now)
            || !self.selected_tween.is_done(now)
            || self.hover_fades.busy(now)
    }

    fn sync_timer(&mut self, hwnd: HWND, now: Instant) {
        let want = self.anim_busy(now);
        if want && !self.anim_timer {
            window::set_timer(hwnd, ANIM_TIMER, 16);
            self.anim_timer = true;
        } else if !want && self.anim_timer {
            window::kill_timer(hwnd, ANIM_TIMER);
            self.anim_timer = false;
        }
    }
}

pub fn open(text: &str, queue: CommandQueue, dark: bool) {
    open_box(text, queue, dark, false, WIDTH, LIMIT);
}
pub fn open_launcher(queue: CommandQueue, dark: bool, width:u32, rows:u32) {
    open_box("", queue, dark, true, width.clamp(480,1000) as f32, rows.clamp(3,12) as usize);
}
fn open_box(text:&str,queue:CommandQueue,dark:bool,launcher:bool,width:f32,limit:usize) {
    close();
    CLASS.with(|c| {
        if c.borrow().is_none() {
            *c.borrow_mut() = WindowClass::register(SEARCH_CLASS, ClassOptions::default()).ok();
        }
    });
    let pt = window::cursor_pos();
    let Some(monitor) = monitors::query(monitors::monitor_from_point(pt.x, pt.y)) else {
        return;
    };
    let dpi = monitor.dpi.max(96);
    let initial = HEIGHT + if launcher { FILTER_H + FOOTER } else { 0.0 };
    let Some(r) = place(monitor.work_area, dpi, initial, width) else {
        return;
    };
    let handler: MessageHandler = {
        let queue = queue.clone();
        Box::new(move |hwnd, message, wp, lp| match message {
            msg::WM_COMMAND if msg::hi_u16(wp) == edit::EN_CHANGE => {
                queue.push(Command::PeekSearchChanged);
                Some(0)
            }
            edit::WM_CTLCOLOREDIT_MSG => {
                ACTIVE.with(|a| a.try_borrow().ok()?.as_ref().map(|s| s.edit.ctl_color(wp)))
            }
            msg::WM_SETFOCUS => {
                ACTIVE.with(|a| {
                    if let Ok(a) = a.try_borrow()
                        && let Some(s) = a.as_ref()
                    {
                        s.edit.focus();
                    }
                });
                Some(0)
            }
            msg::WM_ERASEBKGND => Some(1),
            WM_APP_ICON_READY | msg::WM_TIMER if message == WM_APP_ICON_READY || wp == ICON_RETRY_TIMER => {
                ACTIVE.with(|a| {
                    let Ok(mut active) = a.try_borrow_mut() else { return };
                    let Some(s) = active.as_mut().filter(|s| s.window.hwnd() == hwnd) else { return };
                    if s.icons.cache.drain_results() != 0 {
                        let page = s.page();
                        s.icons.update(&s.results[page], s.dpi);
                        paint::invalidate(hwnd);
                    }
                    window::kill_timer(hwnd, ICON_RETRY_TIMER);
                    if let Some(delay) = s.icons.cache.flush_retries() {
                        window::set_timer(hwnd, ICON_RETRY_TIMER, delay.as_millis().max(1) as u32);
                    }
                });
                Some(0)
            }
            msg::WM_DPICHANGED => {
                relayout(hwnd, (wp & 0xffff) as u32);
                Some(0)
            }
            msg::WM_SIZE => {
                resize_input(hwnd);
                Some(0)
            }
            msg::WM_PAINT => {
                paint_box(hwnd);
                Some(0)
            }
            msg::WM_TIMER if wp == ANIM_TIMER => {
                let step_info = ACTIVE.with(|a| {
                    let mut a = a.borrow_mut();
                    let s = a.as_mut()?;
                    let now = Instant::now();
                    let alpha = s.alpha_tween.value_at(now).round().clamp(0.0, 255.0) as u8;
                    let cur_h = s.height_tween.value_at(now);
                    let dy = px(s.slide_y.value_at(now), s.dpi);
                    let cur_rect = s.window.window_rect();
                    let rect = place(s.monitor.work_area, s.dpi, cur_h, s.width)
                        .map(|mut r| {
                            r.top += dy;
                            r.bottom += dy;
                            r
                        })
                        .filter(|r| {
                            r.top != cur_rect.top
                                || (r.bottom - r.top) != (cur_rect.bottom - cur_rect.top)
                        });
                    s.sync_timer(hwnd, now);
                    Some((alpha, rect))
                });
                if let Some((alpha, rect)) = step_info {
                    window::set_layered_alpha(hwnd, alpha);
                    if let Some(r) = rect {
                        let _ = window::set_window_bounds(
                            hwnd,
                            r.left,
                            r.top,
                            r.right - r.left,
                            r.bottom - r.top,
                        );
                    }
                    paint::invalidate(hwnd);
                }
                Some(0)
            }
            msg::WM_MOUSEMOVE => {
                let y = msg::hi_i16(lp);
                window::track_mouse_leave(hwnd);
                let redraw = ACTIVE.with(|a| {
                    let mut a = a.borrow_mut();
                    let Some(s) = a.as_mut() else {
                        return false;
                    };
                    let top = px(s.header() + LIST_PAD, s.dpi);
                    let bottom = top + px(ROW * s.page().len() as f32, s.dpi);
                    let next = if s.searching && y >= top && y < bottom && !s.results.is_empty() {
                        let row = ((y - top) / px(ROW, s.dpi)) as usize;
                        s.page().nth(row)
                    } else {
                        None
                    };
                    let prev = s.hover;
                    let changed = prev != next;
                    s.hover = next;
                    let now = Instant::now();
                    if let Some(p) = prev
                        && Some(p) != next
                    {
                        s.hover_fades.set(s.animate, p, 0.0, now);
                    }
                    if let Some(h) = next {
                        s.hover_fades.set(s.animate, h, 1.0, now);
                    }
                    s.hover_fades.prune(now, |_| true);
                    s.sync_timer(hwnd, now);
                    changed || s.hover_fades.busy(now)
                });
                if redraw {
                    paint::invalidate(hwnd);
                }
                Some(0)
            }
            msg::WM_MOUSELEAVE => {
                ACTIVE.with(|a| {
                    if let Some(s) = a.borrow_mut().as_mut() {
                        let now = Instant::now();
                        if let Some(prev) = s.hover.take() {
                            s.hover_fades.set(s.animate, prev, 0.0, now);
                        }
                        s.hover_fades.prune(now, |_| true);
                        s.sync_timer(hwnd, now);
                    }
                });
                paint::invalidate(hwnd);
                Some(0)
            }
            msg::WM_LBUTTONUP => {
                click_at(msg::lo_i16(lp), msg::hi_i16(lp));
                Some(0)
            }
            msg::WM_MOUSEWHEEL => {
                let delta = (wp >> 16) as u16 as i16;
                if delta != 0 {
                    queue.push(Command::PeekSearchStep(if delta > 0 { -1 } else { 1 }));
                }
                Some(0)
            }
            msg::WM_ACTIVATE if wp & 0xffff == 0 => {
                if !crate::peek::keeps_peek(HWND(lp as *mut _)) {
                    queue.push(Command::EndPeek("search box lost the focus"));
                }
                None
            }
            msg::WM_CLOSE => {
                queue.push(Command::EndPeek("search box closed"));
                Some(0)
            }
            _ => None,
        })
    };
    let created = CLASS.with(|c| {
        let c = c.borrow();
        WindowBuilder::new(c.as_ref()?)
            .title("ClearDesk")
            .style(style::POPUP | style::CLIPCHILDREN)
            .ex_style(style::EX_TOOLWINDOW | style::EX_TOPMOST | style::EX_LAYERED)
            .bounds(r.left, r.top, r.right - r.left, r.bottom - r.top)
            .create(handler)
            .ok()
    });
    let Some(window) = created else { return };
    let _ = dwm::set_corner_preference(window.hwnd(), dwm::CornerPreference::Round);
    let _ = dwm::set_border_color_none(window.hwnd());
    let input = contents(r.right - r.left, r.bottom - r.top, dpi).edit;
    let Ok(mut ctl) = edit::EditControl::create(
        window.hwnd(),
        input.right - input.left,
        input.bottom - input.top,
        dpi,
        TEXT_SIZE,
        text,
        dark,
        on_key,
    ) else {
        return;
    };
    let palette = SearchPalette::new(dark);
    ctl.set_appearance(
        fonts::cjk_ui_face(),
        TEXT_SIZE,
        dpi,
        palette.text,
        palette.background,
    );
    ctl.set_placeholder(if launcher { "搜索应用、文件和文件夹" } else { "搜索" });
    ctl.set_bounds(
        input.left,
        input.top,
        input.right - input.left,
        input.bottom - input.top,
    );
    let hwnd = window.hwnd();
    let now = Instant::now();
    let animate = sysparams::client_area_animation();
    let alpha_tween = if animate {
        Tween::new(
            0.0,
            255.0,
            Duration::from_millis(160),
            Curve::Decelerate,
            now,
        )
    } else {
        Tween::at(255.0, now)
    };
    let slide_y = if animate {
        let dy = px(-22.0, dpi);
        let _ = window::set_window_bounds(hwnd, r.left, r.top + dy, r.right - r.left, r.bottom - r.top);
        Tween::new(
            -22.0,
            0.0,
            Duration::from_millis(240),
            Curve::FluentSpring,
            now,
        )
    } else {
        Tween::at(0.0, now)
    };
    ACTIVE.with(|a| {
        *a.borrow_mut() = Some(Session {
            edit: ctl,
            window,
            queue,
            dpi,
            dark,
            glyph_font: Font::new(fonts::icon_face(), 18.0, dpi),
            name_font: Font::new(fonts::cjk_ui_face(), 13.5, dpi),
            small_font: Font::new(fonts::cjk_ui_face(), 11.0, dpi),
            results: Vec::new(),
            icons: PageIcons::new(hwnd),
            selected: 0,
            hover: None,
            launcher, width, limit, scope: 0, status: "正在读取目录…",
            capacity: limit,
            searching: false,
            animate,
            alpha_tween,
            slide_y,
            height_tween: Tween::at(initial, now),
            selected_tween: Tween::at(0.0, now),
            hover_fades: Fades::new(
                Duration::from_millis(95),
                Duration::from_millis(130),
                Curve::Decelerate,
            ),
            anim_timer: false,
            monitor,
        });
    });
    window::set_layered_alpha(hwnd, if animate { 0 } else { 255 });
    window::show_normal(hwnd);
    window::bring_to_front(hwnd);
    ACTIVE.with(|a| {
        if let Some(s) = a.borrow_mut().as_mut() {
            let end = text.encode_utf16().count() as i32;
            s.edit.focus_and_select(end, end);
            s.sync_timer(hwnd, now);
        }
    });
}

fn resize_input(hwnd: HWND) {
    ACTIVE.with(|a| {
        let Ok(a) = a.try_borrow() else { return };
        let Some(s) = a.as_ref().filter(|s| s.window.hwnd() == hwnd) else {
            return;
        };
        let (w, h) = s.window.client_size();
        let r = contents(w, h, s.dpi).edit;
        s.edit
            .set_bounds(r.left, r.top, r.right - r.left, r.bottom - r.top);
    });
    paint::invalidate(hwnd);
}

fn relayout(hwnd: HWND, dpi: u32) {
    let dpi = dpi.max(96);
    let Some(monitor) = monitors::query(monitors::monitor_from_window(hwnd)) else {
        return;
    };
    let bounds = ACTIVE.with(|a| {
        let Ok(mut a) = a.try_borrow_mut() else {
            return None;
        };
        let s = a.as_mut().filter(|s| s.window.hwnd() == hwnd)?;
        if s.dpi != dpi {
            s.edit.set_font_dpi(dpi, TEXT_SIZE);
            s.glyph_font = Font::new(fonts::icon_face(), 18.0, dpi);
            s.name_font = Font::new(fonts::cjk_ui_face(), 13.5, dpi);
            s.small_font = Font::new(fonts::cjk_ui_face(), 11.0, dpi);
            s.dpi = dpi;
        }
        let work = monitor.work_area;
        s.monitor = monitor;
        let free = work.bottom - work.top - px(s.header() + LIST_PAD * 2.0 + if s.launcher { FOOTER } else { 0.0 }, dpi);
        s.capacity = ((free.max(0) / px(ROW, dpi)) as usize).min(s.limit);
        let page = s.page();
        s.icons.update(&s.results[page], dpi);
        let now = Instant::now();
        let target_h = s.height();
        let d_h = s.dur(Duration::from_millis(220));
        if d_h.is_zero() {
            s.height_tween = Tween::at(target_h, now);
        } else if (target_h - s.height_tween.target()).abs() > 0.25 {
            s.height_tween
                .retarget(target_h, d_h, Curve::Expressive, now);
        }
        let dy = px(s.slide_y.value_at(now), dpi);
        s.sync_timer(hwnd, now);
        place(work, dpi, s.height_tween.value_at(now), s.width).map(|mut r| {
            r.top += dy;
            r.bottom += dy;
            r
        })
    });
    if let Some(r) = bounds {
        // WM_SIZE is synchronous: release ACTIVE before resizing the HWND.
        let _ = window::set_window_bounds(hwnd, r.left, r.top, r.right - r.left, r.bottom - r.top);
        resize_input(hwnd);
    }
}

fn paint_box(hwnd: HWND) {
    let _paint = paint::Paint::begin(hwnd);
    ACTIVE.with(|a| {
        let Ok(a) = a.try_borrow() else { return };
        let Some(s) = a.as_ref() else { return };
        let (width, height) = s.window.client_size();
        let area = RECT {
            left: 0,
            top: 0,
            right: width,
            bottom: height,
        };
        let Ok(c) = Canvas::new(hwnd, area, s.dpi) else {
            return;
        };
        let scale = 96.0 / s.dpi as f32;
        let (w, h) = (width as f32 * scale, height as f32 * scale);
        let now = Instant::now();
        let palette = SearchPalette::new(s.dark);
        c.fill(palette.background);
        c.panel([0.5, 0.5, w - 0.5, h - 0.5], palette.background, palette.border);
        let layout = contents(width, height, s.dpi);
        if let Some(r) = layout.glyph {
            c.text(
                [r.left as f32 * scale, 0.0, r.right as f32 * scale, HEIGHT],
                "\u{E721}",
                &s.glyph_font,
                palette.muted,
                false,
            );
        }
        if let Some(r) = layout.status {
            if s.searching && !s.results.is_empty() {
                let count = format!("{} / {}", s.selected + 1, s.results.len());
                c.text(
                    [r.left as f32 * scale, 0.0, w - 50.0, HEIGHT],
                    &count,
                    &s.small_font,
                    palette.muted,
                    false,
                );
            }
            if s.searching {
                c.rounded_card(
                    [w - 42.0, 14.0, w - 14.0, 40.0],
                    palette.hover,
                    palette.border,
                    false,
                    6.0,
                );
                c.text_centered(
                    [w - 42.0, 14.0, w - 14.0, 40.0],
                    "×",
                    &s.name_font,
                    palette.muted,
                );
            }
        }
        if h > HEIGHT + 1.0 {
            c.card(
                [14.0, HEIGHT, w - 14.0, HEIGHT + 1.0],
                palette.border,
                palette.border,
                false,
            );
        }
        if s.launcher {
            for (index,label) in pecofence_core::launcher::TYPES.iter().enumerate() {
                let x = 12.0 + 66.0 * index as f32;
                let rect = [x,HEIGHT+7.0,x+60.0,HEIGHT+35.0];
                if index == s.scope { c.rounded_card(rect,palette.selected,palette.selected_border,false,7.0); }
                c.text_centered(rect,label,&s.small_font,if index==s.scope {palette.accent} else {palette.muted});
            }
            if w > 477.0 {
                c.text_centered([w-140.0, HEIGHT, w-8.0, s.header()], s.status, &s.small_font, palette.muted);
            }
            c.card([14.0,s.header()-1.0,w-14.0,s.header()],palette.border,palette.border,false);
        }
        if s.searching && s.results.is_empty() {
            c.text_centered(
                [16.0, s.header(), w - 16.0, s.header() + EMPTY_H],
                if s.launcher && s.status=="正在搜索…" { "正在搜索…" } else if s.launcher && s.status=="搜索中…" { "正在读取更多文件…" } else { "无结果" },
                &s.small_font,
                palette.muted,
            );
        } else if s.searching {
            let list_top = s.header() + LIST_PAD;
            let page = s.page();
            let page_len = page.len();
            if page_len > 0 {
                for (row, index) in page.clone().enumerate() {
                    let y = list_top + row as f32 * ROW;
                    let ht = s.hover_fades.value(&index, now);
                    if ht > 0.01 && index != s.selected {
                        c.rounded_card(
                            [10.0, y + 2.0, w - 10.0, y + ROW - 2.0],
                            blend_colorref(palette.background, palette.hover, ht),
                            blend_colorref(palette.background, palette.border, ht),
                            false,
                            7.0,
                        );
                    }
                }
                let max_local = page_len.saturating_sub(1) as f32;
                let sel_local = s
                    .selected_tween
                    .value_at(now)
                    .clamp(-0.08, max_local + 0.08);
                let sy = list_top + sel_local * ROW;
                let stretch = (s.selected_tween.target() - sel_local).abs().min(1.5) * 8.0;
                c.rounded_card(
                    [10.0, sy + 2.0, w - 10.0, sy + ROW - 2.0],
                    palette.selected,
                    palette.selected_border,
                    true,
                    7.0,
                );
                let pill_cy = sy + ROW * 0.5;
                let pill_half = (ROW * 0.5 - 12.0 + stretch).min(ROW * 0.5 - 4.0);
                c.rounded_card(
                    [12.0, pill_cy - pill_half, 15.5, pill_cy + pill_half],
                    palette.accent,
                    palette.accent,
                    false,
                    1.8,
                );
            }
            for (row, index) in page.enumerate() {
                let item = &s.results[index];
                let y = list_top + row as f32 * ROW;
                if let Some(bitmap) = item.icon_path.as_ref().and_then(|p| s.icons.bitmaps.get(p)) {
                    let top = y + (ROW - ICON_DIP) * 0.5;
                    c.icon([22.0, top, 22.0 + ICON_DIP, top + ICON_DIP], bitmap);
                } else {
                    let glyph = if item.detail.starts_with("图片  ·") {
                        "\u{EB9F}"
                    } else if item.detail.starts_with("应用  ·") {
                        "\u{ECAA}"
                    } else if item.detail.contains("文件夹") || item.detail.contains("目录") {
                        "\u{E8B7}"
                    } else {
                        "\u{E8A5}"
                    };
                    c.text_centered(
                        [22.0, y, 48.0, y + ROW], glyph, &s.glyph_font,
                        if index == s.selected { palette.accent } else { palette.muted },
                    );
                }
                c.text(
                    [56.0, y + 5.0, w - 20.0, y + 29.0],
                    &item.name,
                    &s.name_font,
                    palette.text,
                    false,
                );
                c.text(
                    [56.0, y + 28.0, w - 20.0, y + 48.0],
                    &item.detail,
                    &s.small_font,
                    palette.muted,
                    false,
                );
            }
        }
        if s.launcher && h >= s.header() + FOOTER - 1.0 {
            c.card([14.0,h-FOOTER,w-14.0,h-FOOTER+1.0],palette.border,palette.border,false);
            c.text([20.0,h-FOOTER,w-12.0,h],"↑ ↓ 选择      Enter 打开      Ctrl+Enter 打开目录      Tab 筛选      Esc 关闭",&s.small_font,palette.muted,false);
        }
        c.present();
    });
}

fn click_at(x: i32, y: i32) {
    ACTIVE.with(|a| {
        let a = a.borrow();
        let Some(s) = a.as_ref() else { return };
        let (w, h) = s.window.client_size();
        let layout = contents(w, h, s.dpi);
        if s.searching
            && layout.status.is_some()
            && x >= w - px(42.0, s.dpi)
            && x <= w - px(14.0, s.dpi)
            && y >= px(14.0, s.dpi)
            && y < px(40.0, s.dpi)
        {
            s.edit.set_text("");
            s.edit.focus();
            return;
        }
        if s.launcher && (px(HEIGHT,s.dpi)..px(s.header(),s.dpi)).contains(&y) {
            let pos = x as f32 * 96.0 / s.dpi as f32 - 12.0;
            if pos>=0.0 && pos<330.0 && pos%66.0<60.0 {
                s.queue.push(Command::LauncherScope((pos/66.0) as usize));
                s.edit.focus();
            }
            return;
        }
        let top = px(s.header() + LIST_PAD, s.dpi);
        let bottom = top + px(ROW * s.page().len() as f32, s.dpi);
        if !s.searching || x < px(10.0, s.dpi) || x >= w - px(10.0, s.dpi) || y < top || y >= bottom {
            return;
        }
        let row = ((y - top) / px(ROW, s.dpi)) as usize;
        if let Some(index) = s.page().nth(row) {
            s.queue
                .push(Command::PeekSearchStep(index as i32 - s.selected as i32));
            s.queue.push(Command::PeekSearchOpen);
        }
    });
}

fn on_key(vk: u32) -> bool {
    let launcher = ACTIVE.with(|a| a.try_borrow().is_ok_and(|s| s.as_ref().is_some_and(|s| s.launcher)));
    let command = match vk {
        0x09 if launcher => Command::LauncherScope(usize::MAX),
        0x0D if launcher && window::key_down(0x11) => Command::LauncherLocation,
        k if k == msg::VK_RETURN => Command::PeekSearchOpen,
        k if k == msg::VK_ESCAPE => Command::EndPeek("Esc pressed in the search box"),
        0x26 => Command::PeekSearchStep(-1),
        0x28 => Command::PeekSearchStep(1),
        _ => return false,
    };
    ACTIVE.with(|a| {
        if let Ok(a) = a.try_borrow()
            && let Some(s) = a.as_ref()
        {
            s.queue.push(command);
        }
    });
    true
}

pub fn is_open() -> bool {
    ACTIVE.with(|a| a.borrow().is_some())
}

pub fn query() -> Option<String> {
    ACTIVE.with(|a| a.borrow().as_ref().map(|s| s.edit.text()))
}

pub fn append(text: &str) {
    ACTIVE.with(|a| {
        if let Some(s) = a.borrow().as_ref() {
            s.edit.set_text(&(s.edit.text() + text));
        }
    });
}

pub fn set_scope(scope: usize, status: &'static str) {
    ACTIVE.with(|a| if let Some(s)=a.borrow_mut().as_mut() { s.scope=scope; s.status=status; });
}

pub fn set_results(results: Vec<SearchResult>, selected: usize, searching: bool) {
    let layout = ACTIVE.with(|a| {
        let mut a = a.borrow_mut();
        let s = a.as_mut()?;
        let prev_start = result_page(s.results.len(), s.selected, s.capacity).start;
        s.selected = selected.min(results.len().saturating_sub(1));
        s.results = results;
        s.searching = searching;
        let new_start = s.page().start;
        let new_local = s.selected.saturating_sub(new_start) as f32;
        let now = Instant::now();
        let d_sel = s.dur(Duration::from_millis(180));
        if prev_start != new_start || d_sel.is_zero() {
            s.selected_tween = Tween::at(new_local, now);
        } else {
            s.selected_tween
                .retarget(new_local, d_sel, Curve::FluentSpring, now);
        }
        s.sync_timer(s.window.hwnd(), now);
        Some((s.window.hwnd(), s.dpi))
    });
    if let Some((hwnd, dpi)) = layout {
        relayout(hwnd, dpi);
    }
}

pub fn raise() {
    if let Some(hwnd) = ACTIVE.with(|a| a.borrow().as_ref().map(|s| s.window.hwnd())) {
        let _ = desktop::raise_in_band(hwnd);
    }
}

pub fn close() {
    let session = ACTIVE.with(|a| a.borrow_mut().take());
    drop(session);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_icons_follow_paths_across_page_and_dpi_changes() {
        let class = WindowClass::register("ClearDesk.SearchIconTest", ClassOptions::default()).unwrap();
        let window = WindowBuilder::new(&class)
            .style(style::POPUP)
            .create(Box::new(|_, _, _, _| None))
            .unwrap();
        let mut icons = PageIcons::new(window.hwnd());
        let exe = std::env::current_exe().unwrap();
        let folder = exe.parent().unwrap().to_path_buf();
        let rows = [exe.clone(), folder.clone()].map(|path| SearchResult {
            name: "Same label".into(),
            detail: String::new(),
            icon_path: Some(path),
        });
        let mut load = |page: &[SearchResult], dpi| {
            icons.update(page, dpi);
            let until = Instant::now() + Duration::from_secs(5);
            while icons.bitmaps.len() < page.len() {
                assert!(Instant::now() < until, "shell icon did not arrive");
                std::thread::sleep(Duration::from_millis(10));
                icons.cache.drain_results();
                icons.cache.flush_retries();
                icons.update(page, dpi);
            }
            assert_eq!(icons.bitmaps.len(), page.len());
            for row in page {
                assert!(icons.bitmaps.contains_key(row.icon_path.as_ref().unwrap()));
            }
        };
        load(&rows, 96);
        load(&rows[1..], 96);
        load(&rows[..1], 144);
        load(&[], 144);
    }

    #[test]
    fn search_popup_fits_a_portrait_high_dpi_work_area() {
        let work = RECT {
            left: -1080,
            top: -200,
            right: 0,
            bottom: 1680,
        };
        let r = placement(work, 192, HEIGHT + LIST_PAD * 2.0 + ROW * 6.0).unwrap();
        assert!(r.left >= work.left && r.right <= work.right);
        assert!(r.top >= work.top && r.bottom <= work.bottom);
    }

    #[test]
    fn search_contents_keep_input_inside_narrow_windows_at_each_dpi() {
        for dpi in [96, 144, 192] {
            for w in [1, 32, 160, 320, 600, 1080, 1280] {
                let h = 20;
                let layout = contents(w, h, dpi);
                for r in [Some(layout.edit), layout.glyph, layout.status]
                    .into_iter()
                    .flatten()
                {
                    assert!(r.left >= 0 && r.right <= w && r.left <= r.right);
                    assert!(r.top >= 0 && r.bottom <= h && r.top <= r.bottom);
                }
                assert!(layout.edit.right > layout.edit.left);
                if let Some(status) = layout.status {
                    assert!(layout.edit.right < status.left);
                }
                if let Some(glyph) = layout.glyph {
                    assert!(glyph.right < layout.edit.left);
                }
            }
        }
    }

    #[test]
    fn search_keeps_normal_layout_and_rejects_empty_work_areas() {
        let layout = contents(600, 54, 96);
        assert_eq!(
            (
                layout.edit.left,
                layout.edit.top,
                layout.edit.right,
                layout.edit.bottom
            ),
            (54, 14, 446, 40)
        );
        assert_eq!(layout.status.unwrap().left, 454);
        assert!(
            placement(
                RECT {
                    left: 100,
                    top: 100,
                    right: 100,
                    bottom: 100
                },
                96,
                HEIGHT
            )
            .is_none()
        );
        let work = RECT {
            left: 30000,
            top: -1000,
            right: 30032,
            bottom: -980,
        };
        let r = placement(work, 192, HEIGHT).unwrap();
        assert_eq!(
            (r.left, r.top, r.right, r.bottom),
            (work.left, work.top, work.right, work.bottom)
        );
    }

    #[test]
    fn result_pages_follow_selection_and_do_not_include_missing_rows() {
        assert_eq!(result_page(14, 0, 6), 0..6);
        assert_eq!(result_page(14, 5, 6), 0..6);
        assert_eq!(result_page(14, 6, 6), 6..12);
        assert_eq!(result_page(14, 13, 6), 12..14);
        assert_eq!(result_page(2, 99, 6), 0..2);
        assert_eq!(result_page(0, 0, 6), 0..0);
        assert_eq!(result_page(14, 8, 0), 0..0);
    }
}
