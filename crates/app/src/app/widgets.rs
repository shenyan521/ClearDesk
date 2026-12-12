//! App-level lifecycle, visibility/overlap/maximize mediation, context menus, and persistence
//! for desktop widgets.

use super::*;
use crate::commands::WM_APP_WIDGET_DATA;
use crate::widgets::{WidgetPainter, WidgetTelemetryService, WidgetTelemetrySnapshot, WidgetWindow};
use pecofence_core::geometry::{self, PxRect};
use pecofence_core::widgets::{
    DesktopWidget, WidgetId, WidgetKind, WidgetVisibility, clamp_widget_rect,
    evaluate_widget_visibility, find_free_spot,
};
use pecofence_platform::hid_battery::BATTERY_IDLE_TIMEOUT_MS;

const CMD_WIDGET_REFRESH: u32 = 1;
const CMD_WIDGET_LOCK: u32 = 2;
const CMD_WIDGET_MOVE_FREE: u32 = 3;
const CMD_WIDGET_SETTINGS: u32 = 4;
const CMD_WIDGET_DELETE: u32 = 5;
const CMD_WIDGET_FIELD_BASE: u32 = 20;

#[derive(Default)]
pub(super) struct WidgetsRuntime {
    class: Option<WindowClass>,
    painter: Option<WidgetPainter>,
    windows: HashMap<WidgetId, WidgetWindow>,
    visibilities: HashMap<WidgetId, WidgetVisibility>,
    telemetry: Option<WidgetTelemetryService>,
    snapshot: Rc<WidgetTelemetrySnapshot>,
    applied_seq: u64,
    paused: bool,
    _device_notify: Option<pecofence_platform::hid_battery::DeviceNotifyGuard>,
    was_input_idle: bool,
}

impl WidgetsRuntime {
    pub(super) fn battery(&self) -> &pecofence_platform::hid_battery::BatterySnapshot {
        &self.snapshot.battery
    }
    pub(super) fn first_visible_hwnd(&self) -> Option<HWND> {
        self.windows
            .values()
            .find(|w| w.is_visible())
            .map(WidgetWindow::hwnd)
    }

    pub(super) fn trim_idle(&self) {
        for window in self.windows.values() {
            if !window.is_visible() {
                window.trim_idle();
            }
        }
    }
}

impl App {
    fn ensure_widgets_runtime(&mut self) -> bool {
        if self.widgets.class.is_none() {
            match WidgetWindow::register_class() {
                Ok(cls) => self.widgets.class = Some(cls),
                Err(e) => {
                    tracing::warn!(error = %e, "widget window class registration failed");
                    return false;
                }
            }
        }
        if self.widgets.painter.is_none() {
            match WidgetPainter::with_stack(self.ctx.stack.clone()) {
                Ok(p) => self.widgets.painter = Some(p),
                Err(e) => {
                    tracing::warn!(error = %e, "widget painter init failed");
                    return false;
                }
            }
        }
        if self.widgets.telemetry.is_none() {
            self.widgets.telemetry = Some(WidgetTelemetryService::start(
                self.control.hwnd(),
                WM_APP_WIDGET_DATA,
            ));
        }
        if self.widgets._device_notify.is_none() {
            self.widgets._device_notify =
                pecofence_platform::hid_battery::register_device_notifications(self.control.hwnd());
        }
        window::set_coalescable_timer(self.control.hwnd(), TIMER_WIDGET_OCCLUSION, 3_000, 1_000);
        true
    }

    pub(super) fn init_widgets(&mut self) {
        self.state.config.settings.widgets.normalize();
        if !self.battery_enabled() {
            self.widgets.paused = true;
            return;
        }
        if !self.ensure_widgets_runtime() {
            return;
        }
        self.sync_widgets();
    }

