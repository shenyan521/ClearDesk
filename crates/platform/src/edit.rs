//! A themed single-line EDIT control with key interception (Enter/Esc via subclassing).

use crate::bindings::*;
use crate::paint::Font;
use crate::wide::{from_wide, to_wide};
use windows_core::{Error, PCWSTR, PWSTR, Result};

pub const EN_KILLFOCUS: u32 = crate::bindings::EN_KILLFOCUS as u32;
pub const EN_CHANGE: u32 = crate::bindings::EN_CHANGE as u32;
pub const WM_CTLCOLOREDIT_MSG: u32 = WM_CTLCOLOREDIT as u32;

type KeyHandler = fn(u32) -> bool;

pub struct EditControl {
    hwnd: HWND,
    font: Font,
    brush: HBRUSH,
    text_color: u32,
    back_color: u32,
}

impl EditControl {
    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }

    pub fn set_placeholder(&self, text: &str) {
        let text = to_wide(text);
        // EM_SETCUEBANNER copies the string before returning.
        unsafe {
            SendMessageW(self.hwnd, 0x1501, WPARAM(1), LPARAM(text.as_ptr() as isize));
        }
    }
    /// Creates the control filling `parent`'s client area, its text `font_dip` DIPs high.
    #[allow(clippy::too_many_arguments)]
    pub fn create(
        parent: HWND,
        width: i32,
        height: i32,
        dpi: u32,
        font_dip: f32,
        text: &str,
        dark: bool,
        on_key: KeyHandler,
    ) -> Result<Self> {
        let class = to_wide("EDIT");
        let text_w = to_wide(text);
        let (text_color, back_color) = if dark {
            (0x00FF_FFFF, 0x0032_3232)
        } else {
            (0x001B_1B1B, 0x00FB_FBFB)
        };
        // SAFETY: standard control creation; all buffers outlive the calls.
        unsafe {
            let hwnd = CreateWindowExW(
                0,
                PCWSTR(class.as_ptr()),
                PCWSTR(text_w.as_ptr()),
                (WS_CHILD | WS_VISIBLE | ES_AUTOHSCROLL) as u32,
                0,
                0,
                width,
                height,
                Some(parent),
                None,
                None,
                None,
            );
            if hwnd.0.is_null() {
                return Err(Error::from_thread());
            }
            let font = Font::new(crate::fonts::text_face(), font_dip, dpi);
            SendMessageW(
                hwnd,
                WM_SETFONT as u32,
                WPARAM(font.handle().0 as usize),
                LPARAM(1),
            );
            let brush = CreateSolidBrush(COLORREF(back_color));
            let _ = SetWindowSubclass(hwnd, Some(subclass_proc), 1, on_key as usize);
            Ok(Self {
                hwnd,
                font,
                brush,
                text_color,
                back_color,
            })
        }
    }

    /// Sets the native input's font and colours without replacing its IME context.
    pub fn set_appearance(
        &mut self,
        face: &str,
        font_dip: f32,
        dpi: u32,
        text: u32,
        background: u32,
    ) {
        let font = Font::new(face, font_dip, dpi);
        unsafe {
            let brush = CreateSolidBrush(COLORREF(background));
            SendMessageW(
                self.hwnd,
                WM_SETFONT as u32,
                WPARAM(font.handle().0 as usize),
                LPARAM(0),
            );
            let _ = DeleteObject(HGDIOBJ(self.brush.0));
            self.brush = brush;
        }
        self.font = font;
        self.text_color = text;
        self.back_color = background;
        crate::paint::invalidate(self.hwnd);
    }

    pub fn focus(&self) {
        // SAFETY: plain FFI call on our control.
        unsafe {
            let _ = SetFocus(Some(self.hwnd));
        }
    }

    /// Change DPI without replacing the native EDIT, its text, selection or IME context.
    pub fn set_font_dpi(&mut self, dpi: u32, font_dip: f32) {
        let font = Font::new(crate::fonts::text_face(), font_dip, dpi);
        // SAFETY: the new font stays owned until the next replacement or control destruction.
        unsafe {
            SendMessageW(
                self.hwnd,
                WM_SETFONT as u32,
                WPARAM(font.handle().0 as usize),
                LPARAM(0),
            );
        }
        self.font = font;
        crate::paint::invalidate(self.hwnd);
    }

    pub fn focus_and_select_all(&self) {
        self.focus_and_select(0, -1);
    }

    /// Focuses the control and selects `start..end` (UTF-16 units; `end` = -1 selects to the
    /// end). Explorer's rename box selects only the stem this way.
    pub fn focus_and_select(&self, start: i32, end: i32) {
        // SAFETY: plain FFI calls on our control.
        unsafe {
            let _ = SetFocus(Some(self.hwnd));
            SendMessageW(
                self.hwnd,
                EM_SETSEL as u32,
                WPARAM(start as usize),
                LPARAM(end as isize),
            );
        }
    }

    /// Moves the control within its parent (client pixels).
    pub fn set_bounds(&self, x: i32, y: i32, width: i32, height: i32) {
        // SAFETY: plain FFI call on our control.
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                None,
                x,
                y,
                width,
                height,
                (SWP_NOZORDER | SWP_NOACTIVATE) as u32,
            );
        }
    }

    /// Replaces the text (the parent gets `EN_CHANGE`) and puts the caret after it.
    pub fn set_text(&self, text: &str) {
        let wide = to_wide(text);
        let end = text.encode_utf16().count();
        // SAFETY: the buffer outlives the call; plain messages to our control.
        unsafe {
            let _ = SetWindowTextW(self.hwnd, PCWSTR(wide.as_ptr()));
            SendMessageW(
                self.hwnd,
                EM_SETSEL as u32,
                WPARAM(end),
                LPARAM(end as isize),
            );
        }
    }

    /// Background colour (COLORREF), for a parent that paints around the control.
    pub fn back_color(&self) -> u32 {
        self.back_color
    }

    pub fn text(&self) -> String {
        // SAFETY: buffer sized from the control's own length.
        unsafe {
            let len = GetWindowTextLengthW(self.hwnd);
            let mut buf = vec![0u16; (len.max(0) as usize) + 1];
            let n = GetWindowTextW(self.hwnd, PWSTR(buf.as_mut_ptr()), buf.len() as i32);
            from_wide(&buf[..n.max(0) as usize])
        }
    }

    /// Handles `WM_CTLCOLOREDIT` for the parent: sets colours and returns the brush.
    pub fn ctl_color(&self, hdc_wparam: usize) -> isize {
        // SAFETY: wParam is the control's HDC for this message.
        unsafe {
            let hdc = HDC(hdc_wparam as *mut core::ffi::c_void);
            let _ = SetTextColor(hdc, COLORREF(self.text_color));
            let _ = SetBkColor(hdc, COLORREF(self.back_color));
        }
        self.brush.0 as isize
    }
}

