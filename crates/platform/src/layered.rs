//! Per-pixel-alpha layered windows (`UpdateLayeredWindow`), used for the fence shadow.

use crate::bindings::*;
use windows_core::{Error, Result};

/// A premultiplied BGRA image in a GDI DIB section (selected into its own memory DC), ready
/// to present to a `WS_EX_LAYERED` window. After presenting, the window keeps the content:
/// drop the image and use [`set_alpha`] for fades. The GDI objects are released on drop.
pub struct LayeredImage {
    mem: HDC,
    dib: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u8,
    width: i32,
    height: i32,
}

/// Allocates a 32-bit top-down BGRA DIB section (`w` × `h`). Caller owns the `HBITMAP`.
pub(crate) unsafe fn create_top_down_dib(
    hdc: Option<HDC>,
    w: i32,
    h: i32,
) -> Result<(HBITMAP, *mut u8)> {
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h, // top-down
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB as u32,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits: *mut core::ffi::c_void = core::ptr::null_mut();
    // SAFETY: caller ensures `hdc` (if Some) is valid and `w`/`h` are positive.
    let dib = unsafe { CreateDIBSection(hdc, &info, DIB_RGB_COLORS as u32, &mut bits, None, 0) };
    if dib.0.is_null() || bits.is_null() {
        return Err(Error::from_thread());
    }
    Ok((dib, bits.cast()))
}

impl LayeredImage {
    /// Uploads a `w` x `h` premultiplied BGRA image (`bgra.len()` must be `w * h * 4`).
    pub fn new(w: i32, h: i32, bgra: &[u8]) -> Result<Self> {
        if w <= 0 || h <= 0 || bgra.len() != (w * h * 4) as usize {
            return Err(Error::from_hresult(E_INVALIDARG));
        }
        // SAFETY: the DIB section's bits are written before use and the buffer size matches
        // the header; the DC and bitmap created here are owned by the returned value and
        // released in `Drop` (or right here on failure).
        unsafe {
            let screen = GetDC(None);
            let mem = CreateCompatibleDC(Some(screen));
            let dib_res = create_top_down_dib(Some(screen), w, h);
            let _ = ReleaseDC(None, screen);
            let (dib, bits) = match dib_res {
                Ok(pair) => pair,
                Err(err) => {
                    let _ = DeleteDC(mem);
                    return Err(err);
                }
            };
            core::ptr::copy_nonoverlapping(bgra.as_ptr(), bits, bgra.len());
            let old = SelectObject(mem, HGDIOBJ(dib.0));
            Ok(Self {
                mem,
                dib,
                old,
                bits,
                width: w,
                height: h,
            })
        }
    }

    /// Pixel size of the image.
    pub fn size(&self) -> (i32, i32) {
        (self.width, self.height)
    }

    /// Captures one screen rectangle (physical pixels) into an opaque image. The drop mask shows
    /// the wallpaper that was under the icon column before Explorer's layout clamped the parked
    /// members, so the strip matches its surroundings while it covers the forced paint.
    pub fn capture(x: i32, y: i32, w: i32, h: i32) -> Result<Self> {
        if w <= 0 || h <= 0 {
            return Err(Error::from_hresult(E_INVALIDARG));
        }
        // SAFETY: the DIB is created and written before use; every GDI object is released on
        // success in `Drop` and explicitly on failure.
        unsafe {
            let screen = GetDC(None);
            let mem = CreateCompatibleDC(Some(screen));
            let (dib, bits) = match create_top_down_dib(Some(screen), w, h) {
                Ok(pair) => pair,
                Err(err) => {
                    let _ = DeleteDC(mem);
                    let _ = ReleaseDC(None, screen);
                    return Err(err);
                }
            };
            let old = SelectObject(mem, HGDIOBJ(dib.0));
            windows_core::link!("gdi32.dll" "system" fn BitBlt(
                hdc: HDC, x: i32, y: i32, cx: i32, cy: i32,
                hdc_src: HDC, x1: i32, y1: i32, rop: u32
            ) -> i32);
            let copied = BitBlt(mem, 0, 0, w, h, screen, x, y, 0x00CC_0020);
            let _ = ReleaseDC(None, screen);
            if copied == 0 {
                let err = Error::from_thread();
                let _ = SelectObject(mem, old);
                let _ = DeleteObject(HGDIOBJ(dib.0));
                let _ = DeleteDC(mem);
                return Err(err);
            }
            let len = (w * h * 4) as usize;
            let pixels = core::slice::from_raw_parts_mut(bits, len);
            // GetDIBits/BitBlt leave the alpha byte undefined; the mask is opaque.
            for alpha in pixels.iter_mut().skip(3).step_by(4) {
                *alpha = 255;
            }
            Ok(Self {
                mem,
                dib,
                old,
                bits,
                width: w,
                height: h,
            })
        }
    }