    pub(super) fn shutdown_widgets(&mut self) {
        window::kill_timer(self.control.hwnd(), TIMER_WIDGET_OCCLUSION);
        window::kill_timer(self.control.hwnd(), TIMER_WIDGET_DATA_RETRY);
        window::kill_timer(self.control.hwnd(), TIMER_WIDGET_DEVICE_CHANGE);
        window::kill_timer(self.control.hwnd(), TIMER_WIDGET_DEVICE_FOLLOWUP);
        self.widgets._device_notify = None;
        if let Some(mut telemetry) = self.widgets.telemetry.take() {
            telemetry.shutdown();
        }
        self.widgets.painter = None;
        self.widgets.applied_seq = 0;
        self.widgets.snapshot = Default::default();
        if let Some(a) = self.anchor.borrow_mut().as_mut() {
            for w in self.widgets.windows.values() {
                a.unregister_widget(w.hwnd());
            }
        }
        self.widgets.windows.clear();
        self.widgets.visibilities.clear();
    }

    /// Reconciles live widget windows against `self.state.config.widgets` and updates their
    /// visibility, fence-overlap hiding, maximized-window pause, and background polling demand.
    pub(super) fn sync_widgets(&mut self) {
        if !self.battery_enabled() {
            self.shutdown_widgets();
            self.widgets.paused = true;
            return;
        }
        if !self.ensure_widgets_runtime() {
            return;
        }
        let Some(class) = self.widgets.class.as_ref() else {
            return;
        };
        let Some(painter) = self.widgets.painter.as_ref() else {
            return;
        };

        let saved: Vec<_> = self.state.config.widgets.iter().filter(|w| w.kind == WidgetKind::Battery24g).cloned().collect();
        let wanted_ids: HashSet<WidgetId> = saved.iter().map(|w| w.id).collect();

        // Remove windows for deleted widgets.
        let gone: Vec<WidgetId> = self
            .widgets
            .windows
            .keys()
            .copied()
            .filter(|id| !wanted_ids.contains(id))
            .collect();
        for id in gone {
            if let Some(win) = self.widgets.windows.remove(&id) {
                if let Some(a) = self.anchor.borrow_mut().as_mut() {
                    a.unregister_widget(win.hwnd());
                }
                win.set_visible(false);
            }
            self.widgets.visibilities.remove(&id);
        }

        let theme = *self.ctx.theme.borrow();
        let global_opacity = self.state.config.settings.widgets.opacity;

        for cfg in &saved {
            let Some(wa) = geometry::resolve_work_area(&cfg.geometry, &self.state.work_areas) else {
                continue;
            };
            let px = clamp_widget_rect(cfg.kind, geometry::denormalize(&cfg.geometry, wa), wa);
            let rect = RECT {
                left: px.left,
                top: px.top,
                right: px.right,
                bottom: px.bottom,
            };
            let opacity = cfg.opacity.unwrap_or(global_opacity);
            let weather = cfg.weather_config(&self.state.config.settings.widgets);
            if let Some(win) = self.widgets.windows.get(&cfg.id) {
                win.set_rect(rect);
                win.set_locked(cfg.locked);
                win.set_content(weather, &cfg.content);
                win.set_visuals(theme, opacity);
            } else {
                match WidgetWindow::create(
                    class,
                    cfg.id,
                    cfg.kind,
                    rect,
                    cfg.locked,
                    theme,
                    opacity,
                    self.widgets.snapshot.clone(),
                    painter.for_window(self.ctx.stack.clone(), cfg.content.clone()),
                    self.ctx.behavior.clone(),
                    weather,
                    self.queue.clone(),
                ) {
                    Ok(win) => {
                        self.widgets.windows.insert(cfg.id, win);
                    }
                    Err(e) => {
                        tracing::warn!(kind = ?cfg.kind, error = %e, "failed to create widget window");
                    }
                }
            }
        }

        self.sync_widget_visibility();
    }

    fn visible_fence_px_rects(&self) -> Vec<PxRect> {
        if self.state.config.settings.desktop_dock_mode {
            return Vec::new();
        }
        let fences_hidden = self
            .anchor
            .borrow()
            .as_ref()
            .is_some_and(|a| a.fences_hidden());
        if fences_hidden {
            return Vec::new();
        }
        self.fences
            .values()
            .map(|w| {
                let r = w.rect();
                PxRect {
                    left: r.left,
                    top: r.top,
                    right: r.right,
                    bottom: r.bottom,
                }
            })
            .filter(|r| r.width() > 0 && r.height() > 0)
            .collect()
    }

