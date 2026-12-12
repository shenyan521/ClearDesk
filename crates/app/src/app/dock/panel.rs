use super::*;
use pecofence_core::{
    dock::{DockMaterial, DockPosition},
    i18n::text as tr,
};
use pecofence_platform::{
    dragdrop::{self, DragPoint, DropEffect, DropHandler, DropTargetRegistration, IDataObject},
    dwm,
    edit::EditControl,
    frameclock::FrameClock,
    layered::LayeredImage,
    monitors, sysparams, theme as sys_theme,
    window::{ClassOptions, WindowBuilder, WindowClass},
};
use pecofence_render::jelly::TileJelly;
use pecofence_render::motion::{Curve, Spring, Tween};
use pecofence_render::offscreen::{OffscreenTarget, dpi_scale};
use std::{
    cell::RefCell,
    rc::Rc,
    time::{Duration, Instant},
};
use windows_canvas::TextFormat;
use windows_sys::Win32::{Graphics::Gdi::*, UI::WindowsAndMessaging::*};

use super::layout::*;
use super::physics::*;
use super::render::*;

pub(super) const TIMER: usize = 1;
pub(super) const PANEL_TRANSITION_TIME: Duration = Duration::from_millis(180);
pub(super) const PANEL_MIN_SCALE: f32 = 0.08;
/// Cap full D2D readback redraws at ~120 FPS so 240/360Hz monitors stay low-CPU while 60/120Hz stay 1:1.
pub(super) const MIN_BAR_REDRAW_INTERVAL: Duration = Duration::from_micros(7_800);
pub(super) const MIN_PANEL_REDRAW_INTERVAL: Duration = Duration::from_micros(7_800);
pub(super) const SEARCH_KEY: u32 = WM_APP + 61;
pub(super) const WORK_DONE: u32 = WM_APP + 62;
pub(super) const HOVER_FRAME: u32 = WM_APP + 63;
pub(super) const PANEL_FRAME: u32 = WM_APP + 64;
pub(super) const BAR_CLASS: &str = "ClearDesk.NativeDock";
pub(super) const PANEL_CLASS: &str = "ClearDesk.NativeDock.Panel";
pub(super) const MOUSE_LEAVE: u32 = 0x02a3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Slot {
    App(usize),
    Group(usize),
    All,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Panel {
    Group(FenceId),
    All,
}

pub(super) enum WorkResult {
    Opened(PathBuf, Option<ItemId>, std::result::Result<(), String>),
    Browsed(u64, PathBuf, std::result::Result<Vec<Member>, String>),
}


pub(super) struct View {
    pub(super) q: CommandQueue,
    pub(super) bar: HWND,
    pub(super) popup: HWND,
    pub(super) edit: Option<EditControl>,
    pub(super) active: bool,
    pub(super) failed: bool,
    pub(super) settings: DockSettings,
    pub(super) dark: bool,
    pub(super) groups: Vec<Group>,
    pub(super) apps: Vec<Member>,
    pub(super) common: Vec<Member>,
    pub(super) bar_rect: RECT,
    pub(super) work: RECT,
    pub(super) full: RECT,
    pub(super) dpi: u32,
    pub(super) step: i32,
    pub(super) pitch: i32,
    pub(super) pad: i32,
    pub(super) visible: usize,
    pub(super) first: usize,
    pub(super) hover: Option<usize>,
    pub(super) hover_at: Option<Instant>,
    pub(super) hover_clock: Option<FrameClock>,
    pub(super) jelly: DockJelly,
    pub(super) item_menu_open: bool,
    pub(super) tooltip: Option<pecofence_platform::tooltip::Tooltip>,
    pub(super) panel: Option<Panel>,
    pub(super) directories: Vec<(PathBuf, Vec<Member>)>,
    pub(super) filtered: Vec<usize>,
    pub(super) query: String,
    pub(super) row: usize,
    pub(super) selected: usize,
    pub(super) cols: usize,
    pub(super) rows: usize,
    pub(super) popup_rect: RECT,
    pub(super) panel_anchor: (f32, f32),
    pub(super) panel_progress: Tween,
    pub(super) panel_jelly: Spring,
    pub(super) panel_jelly_last: Option<Instant>,
    pub(super) panel_closing: bool,
    pub(super) panel_focus_pending: bool,
    pub(super) panel_last: Option<Panel>,
    pub(super) panel_snapshot: Option<(i32, i32, Vec<u8>)>,
    pub(super) panel_hover: Option<usize>,
    pub(super) panel_pressed: Option<usize>,
    pub(super) panel_clock: Option<FrameClock>,
    pub(super) panel_motion: PanelMotion,
    pub(super) panel_last_mouse: Option<(i32, i32)>,
    pub(super) panel_header_hover: HeaderButton,
    pub(super) panel_header_pressed: HeaderButton,
    pub(super) last_panel_paint: Option<Instant>,
    pub(super) bar_pixels: Vec<u8>,
    pub(super) bar_surface: Option<LayeredImage>,
    pub(super) last_bar_paint: Option<Instant>,
    pub(super) bar_alpha: Tween,
    pub(super) bar_want_show: bool,
    pub(super) smart_hide: SmartHideState,
    pub(super) last_cover: Instant,
    pub(super) covered: bool,
    pub(super) fullscreen: bool,
    pub(super) last_fg_hwnd: usize,
    pub(super) last_fg_rect: RECT,
    pub(super) shell_hook_msg: Option<u32>,
    pub(super) timer_interval_ms: u32,
    pub(super) dragging: bool,
    pub(super) browse_generation: u64,
    pub(super) work_tx: std::sync::mpsc::Sender<WorkResult>,
    pub(super) work_rx: std::sync::mpsc::Receiver<WorkResult>,
    pub(super) feedback: Option<String>,
    pub(super) bar_target: OffscreenTarget,
    pub(super) bar_bitmaps: HashMap<(PathBuf, u32), CachedBarIcon>,
    pub(super) panel_target: OffscreenTarget,
    pub(super) panel_bitmaps: HashMap<(PathBuf, u32), CachedBarIcon>,
    pub(super) panel_fonts: Option<(u32, TextFormat, TextFormat, TextFormat)>,
    pub(super) panel_label_cache: HashMap<(String, u32, i32), String>,
    pub(super) icons: IconLoader,
}

pub(in crate::app) struct DesktopDock {
    _bar_drop: DropTargetRegistration,
    _panel_drop: DropTargetRegistration,
    bar: window::Window,
    _popup: window::Window,
    _bar_class: WindowClass,
    _popup_class: WindowClass,
    view: Rc<RefCell<View>>,
}

impl DesktopDock {
    pub(super) fn with_stack(
        q: CommandQueue,
        stack: Rc<RenderStack>,
    ) -> windows_core::Result<Self> {
        let bar_class = WindowClass::register(BAR_CLASS, ClassOptions::default())?;
        let popup_class = WindowClass::register(PANEL_CLASS, ClassOptions::default())?;
        let null = HWND::default();
        let (work_tx, work_rx) = std::sync::mpsc::channel();
        let view = Rc::new(RefCell::new(View {
            q,
            bar: null,
            popup: null,
            edit: None,
            active: false,
            failed: false,
            settings: DockSettings::default(),
            dark: true,
            groups: Vec::new(),
            apps: Vec::new(),
            common: Vec::new(),
            bar_rect: RECT::default(),
            work: RECT::default(),
            full: RECT::default(),
            dpi: 96,
            step: 48,
            pitch: 48,
            pad: 8,
            visible: 0,
            first: 0,
            hover: None,
            hover_at: None,
            hover_clock: None,
            jelly: DockJelly::default(),
            item_menu_open: false,
            tooltip: None,
            panel: None,
            directories: Vec::new(),
            filtered: Vec::new(),
            query: String::new(),
            row: 0,
            selected: 0,
            cols: 1,
            rows: 1,
            popup_rect: RECT::default(),
            panel_anchor: (0.0, 0.0),
            panel_progress: Tween::at(0.0, Instant::now()),
            panel_jelly: Spring::default(),
            panel_jelly_last: None,
            panel_closing: false,
            panel_focus_pending: false,
            panel_last: None,
            panel_snapshot: None,
            panel_hover: None,
            panel_pressed: None,
            panel_clock: None,
            panel_motion: PanelMotion::default(),
            panel_last_mouse: None,
            panel_header_hover: HeaderButton::None,
            panel_header_pressed: HeaderButton::None,
            last_panel_paint: None,
            bar_pixels: Vec::new(),
            bar_surface: None,
            last_bar_paint: None,
            bar_alpha: Tween::at(0.0, Instant::now()),
            bar_want_show: false,
            smart_hide: SmartHideState::default(),
            last_cover: Instant::now(),
            covered: false,
            fullscreen: false,
            last_fg_hwnd: 0,
            last_fg_rect: RECT::default(),
            shell_hook_msg: None,
            timer_interval_ms: 0,
            dragging: false,
            browse_generation: 0,
            work_tx,
            work_rx,
            feedback: None,
            bar_target: OffscreenTarget::with_stack(stack.clone()),
            bar_bitmaps: HashMap::new(),
            panel_target: OffscreenTarget::with_stack(stack),
            panel_bitmaps: HashMap::new(),
            panel_fonts: None,
            panel_label_cache: HashMap::new(),
            icons: IconLoader::new().map_err(|_| windows_core::Error::empty())?,
        }));
        let make = |class, popup| {
            let state = view.clone();
            let ex = WS_EX_TOOLWINDOW
                | WS_EX_TOPMOST
                | WS_EX_LAYERED
                | if popup { 0 } else { WS_EX_NOACTIVATE };
            WindowBuilder::new(class)
                .title(if popup {
                    tr("全部软件")
                } else {
                    "ClearDesk Dock"
                })
                .allow_ime(popup)
                .style(WS_POPUP | if popup { WS_CLIPCHILDREN } else { 0 })
                .ex_style(ex)
                .bounds(0, 0, 1, 1)
                .create(Box::new(move |hwnd, m, w, l| {
                    if m == WM_PAINT && !popup {
                        unsafe {
                            ValidateRect(hwnd.0, std::ptr::null());
                        }
                        return Some(0);
                    }
                    if m == WM_ERASEBKGND {
                        return Some(1);
                    }
                    if m == WM_CONTEXTMENU && w == hwnd.0 as usize {
                        show_context_menu(&state, popup, hwnd, l);
                        return Some(0);
                    }
                    let mut state = state.try_borrow_mut().ok()?;
                    state.message(popup, hwnd, m, w, l)
                }))
        };
        let bar = make(&bar_class, false)?;
        let popup = make(&popup_class, true)?;
        let _ = dwm::set_corner_preference(popup.hwnd(), dwm::CornerPreference::Round);
        let _ = dwm::set_border_color_none(popup.hwnd());
        window::set_layered_alpha(popup.hwnd(), 255);
        let edit = EditControl::create(popup.hwnd(), 1, 1, 96, 14.0, "", true, search_key)?;
        edit.set_placeholder(tr("搜索"));
        window::hide_window(edit.hwnd());
        {
            let mut s = view.borrow_mut();
            s.bar = bar.hwnd();
            s.popup = popup.hwnd();
            s.edit = Some(edit);
            s.tooltip = pecofence_platform::tooltip::Tooltip::create(bar.hwnd(), true).ok();
            s.shell_hook_msg = desktop::register_shell_hook(bar.hwnd());
        }
        let bar_drop = DropTargetRegistration::register(
            bar.hwnd(),
            Box::new(DockTarget::new(view.clone(), false)),
        )?;
        let panel_drop = DropTargetRegistration::register(
            popup.hwnd(),
            Box::new(DockTarget::new(view.clone(), true)),
        )?;
        Ok(Self {
            _bar_drop: bar_drop,
            _panel_drop: panel_drop,
            bar,
            _popup: popup,
            _bar_class: bar_class,
            _popup_class: popup_class,
            view,
        })
    }

    pub(super) fn update(&self, settings: DockSettings, groups: Vec<Group>, theme: ThemeMode) {
        let mut v = self.view.borrow_mut();
        let dark = theme == ThemeMode::Dark;
        if v.settings == settings && v.groups == groups && v.dark == dark {
            return;
        }
        v.settings = settings;
        v.dark = dark;
        v.groups = groups;
        v.apps = applications(&v.groups);
        v.rank();
        if matches!(v.panel, Some(Panel::Group(id)) if !v.groups.iter().any(|g| g.id == id)) {
            v.close_panel();
        }
        v.filter();
        if v.active {
            if v.reflow().is_err() {
                v.failed = true;
            }
            v.sync_timer_cadence();
        }
    }

    pub(super) fn alive(&self) -> bool {
        !self.view.borrow().failed && window::is_window(self.bar.hwnd())
    }

    pub(super) fn resume(&self) -> windows_core::Result<()> {
        let mut v = self.view.borrow_mut();
        v.active = true;
        v.failed = false;
        if let Err(e) = v.reflow() {
            v.active = false;
            v.failed = true;
            return Err(e);
        }
        v.sync_timer_cadence();
        Ok(())
    }

    pub(super) fn suspend(&self) {
        let mut v = self.view.borrow_mut();
        v.active = false;
        v.finish_close_panel();
        v.jelly.reset();
        v.bar_want_show = false;
        v.bar_alpha = Tween::at(0.0, Instant::now());
        v.smart_hide = SmartHideState::default();
        v.fullscreen = false;
        v.last_fg_hwnd = 0;
        v.last_fg_rect = RECT::default();
        v.timer_interval_ms = 0;
        v.set_hover(None);
        // Keep bar surfaces & decoded icons warm for instant double-click toggles;
        // `trim_idle()` releases them automatically once the app goes idle.
        v.panel_target.trim();
        v.panel_bitmaps.clear();
        v.panel_snapshot = None;
        self.bar.kill_timer(TIMER);
        self.bar.hide();
    }

    /// Releases idle Dock GPU render targets when rendering has gone quiet while keeping
    /// decoded icons & cached panel bitmaps warm so opening "All" or groups never stutters.
    pub(in crate::app) fn trim_idle(&self) {
        let Ok(mut v) = self.view.try_borrow_mut() else {
            return;
        };
        if !v.active && v.panel.is_none() && !v.panel_closing {
            v.panel_target.trim();
            v.panel_bitmaps.clear();
            v.panel_snapshot = None;
        }
        if !v.active && !v.settings.double_click_switch {
            v.bar_target.trim();
            v.bar_bitmaps.clear();
            v.bar_surface = None;
            v.bar_pixels.clear();
            v.bar_pixels.shrink_to_fit();
        }
    }

    pub(super) fn on_foreground_changed(&self) {
        let Ok(mut v) = self.view.try_borrow_mut() else {
            return;
        };
        if !v.active {
            return;
        }
        v.check_cover_fast(true);
        if v.fullscreen {
            v.smart_hide.reset_reveal();
        } else if v.covered && v.smart_hide.revealed {
            let p = window::cursor_pos();
            if !contains(v.bar_rect, p.x, p.y) {
                v.smart_hide.reset_reveal();
            }
        }
        v.update_visibility(false);
        v.sync_timer_cadence();
    }
}

pub(super) fn show_context_menu(state: &RefCell<View>, popup: bool, owner: HWND, position: isize) {
    let bounds = window::window_rect(owner);
    let point = if position == -1 {
        POINT {
            x: (bounds.left + bounds.right) / 2,
            y: (bounds.top + bounds.bottom) / 2,
        }
    } else {
        POINT {
            x: position as i16 as i32,
            y: (position >> 16) as i16 as i32,
        }
    };
    let path = {
        let Ok(mut view) = state.try_borrow_mut() else {
            return;
        };
        if !view.active || view.item_menu_open {
            return;
        }
        let x = point.x - bounds.left;
        let y = point.y - bounds.top;
        let path = if popup {
            if view.panel.is_none() || view.panel_is_animating(Instant::now()) {
                return;
            }
            let index = if position == -1 {
                Some(view.selected)
            } else {
                view.on_grid(x, y)
            };
            index
                .and_then(|i| view.filtered.get(i))
                .and_then(|&i| view.members().get(i))
                .map(|member| member.path.clone())
        } else {
            let path = if position == -1 {
                None
            } else {
                view.bar_app_at_client(x, y)
                    .map(Path::to_owned)
            };
            view.set_hover(None);
            view.move_hover(None);
            path
        };
        view.item_menu_open = path.is_some();
        path
    };
    if let Some(path) = path {
        // Tracking the Shell menu dispatches messages. Keep the View unborrowed.
        let result = show_shell_item_menu(owner, point, &path);
        state.borrow_mut().item_menu_open = false;
        if let Err(error) = result {
            tracing::warn!(%error, path = %path.display(), "Dock item menu unavailable");
        }
    } else if !popup {
        pecofence_platform::desktop_view::show_background_context_menu(point.x, point.y);
    }
}

pub(super) fn show_shell_item_menu(owner: HWND, point: POINT, path: &Path) -> windows_core::Result<()> {
    let menu = tray::PopupMenu::new();
    let mut shell_menu = ShellContextMenu::for_paths(&[path])?;
    let shift = window::key_down(pecofence_platform::msg::VK_SHIFT);
    if shell_menu.populate(menu.handle(), 0, 1, 0x6fff, shift)? != 0 {
        let command = menu.show_context(owner, point.x, point.y);
        if shell_menu.contains(command) {
            shell_menu.invoke(command, owner, point, shift)?;
        }
    }
    Ok(())
}

pub(super) fn publish_work(tx: &std::sync::mpsc::Sender<WorkResult>, hwnd: usize, result: WorkResult) {
    if tx.send(result).is_ok() {
        window::post_message(HWND(hwnd as *mut _), WORK_DONE, 0, 0);
    }
}

pub(super) fn search_key(key: u32) -> bool {
    if !matches!(key, 13 | 27 | 38 | 40) {
        return false;
    }
    unsafe {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetFocus;
        PostMessageW(GetParent(GetFocus()), SEARCH_KEY, key as usize, 0) != 0
    }
}

impl View {
    pub(super) fn rank(&mut self) {
        self.common = common_apps(&self.groups, &self.apps, !self.settings.common_fence_ids.is_empty());
    }

    pub(super) fn d(&self, n: i32) -> i32 {
        n * self.dpi as i32 / 96
    }

    pub(super) fn slots(&self) -> usize {
        COMMON_APP_SLOTS + self.groups.len() + 1
    }

    pub(super) fn slot(&self, index: usize) -> Option<Slot> {
        if index < COMMON_APP_SLOTS {
            return (index < self.common.len()).then_some(Slot::App(index));
        }
        let g = index - COMMON_APP_SLOTS;
        if g < self.groups.len() {
            Some(Slot::Group(g))
        } else if g == self.groups.len() {
            Some(Slot::All)
        } else {
            None
        }
    }

    pub(super) fn bar_overhang(&self) -> CanvasOverhang {
        let head = self.d(48);
        let side = self.d(22);
        match self.settings.position {
            DockPosition::Bottom => CanvasOverhang {
                left: side,
                top: head,
                right: side,
                bottom: 0,
            },
            DockPosition::Top => CanvasOverhang {
                left: side,
                top: 0,
                right: side,
                bottom: head,
            },
            DockPosition::Left => CanvasOverhang {
                left: 0,
                top: side,
                right: head,
                bottom: side,
            },
            DockPosition::Right => CanvasOverhang {
                left: head,
                top: side,
                right: 0,
                bottom: side,
            },
        }
    }

    pub(super) fn slot_icon_start(&self, offset: usize) -> i32 {
        self.pad + offset as i32 * self.pitch + (self.pitch - self.step) / 2
    }

    pub(super) fn on_bar(&self, x: i32, y: i32) -> Option<usize> {
        let (long, cross) = if vertical(self.settings.position) {
            (y, x)
        } else {
            (x, y)
        };
        if long < self.pad || cross < 0 || cross >= self.step + 2 * self.pad {
            return None;
        }
        let index = ((long - self.pad) / self.pitch) as usize;
        (index < self.visible).then_some(self.first + index)
    }

    pub(super) fn on_bar_client(&self, client_x: i32, client_y: i32) -> Option<usize> {
        let oh = self.bar_overhang();
        let bx = client_x - oh.left;
        let by = client_y - oh.top;
        if let Some(hit) = self.on_bar(bx, by) {
            return Some(hit);
        }
        if !self.jelly.engaged || self.visible == 0 {
            return None;
        }
        let r = self.bar_rect;
        let cw = (r.right - r.left + oh.left + oh.right) as f32;
        let ch = (r.bottom - r.top + oh.top + oh.bottom) as f32;
        let v = vertical(self.settings.position);
        let px = self.d(self.settings.icon_size as i32).min(self.step) as f32;
        let step = self.step as f32;
        let pad = self.pad as f32;
        let dpi_scale = self.dpi as f32 / 96.0;
        let (cx, cy) = (client_x as f32, client_y as f32);

        // Check popped-up icon bounds in reverse Z-order so the highest hovered icon wins.
        let mut best: Option<(f32, usize)> = None;
        for offset in 0..self.visible {
            let Some(sj) = self.jelly.slots.get(offset) else {
                continue;
            };
            let at = self.slot_icon_start(offset) as f32;
            let (sx, sy) = if v {
                (oh.left as f32 + pad, oh.top as f32 + at)
            } else {
                (oh.left as f32 + at, oh.top as f32 + pad)
            };
            let (bounds, elev) = jelly_icon_rect(
                sx,
                sy,
                step,
                px,
                cw,
                ch,
                self.settings.position,
                dpi_scale,
                sj,
                self.jelly.bar_scroll.pos,
                self.jelly.bar_squash.pos,
                self.jelly.pressed == Some(offset),
            );
            let pad_hit = 3.0 * dpi_scale;
            if cx >= bounds.left - pad_hit
                && cx <= bounds.right + pad_hit
                && cy >= bounds.top - pad_hit
                && cy <= bounds.bottom + pad_hit
            {
                let z = sj.scale.pos + elev * 0.05;
                if best.is_none_or(|(bz, _)| z > bz) {
                    best = Some((z, self.first + offset));
                }
            }
        }
        if let Some((_, index)) = best {
            return Some(index);
        }
        // Keep the active hovered slot locked across the tiny air bridge between pill and icon.
        if let Some(cur) = self.hover
            && cur >= self.first
            && cur < self.first + self.visible
        {
            let offset = cur - self.first;
            let at = self.pad + offset as i32 * self.pitch;
            let (long, cross) = if v { (by, bx) } else { (bx, by) };
            let in_col = long >= at - self.d(8) && long < at + self.pitch + self.d(8);
            let in_bridge = match self.settings.position {
                DockPosition::Bottom | DockPosition::Right => cross < 0 && cross >= -self.d(48),
                DockPosition::Top | DockPosition::Left => {
                    cross >= self.step + 2 * self.pad
                        && cross <= self.step + 2 * self.pad + self.d(48)
                }
            };
            if in_col && in_bridge {
                return Some(cur);
            }
        }
        None
    }

    pub(super) fn bar_app_at(&self, x: i32, y: i32) -> Option<&Path> {
        let vertical = vertical(self.settings.position);
        let px = self.d(self.settings.icon_size as i32).min(self.step) as f32;
        let step = self.step as f32;
        let pad = self.pad as f32;
        let (x, y) = (x as f32, y as f32);
        for index in (self.first..(self.first + self.visible).min(self.common.len())).rev() {
            let offset = index - self.first;
            let at = self.slot_icon_start(offset) as f32;
            let (left, top) = if vertical { (pad, at) } else { (at, pad) };
            let bounds = bar_icon_bounds(left, top, step, px);
            if x >= bounds.left && x < bounds.right && y >= bounds.top && y < bounds.bottom {
                return Some(self.common[index].path.as_path());
            }
        }
        None
    }

    pub(super) fn bar_app_at_client(&self, client_x: i32, client_y: i32) -> Option<&Path> {
        let oh = self.bar_overhang();
        if let Some(p) = self.bar_app_at(client_x - oh.left, client_y - oh.top) {
            return Some(p);
        }
        if !self.jelly.engaged {
            return None;
        }
        match self.on_bar_client(client_x, client_y).and_then(|i| self.slot(i)) {
            Some(Slot::App(i)) => self.common.get(i).map(|m| m.path.as_path()),
            _ => None,
        }
    }

    pub(super) fn reflow(&mut self) -> windows_core::Result<()> {
        let monitors = monitors::enumerate();
        let mon = monitors
            .iter()
            .find(|m| m.primary)
            .or(monitors.first())
            .ok_or_else(windows_core::Error::empty)?;
        self.work = mon.work_area;
        self.full = mon.bounds;
        self.dpi = mon.dpi.max(96);
        let (text, fill) = self.search_colors();
        if let Some(edit) = &mut self.edit {
            edit.set_appearance(
                pecofence_platform::fonts::cjk_ui_face(),
                14.0,
                self.dpi,
                colorref(text),
                colorref(fill),
            );
        }
        (self.bar_rect, self.visible, self.step, self.pad, self.pitch) =
            bar_layout(self.work, self.dpi, &self.settings, self.slots());
        self.first = self.first.min(self.slots().saturating_sub(self.visible));
        self.set_hover(None);
        self.jelly.reset();
        self.paint_bar()?;
        // paint_bar queued the visible Dock icons. Warm one drawer page so a large
        // library cannot fill the worker queue ahead of the group the user opens.
        let icon_size = self.icon_source_size();
        for member in self.apps.iter().take(self.settings.columns as usize * 8) {
            self.icons.request(&member.path, icon_size);
        }
        if self.panel.is_some() {
            self.place_panel();
        }
        self.check_cover_fast(true);
        self.update_visibility(false);
        self.sync_timer_cadence();
        Ok(())
    }

    pub(super) fn sync_timer_cadence(&mut self) {
        if !self.active || self.bar.0.is_null() {
            self.timer_interval_ms = 0;
            return;
        }
        // Adaptive cadence:
        // - Fullscreen & hidden: low 160ms poll (0ms ShellHook + WinEvent catch exit immediately).
        // - Bar visible: fast 50ms single-window foreground check (zero EnumWindows) so in-place
        //   fullscreen transitions that skip ShellHook hide within <= 50ms.
        // - Hidden behind normal covered app: 80ms for responsive 190ms bottom-edge reveal.
        let desired = if self.fullscreen && !self.bar_want_show {
            160
        } else if self.bar_want_show {
            50
        } else if self.settings.smart_hide {
            80
        } else {
            250
        };
        if desired != self.timer_interval_ms {
            self.timer_interval_ms = desired;
            window::set_timer(self.bar, TIMER, desired);
        }
    }

    pub(super) fn window_covers_bar(&self, w: HWND, foreground: HWND) -> bool {
        if w.0.is_null() || w == self.bar || w == self.popup {
            return false;
        }
        if !desktop::is_visible(w) || desktop::is_iconic(w) || desktop::is_cloaked(w) {
            return false;
        }
        let ex = desktop::ex_style(w);
        if ex & WS_EX_TRANSPARENT != 0 {
            return false;
        }
        if ex & WS_EX_TOOLWINDOW != 0 && ex & WS_EX_APPWINDOW == 0 && w != foreground {
            return false;
        }
        if is_ignored_cover_class(&desktop::class_name(w)) {
            return false;
        }
        let raw_rect = window::window_rect(w);
        let frame_rect = dwm::extended_frame_bounds(w).unwrap_or(raw_rect);
        window_covers_dock(frame_rect, self.bar_rect, self.full)
            || window_covers_dock(raw_rect, self.bar_rect, self.full)
    }

    pub(super) fn check_cover_fast(&mut self, force_full_scan: bool) {
        let own_pid = std::process::id();
        let fg = desktop::foreground_window();
        let fg_root = if !fg.0.is_null() {
            desktop::root_ancestor(fg)
        } else {
            HWND::default()
        };
        let fg_raw = fg_root.0 as usize;
        let fg_rect = if !fg_root.0.is_null() {
            window::window_rect(fg_root)
        } else {
            RECT::default()
        };
        let fg_changed =
            fg_raw != self.last_fg_hwnd || fg_rect != self.last_fg_rect;
        // Skip DWM extended-frame + IsZoomed probes on steady 50/80ms ticks while the
        // foreground HWND and window rectangle have not changed (still check D3D state
        // every tick and refresh full probe every 1.2s).
        let cover_due = self.last_cover.elapsed() >= Duration::from_millis(1200);
        let fs = if !force_full_scan
            && !fg_changed
            && !self.fullscreen
            && self.last_fg_hwnd != 0
            && !cover_due
        {
            desktop::is_d3d_or_presentation_fullscreen()
                && desktop::is_foreground_fullscreen_for(
                    fg_root,
                    fg_rect,
                    self.work,
                    self.full,
                    own_pid,
                )
        } else {
            desktop::is_foreground_fullscreen_for(
                fg_root,
                fg_rect,
                self.work,
                self.full,
                own_pid,
            )
        };
        let fs_changed = fs != self.fullscreen;
        self.fullscreen = fs;
        self.last_fg_hwnd = fg_raw;
        self.last_fg_rect = fg_rect;

        if fs {
            // Always yield to true fullscreen apps/games even when smart_hide is disabled.
            self.covered = true;
            self.last_cover = Instant::now();
            return;
        }
        if !self.settings.smart_hide {
            self.covered = false;
            self.last_cover = Instant::now();
            return;
        }
        if fg_changed || fs_changed || force_full_scan || cover_due {
            if self.panel.is_some() || self.panel_closing || self.dragging || self.item_menu_open {
                self.covered = false;
            } else if !fg_root.0.is_null() && is_desktop_class(&desktop::class_name(fg_root)) {
                self.covered = false;
            } else if !fg_root.0.is_null() && self.window_covers_bar(fg_root, fg_root) {
                // Fast path: foreground window already covers the Dock; skip EnumWindows.
                self.covered = true;
            } else {
                self.covered = self.obscured();
            }
            self.last_cover = Instant::now();
        }
    }

    pub(super) fn obscured(&self) -> bool {
        if self.panel.is_some() || self.panel_closing || self.dragging || self.item_menu_open {
            return false;
        }
        if desktop::is_foreground_fullscreen_on_monitor(self.work, self.full, std::process::id()) {
            return true;
        }
        let foreground = desktop::foreground_window();
        if is_desktop_class(&desktop::class_name(foreground)) {
            return false;
        }
        desktop::top_level_windows()
            .into_iter()
            .any(|w| self.window_covers_bar(w, foreground))
    }

    pub(super) fn refresh_cover_and_visibility(&mut self, allow_edge: bool) {
        self.check_cover_fast(true);
        self.update_visibility(allow_edge);
        self.sync_timer_cadence();
    }

    pub(super) fn update_visibility(&mut self, allow_edge: bool) {
        let now = Instant::now();
        let leave_margin = self.d(24);
        let keep_open = if self.fullscreen {
            // Entering fullscreen must not be blocked by stale hover or a closing panel tween.
            self.panel.is_some() || self.dragging || self.item_menu_open
        } else {
            self.panel.is_some()
                || self.panel_closing
                || self.dragging
                || self.item_menu_open
                || self.hover.is_some()
        };
        if self.fullscreen && !keep_open {
            self.smart_hide.reset_reveal();
        }
        let cursor = window::cursor_pos();
        // Prevent false edge-reveals during fullscreen apps/games and during windowed/borderless
        // 3D/FPS games that hide the OS cursor (`ShowCursor(FALSE)` / `SetCursor(NULL)`) or
        // confine it (`ClipCursor`). Only probe cursor/button APIs when an un-revealed Dock sits
        // covered AND the cursor actually touches the reveal edge strip.
        let check_edge_capture = allow_edge
            && !self.fullscreen
            && self.covered
            && !keep_open
            && !self.smart_hide.revealed
            && hot_edge(self.settings.position, self.full, self.bar_rect, cursor.x, cursor.y);
        let (edge_allowed, button_down) = if check_edge_capture {
            let captured = desktop::is_cursor_hidden() || desktop::is_cursor_clipped();
            let down = window::key_down_async(pecofence_platform::msg::VK_LBUTTON)
                || window::key_down_async(pecofence_platform::msg::VK_RBUTTON)
                || window::key_down_async(pecofence_platform::msg::VK_MBUTTON);
            (!captured, down)
        } else {
            (allow_edge && !self.fullscreen, false)
        };
        let show = step_smart_hide(
            &mut self.smart_hide,
            SmartHideInput {
                active: self.active,
                covered: self.covered,
                allow_edge: edge_allowed,
                keep_open,
                button_down,
                edge: self.settings.position,
                full: self.full,
                bar: self.bar_rect,
                cursor,
                leave_margin,
                now,
            },
        );
        if show != self.bar_want_show {
            let animate = sysparams::client_area_animation();
            self.bar_want_show = show;
            if !show {
                self.set_hover(None);
                self.jelly.pressed = None;
                self.jelly.hovered = None;
                let start_alpha = if self.jelly.reveal_spring_active {
                    let from_pos = (1.0 - self.jelly.reveal_slide.pos.clamp(0.0, 1.0)) * 255.0;
                    from_pos.min(self.bar_alpha.value_at(now))
                } else {
                    self.bar_alpha.value_at(now)
                };
                self.jelly.reveal_spring_active = false;
                self.jelly.reveal_slide.snap(0.0);
                // Hide instantaneously when a fullscreen app/game takes over (0ms lag);
                // keep the smooth fade-out for regular maximized desktop windows.
                if animate && !self.fullscreen {
                    self.bar_alpha =
                        Tween::new(start_alpha, 0.0, Duration::from_millis(145), Curve::Accelerate, now);
                    self.request_bar_frame();
                } else {
                    self.jelly.reset();
                    self.bar_alpha = Tween::at(0.0, now);
                    unsafe {
                        ShowWindow(self.bar.0, SW_HIDE);
                    }
                }
            } else {
                if self.bar_pixels.is_empty() {
                    let _ = self.render_bar_in_place();
                }
                let was_hidden = !desktop::is_visible(self.bar);
                let from_slide = if was_hidden {
                    if animate && self.bar_alpha.is_done(now) && self.bar_alpha.value_at(now) > 1.0 {
                        self.bar_alpha = Tween::at(0.0, now);
                    }
                    1.0
                } else {
                    self.current_reveal_slide(now).clamp(0.0, 1.0)
                };
                if animate {
                    self.jelly.trigger_reveal(from_slide, now);
                    self.bar_alpha
                        .retarget(255.0, Duration::from_millis(200), Curve::Decelerate, now);
                    if was_hidden {
                        let _ = self.present_bar_at(now);
                        unsafe {
                            ShowWindow(self.bar.0, SW_SHOWNOACTIVATE);
                        }
                    }
                    self.request_bar_frame();
                } else {
                    self.jelly.reveal_spring_active = false;
                    self.jelly.reveal_slide.snap(0.0);
                    self.bar_alpha = Tween::at(255.0, now);
                    let _ = self.present_bar_at(now);
                    unsafe {
                        ShowWindow(self.bar.0, SW_SHOWNOACTIVATE);
                    }
                }
            }
            self.sync_timer_cadence();
        } else if !show && self.fullscreen && desktop::is_visible(self.bar) {
            // Cancel any in-flight normal fade-out immediately when fullscreen begins.
            self.set_hover(None);
            self.jelly.reset();
            self.bar_alpha = Tween::at(0.0, now);
            unsafe {
                ShowWindow(self.bar.0, SW_HIDE);
            }
            self.sync_timer_cadence();
        }
    }

    pub(super) fn current_reveal_slide(&self, now: Instant) -> f32 {
        if self.jelly.reveal_spring_active {
            self.jelly.reveal_slide.pos
        } else {
            1.0 - (self.bar_alpha.value_at(now) / 255.0).clamp(0.0, 1.0)
        }
    }

    pub(super) fn set_hover(&mut self, hit: Option<usize>) {
        self.hover = hit;
        self.hover_at = hit.map(|_| Instant::now());
        if let Some(tooltip) = &mut self.tooltip {
            tooltip.hide();
        }
    }

    pub(super) fn bar_animations_enabled(&self) -> bool {
        sysparams::client_area_animation()
    }

    pub(super) fn request_bar_frame(&mut self) {
        let hwnd = self.bar.0 as usize;
        self.hover_clock
            .get_or_insert_with(|| {
                FrameClock::start(move || unsafe {
                    PostMessageW(hwnd as _, HOVER_FRAME, 0, 0);
                })
            })
            .request();
    }

    pub(super) fn trigger_launch_bounce(&mut self, slot_offset: usize, launches_panel: bool) {
        if !self.bar_animations_enabled() {
            return;
        }
        self.jelly.trigger_launch(
            slot_offset,
            self.visible,
            launches_panel,
            Instant::now(),
        );
        self.request_bar_frame();
    }

    pub(super) fn press_bar(&mut self, offset: usize) {
        if !self.bar_animations_enabled() {
            return;
        }
        if self.jelly.press(offset, self.visible, Instant::now()) {
            self.request_bar_frame();
        }
    }

    pub(super) fn release_bar_cancel(&mut self) {
        if !self.bar_animations_enabled() {
            self.jelly.pressed = None;
            return;
        }
        if self.jelly.release_cancel(Instant::now()) {
            self.request_bar_frame();
        }
    }

    pub(super) fn scroll_bar(&mut self, shifted_slots: isize, wheel_dir: isize) {
        self.set_hover(None);
        if !self.bar_animations_enabled() {
            self.jelly.reset();
            let _ = self.paint_bar();
            return;
        }
        let step_dip = self.pitch as f32 / dpi_scale(self.dpi);
        self.jelly
            .trigger_scroll(shifted_slots, wheel_dir, step_dip, self.visible, Instant::now());
        let _ = self.paint_bar();
        self.request_bar_frame();
    }

    pub(super) fn move_hover(&mut self, offset: Option<usize>) {
        let now = Instant::now();
        if !self.bar_animations_enabled() {
            self.jelly.reset();
            return;
        }
        if self.jelly.set_hover(offset, self.visible, now) {
            self.request_bar_frame();
        }
    }

    pub(super) fn tick_hover(&mut self, now: Instant) {
        if !self.active {
            return;
        }
        let (repaint, jelly_present, mut active) = self.jelly.step(now);

        let alpha_busy = !self.bar_alpha.is_done(now);
        let present = jelly_present || alpha_busy;
        active |= alpha_busy;

        let throttled = active
            && self
                .last_bar_paint
                .is_some_and(|t| now.saturating_duration_since(t) < MIN_BAR_REDRAW_INTERVAL);
        if repaint && !throttled {
            self.last_bar_paint = Some(now);
            let _ = self.paint_bar();
        } else if present {
            let _ = self.present_bar_at(now);
        }
        if !self.bar_want_show
            && !alpha_busy
            && !self.jelly.reveal_spring_active
            && desktop::is_visible(self.bar)
        {
            unsafe {
                ShowWindow(self.bar.0, SW_HIDE);
            }
        }
        if active {
            self.request_bar_frame();
        } else {
            self.last_bar_paint = None;
        }
    }

    pub(super) fn show_tooltip(&mut self) {
        if !self
            .hover_at
            .is_some_and(|since| since.elapsed() >= Duration::from_millis(350))
        {
            return;
        }
        self.hover_at = None;
        let Some(slot) = self.hover.and_then(|i| self.slot(i)) else {
            return;
        };
        let text = match slot {
            Slot::App(i) => self.common[i].title.clone(),
            Slot::Group(i) => self.groups[i].title.clone(),
            Slot::All => tr("全部软件").into(),
        };
        let p = window::cursor_pos();
        let b = self.bar_rect;
        let lift = if self.jelly.engaged { self.d(30) } else { 0 };
        let (x, y) = match self.settings.position {
            DockPosition::Bottom => (p.x, b.top - self.d(28) - lift),
            DockPosition::Top => (p.x, b.bottom + lift),
            DockPosition::Left => (b.right + lift, p.y),
            DockPosition::Right => (b.left - self.d(72) - lift, p.y),
        };
        if let Some(tip) = &mut self.tooltip {
            tip.show(&text, x, y);
        }
    }

    pub(super) fn members(&self) -> &[Member] {
        if let Some((_, items)) = self.directories.last() {
            return items;
        }
        match &self.panel {
            Some(Panel::All) => &self.apps,
            Some(Panel::Group(id)) => self
                .groups
                .iter()
                .find(|g| &g.id == id)
                .map_or(&[], |g| g.members.as_slice()),
            None => &[],
        }
    }

    pub(super) fn title(&self) -> String {
        if let Some((folder, _)) = self.directories.last() {
            return folder
                .file_name()
                .unwrap_or(folder.as_os_str())
                .to_string_lossy()
                .into_owned();
        }
        match self.panel {
            Some(Panel::All) => tr("全部软件").into(),
            Some(Panel::Group(id)) => self
                .groups
                .iter()
                .find(|g| g.id == id)
                .map_or(String::new(), |g| g.title.clone()),
            None => String::new(),
        }
    }

    pub(super) fn filter(&mut self) {
        let query = self.query.to_lowercase();
        self.filtered = self
            .members()
            .iter()
            .enumerate()
            .filter_map(|(i, m)| {
                (query.is_empty()
                    || pecofence_core::text_match::matches_terms(&m.title, &query)
                    || m.path.to_string_lossy().to_lowercase().contains(&query))
                .then_some(i)
            })
            .collect();
        self.selected = self.selected.min(self.filtered.len().saturating_sub(1));
        self.row = self.row.min(
            self.filtered
                .len()
                .div_ceil(self.cols)
                .saturating_sub(self.rows),
        );
    }

    pub(super) fn slot_rect(&self, index: usize) -> Option<RECT> {
        if index < self.first || index >= self.first + self.visible || self.step <= 0 {
            return None;
        }
        let at = self.slot_icon_start(index - self.first);
        let (lx, ly) = if vertical(self.settings.position) {
            (self.pad, at)
        } else {
            (at, self.pad)
        };
        let b = self.bar_rect;
        Some(RECT {
            left: b.left + lx,
            top: b.top + ly,
            right: b.left + lx + self.step,
            bottom: b.top + ly + self.step,
        })
    }

    pub(super) fn panel_slot_index(&self, panel: &Panel) -> Option<usize> {
        match panel {
            Panel::Group(id) => self
                .groups
                .iter()
                .position(|g| g.id == *id)
                .map(|g| COMMON_APP_SLOTS + g),
            Panel::All => Some(COMMON_APP_SLOTS + self.groups.len()),
        }
    }

    pub(super) fn panel_anchor_point(&self, panel: &Panel) -> (f32, f32) {
        let b = self.bar_rect;
        if let Some(index) = self.panel_slot_index(panel) {
            if let Some(r) = self.slot_rect(index) {
                return (
                    (r.left + r.right) as f32 * 0.5,
                    (r.top + r.bottom) as f32 * 0.5,
                );
            }
            // Slot scrolled outside the visible range: clamp to the matching end of the bar.
            let half = self.pitch as f32 * 0.5;
            if vertical(self.settings.position) {
                let y = if index < self.first {
                    b.top as f32 + self.pad as f32 + half
                } else {
                    b.bottom as f32 - self.pad as f32 - half
                };
                return ((b.left + b.right) as f32 * 0.5, y);
            }
            let x = if index < self.first {
                b.left as f32 + self.pad as f32 + half
            } else {
                b.right as f32 - self.pad as f32 - half
            };
            return (x, (b.top + b.bottom) as f32 * 0.5);
        }
        (
            (b.left + b.right) as f32 * 0.5,
            (b.top + b.bottom) as f32 * 0.5,
        )
    }

    pub(super) fn panel_animations_enabled(&self) -> bool {
        sysparams::client_area_animation()
    }

    pub(super) fn request_panel_frame(&mut self) {
        let hwnd = self.popup.0 as usize;
        self.panel_clock
            .get_or_insert_with(|| {
                FrameClock::start(move || unsafe {
                    PostMessageW(hwnd as _, PANEL_FRAME, 0, 0);
                })
            })
            .request();
    }

    pub(super) fn panel_is_animating(&self, now: Instant) -> bool {
        self.panel_closing
            || !self.panel_progress.is_done(now)
            || !self.panel_jelly.is_settled(0.004, 0.04)
    }

    pub(super) fn sync_panel_edit_visibility(&self, now: Instant) {
        let show_edit = self.panel == Some(Panel::All) && !self.panel_is_animating(now);
        if let Some(edit) = &self.edit {
            unsafe {
                ShowWindow(
                    edit.hwnd().0,
                    if show_edit {
                        SW_SHOWNOACTIVATE
                    } else {
                        SW_HIDE
                    },
                );
            }
        }
    }

    pub(super) fn capture_panel_snapshot(&mut self) {
        let w = (self.popup_rect.right - self.popup_rect.left).max(1);
        let h = (self.popup_rect.bottom - self.popup_rect.top).max(1);
        if let Ok(pixels) = self.render_panel(w, h, true) {
            self.panel_snapshot = Some((w, h, pixels));
        }
    }

    pub(super) fn icon_source_size(&self) -> u32 {
        self.d((self.settings.icon_size as i32).max(38)) as u32
    }

    pub(super) fn warm_visible_panel_icons(&mut self) {
        self.icons.collect();
        let size = self.icon_source_size();
        let paths: Vec<_> = self.filtered.iter()
            .skip(self.row * self.cols)
            .take(self.rows * self.cols)
            .filter_map(|&i| self.members().get(i).map(|m| m.path.clone()))
            .collect();
        // Queue asynchronously so opening "All" or a large group never blocks the UI thread.
        for path in paths {
            self.icons.request(&path, size);
        }
    }

    pub(super) fn place_panel(&mut self) {
        self.layout_panel(None);
    }

    pub(super) fn layout_panel(&mut self, opening: Option<(f32, bool)>) {
        let all = self.panel == Some(Panel::All);
        let cell = self.d(86);
        let b = self.bar_rect;
        let gap = self.d(6);
        let mut area = self.work;
        match self.settings.position {
            DockPosition::Bottom => area.bottom = b.top - gap,
            DockPosition::Top => area.top = b.bottom + gap,
            DockPosition::Left => area.left = b.right + gap,
            DockPosition::Right => area.right = b.left - gap,
        }
        let available_width = (area.right - area.left).max(1);
        let available_height = (area.bottom - area.top).max(1);
        self.cols = (if all {
            self.settings.columns as usize
        } else {
            5
        })
        .clamp(1, ((available_width - self.d(24)) / cell).max(1) as usize);
        let header = self.grid_top();
        let row_height = self.d(74);
        let max_rows = ((available_height - header - self.d(16)) / row_height)
            .clamp(1, if all { 8 } else { 4 }) as usize;
        // Searching should not resize the app drawer under the cursor.
        let wanted_rows = if all {
            self.apps.len().div_ceil(self.cols).max(5)
        } else {
            self.filtered.len().div_ceil(self.cols).max(1)
        };
        self.rows = wanted_rows.min(max_rows);
        self.filter();
        let visible_items = self.filtered.len().saturating_sub(self.row * self.cols).min(self.rows * self.cols);
        self.panel_motion.ensure_grid(self.rows, self.cols);
        if let Some((start, animate)) = opening {
            self.warm_visible_panel_icons();
            let now = Instant::now();
            self.panel_progress = if animate {
                Tween::new(start, 1.0, PANEL_TRANSITION_TIME, Curve::FluentSpring, now)
            } else {
                Tween::at(1.0, now)
            };
            if animate {
                // Crisp, well-damped pop-out stretch that settles cleanly with the 180ms tween.
                self.panel_jelly = Spring {
                    pos: 0.0,
                    vel: 1.6,
                    target: 0.0,
                };
                self.panel_jelly_last = Some(now);
            } else {
                self.panel_jelly.snap(0.0);
                self.panel_jelly_last = None;
            }
            // Keep all tiles immediately settled on open so the opening animation blits a single
            // cached snapshot without re-rasterizing 40-80 tiles every frame on the CPU.
            self.panel_motion.trigger_cascade(
                self.rows,
                self.cols,
                visible_items,
                self.settings.position,
                false,
                false,
                now,
            );
            self.panel_motion.focus_tile(None, false, animate, now);
        }
        let width = (cell * self.cols as i32 + self.d(24)).min(available_width);
        let depth = (header + row_height * self.rows as i32 + self.d(16)).min(available_height);
        if let Some(panel) = &self.panel {
            self.panel_anchor = self.panel_anchor_point(panel);
        }
        let cx = if all {
            (b.right + b.left - width) / 2
        } else {
            self.panel_anchor.0.round() as i32 - width / 2
        };
        let cy = if all {
            (b.bottom + b.top - depth) / 2
        } else {
            self.panel_anchor.1.round() as i32 - depth / 2
        };
        let (x, y) = match self.settings.position {
            DockPosition::Bottom => (cx, area.bottom - depth),
            DockPosition::Top => (cx, area.top),
            DockPosition::Left => (area.left, cy),
            DockPosition::Right => (area.right - width, cy),
        };
        self.popup_rect = window::fit_rect(
            RECT {
                left: x,
                top: y,
                right: x + width,
                bottom: y + depth,
            },
            self.work,
        );
        let now = Instant::now();
        let progress = self.panel_progress.value_at(now);
        let r = self.panel_frame(progress);
        let _ = window::set_window_bounds(
            self.popup,
            r.left,
            r.top,
            r.right - r.left,
            r.bottom - r.top,
        );
        let title: Vec<u16> = self.title().encode_utf16().chain([0]).collect();
        unsafe {
            SetWindowTextW(self.popup.0, title.as_ptr());
        }
        let (x, y, w, h) = self.search_input_bounds(width);
        if let Some(edit) = &self.edit {
            edit.set_bounds(x, y, w, h);
        }
        self.sync_panel_edit_visibility(now);
        if self.panel_is_animating(now) {
            self.capture_panel_snapshot();
        } else {
            self.panel_snapshot = None;
        }
        pecofence_platform::paint::invalidate(self.popup);
    }

    pub(super) fn panel_frame(&self, progress: f32) -> RECT {
        anchored_panel_rect(self.panel_anchor, self.popup_rect, progress)
    }

    pub(super) fn tick_panel_anim(&mut self, now: Instant) {
        let p = self.panel_progress.value_at(now);
        let jelly_busy = if !self.panel_jelly.is_settled(0.004, 0.04) {
            let dt = self
                .panel_jelly_last
                .map_or(0.016, |prev| now.saturating_duration_since(prev).as_secs_f32())
                .clamp(0.0, 0.05);
            self.panel_jelly_last = Some(now);
            self.panel_jelly.step(dt, 360.0, 26.0, 0.004, 0.04)
        } else {
            self.panel_jelly_last = None;
            false
        };
        let alpha = panel_transition_alpha(p);
        let r = anchored_panel_rect_jelly(
            self.panel_anchor,
            self.popup_rect,
            p,
            self.panel_jelly.pos,
            self.settings.position,
        );
        window::set_layered_alpha(self.popup, alpha);
        unsafe {
            SetWindowPos(
                self.popup.0,
                std::ptr::null_mut(),
                r.left,
                r.top,
                (r.right - r.left).max(1),
                (r.bottom - r.top).max(1),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
        if self.panel_closing && self.panel_progress.is_done(now) {
            self.finish_close_panel();
            return;
        }
        if self.panel_progress.is_done(now) && !jelly_busy {
            self.panel_snapshot = None;
            self.sync_panel_edit_visibility(now);
            if self.panel_focus_pending {
                self.panel_focus_pending = false;
                if self.panel == Some(Panel::All)
                    && let Some(edit) = &self.edit
                {
                    edit.focus();
                }
            }
            pecofence_platform::paint::invalidate(self.popup);
            return;
        }
        pecofence_platform::paint::invalidate(self.popup);
    }

    pub(super) fn tick_panel_frame(&mut self, now: Instant) {
        if self.panel.is_none() && !self.panel_closing {
            self.last_panel_paint = None;
            return;
        }
        let window_anim_before = self.panel_is_animating(now);
        let (motion_dirty, motion_busy) = if !self.panel_closing {
            self.panel_motion.step(now)
        } else {
            (false, false)
        };

        let throttled = self
            .last_panel_paint
            .is_some_and(|t| now.saturating_duration_since(t) < MIN_PANEL_REDRAW_INTERVAL);

        if window_anim_before || self.panel_snapshot.is_some() || self.panel_focus_pending {
            // Blit the already-captured snapshot during the window scale-up tween so opening
            // never re-rasterizes the full panel every frame.
            self.tick_panel_anim(now);
            if self.panel.is_none() && !self.panel_closing {
                self.last_panel_paint = None;
                return;
            }
        } else if motion_dirty && (!throttled || !motion_busy) {
            self.last_panel_paint = Some(now);
            pecofence_platform::paint::invalidate(self.popup);
        }

        let still_busy = self.panel_is_animating(now) || motion_busy;
        if still_busy {
            self.request_panel_frame();
        } else {
            self.last_panel_paint = None;
        }
    }

    pub(super) fn local_panel_index(&self, index: usize) -> Option<usize> {
        let first = self.row * self.cols;
        let vis_count = self.rows * self.cols;
        if index < first || index >= first + vis_count || index >= self.filtered.len() {
            return None;
        }
        Some(index - first)
    }

    pub(super) fn panel_cell_center_dip(&self, index: usize) -> Option<(f32, f32)> {
        let local = self.local_panel_index(index)?;
        let top_dip = if self.panel == Some(Panel::All) { 92.0 } else { 55.0 };
        Some((
            12.0 + (local % self.cols) as f32 * 86.0 + 43.0,
            top_dip + (local / self.cols) as f32 * 74.0 + 34.5,
        ))
    }

    pub(super) fn sync_panel_selection(&mut self, now: Instant) {
        let animate = self.panel_animations_enabled();
        self.panel_motion.ensure_grid(self.rows, self.cols);
        let local = self.local_panel_index(self.selected);
        self.panel_motion.focus_tile(local, false, animate, now);
        if animate && self.panel_motion.is_busy() {
            self.request_panel_frame();
        }
    }

    pub(super) fn start_panel_slide(&mut self, from_dip: f32) {
        let now = Instant::now();
        let animate = self.panel_animations_enabled();
        let visible_items = self
            .filtered
            .len()
            .saturating_sub(self.row * self.cols)
            .min(self.rows * self.cols);
        self.panel_motion.trigger_cascade(
            self.rows,
            self.cols,
            visible_items,
            self.settings.position,
            false,
            animate,
            now,
        );
        self.panel_motion.trigger_slide(from_dip, animate, now);
        self.panel_motion.focus_tile(None, false, animate, now);
        if animate && self.panel_motion.is_busy() {
            self.request_panel_frame();
        }
    }

    pub(super) fn set_panel_hover(&mut self, hit: Option<usize>) {
        let now = Instant::now();
        let animate = self.panel_animations_enabled();
        let prev = self.panel_hover;
        if hit == prev {
            return;
        }
        self.panel_hover = hit;
        self.panel_motion.ensure_grid(self.rows, self.cols);
        if let Some(idx) = hit {
            self.selected = idx;
            let local = self.local_panel_index(idx);
            self.panel_motion.focus_tile(local, true, animate, now);
        } else {
            self.panel_motion.focus_tile(None, true, animate, now);
        }
        if animate && self.panel_motion.is_busy() {
            self.request_panel_frame();
        }
        pecofence_platform::paint::invalidate(self.popup);
    }

    pub(super) fn panel_header_hit(&self, x: i32, y: i32) -> HeaderButton {
        if y < 0 || y >= self.d(44) {
            return HeaderButton::None;
        }
        let w = (self.popup_rect.right - self.popup_rect.left).max(1);
        if x >= w - self.d(45) && x <= w {
            HeaderButton::Close
        } else if x >= 0 && x < self.d(45) && !self.directories.is_empty() {
            HeaderButton::Back
        } else {
            HeaderButton::None
        }
    }

    pub(super) fn set_panel_header_hover(&mut self, btn: HeaderButton) {
        if btn == self.panel_header_hover {
            return;
        }
        self.panel_header_hover = btn;
        let now = Instant::now();
        let animate = self.panel_animations_enabled();
        if self.panel_motion.set_header_hover(btn, animate, now) {
            if animate && self.panel_motion.is_busy() {
                self.request_panel_frame();
            }
            pecofence_platform::paint::invalidate(self.popup);
        }
    }

    pub(super) fn reset_panel_chrome(&mut self) {
        self.browse_generation += 1;
        self.directories.clear();
        self.dragging = false;
        self.panel_hover = None;
        self.panel_pressed = None;
        self.panel_last_mouse = None;
        self.panel_header_hover = HeaderButton::None;
        self.panel_header_pressed = HeaderButton::None;
        self.last_panel_paint = None;
        self.panel_motion.reset();
        self.panel_focus_pending = false;
    }

    pub(super) fn open_panel(&mut self, panel: Panel, focus: bool) {
        let now = Instant::now();
        let resuming_same = self.panel_closing && self.panel_last.as_ref() == Some(&panel);
        self.feedback = None;
        self.set_hover(None);
        self.move_hover(None);
        self.panel_closing = false;
        self.reset_panel_chrome();
        self.panel_last = Some(panel.clone());
        self.panel = Some(panel);
        self.directories.clear();
        self.query.clear();
        self.row = 0;
        self.selected = 0;
        if let Some(edit) = &self.edit {
            edit.set_text("");
        }
        let animate = self.panel_animations_enabled();
        let start = if resuming_same {
            self.panel_progress.value_at(now).clamp(0.0, 1.0)
        } else {
            0.0
        };
        self.panel_focus_pending = animate && focus;
        self.filter();
        self.layout_panel(Some((start, animate)));
        if !self.bar_pixels.is_empty() {
            let _ = self.paint_bar();
        }
        let now = Instant::now();
        let p0 = self.panel_progress.value_at(now);
        window::set_layered_alpha(self.popup, panel_transition_alpha(p0));
        unsafe {
            ShowWindow(
                self.popup.0,
                if focus { SW_SHOW } else { SW_SHOWNOACTIVATE },
            );
        }
        if self.panel_is_animating(now) || self.panel_motion.is_busy() {
            self.request_panel_frame();
        }
        if focus {
            window::bring_to_front(self.popup);
            if self.panel_progress.is_done(now)
                && self.panel == Some(Panel::All)
                && let Some(edit) = &self.edit
            {
                edit.focus();
            }
        }
    }

    pub(super) fn close_panel(&mut self) {
        let now = Instant::now();
        let immediate = !self.panel_animations_enabled() || !desktop::is_visible(self.popup);
        if !immediate && self.panel.is_some() && self.panel_snapshot.is_none() {
            self.capture_panel_snapshot();
        }
        self.panel = None;
        self.reset_panel_chrome();
        if immediate {
            self.finish_close_panel();
            return;
        }
        if let Some(edit) = &self.edit {
            window::hide_window(edit.hwnd());
        }
        if !self.bar_pixels.is_empty() {
            let _ = self.paint_bar();
        }
        self.panel_closing = true;
        let current = self.panel_progress.value_at(now).clamp(0.0, 1.0);
        self.panel_progress =
            Tween::new(current, 0.0, PANEL_TRANSITION_TIME, Curve::Standard, now);
        // Subtle suction stretch as the panel zips back into its Dock icon.
        self.panel_jelly.impulse(-2.8);
        self.panel_jelly_last = Some(now);
        self.request_panel_frame();
        pecofence_platform::paint::invalidate(self.popup);
    }

    pub(super) fn finish_close_panel(&mut self) {
        self.panel_closing = false;
        self.panel_last = None;
        self.panel_snapshot = None;
        self.panel_progress = Tween::at(0.0, Instant::now());
        self.panel_jelly.snap(0.0);
        self.panel_jelly_last = None;
        self.reset_panel_chrome();
        self.panel = None;
        if let Some(edit) = &self.edit {
            window::hide_window(edit.hwnd());
        }
        window::hide_window(self.popup);
        window::set_layered_alpha(self.popup, 255);
        if self.active && !self.bar_pixels.is_empty() {
            let _ = self.paint_bar();
        }
        if self.active {
            self.refresh_cover_and_visibility(false);
        }
    }

    pub(super) fn poll_work(&mut self) {
        while let Ok(result) = self.work_rx.try_recv() {
            match result {
                WorkResult::Opened(path, item, result) => {
                    self.q.push(Command::DockOpened { path, item, result })
                }
                WorkResult::Browsed(generation, path, result)
                    if self.browse_generation == generation && self.panel.is_some() =>
                {
                    match result {
                        Ok(members) => {
                            self.directories.push((path, members));
                            self.feedback = None;
                            self.selected = 0;
                            self.row = 0;
                            self.panel_hover = None;
                            self.panel_last_mouse = None;
                            self.filter();
                            self.place_panel();
                            self.start_panel_slide(56.0);
                        }
                        Err(error) => {
                            self.feedback = Some(error);
                            pecofence_platform::paint::invalidate(self.popup);
                        }
                    }
                }
                _ => (),
            }
        }
    }

    pub(super) fn activate(&mut self, index: usize) {
        let offset = index.checked_sub(self.first);
        match self.slot(index) {
            Some(Slot::App(i)) => {
                if let Some(off) = offset {
                    self.trigger_launch_bounce(off, false);
                }
                let item = self.common[i].clone();
                self.launch(item);
            }
            Some(Slot::Group(i)) => {
                if let Some(off) = offset {
                    self.trigger_launch_bounce(off, true);
                }
                self.toggle_panel(Panel::Group(self.groups[i].id));
            }
            Some(Slot::All) => {
                if let Some(off) = offset {
                    self.trigger_launch_bounce(off, true);
                }
                self.toggle_panel(Panel::All);
            }
            None => self.release_bar_cancel(),
        }
    }

    pub(super) fn toggle_panel(&mut self, panel: Panel) {
        if self.panel.as_ref() == Some(&panel) {
            self.close_panel();
        } else {
            self.open_panel(panel, true);
        }
    }

    pub(super) fn launch(&mut self, item: Member) {
        let failure_path = item.path.clone();
        let key = item.item;
        let worker = self.work_tx.clone();
        let hwnd = self.bar.0 as usize;
        process::allow_foreground_handoff();
        if let Err(e) = std::thread::Builder::new()
            .name("dock-launch".into())
            .spawn(move || {
                let _com = pecofence_platform::com::OleGuard::init();
                let result =
                    shell::shell_execute(&item.path, None, None).map_err(|e| e.to_string());
                publish_work(&worker, hwnd, WorkResult::Opened(item.path, key, result));
            })
        {
            self.q.push(Command::DockOpened {
                path: failure_path,
                item: key,
                result: Err(e.to_string()),
            });
        }
        self.smart_hide.reset_reveal();
        self.smart_hide.reveal_cooldown_until = Some(Instant::now() + LAUNCH_REVEAL_COOLDOWN);
        self.close_panel();
        if self.active && !self.panel_closing {
            self.refresh_cover_and_visibility(false);
        }
    }

    pub(super) fn activate_member(&mut self, index: usize) {
        let Some(item) = self
            .filtered
            .get(index)
            .and_then(|&i| self.members().get(i))
            .cloned()
        else {
            return;
        };
        let now = Instant::now();
        let animate = self.panel_animations_enabled();
        self.selected = index;
        let local = self.local_panel_index(index);
        let center = self.panel_cell_center_dip(index);
        self.panel_motion.launch_tile(local, center, animate, now);
        if item.folder {
            if animate && self.panel_motion.is_busy() {
                self.request_panel_frame();
            }
            self.browse_generation += 1;
            let generation = self.browse_generation;
            let worker = self.work_tx.clone();
            let hwnd = self.bar.0 as usize;
            self.feedback = Some(tr("正在读取文件夹…").into());
            pecofence_platform::paint::invalidate(self.popup);
            if let Err(e) = std::thread::Builder::new()
                .name("dock-folder".into())
                .spawn(move || {
                    let result = read_folder(&item.path).map_err(|_| tr("无法读取文件夹").into());
                    publish_work(
                        &worker,
                        hwnd,
                        WorkResult::Browsed(generation, item.path, result),
                    );
                })
            {
                self.feedback = Some(e.to_string());
            }
        } else {
            // Capture the launch ripple & bounce frame into the closing animation!
            if animate && desktop::is_visible(self.popup) {
                self.panel_motion.step(now + Duration::from_millis(24));
                self.capture_panel_snapshot();
            }
            self.launch(item);
        }
    }

    pub(super) fn grid_top(&self) -> i32 {
        self.d(if self.panel == Some(Panel::All) {
            92
        } else {
            55
        })
    }

    pub(super) fn on_grid(&self, x: i32, y: i32) -> Option<usize> {
        let x = x - self.d(12);
        let y = y - self.grid_top();
        if x < 0 || y < 0 {
            return None;
        }
        let col = (x / self.d(86)) as usize;
        let row = (y / self.d(74)) as usize;
        (col < self.cols && row < self.rows).then_some((self.row + row) * self.cols + col)
    }

    pub(super) fn key(&mut self, key: usize) {
        match key {
            27 => self.close_panel(),
            13 => self.activate_member(self.selected),
            8 if !self.directories.is_empty() => {
                self.browse_generation += 1;
                self.feedback = None;
                self.directories.pop();
                self.panel_hover = None;
                self.panel_last_mouse = None;
                self.panel_motion.selected_local = None;
                self.filter();
                self.place_panel();
                self.start_panel_slide(-56.0);
            }
            37..=40 => {
                let delta = match key {
                    37 => -1,
                    38 => -(self.cols as isize),
                    39 => 1,
                    _ => self.cols as isize,
                };
                let old_row = self.row;
                self.selected = self
                    .selected
                    .saturating_add_signed(delta)
                    .min(self.filtered.len().saturating_sub(1));
                let r = self.selected / self.cols;
                self.row = self.row.clamp(r.saturating_sub(self.rows - 1), r);
                let now = Instant::now();
                let animate = self.panel_animations_enabled();
                if self.row != old_row {
                    let shifted = self.row as isize - old_row as isize;
                    self.panel_motion
                        .trigger_scroll(shifted, -shifted.signum(), 74.0, animate, now);
                }
                self.panel_hover = None;
                self.panel_motion.hovered_local = None;
                self.sync_panel_selection(now);
                pecofence_platform::paint::invalidate(self.popup);
            }
            _ => (),
        }
    }

    pub(super) fn message(&mut self, popup: bool, hwnd: HWND, m: u32, w: usize, l: isize) -> Option<isize> {
        let x = l as i16 as i32;
        let y = (l >> 16) as i16 as i32;
        match m {
            WM_PAINT if popup => {
                self.paint_panel();
            }
            WM_DPICHANGED | WM_DISPLAYCHANGE if self.active => {
                if self.reflow().is_err() {
                    self.failed = true;
                }
            }
            WORK_DONE if !popup => self.poll_work(),
            PANEL_FRAME if popup => self.tick_panel_frame(Instant::now()),
            HOVER_FRAME if !popup => self.tick_hover(Instant::now()),
            WM_TIMER if !popup && w == TIMER && self.active => {
                self.poll_work();
                self.show_tooltip();
                if self.icons.collect() {
                    let _ = self.paint_bar();
                    // Keep the opening/closing snapshot stable. The final frame paints live icons.
                    if self.panel.is_some() && self.panel_snapshot.is_none() {
                        pecofence_platform::paint::invalidate(self.popup);
                    }
                }
                self.check_cover_fast(false);
                self.update_visibility(self.settings.smart_hide);
                self.sync_timer_cadence();
            }
            WM_MOUSEMOVE if !popup && self.active => {
                window::track_mouse_leave(hwnd);
                let hit = self.on_bar_client(x, y).filter(|&i| self.slot(i).is_some());
                if hit != self.hover {
                    self.set_hover(hit);
                    self.move_hover(hit.map(|i| i - self.first));
                }
            }
            MOUSE_LEAVE if !popup => {
                self.set_hover(None);
                self.release_bar_cancel();
                self.move_hover(None);
                if self.active && self.settings.smart_hide {
                    let force = self.last_cover.elapsed() >= Duration::from_millis(60);
                    self.check_cover_fast(force);
                    self.update_visibility(false);
                    self.sync_timer_cadence();
                }
            }
            WM_MOUSEMOVE if popup && self.panel.is_some() => {
                window::track_mouse_leave(hwnd);
                if self.panel_last_mouse == Some((x, y)) {
                    return Some(0);
                }
                self.panel_last_mouse = Some((x, y));
                let hdr = self.panel_header_hit(x, y);
                self.set_panel_header_hover(hdr);
                let hit = if hdr == HeaderButton::None {
                    self.on_grid(x, y).filter(|&i| i < self.filtered.len())
                } else {
                    None
                };
                self.set_panel_hover(hit);
            }
            MOUSE_LEAVE if popup => {
                self.panel_last_mouse = None;
                let now = Instant::now();
                let animate = self.panel_animations_enabled();
                self.panel_header_pressed = HeaderButton::None;
                self.set_panel_header_hover(HeaderButton::None);
                if self.panel_pressed.take().is_some() {
                    self.panel_motion.press_tile(None, animate, now);
                    if animate && self.panel_motion.is_busy() {
                        self.request_panel_frame();
                    }
                    pecofence_platform::paint::invalidate(self.popup);
                }
                self.set_panel_hover(None);
            }
            WM_LBUTTONDOWN if !popup && self.active => {
                if let Some(i) = self.on_bar_client(x, y).filter(|&i| self.slot(i).is_some()) {
                    self.press_bar(i - self.first);
                }
            }
            WM_LBUTTONDOWN if popup && self.panel.is_some() => {
                let now = Instant::now();
                let animate = self.panel_animations_enabled();
                let hdr = self.panel_header_hit(x, y);
                if hdr != HeaderButton::None {
                    self.panel_header_pressed = hdr;
                    pecofence_platform::paint::invalidate(self.popup);
                } else {
                    let hit = self.on_grid(x, y).filter(|&i| i < self.filtered.len());
                    if hit != self.panel_pressed {
                        self.panel_pressed = hit;
                        if let Some(idx) = hit {
                            self.selected = idx;
                            let local = self.local_panel_index(idx);
                            self.panel_motion.focus_tile(local, true, animate, now);
                            self.panel_motion.press_tile(local, animate, now);
                        } else {
                            self.panel_motion.press_tile(None, animate, now);
                        }
                        if animate && self.panel_motion.is_busy() {
                            self.request_panel_frame();
                        }
                        pecofence_platform::paint::invalidate(self.popup);
                    }
                }
            }
            WM_LBUTTONUP if !popup => {
                if let Some(i) = self.on_bar_client(x, y) {
                    self.activate(i);
                } else {
                    self.release_bar_cancel();
                }
            }
            WM_LBUTTONUP if popup => {
                let now = Instant::now();
                let animate = self.panel_animations_enabled();
                self.panel_header_pressed = HeaderButton::None;
                if self.panel_pressed.take().is_some() {
                    self.panel_motion.press_tile(None, animate, now);
                    if animate && self.panel_motion.is_busy() {
                        self.request_panel_frame();
                    }
                    pecofence_platform::paint::invalidate(self.popup);
                }
                if y < self.d(44) && x >= self.popup_rect.right - self.popup_rect.left - self.d(45)
                {
                    self.close_panel();
                } else if y < self.d(44) && x < self.d(45) && !self.directories.is_empty() {
                    self.key(8);
                } else if let Some(i) = self.on_grid(x, y) {
                    self.activate_member(i);
                }
            }
            WM_MOUSEWHEEL => {
                let delta = ((w >> 16) as i16 as i32 / 120).signum() as isize;
                if popup {
                    let old_row = self.row;
                    self.row = self.row.saturating_add_signed(-delta).min(
                        self.filtered
                            .len()
                            .div_ceil(self.cols)
                            .saturating_sub(self.rows),
                    );
                    let shifted = self.row as isize - old_row as isize;
                    let now = Instant::now();
                    let animate = self.panel_animations_enabled();
                    self.panel_last_mouse = None;
                    self.panel_motion
                        .trigger_scroll(shifted, delta, 74.0, animate, now);
                    if shifted != 0 {
                        let first = self.row * self.cols;
                        let last = (first + self.rows * self.cols)
                            .min(self.filtered.len())
                            .saturating_sub(1);
                        if !self.filtered.is_empty() && (self.selected < first || self.selected > last)
                        {
                            self.selected = self.selected.clamp(first, last);
                        }
                        self.sync_panel_selection(now);
                    }
                    if animate && self.panel_motion.is_busy() {
                        self.request_panel_frame();
                    }
                    pecofence_platform::paint::invalidate(self.popup);
                } else {
                    let old_first = self.first;
                    self.first = self
                        .first
                        .saturating_add_signed(-delta)
                        .min(self.slots().saturating_sub(self.visible));
                    let shifted = self.first as isize - old_first as isize;
                    self.scroll_bar(shifted, delta);
                }
            }
            WM_COMMAND if popup && (w >> 16) as u32 == EN_CHANGE => {
                self.query = self.edit.as_ref().map(|e| e.text()).unwrap_or_default();
                self.row = 0;
                self.selected = 0;
                self.panel_hover = None;
                self.panel_last_mouse = None;
                self.filter();
                self.place_panel();
                let now = Instant::now();
                let animate = self.panel_animations_enabled();
                if animate {
                    let visible_items = self
                        .filtered
                        .len()
                        .saturating_sub(self.row * self.cols)
                        .min(self.rows * self.cols);
                    self.panel_motion.trigger_cascade(
                        self.rows,
                        self.cols,
                        visible_items,
                        self.settings.position,
                        true,
                        true,
                        now,
                    );
                    self.sync_panel_selection(now);
                    if self.panel_motion.is_busy() {
                        self.request_panel_frame();
                    }
                }
            }
            WM_CTLCOLOREDIT if popup => return self.edit.as_ref().map(|e| e.ctl_color(w)),
            WM_KEYDOWN | SEARCH_KEY if popup => self.key(w),
            WM_ACTIVATE
                if popup
                    && w & 0xffff == WA_INACTIVE as usize
                    && l != self.bar.0 as isize
                    && !self.dragging
                    && !self.item_menu_open =>
            {
                self.close_panel()
            }
            WM_CLOSE => {
                if popup {
                    self.close_panel();
                } else {
                    self.failed = true;
                    window::hide_window(self.bar);
                }
            }
            WM_DESTROY if !popup => {
                if self.shell_hook_msg.take().is_some() {
                    desktop::deregister_shell_hook(hwnd);
                }
            }
            m if !popup && self.active && self.shell_hook_msg == Some(m) => {
                if matches!(
                    w,
                    desktop::HSHELL_RUDEAPPACTIVATED
                        | desktop::HSHELL_WINDOWACTIVATED
                        | desktop::HSHELL_WINDOWCREATED
                        | desktop::HSHELL_WINDOWDESTROYED
                ) {
                    self.check_cover_fast(true);
                    if self.fullscreen {
                        self.smart_hide.reset_reveal();
                    }
                    self.update_visibility(false);
                    self.sync_timer_cadence();
                }
            }
            _ => return None,
        }
        Some(0)
    }
}

pub(super) fn read_folder(path: &Path) -> std::io::Result<Vec<Member>> {
    let mut items: Vec<_> = std::fs::read_dir(path)?
        .filter_map(std::result::Result::ok)
        .filter_map(|entry| {
            let p = entry.path();
            let folder = entry.file_type().ok()?.is_dir();
            Some(Member {
                item: None,
                path: p,
                title: entry.file_name().to_string_lossy().into_owned(),
                folder,
                usage: 0,
                last: 0,
            })
        })
        .collect();
    items.sort_by_cached_key(|m| (!m.folder, m.title.to_lowercase()));
    Ok(items)
}

struct DockTarget {
    view: Rc<RefCell<View>>,
    popup: bool,
    paths: Vec<PathBuf>,
}

impl DockTarget {
    fn new(view: Rc<RefCell<View>>, popup: bool) -> Self {
        Self {
            view,
            popup,
            paths: Vec::new(),
        }
    }

    fn target(&self, view: &mut View, point: DragPoint) -> Option<(FenceId, Option<PathBuf>)> {
        if !view.active {
            return None;
        }
        let id = if self.popup {
            match view.panel {
                Some(Panel::Group(id)) if view.directories.is_empty() => id,
                _ => return None,
            }
        } else {
            let b = view.bar_rect;
            let bar_slot = view.on_bar(point.x - b.left, point.y - b.top)?;
            let Slot::Group(index) = view.slot(bar_slot)? else {
                return None;
            };
            if bar_slot >= view.first {
                view.move_hover(Some(bar_slot - view.first));
            }
            let id = view.groups.get(index)?.id;
            if view.panel != Some(Panel::Group(id)) || !view.directories.is_empty() {
                view.open_panel(Panel::Group(id), false);
            }
            id
        };
        view.groups
            .iter()
            .find(|g| g.id == id)
            .map(|g| (id, g.destination.clone()))
    }

    fn effect(&self, keys: u32, allowed: u32, dest: Option<&Path>) -> DropEffect {
        if self.paths.is_empty() {
            return DropEffect::None;
        }
        let local = self
            .paths
            .iter()
            .all(|p| dragdrop::same_volume(dragdrop::volume_of(p).as_deref(), dest));
        dragdrop::resolve(dragdrop::modifier_effect(keys, local), allowed)
    }
}

impl DropHandler for DockTarget {
    fn drag_enter(
        &mut self,
        data: &IDataObject,
        keys: u32,
        pt: DragPoint,
        allowed: u32,
    ) -> DropEffect {
        self.paths = dragdrop::hdrop_paths(data);
        self.drag_over(keys, pt, allowed)
    }
    fn drag_over(&mut self, keys: u32, pt: DragPoint, allowed: u32) -> DropEffect {
        if self.paths.is_empty() {
            return DropEffect::None;
        }
        let Ok(mut v) = self.view.try_borrow_mut() else {
            return DropEffect::None;
        };
        v.dragging = true;
        self.target(&mut v, pt).map_or(DropEffect::None, |(_, d)| {
            self.effect(keys, allowed, d.as_deref())
        })
    }
    fn drag_leave(&mut self) {
        self.paths.clear();
        if let Ok(mut v) = self.view.try_borrow_mut() {
            v.dragging = false;
        }
    }
    fn drop(&mut self, data: &IDataObject, keys: u32, pt: DragPoint, allowed: u32) -> DropEffect {
        self.paths = dragdrop::hdrop_paths(data);
        let Ok(mut v) = self.view.try_borrow_mut() else {
            return DropEffect::None;
        };
        v.dragging = false;
        let Some((to, dest)) = self.target(&mut v, pt) else {
            return DropEffect::None;
        };
        let effect = self.effect(keys, allowed, dest.as_deref());
        let mode = match effect {
            DropEffect::Move => TransferMode::Move,
            DropEffect::Copy => TransferMode::Copy,
            DropEffect::Link => TransferMode::Link,
            _ => return DropEffect::None,
        };
        v.q.push(Command::ExternalDrop {
            paths: std::mem::take(&mut self.paths),
            to,
            mode,
        });
        effect
    }
}


#[cfg(test)]
mod tests {
    // Both windowed tests register the same process-wide Dock classes.
    static DOCK_WINDOWS: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn all_and_group_finish_opening_after_a_delayed_frame() {
        let _windows = DOCK_WINDOWS.lock().unwrap_or_else(|err| err.into_inner());
        let _ole = pecofence_platform::com::OleGuard::init().unwrap();
        let dock = DesktopDock::with_stack(CommandQueue::new(), Rc::new(RenderStack::new().unwrap())).unwrap();
        let group = FenceId::new_v4();
        let folder = std::env::temp_dir();
        let members = (0..120).map(|i| Member {
            item: None, path: folder.join(format!("cleardesk-test-{i}.lnk")),
            title: format!("Test {i}"), folder: false, usage: 0, last: 0,
        }).collect();
        dock.update(DockSettings::default(), vec![Group {
            id: group, title: "其他".into(), destination: None, common: false, members,
        }], ThemeMode::Light);
        dock.resume().unwrap();
        let mut view = dock.view.borrow_mut();
        assert_eq!(view.common.len(), 8);
        for i in 0..8 {
            assert_eq!(view.slot(i), Some(Slot::App(i)));
        }
        for material in [DockMaterial::Acrylic, DockMaterial::Light, DockMaterial::Dark, DockMaterial::Transparent] {
            view.settings.material = material;
            let pixels = view.render_bar().unwrap();
            let overhang = view.bar_overhang();
            let stride = view.bar_rect.right - view.bar_rect.left + overhang.left + overhang.right;
            let x = overhang.left + view.pad;
            let y = overhang.top + (view.bar_rect.bottom - view.bar_rect.top) / 2;
            assert!(pixels[((y * stride + x) * 4 + 3) as usize] <= 1, "opaque Dock background for {material:?}");
        }
        let work = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };
        let (bar, shown, cell, pad, pitch) = bar_layout(work, 96, &DockSettings::default(), 14);
        let previous = (6 + 5 + 1) * 60 + 16;
        assert!((bar.right - bar.left - previous * 3 / 2).abs() < shown as i32);
        assert_eq!((shown, cell, pad), (14, 60, 8));
        assert!(pitch > cell);
        for i in view.first..view.first + view.visible {
            let r = view.slot_rect(i).unwrap();
            let x = (r.left + r.right) / 2 - view.bar_rect.left;
            let y = (r.top + r.bottom) / 2 - view.bar_rect.top;
            assert_eq!(view.on_bar(x, y), Some(i));
        }
        for panel in [Panel::All, Panel::Group(group)] {
            let start = Instant::now();
            view.open_panel(panel.clone(), false);
            eprintln!("{panel:?} open returned in {:?}", start.elapsed());
            assert_eq!(view.filtered.len(), 120);
            let snapshot = view.panel_snapshot.as_ref().map(|(_, _, px)| px.as_ptr());
            let bar = view.bar;
            view.message(false, bar, WM_TIMER, TIMER, 0);
            assert_eq!(snapshot, view.panel_snapshot.as_ref().map(|(_, _, px)| px.as_ptr()));
            // A busy UI may receive its next frame after the tween has already expired.
            view.panel_jelly.snap(0.0);
            view.tick_panel_frame(Instant::now() + Duration::from_secs(1));
            assert!(view.panel_snapshot.is_none());
            assert_eq!(view.panel.as_ref(), Some(&panel));
            view.finish_close_panel();
        }
    }

    use super::*;

    #[test]
    fn hovered_icon_lifts_and_leaves_its_resting_position_clear() {
        let _windows = DOCK_WINDOWS.lock().unwrap_or_else(|err| err.into_inner());
        let _ole = pecofence_platform::com::OleGuard::init().unwrap();
        let dock = DesktopDock::with_stack(CommandQueue::new(), Rc::new(RenderStack::new().unwrap())).unwrap();
        let view = &mut *dock.view.borrow_mut();
        // An empty group draws one opaque dash, independent of installed apps and icon artwork.
        view.groups.push(Group { id: FenceId::new_v4(), title: String::new(), destination: None, common: false, members: vec![] });
        let work = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };
        (view.bar_rect, view.visible, view.step, view.pad, view.pitch) = bar_layout(work, view.dpi, &view.settings, view.slots());
        let overhang = view.bar_overhang();
        let stride = view.bar_rect.right - view.bar_rect.left + overhang.left + overhang.right;
        let x = overhang.left + view.slot_icon_start(COMMON_APP_SLOTS) + view.step / 2;
        let rest_y = overhang.top + view.pad + view.step / 2;
        let alpha_at = |pixels: &[u8], y: i32| pixels[((y * stride + x) * 4 + 3) as usize];
        assert!(alpha_at(&view.render_bar().unwrap(), rest_y) > 200);

        let start = Instant::now();
        view.jelly.set_hover(Some(COMMON_APP_SLOTS), view.visible, start);
        for frame in 1..=120 {
            view.jelly.step(start + Duration::from_millis(frame * 8));
            if frame == 8 || frame == 120 {
                let pixels = view.render_bar().unwrap();
                assert!((0..rest_y - 3).any(|y| alpha_at(&pixels, y) > 200), "icon did not lift");
                let alpha = alpha_at(&pixels, rest_y);
                assert!(alpha <= 1, "hover painted the background at frame {frame}: alpha {alpha}");
            }
        }
        let launch_t = start + Duration::from_millis(121 * 8);
        view.jelly.trigger_launch(COMMON_APP_SLOTS, view.visible, false, launch_t);
        view.jelly.step(launch_t + Duration::from_millis(40));
        let launch_pixels = view.render_bar().unwrap();
        let launch_alpha = alpha_at(&launch_pixels, rest_y);
        assert!(launch_alpha <= 1, "click launch painted background glow/ring: alpha {launch_alpha}");
    }

    #[test]
    fn all_four_edges_fit_work_area_and_use_only_the_edge_to_reveal() {
        let work = RECT {
            left: -860,
            top: -440,
            right: 0,
            bottom: 0,
        };
        for position in [
            DockPosition::Bottom,
            DockPosition::Top,
            DockPosition::Left,
            DockPosition::Right,
        ] {
            let settings = DockSettings {
                position,
                icon_size: 80,
                ..DockSettings::default()
            };
            let (bar, shown, _, _, _) = bar_layout(work, 144, &settings, 100);
            assert!(shown > 0 && shown < 100);
            assert!(
                bar.left >= work.left
                    && bar.right <= work.right
                    && bar.top >= work.top
                    && bar.bottom <= work.bottom
            );
            let (x, y) = match position {
                DockPosition::Bottom => (bar.left + 2, work.bottom - 1),
                DockPosition::Top => (bar.left + 2, work.top),
                DockPosition::Left => (work.left, bar.top + 2),
                DockPosition::Right => (work.right - 1, bar.top + 2),
            };
            assert!(hot_edge(position, work, bar, x, y));
            assert!(!hot_edge(
                position,
                work,
                bar,
                (work.left + work.right) / 2,
                (work.top + work.bottom) / 2
            ));
        }
    }


    #[test]
    fn smart_hide_resets_reveal_retracts_promptly_and_honors_launch_cooldown() {
        let full = RECT { left: 0, top: 0, right: 2560, bottom: 1440 };
        let bar = RECT { left: 900, top: 1350, right: 1600, bottom: 1400 };
        let t0 = Instant::now();
        let make = |covered, cursor: (i32, i32), button_down, now| SmartHideInput {
            active: true,
            covered,
            allow_edge: true,
            keep_open: false,
            button_down,
            edge: DockPosition::Bottom,
            full,
            bar,
            cursor: POINT { x: cursor.0, y: cursor.1 },
            leave_margin: 24,
            now,
        };
        let mut state = SmartHideState::default();
        // Dragging on the hot edge must not reveal the dock.
        assert!(!step_smart_hide(&mut state, make(true, (1200, 1439), true, t0)));
        assert!(!step_smart_hide(&mut state, make(true, (1200, 1439), true, t0 + Duration::from_millis(300))));
        // Dwell on the hot edge without mouse button reveals after 190ms.
        assert!(!step_smart_hide(&mut state, make(true, (1200, 1439), false, t0)));
        assert!(step_smart_hide(&mut state, make(true, (1200, 1439), false, t0 + EDGE_REVEAL_DELAY)));
        // Crossing the taskbar bridge stays open briefly, then retracts if cursor rests there.
        let t1 = t0 + Duration::from_millis(250);
        assert!(step_smart_hide(&mut state, make(true, (1200, 1415), false, t1)));
        assert!(!step_smart_hide(&mut state, make(true, (1200, 1415), false, t1 + TASKBAR_BRIDGE_DELAY)));
        // Re-reveal, move > leave_margin away into app -> retracts immediately.
        assert!(!step_smart_hide(&mut state, make(true, (1200, 1439), false, t1 + Duration::from_millis(400))));
        assert!(step_smart_hide(&mut state, make(true, (1200, 1439), false, t1 + Duration::from_millis(600))));
        assert!(!step_smart_hide(&mut state, make(true, (1200, 1300), false, t1 + Duration::from_millis(610))));
        // Uncovered desktop clears stale revealed state so returning to a covered app hides immediately.
        state.revealed = true;
        assert!(step_smart_hide(&mut state, make(false, (1200, 1370), false, t1 + Duration::from_millis(700))));
        assert!(!state.revealed);
        assert!(!step_smart_hide(&mut state, make(true, (1200, 1370), false, t1 + Duration::from_millis(710))));
        // Launch cooldown blocks re-reveal even if cursor stays on the hot edge.
        let t2 = t1 + Duration::from_millis(800);
        state.reveal_cooldown_until = Some(t2 + LAUNCH_REVEAL_COOLDOWN);
        assert!(!step_smart_hide(&mut state, make(true, (1200, 1439), false, t2 + Duration::from_millis(300))));
        assert!(!step_smart_hide(&mut state, make(true, (1200, 1439), false, t2 + LAUNCH_REVEAL_COOLDOWN)));
        assert!(step_smart_hide(&mut state, make(true, (1200, 1439), false, t2 + LAUNCH_REVEAL_COOLDOWN + EDGE_REVEAL_DELAY)));

        // Fullscreen or game cursor capture (allow_edge = false) must never reveal the Dock,
        // even if the hidden OS cursor rests on the bottom edge far longer than EDGE_REVEAL_DELAY.
        let mut game_state = SmartHideState::default();
        let make_blocked = |cursor: (i32, i32), now| SmartHideInput {
            allow_edge: false,
            ..make(true, cursor, false, now)
        };
        assert!(!step_smart_hide(&mut game_state, make_blocked((1200, 1439), t2)));
        assert!(!step_smart_hide(&mut game_state, make_blocked((1200, 1439), t2 + Duration::from_secs(2))));
        assert!(game_state.edge_since.is_none());
    }

    #[test]
    fn window_cover_ignores_hairline_overlap_and_handles_taskbar_classes() {
        let full = RECT { left: 0, top: 0, right: 2560, bottom: 1440 };
        let bar = RECT { left: 900, top: 1360, right: 1600, bottom: 1440 };
        // 3 px shadow graze does not cover the dock.
        assert!(!window_covers_dock(RECT { left: 0, top: 0, right: 2496, bottom: 1363 }, bar, full));
        // Real overlap > 4 px covers the dock.
        assert!(window_covers_dock(RECT { left: 0, top: 0, right: 2496, bottom: 1380 }, bar, full));
        // Taskbar is not treated as desktop foreground, yet is ignored as a covering window.
        assert!(!is_desktop_class("Shell_TrayWnd"));
        assert!(is_ignored_cover_class("Shell_TrayWnd"));
        assert!(is_desktop_class("Progman"));
    }

    #[test]
    fn dock_jelly_springs_overshoot_double_hop_and_settle_to_idle() {
        let mut s = Spring::default();
        s.set_target(1.0);
        let mut peak = 0.0f32;
        let mut settled = false;
        for _ in 0..120 {
            let moving = s.step(1.0 / 120.0, 380.0, 17.0, 0.001, 0.008);
            peak = peak.max(s.pos);
            if !moving {
                settled = true;
                break;
            }
        }
        assert!(peak > 1.15 && peak < 1.35, "expected Q-elastic overshoot, got {peak}");
        assert!(settled, "spring must converge so idle CPU stays 0%");
        assert_eq!(s.pos, 1.0);
        assert_eq!(s.vel, 0.0);

        let mut jelly = DockJelly::default();
        let mut now = Instant::now();
        let dt = Duration::from_micros(8_333);

        // Hover enters slot 2: immediately pops up with hop + overshoot + directional tilt + neighbor parting + pill expansion!
        assert!(jelly.set_hover(Some(2), 6, now));
        let mut max_scale = 0.0f32;
        let mut max_hover_hop = 0.0f32;
        let mut max_tilt = 0.0f32;
        for _ in 0..110 {
            now += dt;
            jelly.step(now);
            max_scale = max_scale.max(jelly.slots[2].scale.pos);
            max_hover_hop = max_hover_hop.max(jelly.slots[2].hop);
            max_tilt = max_tilt.max(jelly.slots[2].tilt.pos.abs());
        }
        assert!(max_scale > 1.25, "hovered slot should dramatically overshoot, got {max_scale}");
        assert!(max_hover_hop > 8.0, "hover alone must pop icon upward, got {max_hover_hop}");
        assert!(max_tilt > 4.0, "hover should give playful tilt sway, got {max_tilt}");
        assert!(jelly.slots[1].nudge_x.pos < -10.0 && jelly.slots[3].nudge_x.pos > 10.0);
        assert!(jelly.bar_expand.pos > 10.0, "glass pill should expand outward on hover");
        assert!(jelly.engaged, "hovered dock remains engaged at settled magnification");

        // Press squishes both icon and pill toward screen edge.
        assert!(jelly.press(2, 6, now));
        for _ in 0..24 {
            now += dt;
            jelly.step(now);
        }
        assert!(jelly.slots[2].squash.pos < -0.15, "pressed icon should squish deeply flat");
        assert!(jelly.bar_squash.pos < -0.45, "pressed pill should compress");
        assert!(jelly.bar_recoil.pos > 1.0, "pressed dock should dip toward edge");

        // Release triggers 3-hop celebratory super-bounce + neighbor shockwave (no glow rings).
        assert!(jelly.trigger_launch(2, 6, false, now));
        let mut max_hop = 0.0f32;
        let mut saw_first_bounce = false;
        let mut min_after_peak = f32::MAX;
        let mut second_hop_peak = 0.0f32;
        let mut max_neighbor_hop = 0.0f32;
        for _ in 0..120 {
            now += dt;
            jelly.step(now);
            let h = jelly.slots[2].hop;
            max_hop = max_hop.max(h);
            max_neighbor_hop = max_neighbor_hop.max(jelly.slots[1].hop);
            if !saw_first_bounce && jelly.slots[2].hop_bounces <= 1 {
                saw_first_bounce = true;
            }
            if saw_first_bounce {
                min_after_peak = min_after_peak.min(h);
                second_hop_peak = second_hop_peak.max(h);
            }
        }
        assert!(max_hop > 16.0, "primary launch super-hop too small: {max_hop}");
        assert!(saw_first_bounce, "expected floor impact to consume bounce");
        assert!(min_after_peak < 1.5, "expected bounce valley near floor, got {min_after_peak}");
        assert!(second_hop_peak > 3.5, "expected elastic second hop, got {second_hop_peak}");
        assert!(max_neighbor_hop > 2.5, "neighbors should catch sympathetic ripple hop");

        // Smart-hide reveal spring overshoots past 0.0 and settles cleanly.
        jelly.trigger_reveal(1.0, now);
        let mut min_reveal = 1.0f32;
        for _ in 0..140 {
            now += dt;
            jelly.step(now);
            min_reveal = min_reveal.min(jelly.reveal_slide.pos);
        }
        assert!(min_reveal < -0.05, "reveal should overshoot off edge, got {min_reveal}");
        assert!(!jelly.reveal_spring_active);
        assert_eq!(jelly.reveal_slide.pos, 0.0);

        // Over-scroll rubber-band displaces bar_scroll and bounces back cleanly to 0% idle.
        jelly.trigger_scroll(0, 1, 60.0, 6, now);
        let mut max_scroll = 0.0f32;
        let mut settled_idle = false;
        for _ in 0..240 {
            now += dt;
            let (_, _, busy) = jelly.step(now);
            max_scroll = max_scroll.max(jelly.bar_scroll.pos.abs());
            if !busy {
                settled_idle = true;
                break;
            }
        }
        assert!(max_scroll > 3.0, "rubber-band scroll should visibly flex");
        assert!(settled_idle, "all jelly springs must settle cleanly");
        assert!(!jelly.engaged, "unhovered settled dock disengages to exact resting geometry");
    }

    #[test]
    fn jelly_geometry_matches_rest_and_stays_in_bounds_on_all_four_edges() {
        let step = 60.0;
        let px = 48.0;
        let pad = 8.0;
        let head = 48.0;
        let side = 22.0;
        let rest_slot = TileJelly::default();
        for edge in [
            DockPosition::Bottom,
            DockPosition::Top,
            DockPosition::Left,
            DockPosition::Right,
        ] {
            let (ox, oy, bw, bh) = match edge {
                DockPosition::Bottom => (side, head, 376.0, 86.0),
                DockPosition::Top => (side, 0.0, 376.0, 86.0),
                DockPosition::Left => (0.0, side, 76.0, 376.0),
                DockPosition::Right => (head, side, 76.0, 376.0),
            };
            let (cw, ch) = if vertical(edge) {
                (bw + head, bh + side * 2.0)
            } else {
                (bw + side * 2.0, bh + head)
            };
            let (sx, sy) = if vertical(edge) {
                (ox + pad, oy + pad + step)
            } else {
                (ox + pad + step, oy + pad)
            };
            // Resting pill & icon match exact baseline geometry.
            let pill_rest = jelly_pill_rect(ox, oy, bw, bh, cw, ch, 13.0, edge, 0.0, 0.0, 1.0);
            assert!((pill_rest.rect.left - (ox + 0.7)).abs() < 1e-4);
            assert!((pill_rest.rect.top - (oy + 0.7)).abs() < 1e-4);
            assert!((pill_rest.rect.width() - (bw - 1.4)).abs() < 1e-4);
            assert!((pill_rest.rect.height() - (bh - 1.4)).abs() < 1e-4);

            // Hovered pill expands cleanly into the transparent overhang without clipping!
            let pill_exp = jelly_pill_rect(ox, oy, bw, bh, cw, ch, 13.0, edge, 0.2, 13.0, 1.0);
            if vertical(edge) {
                assert!(pill_exp.rect.height() > bh, "vertical pill should expand lengthwise");
            } else {
                assert!(pill_exp.rect.width() > bw, "horizontal pill should expand lengthwise");
            }

            let (r_rest, elev) =
                jelly_icon_rect(sx, sy, step, px, cw, ch, edge, 1.0, &rest_slot, 0.0, 0.0, false);
            let base = bar_icon_bounds(sx, sy, step, px);
            assert_eq!(elev, 0.0);
            assert!((r_rest.left - base.left).abs() < 1e-3);
            assert!((r_rest.top - base.top).abs() < 1e-3);
            assert!((r_rest.width() - base.width()).abs() < 1e-3);
            assert!((r_rest.height() - base.height()).abs() < 1e-3);

            // Exaggerated hover jump leaps cleanly out above the glass pill without clipping canvas!
            let mut active_slot = TileJelly::default();
            active_slot.scale.pos = 1.25;
            active_slot.squash.pos = 0.22;
            active_slot.hop = 12.0;
            let (r_hop, hop_elev) =
                jelly_icon_rect(sx, sy, step, px, cw, ch, edge, 1.0, &active_slot, 0.0, 0.5, false);
            assert!(hop_elev > 28.0, "hover jump should elevate strongly: {hop_elev}");
            match edge {
                DockPosition::Bottom => {
                    assert!(r_hop.top < oy, "bottom dock hover must leap ABOVE the glass pill");
                    assert!(r_hop.top >= 1.99 && r_hop.bottom <= ch - 1.99);
                    assert!(r_hop.height() > r_hop.width());
                }
                DockPosition::Top => {
                    assert!(r_hop.bottom > oy + bh, "top dock hover must leap BELOW the glass pill");
                    assert!(r_hop.top >= 1.99 && r_hop.bottom <= ch - 1.99);
                    assert!(r_hop.height() > r_hop.width());
                }
                DockPosition::Left => {
                    assert!(r_hop.right > ox + bw, "left dock hover must leap OUT of the glass pill");
                    assert!(r_hop.left >= 1.99 && r_hop.right <= cw - 1.99);
                    assert!(r_hop.width() > r_hop.height());
                }
                DockPosition::Right => {
                    assert!(r_hop.left < ox, "right dock hover must leap OUT of the glass pill");
                    assert!(r_hop.left >= 1.99 && r_hop.right <= cw - 1.99);
                    assert!(r_hop.width() > r_hop.height());
                }
            }

            // Pressed squish widens along main axis and flattens along cross axis.
            let mut press_slot = TileJelly::default();
            press_slot.scale.pos = 0.65;
            press_slot.squash.pos = -0.24;
            let (r_press, _) =
                jelly_icon_rect(sx, sy, step, px, cw, ch, edge, 1.0, &press_slot, 0.0, -0.8, true);
            if vertical(edge) {
                assert!(r_press.height() > r_press.width());
            } else {
                assert!(r_press.width() > r_press.height());
            }
            let pill_squish = jelly_pill_rect(ox, oy, bw, bh, cw, ch, 13.0, edge, -0.8, 0.0, 1.0);
            assert!(pill_squish.radius_x < 13.0);
            if vertical(edge) {
                assert!(pill_squish.rect.width() < bw - 1.4);
            } else {
                assert!(pill_squish.rect.height() < bh - 1.4);
            }
        }
    }

    #[test]
    fn panel_motion_cascades_on_open_glides_tiles_and_settles_idle() {
        let mut pm = PanelMotion::default();
        let mut now = Instant::now();
        let dt = Duration::from_micros(8_333);

        // 1. Opening cascade radiates from Dock anchor side with sheen + overshoot.
        pm.trigger_cascade(3, 5, 15, DockPosition::Bottom, false, true, now);
        assert!(pm.sheen_active);
        assert!(pm.tiles[12].entrance_delay < pm.tiles[0].entrance_delay);
        pm.focus_tile(Some(0), false, true, now);

        let mut max_ent = 0.0f32;
        let mut saw_sheen_done = false;
        for _ in 0..140 {
            now += dt;
            pm.step(now);
            max_ent = max_ent.max(pm.tiles[12].entrance.pos);
            if !pm.sheen_active {
                saw_sheen_done = true;
            }
        }
        assert!(max_ent > 1.06, "tile entrance should spring-overshoot past 1.0, got {max_ent}");
        assert!(saw_sheen_done, "diagonal glass sheen must finish cleanly");

        // 2. Moving focus from tile 0 -> tile 7 triggers hop + overshoot + tilt + neighbor nudge.
        pm.focus_tile(Some(7), true, true, now);
        let mut max_hop = 0.0f32;
        let mut max_scale = 0.0f32;
        let mut max_tilt = 0.0f32;
        let mut max_neighbor_nudge = 0.0f32;
        for _ in 0..90 {
            now += dt;
            pm.step(now);
            max_hop = max_hop.max(pm.tiles[7].hop);
            max_scale = max_scale.max(pm.tiles[7].scale.pos);
            max_tilt = max_tilt.max(pm.tiles[7].tilt.pos.abs());
            max_neighbor_nudge = max_neighbor_nudge.max(pm.tiles[6].nudge_x.pos.abs());
        }
        assert!(max_hop > 3.5, "selecting/hovering item must pop icon upward, got {max_hop}");
        assert!(max_scale > 1.15, "selected tile should overshoot, got {max_scale}");
        assert!(max_tilt > 2.5, "selecting item should give playful tilt sway, got {max_tilt}");
        assert!(max_neighbor_nudge > 1.5, "adjacent tiles should nudge sympathetically, got {max_neighbor_nudge}");

        // 3. Press squishes tile; launch emits expanding ripple + super-hop.
        pm.press_tile(Some(7), true, now);
        for _ in 0..20 {
            now += dt;
            pm.step(now);
        }
        assert!(pm.tiles[7].squash.pos < -0.15, "pressed tile should squish");

        pm.launch_tile(Some(7), Some((227.0, 163.5)), true, now);
        assert!(pm.ripples.iter().any(|r| r.active), "launch must emit accent ripple");
        let mut launch_hop = 0.0f32;
        for _ in 0..60 {
            now += dt;
            pm.step(now);
            launch_hop = launch_hop.max(pm.tiles[7].hop);
        }
        assert!(launch_hop > 6.5, "launch should pop item brightly, got {launch_hop}");

        // 4. Wheel rubber-band scroll & header hover animate and settle cleanly to 0% idle.
        pm.trigger_scroll(0, 1, 74.0, true, now);
        assert!(pm.set_header_hover(HeaderButton::Close, true, now));
        assert!(pm.set_header_hover(HeaderButton::None, true, now));
        pm.focus_tile(None, true, true, now);

        let mut max_scroll = 0.0f32;
        let mut settled_idle = false;
        for _ in 0..260 {
            now += dt;
            let (_, busy) = pm.step(now);
            max_scroll = max_scroll.max(pm.scroll_y.pos.abs());
            if !busy {
                settled_idle = true;
                break;
            }
        }
        assert!(max_scroll > 2.5, "wheel rubber-band scroll should flex visibly");
        assert!(settled_idle, "all panel springs must converge for 0% idle CPU");
        assert!(!pm.is_busy());
        assert!(!pm.engaged);
    }
}
