//! Desktop shell window discovery and z-order anchoring (plan §5.1 / §5.2).
//!
//! Two separate decisions, per the review:
//! * **OS generation** — detected once by capability, never by window shape.
//! * **Icon host** — the top-level window that owns `SHELLDLL_DefView`; re-resolved on every
//!   anchor / show-desktop check because Explorer restructures it at runtime on ≤23H2.

use crate::bindings::*;
use crate::wide::{from_wide, to_wide};
use windows_core::{PCSTR, PCWSTR, PWSTR, Result};

pub use crate::bindings::HWND as RawHwnd;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Generation {
    /// Windows 11 24H2+ : `SHELLDLL_DefView` lives permanently under `Progman`.
    Modern,
    /// ≤ 23H2 : Explorer moves DefView into a top-level `WorkerW` when the desktop is raised.
    Legacy,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostKind {
    /// 24H2+: host is Progman (always).
    Progman,
    /// Legacy, right after logon: DefView still under Progman; expect a WorkerW takeover later.
    ProgmanNotYetRaised,
    /// Legacy, raised: a top-level WorkerW contains DefView.
    WorkerW,
    /// Fallback: root ancestor of the FolderView list view.
    ListViewRoot,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IconHost {
    pub host: HWND,
    pub def_view: HWND,
    pub kind: HostKind,
}

/// Windows build number via `RtlGetVersion` (not subject to manifest lies).
pub fn os_build() -> u32 {
    let mut info = OSVERSIONINFOW {
        dwOSVersionInfoSize: size_of::<OSVERSIONINFOW>() as u32,
        ..Default::default()
    };
    // SAFETY: out-pointer to a properly sized local.
    unsafe {
        let _ = RtlGetVersion(&mut info);
    }
    info.dwBuildNumber
}

pub fn shell_window() -> HWND {
    // SAFETY: plain FFI call.
    unsafe { GetShellWindow() }
}

pub fn class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 128];
    // SAFETY: buffer length is passed; result is NUL-terminated within it.
    let len = unsafe { GetClassNameW(hwnd, PWSTR(buf.as_mut_ptr()), buf.len() as i32) };
    from_wide(&buf[..len.max(0) as usize])
}

/// Inspects a window's class name on the stack when ASCII (no heap `String` allocation).
fn with_class_name<R>(hwnd: HWND, f: impl FnOnce(&str) -> R) -> R {
    let mut wbuf = [0u16; 128];
    // SAFETY: buffer length is passed; result is NUL-terminated within it.
    let len = unsafe { GetClassNameW(hwnd, PWSTR(wbuf.as_mut_ptr()), wbuf.len() as i32) };
    let slice = &wbuf[..len.max(0) as usize];
    let mut ascii = [0u8; 128];
    if slice.iter().all(|&c| c < 0x80) {
        for (dst, &src) in ascii.iter_mut().zip(slice) {
            *dst = src as u8;
        }
        // SAFETY: every byte is < 0x80, so strictly valid UTF-8.
        let s = unsafe { core::str::from_utf8_unchecked(&ascii[..slice.len()]) };
        f(s)
    } else {
        f(&from_wide(slice))
    }
}

pub fn window_pid(hwnd: HWND) -> u32 {
    let mut pid = 0u32;
    // SAFETY: out-pointer to a local.
    unsafe {
        let _ = GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    pid
}

pub fn ex_style(hwnd: HWND) -> u32 {
    // SAFETY: plain FFI call.
    unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 }
}

pub fn window_style(hwnd: HWND) -> u32 {
    // SAFETY: plain FFI call.
    unsafe { GetWindowLongW(hwnd, GWL_STYLE) as u32 }
}

fn is_fully_transparent_layered(hwnd: HWND, ex: u32) -> bool {
    if (ex & WS_EX_LAYERED as u32) == 0 {
        return false;
    }
    windows_core::link!("user32.dll" "system" fn GetLayeredWindowAttributes(
        hwnd: HWND,
        cr_key: *mut u32,
        b_alpha: *mut u8,
        dw_flags: *mut u32,
    ) -> i32);
    const LWA_ALPHA: u32 = 0x0000_0002;
    let mut alpha = 255u8;
    let mut flags = 0u32;
    // SAFETY: out-pointers to stack locals.
    let ok = unsafe {
        GetLayeredWindowAttributes(hwnd, std::ptr::null_mut(), &mut alpha, &mut flags)
    };
    ok != 0 && (flags & LWA_ALPHA) != 0 && alpha == 0
}

/// True when Windows shell reports an active Direct3D/Vulkan exclusive fullscreen or
/// presentation-mode session (`QUNS_RUNNING_D3D_FULL_SCREEN` or `QUNS_PRESENTATION_MODE`).
pub fn is_d3d_or_presentation_fullscreen() -> bool {
    windows_core::link!("shell32.dll" "system" fn SHQueryUserNotificationState(
        state: *mut u32,
    ) -> windows_core::HRESULT);
    const QUNS_RUNNING_D3D_FULL_SCREEN: u32 = 3;
    const QUNS_PRESENTATION_MODE: u32 = 4;
    let mut state = 0u32;
    // SAFETY: out-pointer to a stack local.
    let hr = unsafe { SHQueryUserNotificationState(&mut state) };
    hr.is_ok() && matches!(state, QUNS_RUNNING_D3D_FULL_SCREEN | QUNS_PRESENTATION_MODE)
}

/// True when Windows reports that the OS mouse cursor is hidden (`ShowCursor(FALSE)`), suppressed,
/// or cleared (`SetCursor(NULL)`), as used by 3D/FPS games with centered crosshairs and Raw Input.
/// Returns `false` when `GetCursorInfo` fails (e.g. non-interactive desktop or lock screen).
pub fn is_cursor_hidden() -> bool {
    #[repr(C)]
    struct CursorInfo {
        cb_size: u32,
        flags: u32,
        h_cursor: *mut core::ffi::c_void,
        pt_screen_pos: POINT,
    }
    windows_core::link!("user32.dll" "system" fn GetCursorInfo(pci: *mut CursorInfo) -> i32);
    const CURSOR_SHOWING: u32 = 0x0000_0001;
    let mut info = CursorInfo {
        cb_size: size_of::<CursorInfo>() as u32,
        flags: 0,
        h_cursor: core::ptr::null_mut(),
        pt_screen_pos: POINT::default(),
    };
    // SAFETY: properly sized stack struct passed to GetCursorInfo.
    let ok = unsafe { GetCursorInfo(&mut info) };
    ok != 0 && ((info.flags & CURSOR_SHOWING) == 0 || info.h_cursor.is_null())
}