    /// Re-evaluates:
    /// 1. Fullscreen application occlusion (always hides widgets on fullscreen monitors so they
    ///    can never overlay games, videos, or F11 windows),
    /// 2. Dock mode visibility (`show_in_dock_mode`),
    /// 3. Original fence priority (`hide_on_fence_overlap`: overlapping widgets temporarily hide),
    /// 4. Maximized occlusion (`pause_when_maximized`: pause telemetry when covered,
    ///    resume immediately upon returning to desktop).
    pub(super) fn sync_widget_visibility(&mut self) {
        // Safety net: if a telemetry update arrived while the UI was busy and retry has not fired
        // yet, apply it immediately before updating visibility.
        if self
            .widgets
            .telemetry
            .as_ref()
            .is_some_and(|t| t.published_seq() != self.widgets.applied_seq)
        {
            self.on_widget_data();
        }

        if !self.battery_enabled() {
            self.widgets.visibilities.clear();
            self.widgets.paused = true;
            if let Some(t) = &self.widgets.telemetry {
                t.configure(true);
            }
            return;
        }

        let settings = self.state.config.settings.widgets.clone();
        let dock_mode = self.state.config.settings.desktop_dock_mode;
        let visible_fences = self.visible_fence_px_rects();
        let (mut show_desktop_active, host_hwnd) = self
            .anchor
            .borrow()
            .as_ref()
            .map(|a| (a.is_show_desktop_active(), a.host().map(|h| h.host)))
            .unwrap_or((false, None));

        let own_pid = std::process::id();
        let mut occlusion_by_mon: HashMap<String, desktop::MonitorOcclusion> = HashMap::new();
        let mut any_fullscreen = false;
        let foreign_rects = if settings.enabled {
            let mon_rects: Vec<(RECT, RECT)> = self
                .state
                .work_areas
                .iter()
                .map(|wa| {
                    (
                        RECT {
                            left: wa.left,
                            top: wa.top,
                            right: wa.right,
                            bottom: wa.bottom,
                        },
                        RECT {
                            left: wa.mon_left,
                            top: wa.mon_top,
                            right: wa.mon_right,
                            bottom: wa.mon_bottom,
                        },
                    )
                })
                .collect();
            let (occs, rects) = desktop::collect_widget_occlusion(
                &mon_rects,
                own_pid,
                host_hwnd,
                !show_desktop_active,
            );
            for (wa, occ) in self.state.work_areas.iter().zip(occs) {
                if occ.fullscreen {
                    any_fullscreen = true;
                }
                occlusion_by_mon.insert(wa.device_path.clone(), occ);
            }
            rects
        } else {
            Vec::new()
        };
        if any_fullscreen && show_desktop_active {
            if let Some(a) = self.anchor.borrow_mut().as_mut() {
                a.end_show_desktop_for_fullscreen();
                show_desktop_active = a.is_show_desktop_active();
            }
        }

        let mut active_kinds: HashSet<WidgetKind> = HashSet::new();
        let mut anchor_dirty = false;
        let mut vis_changed = false;
        let mut any_resumed = false;

        for cfg in &self.state.config.widgets {
            let Some(win) = self.widgets.windows.get(&cfg.id) else {
                continue;
            };
            let wr = win.rect();
            let px = PxRect {
                left: wr.left,
                top: wr.top,
                right: wr.right,
                bottom: wr.bottom,
            };
            let mon_id = geometry::resolve_work_area(&cfg.geometry, &self.state.work_areas)
                .map(|w| w.device_path.as_str())
                .unwrap_or("");
            let occ = occlusion_by_mon.get(mon_id).copied().unwrap_or_default();
            let rect_covered = !show_desktop_active
                && foreign_rects
                    .iter()
                    .any(|&cover| desktop::rect_covered_by(wr, cover));
            let mon_max = !show_desktop_active && (occ.maximized || rect_covered);
            let mon_fs = occ.fullscreen;
            let vis = evaluate_widget_visibility(
                &settings,
                dock_mode,
                px,
                &visible_fences,
                mon_max,
                mon_fs,
            );
            let prev_vis = self.widgets.visibilities.insert(cfg.id, vis);
            if prev_vis != Some(vis) {
                vis_changed = true;
            }

            let want_show = vis.should_show_window();
            let was_shown = win.is_visible();
            if want_show != was_shown {
                anchor_dirty = true;
                if want_show {
                    if let Some(a) = self.anchor.borrow_mut().as_mut() {
                        a.prepare_widget_for_show(win.hwnd());
                        a.register_widget(win.hwnd());
                    }
                    win.update_data(&self.widgets.snapshot);
                    win.set_visible(true);
                } else {
                    win.set_visible(false);
                    if let Some(a) = self.anchor.borrow_mut().as_mut() {
                        a.unregister_widget(win.hwnd());
                    }
                }
            } else if want_show {
                // Ensure visible widgets stay registered with the anchor.
                if let Some(a) = self.anchor.borrow_mut().as_mut() {
                    a.register_widget(win.hwnd());
                }
            }

            if vis.should_poll() {
                active_kinds.insert(cfg.kind);
                if prev_vis.is_some_and(|pv| !pv.should_poll()) {
                    any_resumed = true;
                    // Refresh displayed snapshot immediately upon returning to visible desktop.
                    win.update_data(&self.widgets.snapshot);
                } else if prev_vis.is_none() {
                    win.update_data(&self.widgets.snapshot);
                }
            }
        }

        if anchor_dirty {
            if let Some(a) = self.anchor.borrow_mut().as_mut() {
                a.reanchor("widgets visibility updated");
            }
        }

        let paused = active_kinds.is_empty();
        if self.widgets.paused != paused {
            tracing::debug!(
                paused,
                active = active_kinds.len(),
                dock_mode,
                any_fullscreen,
                "widget telemetry pause state changed"
            );
            self.widgets.paused = paused;
        }
        if let Some(t) = &self.widgets.telemetry {
            t.configure(paused);
            if any_resumed && !paused {
                t.wake_for_resume();
            }
        }
        if vis_changed && self.settings.is_some() {
            self.push_settings_state();
        }
    }

