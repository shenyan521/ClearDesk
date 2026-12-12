//! Native double buffer for transient utility panels. No GPU device or render loop.
use crate::{HWND, RECT, paint::Font};
use std::cell::Cell;
use std::ptr::null_mut;
use windows_core::{Error, Result};
use windows_sys::Win32::Graphics::Gdi::*;

thread_local! {
    /// Lazily-created checkerboard pattern brush shared by all canvases on this thread,
    /// avoiding a 16x16 DIB allocation + GDI brush create/destroy on every single paint call.
    static CHECKER_BRUSH: Cell<HBRUSH> = const { Cell::new(null_mut()) };
}

fn thread_checker_brush() -> HBRUSH {
    CHECKER_BRUSH.with(|cell| {
        let existing = cell.get();
        if !existing.is_null() {
            return existing;
        }
        let mut pattern = Vec::with_capacity(16 * 16 * 4);
        for y in 0..16 {
            for x in 0..16 {
                let v = if (x / 8 + y / 8) % 2 == 0 { 194 } else { 226 };
                pattern.extend_from_slice(&[v, v, v, 255]);
            }
        }
        let Ok(tile) = Bitmap::from_bgra(&pattern, 16, 16) else {
            return null_mut();
        };
        let brush = unsafe { CreatePatternBrush(tile.handle) };
        cell.set(brush);
        brush
    })
}

