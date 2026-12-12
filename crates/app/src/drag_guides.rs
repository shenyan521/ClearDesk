//! Alignment guides while a fence is dragged or resized (`snapping.guideLines`): thin
//! click-through layered windows along the edges it lines up with and the screen centre lines
//! it snapped to, placed directly above the moving fence.

use crate::overlay::FadeOverlay;
use pecofence_platform::window::{ClassOptions, WindowClass};
use pecofence_platform::{HWND, desktop};
use pecofence_render::offscreen::dpi_scale;
use windows_core::Result;

pub const DRAG_GUIDE_CLASS: &str = "ClearDesk.DragGuide";
const FADE_TIMER: usize = 4;

/// How far a guide runs past the edges it joins, fading out, in DIPs.
const OVERHANG_DIP: f32 = 12.0;

/// One guide in screen px: a vertical line at x = `at` (horizontal at y = `at` otherwise),
/// running from `from` to `to` along it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GuideLine {
    pub vertical: bool,
    pub at: i32,
    pub from: i32,
    pub to: i32,
}

/// Window bounds (x, y, w, h) of `line` and the width of its dark edges, at `scale`: a 1 DIP
/// white core centred on the edge between a dark hairline on each side.
fn bounds(line: &GuideLine, scale: f32) -> ((i32, i32, i32, i32), i32, i32) {
    let core = scale.round().max(1.0) as i32;
    let hair = (scale * 0.5).round().max(1.0) as i32;
    let overhang = (OVERHANG_DIP * scale).round() as i32;
    let across = line.at - core / 2 - hair;
    let thick = core + 2 * hair;
    let along = line.from - overhang;
    let len = line.to - line.from + 2 * overhang;
    let rect = if line.vertical {
        (across, along, thick, len)
    } else {
        (along, across, len, thick)
    };
    (rect, hair, overhang)
}

/// Premultiplied BGRA for a `w` x `h` px guide: white core, dark edges, ends fading out over
/// `fade` px.
fn render(w: i32, h: i32, vertical: bool, hair: i32, fade: i32) -> Vec<u8> {
    let (across, along) = if vertical { (w, h) } else { (h, w) };
    let fade = fade.max(1) as f32;
    let mut row = vec![[0u8; 4]; across.max(0) as usize];
    for (a, px) in row.iter_mut().enumerate() {
        let core = a as i32 >= hair && (a as i32) < across - hair;
        let (c, alpha) = if core { (1.0, 0.9) } else { (0.0, 0.4) };
        let v = (c * alpha * 255.0f32).round() as u8;
        *px = [v, v, v, (alpha * 255.0).round() as u8];
    }
    let mut bgra = vec![0u8; (w * h * 4) as usize];
    for along_i in 0..along.max(0) {
        let end = ((along_i.min(along - 1 - along_i) as f32 + 0.5) / fade).min(1.0);
        for (a, base) in row.iter().enumerate() {
            let (x, y) = if vertical {
                (a as i32, along_i)
            } else {
                (along_i, a as i32)
            };
            let i = ((y * w + x) * 4) as usize;
            bgra[i] = (base[0] as f32 * end).round() as u8;
            bgra[i + 1] = (base[1] as f32 * end).round() as u8;
            bgra[i + 2] = (base[2] as f32 * end).round() as u8;
            bgra[i + 3] = (base[3] as f32 * end).round() as u8;
        }
    }
    bgra
}

struct LineWindow {
    overlay: FadeOverlay<(i32, i32, bool)>,
}

impl LineWindow {
    fn create(class: &WindowClass) -> Result<Self> {
        Ok(Self {
            overlay: FadeOverlay::create(class, "drag guide", FADE_TIMER)?,
        })
    }

    fn show(&mut self, line: &GuideLine, scale: f32, above: HWND) {
        let ((x, y, w, h), hair, fade) = bounds(line, scale);
        self.overlay.show_with(
            (w, h, line.vertical),
            x,
            y,
            w,
            h,
            110,
            "drag guide",
            |hwnd| {
                let _ = desktop::insert_above(hwnd, above);
            },
            || render(w, h, line.vertical, hair, fade),
        );
    }

    fn hide(&mut self) {
        self.overlay.hide();
    }
}

pub struct DragGuides {
    class: WindowClass,
    /// One window per guide on screen, created on first use and reused.
    lines: Vec<LineWindow>,
}

impl DragGuides {
    pub fn create() -> Result<Self> {
        Ok(Self {
            class: WindowClass::register(DRAG_GUIDE_CLASS, ClassOptions::default())?,
            lines: Vec::new(),
        })
    }

    /// Shows `lines` (and hides any others) directly above `moving` in the z-order.
    pub fn show(&mut self, lines: &[GuideLine], dpi: u32, moving: HWND) {
        while self.lines.len() < lines.len() {
            match LineWindow::create(&self.class) {
                Ok(w) => self.lines.push(w),
                Err(e) => {
                    tracing::warn!(error = %e, "drag guide window unavailable");
                    break;
                }
            }
        }
        let scale = dpi_scale(dpi);
        for (i, w) in self.lines.iter_mut().enumerate() {
            match lines.get(i) {
                Some(line) => w.show(line, scale, moving),
                None => w.hide(),
            }
        }
    }

    pub fn hide(&mut self) {
        for w in &mut self.lines {
            w.hide();
        }
    }

    /// Window rects of the guides on screen, for test dumps.
    pub fn shown(&self) -> Vec<pecofence_platform::RECT> {
        self.lines
            .iter()
            .filter(|w| w.overlay.is_shown())
            .map(|w| w.overlay.window_rect())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// At 200 % the core is 2 px straddling the edge with a 1 px dark hairline each side, and
    /// the line runs 24 px past both ends.
    #[test]
    fn guide_straddles_the_edge_and_overhangs_both_ends() {
        let line = GuideLine {
            vertical: true,
            at: 100,
            from: 50,
            to: 250,
        };
        let ((x, y, w, h), hair, fade) = bounds(&line, 2.0);
        assert_eq!((x, w, hair), (98, 4, 1));
        assert_eq!((y, h, fade), (26, 248, 24));
        let px = render(w, h, true, hair, fade);
        let at = |x: i32, y: i32| px[((y * w + x) * 4 + 3) as usize];
        assert_eq!(at(1, h / 2), 230, "white core");
        assert_eq!(at(0, h / 2), 102, "dark hairline");
        assert!(at(1, 0) < 10, "fades out at the end");
        let flat = GuideLine {
            vertical: false,
            ..line
        };
        let ((_, fy, fw, fh), _, _) = bounds(&flat, 1.0);
        assert_eq!((fy, fw, fh), (99, 224, 3));
    }
}