fn cursor_clip_is_restricted(clip: RECT, virtual_screen: RECT) -> bool {
    let cw = clip.right - clip.left;
    let ch = clip.bottom - clip.top;
    let vw = virtual_screen.right - virtual_screen.left;
    let vh = virtual_screen.bottom - virtual_screen.top;
    if cw <= 0 || ch <= 0 || vw <= 0 || vh <= 0 {
        return false;
    }
    clip.left > virtual_screen.left + 2
        || clip.top > virtual_screen.top + 2
        || clip.right < virtual_screen.right - 2
        || clip.bottom < virtual_screen.bottom - 2
}

/// True when an application (such as a windowed or multi-monitor game) has confined the mouse
/// cursor via `ClipCursor` to a region strictly smaller than the virtual desktop.
pub fn is_cursor_clipped() -> bool {
    windows_core::link!("user32.dll" "system" fn GetClipCursor(rect: *mut RECT) -> i32);
    let mut clip = RECT::default();
    // SAFETY: stack-local RECT out pointer.
    if unsafe { GetClipCursor(&mut clip) } == 0 {
        return false;
    }
    const SM_XVIRTUALSCREEN: i32 = 76;
    const SM_YVIRTUALSCREEN: i32 = 77;
    const SM_CXVIRTUALSCREEN: i32 = 78;
    const SM_CYVIRTUALSCREEN: i32 = 79;
    // SAFETY: plain GetSystemMetrics queries.
    let (vx, vy, vw, vh) = unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    };
    cursor_clip_is_restricted(
        clip,
        RECT {
            left: vx,
            top: vy,
            right: vx + vw,
            bottom: vy + vh,
        },
    )
}

pub const HSHELL_WINDOWCREATED: usize = 1;
pub const HSHELL_WINDOWDESTROYED: usize = 2;
pub const HSHELL_WINDOWACTIVATED: usize = 4;
pub const HSHELL_RUDEAPPACTIVATED: usize = 0x8004;

/// Registers `hwnd` to receive Explorer's `SHELLHOOK` messages (`HSHELL_RUDEAPPACTIVATED`,
/// `HSHELL_WINDOWACTIVATED`, etc.) so fullscreen transitions arrive with 0ms polling delay.
pub fn register_shell_hook(hwnd: HWND) -> Option<u32> {
    windows_core::link!("user32.dll" "system" fn RegisterShellHookWindow(hwnd: HWND) -> i32);
    let msg_name = to_wide("SHELLHOOK");
    // SAFETY: NUL-terminated UTF-16 message name and valid window handle.
    let msg = unsafe { RegisterWindowMessageW(PCWSTR(msg_name.as_ptr())) };
    if msg == 0 {
        return None;
    }
    let ok = unsafe { RegisterShellHookWindow(hwnd) };
    (ok != 0).then_some(msg)
}

/// Unregisters a window previously passed to [`register_shell_hook`].
pub fn deregister_shell_hook(hwnd: HWND) {
    windows_core::link!("user32.dll" "system" fn DeregisterShellHookWindow(hwnd: HWND) -> i32);
    if !hwnd.0.is_null() {
        // SAFETY: valid window handle previously registered via RegisterShellHookWindow.
        unsafe {
            let _ = DeregisterShellHookWindow(hwnd);
        }
    }
}

pub fn is_visible(hwnd: HWND) -> bool {
    // SAFETY: plain FFI call.
    unsafe { IsWindowVisible(hwnd).as_bool() }
}

pub fn is_iconic(hwnd: HWND) -> bool {
    // SAFETY: plain FFI call.
    unsafe { IsIconic(hwnd).as_bool() }
}

pub fn is_zoomed(hwnd: HWND) -> bool {
    windows_core::link!("user32.dll" "system" fn IsZoomed(hwnd: HWND) -> i32);
    // SAFETY: plain FFI call.
    unsafe { IsZoomed(hwnd) != 0 }
}

fn is_ignored_maximize_class(class: &str) -> bool {
    matches!(
        class,
        "Progman"
            | "WorkerW"
            | "SHELLDLL_DefView"
            | "SysListView32"
            | "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
            | "NotifyIconOverflowWindow"
            | "TopLevelWindowForOverflowXamlIsland"
            | "XamlExplorerHostIslandWindow"
            | "Windows.UI.Core.CoreWindow"
            | "Shell_InputSwitchTopLevelWindow"
            | "ForegroundStaging"
            | "ApplicationManager_DesktopShellWindow"
            | "EdgeUiInputTopWndClass"
            | "EdgeUiInputWndClass"
    ) || class.starts_with("ClearDesk.")
}

/// Occlusion state of one monitor by foreign application windows above the desktop host.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MonitorOcclusion {
    /// A maximized, borderless-fullscreen, or near-full-screen window covers this monitor.
    pub maximized: bool,
    /// A true fullscreen application (exclusive D3D/Vulkan, borderless fullscreen, video/browser
    /// F11 fullscreen, or presentation mode) covers this monitor's full bounds.
    pub fullscreen: bool,
}

fn covers_full_rect(rect: RECT, mon_full: RECT) -> bool {
    rect.left <= mon_full.left + 2
        && rect.top <= mon_full.top + 2
        && rect.right >= mon_full.right - 2
        && rect.bottom >= mon_full.bottom - 2
}