/// Linearly blend two Win32 `COLORREF` (`0x00BBGGRR`) values by `t` in `0.0..=1.0`.
pub fn mix_color(a: u32, b: u32, t: f32) -> u32 {
    let t = t.clamp(0.0, 1.0);
    let ch = |shift: u32| -> u32 {
        let ca = ((a >> shift) & 0xFF) as f32;
        let cb = ((b >> shift) & 0xFF) as f32;
        (ca + (cb - ca) * t).round().clamp(0.0, 255.0) as u32
    };
    ch(0) | (ch(8) << 8) | (ch(16) << 16)
}
pub struct Bitmap {
    handle: HBITMAP,
    pub width: u32,
    pub height: u32,
}
impl Bitmap {
    pub fn from_bgra(bytes: &[u8], width: u32, height: u32) -> Result<Self> {
        unsafe {
            if bytes.len() != width as usize * height as usize * 4 {
                return Err(Error::empty());
            }
            let mut info: BITMAPINFO = std::mem::zeroed();
            info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
            info.bmiHeader.biWidth = width as i32;
            info.bmiHeader.biHeight = -(height as i32);
            info.bmiHeader.biPlanes = 1;
            info.bmiHeader.biBitCount = 32;
            let mut bits = null_mut();
            let handle =
                CreateDIBSection(null_mut(), &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            if handle.is_null() {
                return Err(Error::from_thread());
            }
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), bits.cast(), bytes.len());
            Ok(Self {
                handle,
                width,
                height,
            })
        }
    }
}
impl Drop for Bitmap {
    fn drop(&mut self) {
        unsafe {
            DeleteObject(self.handle);
        }
    }
}
pub struct Canvas {
    hwnd: HWND,
    dest: HDC,
    dc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    area: RECT,
    scale: f32,
    bits: *mut u8,
}
impl Canvas {
    /// Memory DC for custom GDI drawing, in buffer-local physical pixels. Nothing reaches
    /// the window until `present`; restore any GDI objects selected by the caller.
    pub fn hdc(&self) -> HDC {
        self.dc
    }
    pub fn new(hwnd: HWND, area: RECT, dpi: u32) -> Result<Self> {
        unsafe {
            let (w, h) = (area.right - area.left, area.bottom - area.top);
            if w <= 0 || h <= 0 {
                return Err(Error::empty());
            }
            // The popup keeps a native EDIT and buttons above its buffered chrome.
            // Exclude their client areas even when a parent-only invalidation repaints.
            let dest = GetDCEx(hwnd.0, std::ptr::null_mut(), DCX_CACHE | DCX_CLIPCHILDREN);
            let dc = CreateCompatibleDC(dest);
            let mut info: BITMAPINFO = std::mem::zeroed();
            info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
            info.bmiHeader.biWidth = w;
            info.bmiHeader.biHeight = -h;
            info.bmiHeader.biPlanes = 1;
            info.bmiHeader.biBitCount = 32;
            let mut bits = null_mut();
            let bitmap = CreateDIBSection(dest, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            if dest.is_null() || dc.is_null() || bitmap.is_null() {
                if !bitmap.is_null() {
                    DeleteObject(bitmap);
                }
                if !dc.is_null() {
                    DeleteDC(dc);
                }
                if !dest.is_null() {
                    ReleaseDC(hwnd.0, dest);
                }
                return Err(Error::from_thread());
            }
            let old = SelectObject(dc, bitmap);
            SetBkMode(dc, TRANSPARENT as i32);
            Ok(Self {
                hwnd,
                dest,
                dc,
                bitmap,
                old,
                area,
                scale: dpi as f32 / 96.0,
                bits: bits.cast(),
            })
        }
    }
    fn rect(&self, r: [f32; 4]) -> windows_sys::Win32::Foundation::RECT {
        windows_sys::Win32::Foundation::RECT {
            left: (r[0] * self.scale).round() as i32 - self.area.left,
            top: (r[1] * self.scale).round() as i32 - self.area.top,
            right: (r[2] * self.scale).round() as i32 - self.area.left,
            bottom: (r[3] * self.scale).round() as i32 - self.area.top,
        }
    }
    pub fn fill(&self, color: u32) {
        unsafe {
            let r = windows_sys::Win32::Foundation::RECT {
                left: 0,
                top: 0,
                right: self.area.right - self.area.left,
                bottom: self.area.bottom - self.area.top,
            };
            SetDCBrushColor(self.dc, color);
            FillRect(self.dc, &r, GetStockObject(DC_BRUSH) as HBRUSH);
        }
    }
    pub fn card(&self, r: [f32; 4], fill: u32, stroke: u32, selected: bool) {
        self.rounded(r, fill, stroke, selected, 9.0);
    }
    pub fn rounded_card(&self, r: [f32; 4], fill: u32, stroke: u32, selected: bool, radius: f32) {
        self.rounded(r, fill, stroke, selected, radius);
    }
    pub fn panel(&self, r: [f32; 4], fill: u32, stroke: u32) {
        self.rounded(r, fill, stroke, false, 16.0);
    }
    fn rounded(&self, r: [f32; 4], fill: u32, stroke: u32, selected: bool, radius: f32) {
        let rect = self.rect(r);
        let cw = self.area.right - self.area.left;
        let ch = self.area.bottom - self.area.top;
        let x0 = rect.left.clamp(0, cw);
        let y0 = rect.top.clamp(0, ch);
        let x1 = rect.right.clamp(0, cw);
        let y1 = rect.bottom.clamp(0, ch);
        let rw = (rect.right - rect.left) as f32;
        let rh = (rect.bottom - rect.top) as f32;
        if x1 <= x0 || y1 <= y0 || rw <= 1.0 || rh <= 1.0 {
            return;
        }
        let rad = (radius * self.scale).min(rw.min(rh) * 0.5).max(0.0);
        let sw = if stroke == fill {
            0.0
        } else if selected {
            (1.6 * self.scale).max(1.5)
        } else {
            self.scale.floor().max(1.0)
        };
        let fc = [(fill >> 16) as f32, ((fill >> 8) & 0xff) as f32, (fill & 0xff) as f32];
        let sc = [(stroke >> 16) as f32, ((stroke >> 8) & 0xff) as f32, (stroke & 0xff) as f32];
        let half_w = rw * 0.5;
        let half_h = rh * 0.5;
        let inner_w = half_w - rad;
        let inner_h = half_h - rad;
        unsafe {
            GdiFlush();
            let pixels = std::slice::from_raw_parts_mut(self.bits, (cw * ch * 4) as usize);
            let reach = (rad + sw + 1.5).ceil() as i32;
            let fill_px = [fc[0] as u8, fc[1] as u8, fc[2] as u8, 255];
            let mid_l = (rect.left + reach).clamp(x0, x1);
            let mid_r = (rect.right - reach).clamp(mid_l, x1);
            for y in y0..y1 {
                let ly = (y - rect.top) as f32 + 0.5;
                let dy = (ly - half_h).abs() - inner_h;
                let near_tb = (y - rect.top) < reach || (rect.bottom - 1 - y) < reach;
                if !near_tb {
                    let row_base = (y * cw) as usize;
                    for x in mid_l..mid_r {
                        let idx = (row_base + x as usize) * 4;
                        pixels[idx..idx + 4].copy_from_slice(&fill_px);
                    }
                }
                let spans = if near_tb {
                    [(x0, x1), (0, 0)]
                } else {
                    [(x0, mid_l), (mid_r, x1)]
                };
                let row_base = (y * cw) as usize;
                for (sx, ex) in spans {
                    for x in sx..ex {
                        let lx = (x - rect.left) as f32 + 0.5;
                        let dx = (lx - half_w).abs() - inner_w;
                        let d = if dx > 0.0 && dy > 0.0 {
                            dx.hypot(dy) - rad
                        } else {
                            dx.max(dy) - rad
                        };
                        let outer_cov = (0.5 - d).clamp(0.0, 1.0);
                        if outer_cov <= 0.0 {
                            continue;
                        }
                        let inner_cov = if sw > 0.0 {
                            (0.5 - (d + sw)).clamp(0.0, 1.0)
                        } else {
                            outer_cov
                        };
                        let idx = (row_base + x as usize) * 4;
                        if inner_cov >= 1.0 {
                            pixels[idx..idx + 4].copy_from_slice(&fill_px);
                            continue;
                        }
                        let border_w = (outer_cov - inner_cov).max(0.0);
                        let inv = 1.0 - outer_cov;
                        for c in 0..3 {
                            let blended = fc[c] * inner_cov
                                + sc[c] * border_w
                                + pixels[idx + c] as f32 * inv;
                            pixels[idx + c] = (blended + 0.5).clamp(0.0, 255.0) as u8;
                        }
                        pixels[idx + 3] = 255;
                    }
                }
            }
        }
    }
    pub fn text(&self, r: [f32; 4], text: &str, font: &Font, color: u32, wrap: bool) {
        let flags = if wrap {
            DT_WORDBREAK | DT_EDITCONTROL
        } else {
            DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS
        };
        self.draw_text(r, text, font, color, flags);
    }
    pub fn text_centered(&self, r: [f32; 4], text: &str, font: &Font, color: u32) {
        self.draw_text(
            r,
            text,
            font,
            color,
            DT_SINGLELINE | DT_VCENTER | DT_CENTER | DT_END_ELLIPSIS,
        );
    }
    fn draw_text(&self, r: [f32; 4], text: &str, font: &Font, color: u32, flags: u32) {
        unsafe {
            if text.is_empty() {
                return;
            }
            let mut rect = self.rect(r);
            let b: Vec<u16> = text.encode_utf16().collect();
            let old = SelectObject(self.dc, font.handle().0);
            SetTextColor(self.dc, color);
            DrawTextW(
                self.dc,
                b.as_ptr(),
                b.len() as i32,
                &mut rect,
                DT_NOPREFIX | flags,
            );
            SelectObject(self.dc, old);
        }
    }
    pub fn image(&self, r: [f32; 4], bitmap: &Bitmap) {
        self.draw_image(r, bitmap, true);
    }
    /// Application icons blend into the panel; only image previews need a checkerboard.
    pub fn icon(&self, r: [f32; 4], bitmap: &Bitmap) {
        self.draw_image(r, bitmap, false);
    }
    fn draw_image(&self, r: [f32; 4], bitmap: &Bitmap, checkerboard: bool) {
        unsafe {
            let rect = self.rect(r);
            let scale = ((rect.right - rect.left) as f32 / bitmap.width as f32)
                .min((rect.bottom - rect.top) as f32 / bitmap.height as f32);
            let w = (bitmap.width as f32 * scale).round() as i32;
            let h = (bitmap.height as f32 * scale).round() as i32;
            let image_rect = windows_sys::Win32::Foundation::RECT {
                left: rect.left + (rect.right - rect.left - w) / 2,
                top: rect.top + (rect.bottom - rect.top - h) / 2,
                right: rect.left + (rect.right - rect.left + w) / 2,
                bottom: rect.top + (rect.bottom - rect.top + h) / 2,
            };
            if checkerboard {
                let checker = thread_checker_brush();
                if !checker.is_null() {
                    FillRect(self.dc, &image_rect, checker);
                }
            }
            let source = CreateCompatibleDC(self.dc);
            let old = SelectObject(source, bitmap.handle);
            AlphaBlend(
                self.dc,
                rect.left + (rect.right - rect.left - w) / 2,
                rect.top + (rect.bottom - rect.top - h) / 2,
                w,
                h,
                source,
                0,
                0,
                bitmap.width as i32,
                bitmap.height as i32,
                BLENDFUNCTION {
                    BlendOp: AC_SRC_OVER as u8,
                    BlendFlags: 0,
                    SourceConstantAlpha: 255,
                    AlphaFormat: AC_SRC_ALPHA as u8,
                },
            );
            SelectObject(source, old);
            DeleteDC(source);
        }
    }
    pub fn present(&self) {
        unsafe {
            BitBlt(
                self.dest,
                self.area.left,
                self.area.top,
                self.area.right - self.area.left,
                self.area.bottom - self.area.top,
                self.dc,
                0,
                0,
                SRCCOPY,
            );
        }
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            DeleteObject(self.bitmap);
            DeleteDC(self.dc);
            ReleaseDC(self.hwnd.0, self.dest);
        }
    }
}