    pub(super) fn on_widget_data(&mut self) {
        let Some(t) = &self.widgets.telemetry else {
            return;
        };
        if t.published_seq() == self.widgets.applied_seq { return; }
        let (seq, snap) = t.take_snapshot();
        self.widgets.applied_seq = seq;
        self.widgets.snapshot = Rc::new(snap);
        // Always update every window's cached snapshot; hidden windows store it without painting
        // and render fresh telemetry immediately once shown again.
        for win in self.widgets.windows.values() {
            win.update_data(&self.widgets.snapshot);
        }
    }

    pub(super) fn refresh_widget_visuals(&mut self) {
        let theme = *self.ctx.theme.borrow();
        let global_opacity = self.state.config.settings.widgets.opacity;
        for cfg in &self.state.config.widgets {
            if let Some(win) = self.widgets.windows.get(&cfg.id) {
                win.set_visuals(theme, cfg.opacity.unwrap_or(global_opacity));
            }
        }
    }

    /// Creates a widget inside the screen rectangle `rect` (used by desktop marquee "划放").
    pub(super) fn create_widget_at(&mut self, kind: WidgetKind, rect: RECT) -> Option<WidgetId> {
        let cx = (rect.left + rect.right) / 2;
        let cy = (rect.top + rect.bottom) / 2;
        let wa = self
            .state
            .work_areas
            .iter()
            .find(|w| cx >= w.left && cx < w.right && cy >= w.top && cy < w.bottom)
            .or_else(|| self.state.work_areas.first())?
            .clone();
        let raw = PxRect {
            left: rect.left,
            top: rect.top,
            right: rect.right,
            bottom: rect.bottom,
        };
        let clamped = clamp_widget_rect(kind, raw, &wa);
        let geo = geometry::normalize(clamped, &wa);
        let widget = DesktopWidget::new(kind, geo);
        let id = widget.id;
        if !self.state.config.settings.widgets.enabled {
            self.state.config.settings.widgets.enabled = true;
        }
        self.state.config.widgets.push(widget);
        self.state.mark_dirty();
        self.sync_widgets();
        self.schedule_save();
        self.push_settings_state();
        Some(id)
    }