/// Pure geometric & style classifier for whether a foreign window maximizes over or fullscreens
/// on a monitor.
pub fn classify_window_occlusion(
    frame_rect: RECT,
    raw_rect: RECT,
    mon_work: RECT,
    mon_full: RECT,
    zoomed: bool,
    topmost: bool,
    style: u32,
) -> MonitorOcclusion {
    let work_w = (mon_work.right - mon_work.left).max(1);
    let work_h = (mon_work.bottom - mon_work.top).max(1);
    let full_w = (mon_full.right - mon_full.left).max(1);
    let full_h = (mon_full.bottom - mon_full.top).max(1);

    let covers_full =
        covers_full_rect(frame_rect, mon_full) || covers_full_rect(raw_rect, mon_full);
    let has_taskbar_strip = mon_work != mon_full;
    let has_standard_caption = (style & WS_CAPTION as u32) == WS_CAPTION as u32;
    let fullscreen = covers_full && (has_taskbar_strip || !zoomed || !has_standard_caption || topmost);
    if fullscreen {
        return MonitorOcclusion {
            maximized: true,
            fullscreen: true,
        };
    }

    let ox = (frame_rect.right.min(mon_work.right) - frame_rect.left.max(mon_work.left)).max(0);
    let oy = (frame_rect.bottom.min(mon_work.bottom) - frame_rect.top.max(mon_work.top)).max(0);
    if ox == 0 || oy == 0 {
        return MonitorOcclusion::default();
    }
    if zoomed && ox * 2 >= work_w && oy * 2 >= work_h {
        return MonitorOcclusion {
            maximized: true,
            fullscreen: false,
        };
    }
    let full_ox =
        (frame_rect.right.min(mon_full.right) - frame_rect.left.max(mon_full.left)).max(0);
    let full_oy =
        (frame_rect.bottom.min(mon_full.bottom) - frame_rect.top.max(mon_full.top)).max(0);
    let maximized = (ox * 10 >= work_w * 9 && oy * 10 >= work_h * 9)
        || (full_ox * 10 >= full_w * 9 && full_oy * 10 >= full_h * 9);
    MonitorOcclusion {
        maximized,
        fullscreen: false,
    }
}

fn foreign_window_geometry(w: HWND, fg: HWND, own_pid: u32) -> Option<(RECT, RECT, bool, bool, u32)> {
    // Cheap local user32 checks first so hidden, 0x0, own, or ignored windows skip DWM IPC
    // calls (`is_cloaked`, `extended_frame_bounds`) and heap allocations.
    if w.0.is_null() || !is_visible(w) || is_iconic(w) || window_pid(w) == own_pid {
        return None;
    }
    let ex = ex_style(w);
    if (ex & WS_EX_TRANSPARENT as u32) != 0 {
        return None;
    }
    const WS_EX_APPWINDOW_FLAG: u32 = 0x0004_0000;
    if (ex & WS_EX_TOOLWINDOW as u32) != 0 && (ex & WS_EX_APPWINDOW_FLAG) == 0 && w != fg {
        return None;
    }
    let raw_rect = crate::window::window_rect(w);
    if raw_rect.right <= raw_rect.left || raw_rect.bottom <= raw_rect.top {
        return None;
    }
    if with_class_name(w, is_ignored_maximize_class) || is_cloaked(w) || is_fully_transparent_layered(w, ex) {
        return None;
    }
    let frame_rect = crate::dwm::extended_frame_bounds(w).unwrap_or(raw_rect);
    Some((
        frame_rect,
        raw_rect,
        is_zoomed(w),
        (ex & WS_EX_TOPMOST as u32) != 0,
        window_style(w),
    ))
}

fn check_foreign_window_occlusion(
    w: HWND,
    fg: HWND,
    own_pid: u32,
    mon_work: RECT,
    mon_full: RECT,
) -> MonitorOcclusion {
    let Some((frame_rect, raw_rect, zoomed, topmost, style)) =
        foreign_window_geometry(w, fg, own_pid)
    else {
        return MonitorOcclusion::default();
    };
    classify_window_occlusion(frame_rect, raw_rect, mon_work, mon_full, zoomed, topmost, style)
}

fn d3d_fullscreen_covers_monitor(r: RECT, mon_full: RECT) -> bool {
    let cx = (r.left + r.right) / 2;
    let cy = (r.top + r.bottom) / 2;
    let intersects_mon = r.right > mon_full.left
        && r.left < mon_full.right
        && r.bottom > mon_full.top
        && r.top < mon_full.bottom;
    (cx >= mon_full.left && cx < mon_full.right && cy >= mon_full.top && cy < mon_full.bottom)
        || (intersects_mon && covers_full_rect(r, mon_full))
        || (r.right <= r.left && r.bottom <= r.top)
}

/// Fast single-window check (zero `EnumWindows`) using caller-supplied `fg_root` and `fg_rect`
/// so callers that already inspected the foreground window avoid duplicate user32 queries.
pub fn is_foreground_fullscreen_for(
    fg_root: HWND,
    fg_rect: RECT,
    mon_work: RECT,
    mon_full: RECT,
    own_pid: u32,
) -> bool {
    if is_d3d_or_presentation_fullscreen() {
        if fg_root.0.is_null() {
            return true;
        }
        if window_pid(fg_root) != own_pid
            && !with_class_name(fg_root, is_ignored_maximize_class)
            && d3d_fullscreen_covers_monitor(fg_rect, mon_full)
        {
            return true;
        }
    }

    if fg_root.0.is_null() {
        return false;
    }
    if check_foreign_window_occlusion(fg_root, fg_root, own_pid, mon_work, mon_full).fullscreen {
        return true;
    }
    const GW_OWNER: u32 = 4;
    // SAFETY: plain Win32 GetWindow query.
    let owner = unsafe { GetWindow(fg_root, GW_OWNER) };
    if !owner.0.is_null() && owner != fg_root {
        let owner_root = root_ancestor(owner);
        if check_foreign_window_occlusion(owner_root, owner_root, own_pid, mon_work, mon_full)
            .fullscreen
        {
            return true;
        }
    }
    false
}

