//! Shared offscreen Direct2D render target + DirectWrite text-format helpers.

use crate::stack::{self, RenderStack};
use pecofence_platform::fonts;
use std::rc::Rc;
use windows_canvas::{
    DrawingSession, FontWeight, GpuDevice, Matrix3x2, ParagraphAlignment, RenderTarget,
    TextAlignment, TextFormat, WordWrapping,
};
use windows_core::Result;

/// DPI scale factor clamped to at least 1.0 (96 DPI).
#[inline]
pub fn dpi_scale(dpi: u32) -> f32 {
    dpi.max(96) as f32 / 96.0
}

pub fn cjk_text_format(
    size: f32,
    weight: FontWeight,
    h: TextAlignment,
    v: ParagraphAlignment,
    wrap: WordWrapping,
) -> Result<TextFormat> {
    Ok(TextFormat::with_locale(fonts::cjk_ui_face(), size, weight, "zh-CN")?
        .with_alignment(h)
        .with_paragraph_alignment(v)
        .with_word_wrapping(wrap))
}

pub fn icon_text_format(size: f32) -> Result<TextFormat> {
    Ok(TextFormat::new(fonts::icon_face(), size)?
        .with_alignment(TextAlignment::Center)
        .with_paragraph_alignment(ParagraphAlignment::Center)
        .with_word_wrapping(WordWrapping::NoWrap))
}

/// Manages an offscreen Direct2D [`RenderTarget`] synchronized with the shared [`RenderStack`].
pub struct OffscreenTarget {
    stack: Option<Rc<RenderStack>>,
    device: GpuDevice,
    gpu_gen: u32,
    target: Option<RenderTarget>,
    size_px: (u32, u32),
}

impl OffscreenTarget {
    pub fn new_low_footprint() -> Result<Self> {
        let (device, _) = GpuDevice::new_low_footprint()?;
        Ok(Self {
            stack: None,
            device,
            gpu_gen: 0,
            target: None,
            size_px: (0, 0),
        })
    }

    pub fn with_stack(stack: Rc<RenderStack>) -> Self {
        let device = stack.gpu_device();
        let gpu_gen = stack.device_generation();
        Self {
            stack: Some(stack),
            device,
            gpu_gen,
            target: None,
            size_px: (0, 0),
        }
    }

    /// Drops the render target when the shared GPU device has been rebuilt.
    pub fn sync_gpu(&mut self) -> bool {
        let Some(stack) = &self.stack else {
            return false;
        };
        let generation = stack.device_generation();
        if generation != self.gpu_gen {
            self.device = stack.gpu_device();
            self.gpu_gen = generation;
            self.trim();
            return true;
        }
        false
    }

    pub fn size_px(&self) -> (u32, u32) {
        self.size_px
    }

    pub fn device(&self) -> GpuDevice {
        self.device.clone()
    }

    pub fn trim(&mut self) {
        self.target = None;
        self.size_px = (0, 0);
    }

    /// Ensures the offscreen target matches `(width_px, height_px)`.
    /// Returns `(gpu_rebuilt, target_recreated)`.
    pub fn prepare(&mut self, width_px: u32, height_px: u32) -> Result<(bool, bool)> {
        let gpu_rebuilt = self.sync_gpu();
        let w = width_px.max(1);
        let h = height_px.max(1);
        let mut target_recreated = gpu_rebuilt;
        if self.target.is_none() || self.size_px != (w, h) {
            self.target = Some(self.device.create_render_target(w, h)?);
            self.size_px = (w, h);
            target_recreated = true;
        }
        Ok((gpu_rebuilt, target_recreated))
    }

    /// Draws into the offscreen target (optionally wrapping a DPI-aware session) and reads BGRA
    /// pixels into `out`, reusing its allocation across frames.
    pub fn draw_pixels_into<F>(
        &mut self,
        width_px: u32,
        height_px: u32,
        dpi: Option<u32>,
        periodic: bool,
        out: &mut Vec<u8>,
        draw_fn: F,
    ) -> Result<()>
    where
        F: FnOnce(&DrawingSession) -> Result<()>,
    {
        self.prepare(width_px, height_px)?;
        let target = self.target.as_ref().expect("prepare creates render target");
        target.draw(|raw| match dpi {
            Some(d) => {
                let s = DrawingSession::from_borrowed_context_with_dpi(
                    raw.raw(),
                    Matrix3x2::identity(),
                    d.max(96) as f32,
                );
                draw_fn(&s)
            }
            None => draw_fn(raw),
        })?;
        target.read_pixels_into(out)?;
        if periodic {
            stack::note_periodic_draw();
        } else {
            stack::note_draw();
        }
        Ok(())
    }

    /// Draws into the offscreen target (optionally wrapping a DPI-aware session) and reads BGRA pixels.
    pub fn draw_pixels<F>(
        &mut self,
        width_px: u32,
        height_px: u32,
        dpi: Option<u32>,
        periodic: bool,
        draw_fn: F,
    ) -> Result<Vec<u8>>
    where
        F: FnOnce(&DrawingSession) -> Result<()>,
    {
        let mut pixels = Vec::new();
        self.draw_pixels_into(width_px, height_px, dpi, periodic, &mut pixels, draw_fn)?;
        Ok(pixels)
    }
}