    /// Creates a widget at a clean non-overlapping spot near `(x, y)` (used by tray),
    /// or automatically on the first open desktop area when `preferred` is `None` (used by Settings).
    pub(super) fn create_widget_near(&mut self, kind: WidgetKind, x: i32, y: i32) -> Option<WidgetId> {
        self.create_widget_with_hint(kind, Some((x, y)))
    }

    pub(super) fn create_widget_auto(&mut self, kind: WidgetKind) -> Option<WidgetId> {
        self.create_widget_with_hint(kind, None)
    }

    /// Toggles a widget kind on/off from Settings: clicking once displays it on the desktop
    /// (in an open non-overlapping spot); clicking again removes it. Returns `true` if now shown.
    pub(super) fn toggle_widget_kind(&mut self, kind: WidgetKind) -> bool {
        let existing: Vec<WidgetId> = self
            .state
            .config
            .widgets
            .iter()
            .filter(|w| w.kind == kind)
            .map(|w| w.id)
            .collect();
        if !existing.is_empty() {
            self.state.config.widgets.retain(|w| w.kind != kind);
            self.state.mark_dirty();
            self.sync_widgets();
            self.schedule_save();
            self.push_settings_state();
            false
        } else {
            self.create_widget_auto(kind).is_some()
        }
    }

    fn create_widget_with_hint(
        &mut self,
        kind: WidgetKind,
        preferred: Option<(i32, i32)>,
    ) -> Option<WidgetId> {
        let wa = preferred
            .and_then(|(x, y)| {
                self.state
                    .work_areas
                    .iter()
                    .find(|w| x >= w.left && x < w.right && y >= w.top && y < w.bottom)
            })
            .or_else(|| self.state.work_areas.first())?
            .clone();
        let scale = wa.scale();
        let (dw, dh) = kind.default_size_dip();
        let w_px = (dw * scale).round() as i32;
        let h_px = (dh * scale).round() as i32;
        let mut occupied = self.visible_fence_px_rects();
        for win in self.widgets.windows.values() {
            if win.is_visible() {
                let r = win.rect();
                occupied.push(PxRect {
                    left: r.left,
                    top: r.top,
                    right: r.right,
                    bottom: r.bottom,
                });
            }
        }
        let spot = find_free_spot(&wa, w_px, h_px, preferred, &occupied);
        self.create_widget_at(
            kind,
            RECT {
                left: spot.left,
                top: spot.top,
                right: spot.right,
                bottom: spot.bottom,
            },
        )
    }

    pub(super) fn on_widget_bounds_changed(&mut self, id: WidgetId, rect: RECT) {
        let cx = (rect.left + rect.right) / 2;
        let cy = (rect.top + rect.bottom) / 2;
        let Some(wa) = self
            .state
            .work_areas
            .iter()
            .find(|w| cx >= w.left && cx < w.right && cy >= w.top && cy < w.bottom)
            .or_else(|| self.state.work_areas.first())
            .cloned()
        else {
            return;
        };
        let px = PxRect {
            left: rect.left,
            top: rect.top,
            right: rect.right,
            bottom: rect.bottom,
        };
        if let Some(w) = self.state.config.widgets.iter_mut().find(|w| w.id == id) {
            let clamped = clamp_widget_rect(w.kind, px, &wa);
            w.geometry = geometry::normalize(clamped, &wa);
            self.state.mark_dirty();
        }
        self.sync_widget_visibility();
        self.schedule_save();
        self.push_settings_state();
    }

    pub(super) fn delete_widget(&mut self, id: WidgetId) {
        let before = self.state.config.widgets.len();
        self.state.config.widgets.retain(|w| w.id != id);
        if self.state.config.widgets.len() != before {
            self.state.mark_dirty();
            self.sync_widgets();
            self.schedule_save();
            self.push_settings_state();
        }
    }