/// Fast single-window check (zero `EnumWindows`) for whether the current foreground application
/// is running in true fullscreen (exclusive D3D/Vulkan, presentation mode, or borderless
/// fullscreen covering `mon_full`) on the given monitor.
pub fn is_foreground_fullscreen_on_monitor(mon_work: RECT, mon_full: RECT, own_pid: u32) -> bool {
    let fg = foreground_window();
    let fg_root = if !fg.0.is_null() {
        root_ancestor(fg)
    } else {
        HWND::default()
    };
    let fg_rect = if !fg_root.0.is_null() {
        crate::window::window_rect(fg_root)
    } else {
        RECT::default()
    };
    is_foreground_fullscreen_for(fg_root, fg_rect, mon_work, mon_full, own_pid)
}

/// Pure geometric helper: returns true when `cover` hides at least 90% of `target`'s area.
pub fn rect_covered_by(target: RECT, cover: RECT) -> bool {
    let tw = (target.right - target.left).max(0) as i64;
    let th = (target.bottom - target.top).max(0) as i64;
    let area = tw * th;
    if area <= 0 {
        return false;
    }
    let ox = (target.right.min(cover.right) - target.left.max(cover.left)).max(0) as i64;
    let oy = (target.bottom.min(cover.bottom) - target.top.max(cover.top)).max(0) as i64;
    ox * oy * 10 >= area * 9
}

/// Single-pass widget occlusion snapshot across all monitors: walks top-level windows once
/// above the desktop host to compute both each monitor's maximize/fullscreen state and the
/// opaque foreign window rects.
pub fn collect_widget_occlusion(
    monitors: &[(RECT, RECT)],
    own_pid: u32,
    host_hwnd: Option<HWND>,
    need_foreign_rects: bool,
) -> (Vec<MonitorOcclusion>, Vec<RECT>) {
    let mut occs = vec![MonitorOcclusion::default(); monitors.len()];
    let mut foreign_rects = Vec::new();
    if monitors.is_empty() {
        return (occs, foreign_rects);
    }

    let fg = foreground_window();
    let stop_host = host_hwnd.or_else(|| {
        let s = shell_window();
        (!s.0.is_null()).then_some(s)
    });

    let fg_root = if !fg.0.is_null() {
        root_ancestor(fg)
    } else {
        HWND::default()
    };

    if is_d3d_or_presentation_fullscreen() {
        if fg_root.0.is_null() {
            for occ in &mut occs {
                *occ = MonitorOcclusion {
                    maximized: true,
                    fullscreen: true,
                };
            }
        } else if window_pid(fg_root) != own_pid
            && !with_class_name(fg_root, is_ignored_maximize_class)
        {
            let r = crate::window::window_rect(fg_root);
            for (idx, &(_, mon_full)) in monitors.iter().enumerate() {
                if d3d_fullscreen_covers_monitor(r, mon_full) {
                    occs[idx] = MonitorOcclusion {
                        maximized: true,
                        fullscreen: true,
                    };
                }
            }
        }
    }

    let fg_frame = if !fg_root.0.is_null() {
        visit_occlusion_window(fg_root, fg_root, own_pid, monitors, &mut occs, &mut foreign_rects, false)
    } else {
        None
    };

    // If the foreground app already fullscreens every monitor, no behind-it window can
    // uncover widgets; skip enumerating all top-level windows cleanly.
    if occs.iter().all(|o| o.fullscreen) {
        return (occs, foreign_rects);
    }

    for w in top_level_windows() {
        if stop_host.is_some_and(|h| h == w) {
            break;
        }
        if w == fg_root {
            if need_foreign_rects
                && let Some(r) = fg_frame
                && r.right > r.left
                && r.bottom > r.top
            {
                foreign_rects.push(r);
            }
            continue;
        }
        visit_occlusion_window(w, fg, own_pid, monitors, &mut occs, &mut foreign_rects, need_foreign_rects);
    }

    (occs, foreign_rects)
}

fn visit_occlusion_window(
    w: HWND,
    fg_check: HWND,
    own_pid: u32,
    monitors: &[(RECT, RECT)],
    occs: &mut [MonitorOcclusion],
    foreign_rects: &mut Vec<RECT>,
    collect_rect: bool,
) -> Option<RECT> {
    let (frame_rect, raw_rect, zoomed, topmost, style) =
        foreign_window_geometry(w, fg_check, own_pid)?;
    if collect_rect && frame_rect.right > frame_rect.left && frame_rect.bottom > frame_rect.top {
        foreign_rects.push(frame_rect);
    }
    for (idx, &(mon_work, mon_full)) in monitors.iter().enumerate() {
        if occs[idx].fullscreen {
            continue;
        }
        let w_occ = classify_window_occlusion(
            frame_rect, raw_rect, mon_work, mon_full, zoomed, topmost, style,
        );
        occs[idx].maximized |= w_occ.maximized;
        occs[idx].fullscreen |= w_occ.fullscreen;
    }
    Some(frame_rect)
}

pub fn is_window(hwnd: HWND) -> bool {
    // SAFETY: plain FFI call.
    unsafe { IsWindow(Some(hwnd)).as_bool() }
}

pub fn root_ancestor(hwnd: HWND) -> HWND {
    // SAFETY: plain FFI call.
    unsafe { GetAncestor(hwnd, GA_ROOT as u32) }
}

pub fn foreground_window() -> HWND {
    // SAFETY: plain FFI call.
    unsafe { GetForegroundWindow() }
}

pub fn window_from_point(x: i32, y: i32) -> HWND {
    // SAFETY: plain FFI call.
    unsafe { WindowFromPoint(POINT { x, y }) }
}

/// Detects the desktop window generation by capability (Lively + Rainmeter probes).
pub fn detect_generation() -> Generation {
    let shell = shell_window();
    let noredir = !shell.0.is_null() && (ex_style(shell) & WS_EX_NOREDIRECTIONBITMAP as u32) != 0;
    // SAFETY: querying an export by name; both handles are process-lifetime.
    let topology_export = unsafe {
        let user32 = GetModuleHandleW(PCWSTR(to_wide("user32.dll").as_ptr()));
        !user32.0.is_null()
            && GetProcAddress(
                user32,
                PCSTR(c"GetCurrentMonitorTopologyId".as_ptr().cast()),
            )
            .is_some()
    };
    if noredir != topology_export {
        tracing::warn!(
            noredir,
            topology_export,
            "generation probes disagree; taking OR"
        );
    }
    if noredir || topology_export {
        Generation::Modern
    } else {
        Generation::Legacy
    }
}