impl Drop for EditControl {
    fn drop(&mut self) {
        // SAFETY: we own these GDI objects; the control dies with its parent window.
        unsafe {
            let _ = RemoveWindowSubclass(self.hwnd, Some(subclass_proc), 1);
            let _ = DestroyWindow(self.hwnd);
            let _ = DeleteObject(HGDIOBJ(self.brush.0));
        }
    }
}

/// Forwards navigation keys (Up/Down/Enter/Escape and Ctrl+F) from a child `EDIT`
/// control to its parent via `parent_msg` (`wparam = vk`, `lparam = edit_hwnd`).
/// If the parent returns non-zero, the key is consumed cleanly without a system beep.
pub fn install_key_forwarder(hwnd: *mut core::ffi::c_void, parent_msg: u32) {
    if hwnd.is_null() || parent_msg == 0 {
        return;
    }
    unsafe {
        let _ = SetWindowSubclass(
            HWND(hwnd),
            Some(forward_subclass_proc),
            2,
            parent_msg as usize,
        );
    }
}

unsafe extern "system" fn forward_subclass_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    refdata: usize,
) -> LRESULT {
    unsafe {
        if msg == WM_NCDESTROY as u32 {
            let _ = RemoveWindowSubclass(hwnd, Some(forward_subclass_proc), id);
        } else if msg == WM_KEYDOWN as u32 && refdata != 0 {
            let vk = wparam.0 as i32;
            let forward = matches!(vk, VK_UP | VK_DOWN | VK_RETURN | VK_ESCAPE)
                || (vk == b'F' as i32 && GetKeyState(VK_CONTROL) < 0);
            if forward {
                let parent = GetParent(hwnd);
                if !parent.0.is_null()
                    && SendMessageW(parent, refdata as u32, wparam, LPARAM(hwnd.0 as isize)).0 != 0
                {
                    return LRESULT(0);
                }
            }
        } else if msg == WM_CHAR as u32
            && (wparam.0 == VK_RETURN as usize || wparam.0 == VK_ESCAPE as usize)
        {
            return LRESULT(0);
        }
        DefSubclassProc(hwnd, msg, wparam, lparam)
    }
}

unsafe extern "system" fn subclass_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _id: usize,
    refdata: usize,
) -> LRESULT {
    // SAFETY: refdata is the `KeyHandler` fn pointer registered in `create`.
    unsafe {
        if msg == WM_KEYDOWN as u32 && refdata != 0 {
            let handler: KeyHandler = core::mem::transmute::<usize, KeyHandler>(refdata);
            match std::panic::catch_unwind(|| handler(wparam.0 as u32)) {
                Ok(true) => return LRESULT(0),
                Ok(false) => {},
                Err(_) => tracing::error!("panic in edit control key handler"),
            }
        }
        if msg == WM_CHAR as u32 && (wparam.0 == 13 || wparam.0 == 27) {
            return LRESULT(0); // swallow the beep for Enter/Esc
        }
        DefSubclassProc(hwnd, msg, wparam, lparam)
    }
}