    pub(super) fn toggle_widget_lock(&mut self, id: WidgetId) {
        if let Some(w) = self.state.config.widgets.iter_mut().find(|w| w.id == id) {
            w.locked = !w.locked;
            let locked = w.locked;
            self.state.mark_dirty();
            if let Some(win) = self.widgets.windows.get(&id) {
                win.set_locked(locked);
            }
            self.schedule_save();
            self.push_settings_state();
        }
    }

    pub(super) fn move_widget_to_free_spot(&mut self, id: WidgetId) {
        let Some(cfg) = self.state.config.widgets.iter().find(|w| w.id == id).cloned() else {
            return;
        };
        let Some(wa) = geometry::resolve_work_area(&cfg.geometry, &self.state.work_areas).cloned()
        else {
            return;
        };
        let cur = geometry::denormalize(&cfg.geometry, &wa);
        let mut occupied = self.visible_fence_px_rects();
        for (other_id, win) in &self.widgets.windows {
            if *other_id != id && win.is_visible() {
                let r = win.rect();
                occupied.push(PxRect {
                    left: r.left,
                    top: r.top,
                    right: r.right,
                    bottom: r.bottom,
                });
            }
        }
        let spot = find_free_spot(&wa, cur.width(), cur.height(), None, &occupied);
        let geo = geometry::normalize(spot, &wa);
        if let Some(w) = self.state.config.widgets.iter_mut().find(|w| w.id == id) {
            w.geometry = geo;
            self.state.mark_dirty();
        }
        self.sync_widgets();
        self.schedule_save();
        self.push_settings_state();
    }

    fn battery_enabled(&self) -> bool {
        self.state.config.settings.widgets.enabled && self.state.config.widgets.iter().any(|w| w.kind == WidgetKind::Battery24g)
    }

    pub(super) fn widget_refresh_now(&mut self) {
        if let Some(t) = &self.widgets.telemetry {
            t.request_refresh_now();
        }
    }


    pub(super) fn on_widget_device_change(&mut self, followup: bool) {
        let has_battery_widget = self.state.config.settings.widgets.enabled
            && self
                .state
                .config
                .widgets
                .iter()
                .any(|w| w.kind == WidgetKind::Battery24g);
        if !has_battery_widget {
            return;
        }
        if let Some(t) = &self.widgets.telemetry {
            t.notify_device_change();
        }
        // Classic Bluetooth HFP (`DEVPKEY_Bluetooth_Battery`) and USB charging state often
        // publish 1.5–2.5s after initial device arrival; schedule one follow-up pass.
        if !followup {
            window::set_timer(self.control.hwnd(), TIMER_WIDGET_DEVICE_FOLLOWUP, 2_500);
        }
    }

    /// Refreshes batteries when input resumes after the battery reader's idle pause.
    pub(super) fn check_widget_input_wake(&mut self) {
        let Some(idle_ms) = pecofence_platform::hid_battery::last_input_idle_ms() else {
            return;
        };
        if idle_ms >= BATTERY_IDLE_TIMEOUT_MS {
            self.widgets.was_input_idle = true;
        } else if self.widgets.was_input_idle && idle_ms < 5_000 {
            self.widgets.was_input_idle = false;
            if !self.widgets.paused
                && let Some(t) = &self.widgets.telemetry
            {
                t.wake_battery_now();
            }
        }
    }