fn find_child(parent: HWND, class: &str) -> HWND {
    let class = to_wide(class);
    // SAFETY: strings outlive the call.
    unsafe { FindWindowExW(Some(parent), None, PCWSTR(class.as_ptr()), PCWSTR::null()) }
}

/// Direct child windows of `parent` (class, rect, visible), for diagnostics.
pub fn child_windows(parent: HWND) -> Vec<(HWND, String, RECT, bool)> {
    let mut out = Vec::new();
    let mut prev: Option<HWND> = None;
    loop {
        // SAFETY: plain FFI enumeration.
        let child = unsafe { FindWindowExW(Some(parent), prev, PCWSTR::null(), PCWSTR::null()) };
        if child.0.is_null() {
            break;
        }
        let mut rect = RECT::default();
        // SAFETY: out-pointer to a local.
        unsafe {
            let _ = GetWindowRect(child, &mut rect);
        }
        out.push((child, class_name(child), rect, is_visible(child)));
        prev = Some(child);
        if out.len() > 64 {
            break;
        }
    }
    out
}

/// The top-level windows of `class`, in z-order (top to bottom): what filtering
/// `top_level_windows` by `class_name` gives, without a class lookup per window.
pub fn windows_of_class(class: &str) -> Vec<HWND> {
    let class = to_wide(class);
    let mut out = Vec::new();
    let mut prev: Option<HWND> = None;
    loop {
        // SAFETY: plain FFI enumeration; the string outlives the call.
        let next = unsafe { FindWindowExW(None, prev, PCWSTR(class.as_ptr()), PCWSTR::null()) };
        if next.0.is_null() {
            break;
        }
        out.push(next);
        prev = Some(next);
    }
    out
}

/// Enumerates top-level windows in z-order (top to bottom).
pub fn top_level_windows() -> Vec<HWND> {
    let mut out: Vec<HWND> = Vec::new();
    // SAFETY: the callback only runs during this call with a pointer to `out`.
    unsafe {
        let _ = EnumWindows(Some(enum_proc), LPARAM(&mut out as *mut Vec<HWND> as isize));
    }
    out
}

unsafe extern "system" fn enum_proc(hwnd: HWND, data: LPARAM) -> windows_core::BOOL {
    let result = std::panic::catch_unwind(|| {
        // SAFETY: `data` is the Vec pointer from `top_level_windows`.
        unsafe { (*(data.0 as *mut Vec<HWND>)).push(hwnd) };
    });
    if result.is_err() {
        tracing::error!("panic while enumerating windows");
    }
    windows_core::BOOL(i32::from(result.is_ok()))
}

/// Resolves the current desktop icon host. Never cache the result across events.
pub fn resolve_icon_host(generation: Generation) -> Option<IconHost> {
    let progman = shell_window();
    if progman.0.is_null() || class_name(progman) != "Progman" {
        return None;
    }
    let def_view_under_progman = find_child(progman, "SHELLDLL_DefView");

    if generation == Generation::Modern {
        // 24H2+: DefView may be absent for a moment during Explorer restart; still anchor to
        // Progman.
        return Some(IconHost {
            host: progman,
            def_view: def_view_under_progman,
            kind: HostKind::Progman,
        });
    }

    if !def_view_under_progman.0.is_null() {
        return Some(IconHost {
            host: progman,
            def_view: def_view_under_progman,
            kind: HostKind::ProgmanNotYetRaised,
        });
    }

    let explorer_pid = window_pid(progman);
    for hwnd in top_level_windows() {
        if class_name(hwnd) != "WorkerW" || window_pid(hwnd) != explorer_pid {
            continue;
        }
        let def_view = find_child(hwnd, "SHELLDLL_DefView");
        if !def_view.0.is_null() {
            return Some(IconHost {
                host: hwnd,
                def_view,
                kind: HostKind::WorkerW,
            });
        }
    }

    // Last resort: locate the FolderView list view anywhere and take its root.
    let list_view = {
        let class = to_wide("SysListView32");
        let title = to_wide("FolderView");
        // SAFETY: strings outlive the call.
        unsafe { FindWindowExW(None, None, PCWSTR(class.as_ptr()), PCWSTR(title.as_ptr())) }
    };
    if !list_view.0.is_null() {
        let root = root_ancestor(list_view);
        return Some(IconHost {
            host: root,
            def_view: find_child(root, "SHELLDLL_DefView"),
            kind: HostKind::ListViewRoot,
        });
    }
    None
}

const ANCHOR_FLAGS: u32 = (SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER) as u32;

/// A foreign window that can actually occlude the desktop. Minimized terminal
/// windows and zero-sized pseudo-console hosts may keep WS_VISIBLE set.
pub fn has_visible_surface(hwnd: HWND) -> bool {
    if !is_visible(hwnd) || is_iconic(hwnd) || is_cloaked(hwnd) {
        return false;
    }
    let mut rect = RECT::default();
    // SAFETY: caller-supplied HWND and a local, correctly sized output rectangle.
    (unsafe { GetWindowRect(hwnd, &mut rect).as_bool() })
        && rect.right > rect.left
        && rect.bottom > rect.top
}

/// `HRESULT_FROM_WIN32(ERROR_ACCESS_DENIED)`: what `SetWindowPos` reports when UIPI refuses it.
const E_ACCESS_DENIED: windows_core::HRESULT = windows_core::HRESULT(0x8007_0005_u32 as i32);

