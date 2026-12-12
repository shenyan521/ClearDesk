//! Small GDI painting for the native popups (the Peek search box): solid fills and one line of
//! text between `BeginPaint` / `EndPaint`.

use crate::bindings::*;
use crate::wide::to_wide;
use windows_core::PCWSTR;

/// A GDI font, deleted on drop.
pub struct Font(HFONT);

impl Font {
    pub fn handle(&self) -> HFONT {
        self.0
    }
    /// `face` at an em height of `size_dip` DIPs for `dpi`.
    pub fn new(face: &str, size_dip: f32, dpi: u32) -> Self {
        let face = to_wide(face);
        // SAFETY: the face buffer outlives the call.
        let font = unsafe {
            CreateFontW(
                -(size_dip * dpi as f32 / 96.0).round() as i32,
                0,
                0,
                0,
                FW_NORMAL,
                0,
                0,
                0,
                DEFAULT_CHARSET as u32,
                OUT_DEFAULT_PRECIS as u32,
                CLIP_DEFAULT_PRECIS as u32,
                CLEARTYPE_QUALITY as u32,
                (DEFAULT_PITCH | FF_DONTCARE) as u32,
                PCWSTR(face.as_ptr()),
            )
        };
        Self(font)
    }
}

impl Drop for Font {
    fn drop(&mut self) {
        // SAFETY: we own the font; it is not selected into any DC once painting ended.
        unsafe {
            let _ = DeleteObject(HGDIOBJ(self.0.0));
        }
    }
}

/// One `WM_PAINT`: begun on creation, ended on drop.
pub struct Paint {
    hwnd: HWND,
    ps: PAINTSTRUCT,
}

impl Paint {
    pub fn begin(hwnd: HWND) -> Self {
        let mut ps = PAINTSTRUCT::default();
        // SAFETY: `ps` lives in the returned value until `EndPaint` in drop.
        unsafe {
            BeginPaint(hwnd, &mut ps);
        }
        Self { hwnd, ps }
    }
}

impl Drop for Paint {
    fn drop(&mut self) {
        // SAFETY: ends the paint begun in `begin` with the same structure.
        unsafe {
            let _ = EndPaint(self.hwnd, &self.ps);
        }
    }
}

/// Asks for a repaint of the whole client area (background included).
pub fn invalidate(hwnd: HWND) {
    // SAFETY: plain FFI call.
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, true);
    }
}