    pub(super) fn show_widget_menu(&mut self, id: WidgetId, x: i32, y: i32) {
        let Some(cfg) = self.state.config.widgets.iter().find(|w| w.id == id).cloned() else {
            return;
        };
        let owner = self
            .widgets
            .windows
            .get(&id)
            .map(WidgetWindow::hwnd)
            .unwrap_or_else(|| self.control.hwnd());
        let menu = PopupMenu::new();
        let fields = cfg.kind.display_fields();
        let content_menu = PopupMenu::new();
        for (index, &(field, title)) in fields.iter().enumerate() {
            content_menu.item(CMD_WIDGET_FIELD_BASE + index as u32, title, cfg.content.shows(field), false);
        }
        menu.submenu("显示内容", content_menu).icon('\u{E8A1}');
        menu.item(CMD_WIDGET_REFRESH, "立即刷新数据", false, false)
            .icon('\u{E72C}')
            .item(
                CMD_WIDGET_LOCK,
                if cfg.locked { "解锁位置与大小" } else { "锁定位置与大小" },
                false,
                false,
            )
            .icon(if cfg.locked { '\u{E785}' } else { '\u{E72E}' })
            .item(CMD_WIDGET_MOVE_FREE, "自动移至空白位置", false, cfg.locked)
            .icon('\u{E759}')
            .item(CMD_WIDGET_SETTINGS, "此小组件的设置…", false, false)
            .icon('\u{E713}')
            .separator()
            .item(CMD_WIDGET_DELETE, "删除此小组件", false, false)
            .icon('\u{E74D}');

        self.state.save_if_dirty();
        match menu.show_context(owner, x, y) {
            CMD_WIDGET_REFRESH => self.widget_refresh_now(),
            CMD_WIDGET_LOCK => self.toggle_widget_lock(id),
            CMD_WIDGET_MOVE_FREE => self.move_widget_to_free_spot(id),
            CMD_WIDGET_SETTINGS => {
                self.open_settings();
                self.push_settings_state();
                if let Some(host) = &self.settings {
                    host.post(crate::settings_host::HostMessage::EditWidget(id));
                }
            }
            CMD_WIDGET_DELETE => self.delete_widget(id),
            cmd if cmd >= CMD_WIDGET_FIELD_BASE => {
                if let Some(&(field, _)) = fields.get((cmd - CMD_WIDGET_FIELD_BASE) as usize)
                    && let Some(widget) = self.state.config.widgets.iter_mut().find(|w| w.id == id)
                {
                    widget.content.toggle(field);
                    if let Some(window) = self.widgets.windows.get(&id) {
                        window.set_content(widget.weather_config(&self.state.config.settings.widgets), &widget.content);
                    }
                    self.state.mark_dirty();
                    self.sync_widget_visibility();
                    self.schedule_save();
                    self.push_settings_state();
                }
            }
            _ => {}
        }
    }

    pub(super) fn open_widget_settings(&mut self) {
        self.open_settings();
        if let Some(h) = &self.settings {
            h.post(crate::settings_host::HostMessage::ShowWidgets);
        }
    }

    pub(super) fn widgets_view_state(&self) -> Vec<crate::settings_host::WidgetViewState> {
        self.state
            .config
            .widgets
            .iter()
            .filter(|w| w.kind == WidgetKind::Battery24g)
            .map(|w| {
                let vis = self
                    .widgets
                    .visibilities
                    .get(&w.id)
                    .copied()
                    .unwrap_or(WidgetVisibility::HiddenDisabled);
                crate::settings_host::WidgetViewState {
                    id: w.id.to_string(),
                    kind: w.kind.as_str(),
                    title: w.kind.title(),
                    locked: w.locked,
                    opacity: w.opacity,
                    weather: w.weather.clone(),
                    content: w.content.clone(),
                    status: vis.status_label(),
                    overlapping_fence: vis == WidgetVisibility::HiddenByFenceOverlap,
                    visible: vis == WidgetVisibility::Visible,
                }
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::super::ipc::patch_settings_path;
    use pecofence_core::Settings;
    use serde_json::json;

    #[test]
    fn settings_patch_enforces_widget_poll_interval_and_opacity_bounds() {
        let base = Settings::default();
        let ok = patch_settings_path(&base, "widgets.pollIntervalSecs", json!(8)).unwrap();
        assert_eq!(ok.widgets.poll_interval_secs, 8);
        assert!(patch_settings_path(&base, "widgets.pollIntervalSecs", json!(4)).is_err());
        assert!(patch_settings_path(&base, "widgets.pollIntervalSecs", json!(11)).is_err());

        let ok_op = patch_settings_path(&base, "widgets.opacity", json!(60)).unwrap();
        assert_eq!(ok_op.widgets.opacity, 60);
        assert!(patch_settings_path(&base, "widgets.opacity", json!(10)).is_err());
        assert!(patch_settings_path(&base, "widgets.opacity", json!(120)).is_err());
    }
}