/// Inserts `hwnd` directly above `host` in the z-order: below the lowest window above `host`
/// that paints a surface, or at the top of the normal band when there is none (HWND_BOTTOM
/// would put `hwnd` under a raised `host`) or when that window is topmost while `host` is not:
/// with no app window open it is the taskbar, and a window inserted after a topmost one becomes
/// topmost itself. A topmost `host` (a fence during Peek) keeps `hwnd` right above it.
///
/// Placing a window below one of an elevated process (an app run as administrator, lowest
/// above the desktop) is refused by UIPI, which would leave `hwnd` wherever it is — over every
/// app. When `host` is the bottom-most window (Progman on current Windows), `hwnd` then goes to
/// the bottom and `host` back under it, which references no foreign window; `hwnd` spends well
/// under a millisecond behind the desktop.
fn has_visible_foreign_app_below(host: HWND, exclude: HWND) -> bool {
    let own_pid = std::process::id();
    // SAFETY: plain Win32 z-order traversal.
    unsafe {
        let mut cur = GetWindow(host, GW_HWNDNEXT as u32);
        while !cur.0.is_null() {
            if cur != exclude && has_visible_surface(cur) && window_pid(cur) != own_pid {
                let cls = class_name(cur);
                if cls != "Progman" && cls != "WorkerW" {
                    return true;
                }
            }
            cur = GetWindow(cur, GW_HWNDNEXT as u32);
        }
    }
    false
}

pub fn insert_above(hwnd: HWND, host: HWND) -> Result<()> {
    // SAFETY: plain FFI calls on caller-supplied handles.
    unsafe {
        // Strip stale WS_EX_TOPMOST before anchoring to a non-topmost host; otherwise `HWND_TOP`
        // or an early return when `above == hwnd` would keep the window floating above apps.
        if is_topmost(hwnd) && !is_topmost(host) {
            let _ = SetWindowPos(hwnd, Some(HWND_NOTOPMOST), 0, 0, 0, 0, ANCHOR_FLAGS);
        }
        let above = surface_window_above(host, hwnd);
        if above == hwnd {
            return Ok(());
        }
        let insert_after = if above.0.is_null() || (is_topmost(above) && !is_topmost(host)) {
            HWND_TOP
        } else {
            above
        };
        match SetWindowPos(hwnd, Some(insert_after), 0, 0, 0, 0, ANCHOR_FLAGS).ok() {
            Err(e) if e.code() == E_ACCESS_DENIED => {
                // Even if hidden windows or a live-wallpaper WorkerW sit below `host`, we can
                // safely anchor from the bottom as long as no foreign app window sits below `host`
                // (meaning the desktop is not currently raised in front of apps).
                if !has_visible_foreign_app_below(host, hwnd) {
                    tracing::debug!(
                        ?above,
                        "placement under an elevated window refused; anchoring from the bottom"
                    );
                    SetWindowPos(hwnd, Some(HWND_BOTTOM), 0, 0, 0, 0, ANCHOR_FLAGS).ok()?;
                    SetWindowPos(host, Some(HWND_BOTTOM), 0, 0, 0, 0, ANCHOR_FLAGS).ok()
                } else {
                    tracing::debug!(
                        ?above,
                        "placement under an elevated window refused while host is raised; sending window to bottom"
                    );
                    SetWindowPos(hwnd, Some(HWND_BOTTOM), 0, 0, 0, 0, ANCHOR_FLAGS).ok()
                }
            }
            placed => placed,
        }
    }
}

/// The lowest window above `host` that paints a surface, which `insert_above` places `hwnd`
/// under; `hwnd` itself when it comes first, a null HWND when there is none.
pub fn surface_window_above(host: HWND, hwnd: HWND) -> HWND {
    // SAFETY: plain FFI calls on caller-supplied handles.
    unsafe {
        let mut above = GetWindow(host, GW_HWNDPREV as u32);
        // Nonvisual windows can sit directly above Progman. A minimized elevated
        // terminal may reject relative placement even though it paints no surface.
        while !above.0.is_null() && above != hwnd && !has_visible_surface(above) {
            above = GetWindow(above, GW_HWNDPREV as u32);
        }
        above
    }
}

/// The window directly above `hwnd` in the z-order (null HWND if none).
pub fn window_above(hwnd: HWND) -> HWND {
    // SAFETY: plain FFI call.
    unsafe { GetWindow(hwnd, GW_HWNDPREV as u32) }
}

/// Inserts `hwnd` directly below `reference` in the z-order.
pub fn insert_after(hwnd: HWND, reference: HWND) -> Result<()> {
    // SAFETY: plain FFI call.
    unsafe { SetWindowPos(hwnd, Some(reference), 0, 0, 0, 0, ANCHOR_FLAGS).ok() }
}

pub fn is_topmost(hwnd: HWND) -> bool {
    ex_style(hwnd) & WS_EX_TOPMOST as u32 != 0
}

/// Moves `hwnd` into (or out of) the topmost band without activating it.
pub fn set_topmost(hwnd: HWND, on: bool) -> Result<()> {
    let after = if on { HWND_TOPMOST } else { HWND_NOTOPMOST };
    // SAFETY: plain FFI call.
    unsafe { SetWindowPos(hwnd, Some(after), 0, 0, 0, 0, ANCHOR_FLAGS).ok() }
}

/// Raises `hwnd` to the top of whichever band (topmost / normal) it is in.
pub fn raise_in_band(hwnd: HWND) -> Result<()> {
    // SAFETY: plain FFI call.
    unsafe { SetWindowPos(hwnd, Some(HWND_TOP), 0, 0, 0, 0, ANCHOR_FLAGS).ok() }
}

/// Pushes `hwnd` to the bottom of the non-topmost band.
pub fn send_to_bottom(hwnd: HWND) -> Result<()> {
    // SAFETY: plain FFI call.
    unsafe { SetWindowPos(hwnd, Some(HWND_BOTTOM), 0, 0, 0, 0, ANCHOR_FLAGS).ok() }
}

/// True when a window of class `class` exists *below* `host` in the z-order — i.e. Explorer
/// has raised the desktop above our (normally just-above-host) windows.
pub fn is_below(host: HWND, class: &str) -> bool {
    let class = to_wide(class);
    // SAFETY: strings outlive the call.
    let found = unsafe { FindWindowExW(None, Some(host), PCWSTR(class.as_ptr()), PCWSTR::null()) };
    !found.0.is_null()
}