    /// Overwrites the DIB section's premultiplied BGRA pixels in place so animated layered
    /// windows can reuse a single GDI bitmap and DC across frames with zero kernel allocation.
    pub fn update_pixels(&mut self, bgra: &[u8]) -> Result<()> {
        let expected = (self.width * self.height * 4) as usize;
        if bgra.len() != expected || self.bits.is_null() {
            return Err(Error::from_hresult(E_INVALIDARG));
        }
        // SAFETY: `self.bits` points to the live `width * height * 4` DIB section backing
        // `self.dib`, which remains valid until `Drop`.
        unsafe {
            core::ptr::copy_nonoverlapping(bgra.as_ptr(), self.bits, expected);
        }
        Ok(())
    }

    /// Presents the image to `hwnd` at (`x`, `y`) (screen pixels), sizing the window to the
    /// image. `alpha` is the constant alpha multiplied into every pixel
    /// (`SourceConstantAlpha`): 255 shows the image as is, smaller values fade the whole window
    /// without re-rendering it.
    pub fn present(&self, hwnd: HWND, x: i32, y: i32, alpha: u8) -> Result<()> {
        // SAFETY: the memory DC still has the DIB selected (both live as long as `self`); the
        // screen DC is released before returning.
        unsafe {
            let screen = GetDC(None);
            let dst = POINT { x, y };
            let size = SIZE {
                cx: self.width,
                cy: self.height,
            };
            let src = POINT { x: 0, y: 0 };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: alpha,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            let ok = UpdateLayeredWindow(
                hwnd,
                Some(screen),
                Some(&dst),
                Some(&size),
                Some(self.mem),
                Some(&src),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA as u32,
            );
            let _ = ReleaseDC(None, screen);
            ok.ok()
        }
    }
}

/// Repositions a layered window using its last presented pixels.
pub fn move_to(hwnd: HWND, x: i32, y: i32) -> Result<()> {
    let destination = POINT { x, y };
    // With a null source DC the compositor keeps the surface, size and blend state.
    unsafe {
        UpdateLayeredWindow(hwnd, None, Some(&destination), None, None, None, COLORREF(0), None, 0).ok()
    }
}

/// Changes only the constant alpha of a layered window whose content was presented before.
/// The system keeps that content, so the source bitmap may already be gone
/// (`UpdateLayeredWindow` with a NULL source DC: "the shape and visual context of the window
/// will not change").
pub fn set_alpha(hwnd: HWND, alpha: u8) -> Result<()> {
    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: alpha,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };
    // SAFETY: plain call; every optional pointer is NULL except the blend on the stack.
    unsafe {
        UpdateLayeredWindow(
            hwnd,
            None,
            None,
            None,
            None,
            None,
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA as u32,
        )
        .ok()
    }
}

impl Drop for LayeredImage {
    fn drop(&mut self) {
        // SAFETY: the objects were created in `new` and are released exactly once here.
        unsafe {
            let _ = SelectObject(self.mem, self.old);
            let _ = DeleteObject(HGDIOBJ(self.dib.0));
            let _ = DeleteDC(self.mem);
        }
    }
}