/// The lowest visible `WS_EX_TOPMOST` window, i.e. the boundary between the topmost band and
/// the normal band. Inserting after it puts a window on top of all normal windows.
pub fn lowest_topmost_window() -> Option<HWND> {
    top_level_windows()
        .into_iter()
        .filter(|&h| is_visible(h) && (ex_style(h) & WS_EX_TOPMOST as u32) != 0)
        .last()
}

pub fn is_cloaked(hwnd: HWND) -> bool {
    let mut cloaked: u32 = 0;
    // SAFETY: out-pointer sized for a DWORD.
    unsafe {
        let _ = DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED as u32,
            (&mut cloaked as *mut u32).cast(),
            size_of::<u32>() as u32,
        );
    }
    cloaked != 0
}

pub fn set_cloak(hwnd: HWND, cloak: bool) -> Result<()> {
    let value: i32 = cloak as i32;
    // SAFETY: value outlives the call.
    unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_CLOAK as u32,
            (&value as *const i32).cast(),
            size_of::<i32>() as u32,
        )
        .ok()
    }
}

pub fn hide_window(hwnd: HWND) {
    // SAFETY: plain FFI call.
    unsafe {
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
}

/// Injects a left double-click at screen coordinates (test tooling only).
pub fn send_double_click(x: i32, y: i32) {
    // SAFETY: synthesizes input for the current session.
    unsafe {
        let _ = SetCursorPos(x, y);
        for _ in 0..2 {
            mouse_event(MOUSEEVENTF_LEFTDOWN as u32, 0, 0, 0, 0);
            mouse_event(MOUSEEVENTF_LEFTUP as u32, 0, 0, 0, 0);
            std::thread::sleep(std::time::Duration::from_millis(60));
        }
    }
}

pub fn show_no_activate(hwnd: HWND) {
    // SAFETY: plain FFI call.
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
}

/// Registers (or looks up) the `TaskbarCreated` broadcast message id.
pub fn taskbar_created_message() -> u32 {
    registered_message("TaskbarCreated")
}

/// Registers a named message shared with a native companion process.
pub fn registered_message(name: &str) -> u32 {
    let name = to_wide(name);
    // SAFETY: string outlives the call.
    unsafe { RegisterWindowMessageW(PCWSTR(name.as_ptr())) }
}

/// Injects a Win+D keystroke (test tooling only).
pub fn send_win_d() {
    const VK_D: u8 = 0x44;
    // SAFETY: plain FFI calls; synthesizes keyboard input for the current session.
    unsafe {
        keybd_event(VK_LWIN as u8, 0, 0, 0);
        keybd_event(VK_D, 0, 0, 0);
        keybd_event(VK_D, 0, KEYEVENTF_KEYUP as u32, 0);
        keybd_event(VK_LWIN as u8, 0, KEYEVENTF_KEYUP as u32, 0);
    }
}

/// Taps the unassigned virtual key 0xE8 while Alt is held, so that releasing Alt is not a lone
/// Alt press for the foreground window (which would open its menu bar). AutoHotkey's
/// `#MenuMaskKey` does the same.
pub fn mask_alt_release() {
    const VK_UNASSIGNED: u8 = 0xE8;
    // SAFETY: plain FFI calls; synthesizes keyboard input for the current session.
    unsafe {
        keybd_event(VK_UNASSIGNED, 0, 0, 0);
        keybd_event(VK_UNASSIGNED, 0, KEYEVENTF_KEYUP as u32, 0);
    }
}

/// Human-readable z-order dump around the fences, for spike logs.
pub fn describe_zorder(interesting: &[HWND], all_visible: bool) -> String {
    let mut lines = Vec::new();
    for (i, h) in top_level_windows().into_iter().enumerate() {
        let cls = class_name(h);
        let tagged = interesting.contains(&h);
        let is_shell = cls == "Progman" || (cls == "WorkerW" && is_visible(h));
        if tagged || is_shell || (all_visible && is_visible(h) && !is_cloaked(h)) {
            lines.push(format!(
                "{i:4} {:>18} {:#x} vis={} cloak={} iconic={}{}",
                cls,
                h.0 as usize,
                is_visible(h) as u8,
                is_cloaked(h) as u8,
                is_iconic(h) as u8,
                if tagged { "  <== ours" } else { "" }
            ));
        }
    }
    lines.join("\n")
}

#[cfg(test)]
mod anchor_tests {
    use super::*;
    use crate::window::{ClassOptions, WindowBuilder, WindowClass, ZOrder, style, swp};

    #[test]
    fn occlusion_classifier_distinguishes_maximized_and_fullscreen() {
        let full = RECT { left: 0, top: 0, right: 2560, bottom: 1440 };
        let work = RECT { left: 0, top: 0, right: 2496, bottom: 1440 };

        // Normal maximized app respects the taskbar work area -> maximized only, not fullscreen.
        let max_occ = classify_window_occlusion(work, work, work, full, true, false, WS_CAPTION as u32);
        assert!(max_occ.maximized);
        assert!(!max_occ.fullscreen);

        // Per-widget occlusion: >=90% coverage pauses, partial overlap does not.
        let widget = RECT { left: 1600, top: 170, right: 1850, bottom: 330 };
        assert!(rect_covered_by(widget, RECT { left: 1500, top: 100, right: 1920, bottom: 500 }));
        assert!(!rect_covered_by(widget, RECT { left: 1500, top: 100, right: 1700, bottom: 500 }));
        assert!(!rect_covered_by(widget, RECT { left: 0, top: 0, right: 800, bottom: 600 }));

        // Fullscreen app covers full monitor bounds (over taskbar) -> fullscreen & maximized.
        let fs_occ = classify_window_occlusion(full, full, work, full, false, false, 0);
        assert!(fs_occ.maximized);
        assert!(fs_occ.fullscreen);

        // Auto-hide taskbar (`work == full`): standard maximized captioned window is maximized only,
        // while borderless / captionless / topmost fullscreen window is fullscreen.
        let autohide_max =
            classify_window_occlusion(full, full, full, full, true, false, WS_CAPTION as u32);
        assert!(autohide_max.maximized);
        assert!(!autohide_max.fullscreen);

        let autohide_fs = classify_window_occlusion(full, full, full, full, false, false, 0);
        assert!(autohide_fs.maximized);
        assert!(autohide_fs.fullscreen);

        let autohide_topmost_fs =
            classify_window_occlusion(full, full, full, full, true, true, WS_CAPTION as u32);
        assert!(autohide_topmost_fs.fullscreen);

        // Small floating window is neither maximized nor fullscreen.
        let small = RECT { left: 100, top: 100, right: 900, bottom: 700 };
        let small_occ =
            classify_window_occlusion(small, small, work, full, false, false, WS_CAPTION as u32);
        assert!(!small_occ.maximized);
        assert!(!small_occ.fullscreen);
    }

    #[test]
    fn insert_above_clears_stale_topmost_flag() -> Result<()> {
        let class = WindowClass::register("PecoFence.Test.ClearTopmost", ClassOptions::default())?;
        let make = || {
            WindowBuilder::new(&class)
                .style(style::POPUP)
                .ex_style(style::EX_TOOLWINDOW | style::EX_NOACTIVATE)
                .bounds(-32000, -32000, 1, 1)
                .create(Box::new(|_, _, _, _| None))
        };
        let host = make()?;
        let target = make()?;
        host.show_no_activate();
        target.show_no_activate();
        set_topmost(target.hwnd(), true)?;
        assert!(is_topmost(target.hwnd()));
        insert_above(target.hwnd(), host.hwnd())?;
        assert!(!is_topmost(target.hwnd()));
        Ok(())
    }

    #[test]
    fn desktop_placement_skips_hidden_popups() -> Result<()> {
        let class = WindowClass::register("PecoFence.Test.VisibleAnchor", ClassOptions::default())?;
        let make = || {
            WindowBuilder::new(&class)
                .style(style::POPUP)
                .ex_style(style::EX_TOOLWINDOW | style::EX_NOACTIVATE)
                .bounds(-32000, -32000, 1, 1)
                .create(Box::new(|_, _, _, _| None))
        };
        let host = make()?;
        let reference = make()?;
        let hidden_popup = make()?;
        let target = make()?;
        host.show_no_activate();
        reference.show_no_activate();
        target.show_no_activate();
        hidden_popup.set_bounds_z(
            0,
            0,
            0,
            0,
            ZOrder::After(reference.hwnd()),
            swp::NOMOVE | swp::NOSIZE,
        )?;
        host.set_bounds_z(
            0,
            0,
            0,
            0,
            ZOrder::After(hidden_popup.hwnd()),
            swp::NOMOVE | swp::NOSIZE,
        )?;
        assert_eq!(window_above(host.hwnd()), hidden_popup.hwnd());
        insert_above(target.hwnd(), host.hwnd())?;
        assert_eq!(window_above(target.hwnd()), reference.hwnd());
        // Already in the correct visible position: do not try inserting after itself.
        insert_above(target.hwnd(), host.hwnd())?;
        assert_eq!(window_above(target.hwnd()), reference.hwnd());
        Ok(())
    }

    #[test]
    fn desktop_placement_skips_empty_minimized_and_cloaked_windows() -> Result<()> {
        let class =
            WindowClass::register("PecoFence.Test.NonvisualAnchor", ClassOptions::default())?;
        let make = || {
            WindowBuilder::new(&class)
                .style(style::POPUP)
                .ex_style(style::EX_TOOLWINDOW | style::EX_NOACTIVATE)
                .bounds(-32000, -32000, 1, 1)
                .create(Box::new(|_, _, _, _| None))
        };
        for mode in ["empty", "minimized", "cloaked"] {
            let host = make()?;
            let reference = make()?;
            let phantom = make()?;
            let target = make()?;
            for w in [&host, &reference, &phantom, &target] {
                w.show_no_activate();
            }
            match mode {
                "empty" => phantom.set_bounds(-32000, -32000, 0, 0)?,
                "minimized" => {
                    // SAFETY: our own off-screen fixture, without activation.
                    unsafe {
                        windows_sys::Win32::UI::WindowsAndMessaging::ShowWindow(
                            phantom.hwnd().0,
                            windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWMINNOACTIVE,
                        );
                    }
                }
                "cloaked" => set_cloak(phantom.hwnd(), true)?,
                _ => unreachable!(),
            }
            assert!(!has_visible_surface(phantom.hwnd()), "{mode}");
            phantom.set_bounds_z(
                0,
                0,
                0,
                0,
                ZOrder::After(reference.hwnd()),
                swp::NOMOVE | swp::NOSIZE,
            )?;
            host.set_bounds_z(
                0,
                0,
                0,
                0,
                ZOrder::After(phantom.hwnd()),
                swp::NOMOVE | swp::NOSIZE,
            )?;
            insert_above(target.hwnd(), host.hwnd())?;
            assert_eq!(window_above(target.hwnd()), reference.hwnd(), "{mode}");
        }
        assert!(cursor_clip_is_restricted(
            RECT { left: 100, top: 100, right: 1820, bottom: 980 },
            RECT { left: 0, top: 0, right: 2560, bottom: 1440 },
        ));
        assert!(cursor_clip_is_restricted(
            RECT { left: 0, top: 0, right: 2560, bottom: 1440 },
            RECT { left: 0, top: 0, right: 4480, bottom: 1440 },
        ));
        assert!(!cursor_clip_is_restricted(
            RECT { left: 0, top: 0, right: 2560, bottom: 1440 },
            RECT { left: 0, top: 0, right: 2560, bottom: 1440 },
        ));
        assert!(!cursor_clip_is_restricted(
            RECT { left: 0, top: 0, right: 0, bottom: 0 },
            RECT { left: 0, top: 0, right: 2560, bottom: 1440 },
        ));
        Ok(())
    }
}
