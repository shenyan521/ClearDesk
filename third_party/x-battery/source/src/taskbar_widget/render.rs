//! Native taskbar text at its measured size, without stretching glyph outlines.

use crate::{tray_prefs::TrayKind, win32::Handle};
use std::{mem, ptr};
use winapi::{shared::windef::{HDC, HGDIOBJ, SIZE}, um::wingdi::*};

struct Font(HGDIOBJ);
impl Drop for Font {
    fn drop(&mut self) { unsafe { DeleteObject(self.0); } }
}

struct Dc(HDC);
impl Dc {
    fn new() -> Option<Self> {
        let dc = unsafe { CreateCompatibleDC(ptr::null_mut()) };
        (!dc.is_null()).then_some(Self(dc))
    }
}
impl Drop for Dc {
    fn drop(&mut self) { unsafe { DeleteDC(self.0); } }
}

struct Selection(HDC, HGDIOBJ);
impl Selection {
    fn new(dc: HDC, object: HGDIOBJ) -> Option<Self> {
        let old = unsafe { SelectObject(dc, object) };
        (!old.is_null() && old != HGDI_ERROR).then_some(Self(dc, old))
    }
}
impl Drop for Selection {
    fn drop(&mut self) { unsafe { SelectObject(self.0, self.1); } }
}

struct Dib { handle: HGDIOBJ, pixels: *mut u32 }
impl Dib {
    fn new(width: i32, height: i32) -> Option<Self> {
        if width <= 0 || height <= 0 { return None; }
        let mut info: BITMAPINFO = unsafe { mem::zeroed() };
        info.bmiHeader.biSize = mem::size_of::<BITMAPINFOHEADER>() as u32;
        info.bmiHeader.biWidth = width;
        info.bmiHeader.biHeight = -height;
        info.bmiHeader.biPlanes = 1;
        info.bmiHeader.biBitCount = 32;
        let mut bits = ptr::null_mut();
        let bitmap = unsafe { CreateDIBSection(ptr::null_mut(), &info, DIB_RGB_COLORS,
            &mut bits, ptr::null_mut(), 0) };
        if bitmap.is_null() { return None; }
        let dib = Self { handle: bitmap as _, pixels: bits.cast() };
        (!bits.is_null()).then_some(dib)
    }
}
impl Drop for Dib {
    fn drop(&mut self) { unsafe { DeleteObject(self.handle); } }
}

fn px(value: f32, scale: f32) -> i32 { (value * scale).round().max(1.0) as i32 }

fn native_font(candidates: &[(&str, f32)], scale: f32, weight: i32) -> Option<Font> {
    let dc = Dc::new()?;
    for (face, size) in candidates {
        let name = crate::win32::to_wide(face);
        let font = unsafe { CreateFontW(-px(*size, scale), 0, 0, 0, weight,
            0, 0, 0, DEFAULT_CHARSET as _, OUT_DEFAULT_PRECIS as _, CLIP_DEFAULT_PRECIS as _,
            ANTIALIASED_QUALITY as _, DEFAULT_PITCH as _, name.as_ptr()) };
        if font.is_null() { continue; }
        let font = Font(font as _);
        let _selection = Selection::new(dc.0, font.0)?;
        let mut actual = [0u16; 128];
        let length = unsafe { GetTextFaceW(dc.0, actual.len() as i32, actual.as_mut_ptr()) };
        let length = (length.max(0) as usize).min(actual.len());
        let end = actual[..length].iter().position(|c| *c == 0).unwrap_or(length);
        if String::from_utf16_lossy(&actual[..end]).eq_ignore_ascii_case(face) {
            return Some(font);
        }
    }
    None
}

struct Mask { width: i32, height: i32, alpha: Vec<u8> }
impl Mask {
    fn charging_bolt(scale: f32) -> Self {
        let (width, height) = (px(8.0, scale), px(12.0, scale));
        let outline = [(0.5, 0.0), (1.0, 0.0), (0.6, 0.4), (1.0, 0.4),
            (0.15, 1.0), (0.35, 0.6), (0.0, 0.6)];
        let mut alpha = Vec::with_capacity((width * height) as usize);
        for y in 0..height {
            for x in 0..width {
                let mut covered = 0;
                for sy in 0..4 { for sx in 0..4 {
                    let qx = (x as f32 + (sx as f32 + 0.5) / 4.0) / width as f32;
                    let qy = (y as f32 + (sy as f32 + 0.5) / 4.0) / height as f32;
                    let mut inside = false;
                    for index in 0..outline.len() {
                        let (ax, ay) = outline[index];
                        let (bx, by) = outline[(index + 1) % outline.len()];
                        if (ay > qy) != (by > qy) && qx < (bx - ax) * (qy - ay) / (by - ay) + ax {
                            inside = !inside;
                        }
                    }
                    covered += u32::from(inside);
                }}
                alpha.push((covered * 255 / 16) as u8);
            }
        }
        Self { width, height, alpha }
    }

    fn text(text: &str, font: &Font, light: bool) -> Option<Self> {
        let dc = Dc::new()?;
        let _font = Selection::new(dc.0, font.0)?;
        let text: Vec<_> = text.encode_utf16().collect();
        let mut size: SIZE = unsafe { mem::zeroed() };
        if unsafe { GetTextExtentPoint32W(dc.0, text.as_ptr(), text.len() as i32, &mut size) } == 0 {
            return None;
        }
        let (width, height) = (size.cx + 8, size.cy + 8);
        let dib = Dib::new(width, height)?;
        let _bitmap = Selection::new(dc.0, dib.handle)?;
        let pixels = unsafe { std::slice::from_raw_parts_mut(dib.pixels, (width * height) as usize) };
        pixels.fill(if light { 0x00ff_ffff } else { 0 });
        unsafe {
            SetBkMode(dc.0, TRANSPARENT as _);
            SetTextColor(dc.0, if light { 0 } else { 0x00ff_ffff });
            if TextOutW(dc.0, 4, 4, text.as_ptr(), text.len() as i32) == 0 { return None; }
            GdiFlush();
        }
        let coverage = |pixel: u32| {
            let shade = ((pixel & 255) + ((pixel >> 8) & 255) + ((pixel >> 16) & 255)) / 3;
            if light { (255 - shade) as u8 } else { shade as u8 }
        };
        let (mut left, mut top, mut right, mut bottom) = (width, height, -1, -1);
        for y in 0..height {
            for x in 0..width {
                if coverage(pixels[(y * width + x) as usize]) != 0 {
                    left = left.min(x); right = right.max(x);
                    top = top.min(y); bottom = bottom.max(y);
                }
            }
        }
        if right < left { return None; }
        let mut alpha = Vec::with_capacity(((right - left + 1) * (bottom - top + 1)) as usize);
        for y in top..=bottom {
            for x in left..=right { alpha.push(coverage(pixels[(y * width + x) as usize])); }
        }
        Some(Self { width: right - left + 1, height: bottom - top + 1, alpha })
    }
}

fn glyph(kind: TrayKind) -> &'static str {
    kind.fluent_glyph()
}

struct Item { icon: Mask, label: Mask, charge: Option<Mask>, icon_color: u32, color: u32 }

pub(super) struct Layout {
    items: Vec<Item>,
    charge_color: u32,
    light: bool,
    scale: f32,
    padding: i32,
    icon_gap: i32,
    device_gap: i32,
    charge_gap: i32,
}

impl Layout {
    pub fn new(content: &super::StripContent, light: bool, scale: f32) -> Option<Self> {
        if !content.is_displayable() || !scale.is_finite() || scale <= 0.0 { return None; }
        let text = native_font(&[("Segoe UI Variable Text", 13.0), ("Segoe UI", 12.0)], scale, FW_SEMIBOLD)?;
        let icons = native_font(&[("Segoe Fluent Icons", 16.0), ("Segoe MDL2 Assets", 16.0)], scale, FW_SEMIBOLD)?;
        let foreground = if light { 0xff16_1917 } else { 0xfff2_f5f1 };
        let muted = if light { 0xff5a_615c } else { 0xffa8_b0aa };
        let red = if light { 0xffc4_2b1c } else { 0xffff_6b6b };
        let items = if !content.items.is_empty() {
            content.items.iter().map(|item| Some(Item {
                icon: Mask::text(glyph(item.kind), &icons, light)?,
                label: Mask::text(&item.level.map(|v| v.label(true)).unwrap_or_else(|| "—".into()), &text, light)?,
                charge: if item.charging && item.level.is_some() {
                    Some(Mask::charging_bolt(scale))
                } else { None },
                icon_color: foreground,
                color: if item.level.is_some_and(|v| v.value <= item.low_threshold) { red } else { foreground },
            })).collect::<Option<Vec<_>>>()?
        } else {
            let empty_label = content.empty_label.as_deref().filter(|s| !s.is_empty())?;
            vec![Item {
                icon: Mask::text(glyph(TrayKind::Generic), &icons, light)?,
                label: Mask::text(empty_label, &text, light)?,
                charge: None,
                icon_color: muted,
                color: muted,
            }]
        };
        Some(Self { items,
            charge_color: crate::ui::theme::CHARGING_GREEN,
            light,
            scale,
            padding: px(6.0, scale), icon_gap: px(4.0, scale),
            device_gap: px(10.0, scale), charge_gap: px(2.0, scale),
        })
    }

    pub fn width(&self, count: usize) -> i32 {
        let count = count.min(self.items.len());
        if count == 0 { return 0; }
        self.padding * 2 + self.items[..count].iter().map(|item| {
            item.icon.width + self.icon_gap + item.label.width
                + item.charge.as_ref().map_or(0, |mark| self.charge_gap + mark.width)
        }).sum::<i32>() + self.device_gap * (count - 1) as i32
    }

    pub fn visible_count(&self, available: i32) -> usize {
        (1..=self.items.len()).rev().find(|count| self.width(*count) <= available).unwrap_or(0)
    }

    pub fn raster(&self, count: usize, height: i32, hovered: bool) -> Option<Raster> {
        let count = count.min(self.items.len());
        let width = self.width(count);
        if width <= 0 || height <= 0 { return None; }
        let mut raster = Raster { width, height, pixels: vec![0x0100_0000; (width * height) as usize] };
        if hovered {
            raster.hover_pill(self.light, self.scale);
        }
        let mut x = self.padding;
        for item in &self.items[..count] {
            raster.mask(&item.icon, x, item.icon_color);
            x += item.icon.width + self.icon_gap;
            raster.mask(&item.label, x, item.color);
            x += item.label.width;
            if let Some(mark) = &item.charge {
                x += self.charge_gap;
                raster.mask(mark, x, self.charge_color);
                x += mark.width;
            }
            x += self.device_gap;
        }
        Some(raster)
    }
}

pub(super) struct Raster { pub width: i32, pub height: i32, pub pixels: Vec<u32> }
impl Raster {
    /// 绘制 Win11 风格的悬停圆角胶囊底色（2×2 超采样抗锯齿，严格保持预乘 alpha 不变量）。
    fn hover_pill(&mut self, light: bool, scale: f32) {
        let inset_x = px(1.0, scale) as f32;
        let inset_y = px(4.0, scale).min((self.height / 4).max(1)) as f32;
        let left = inset_x;
        let top = inset_y;
        let right = (self.width as f32 - inset_x).max(left + 1.0);
        let bottom = (self.height as f32 - inset_y).max(top + 1.0);
        let radius = px(5.0, scale)
            .min(((right - left) / 2.0) as i32)
            .min(((bottom - top) / 2.0) as i32)
            .max(1) as f32;
        let (rgb, max_alpha): (u32, u32) = if light {
            (0x0000_0000, 18)
        } else {
            (0x00ff_ffff, 28)
        };
        let inside_rounded = |qx: f32, qy: f32| -> bool {
            if qx < left || qx >= right || qy < top || qy >= bottom {
                return false;
            }
            let cx = if qx < left + radius {
                left + radius
            } else if qx > right - radius {
                right - radius
            } else {
                return true;
            };
            let cy = if qy < top + radius {
                top + radius
            } else if qy > bottom - radius {
                bottom - radius
            } else {
                return true;
            };
            let dx = qx - cx;
            let dy = qy - cy;
            dx * dx + dy * dy <= radius * radius
        };
        for y in 0..self.height {
            for x in 0..self.width {
                let mut covered = 0u32;
                for sy in 0..2 {
                    for sx in 0..2 {
                        let qx = x as f32 + (sx as f32 + 0.5) * 0.5;
                        let qy = y as f32 + (sy as f32 + 0.5) * 0.5;
                        covered += u32::from(inside_rounded(qx, qy));
                    }
                }
                if covered == 0 {
                    continue;
                }
                let a = ((max_alpha * covered + 2) / 4).clamp(1, 255);
                let r = (((rgb >> 16) & 255) * a / 255).min(a);
                let g = (((rgb >> 8) & 255) * a / 255).min(a);
                let b = ((rgb & 255) * a / 255).min(a);
                self.pixels[(y * self.width + x) as usize] = (a << 24) | (r << 16) | (g << 8) | b;
            }
        }
    }

    fn mask(&mut self, mask: &Mask, left: i32, color: u32) {
        let top = (self.height - mask.height) / 2;
        for y in 0..mask.height {
            for x in 0..mask.width {
                let (dx, dy) = (left + x, top + y);
                if dx < 0 || dx >= self.width || dy < 0 || dy >= self.height { continue; }
                let sa = mask.alpha[(y * mask.width + x) as usize] as u32;
                if sa == 0 { continue; }
                let sr = ((color >> 16) & 255u32) * sa / 255;
                let sg = ((color >> 8) & 255u32) * sa / 255;
                let sb = (color & 255u32) * sa / 255;
                let idx = (dy * self.width + dx) as usize;
                let dst = self.pixels[idx];
                let da = dst >> 24;
                let dr = (dst >> 16) & 255;
                let dg = (dst >> 8) & 255;
                let db = dst & 255;
                let inv = 255 - sa;
                let out_a = (sa + (da * inv + 127) / 255).clamp(1, 255);
                let out_r = (sr + (dr * inv + 127) / 255).min(out_a);
                let out_g = (sg + (dg * inv + 127) / 255).min(out_a);
                let out_b = (sb + (db * inv + 127) / 255).min(out_a);
                self.pixels[idx] = (out_a << 24) | (out_r << 16) | (out_g << 8) | out_b;
            }
        }
    }

    pub fn bitmap(&self) -> Option<Handle> {
        let dib = Dib::new(self.width, self.height)?;
        unsafe { ptr::copy_nonoverlapping(self.pixels.as_ptr(), dib.pixels, self.pixels.len()); }
        let handle = dib.handle as Handle;
        mem::forget(dib);
        Some(handle)
    }
}

#[cfg(test)]
mod tests {
    use super::super::{StripContent, StripItem};
    use super::*;
    fn item(value: u8, kind: TrayKind) -> StripItem {
        StripItem {
            level: Some(crate::device::BatteryPercent { value, approximate: false }),
            charging: false,
            kind,
            low_threshold: crate::settings::DEFAULT_LOW_BATTERY_THRESHOLD,
        }
    }
    fn content(items: Vec<StripItem>) -> StripContent {
        StripContent { items, empty_label: None }
    }

    #[test]
    fn native_layout_fits_whole_devices_and_single_device_keeps_its_icon() {
        let items = [item(75, TrayKind::Mouse), item(100, TrayKind::Keyboard),
            item(18, TrayKind::Headset), item(67, TrayKind::Gamepad)];
        for scale in [1.0, 1.25, 1.5, 2.0] {
            let layout = Layout::new(&content(items.to_vec()), true, scale).expect("native fonts");
            let one = Layout::new(&content(items[..1].to_vec()), true, scale).unwrap();
            assert_eq!(one.width(1), layout.width(1));
            assert!(one.items[0].icon.width > 0);
            assert!(layout.width(2) < (130.0 * scale) as i32);
            assert!(layout.width(4) < (260.0 * scale) as i32);
            for count in 1..=items.len() {
                assert_eq!(layout.visible_count(layout.width(count)), count);
                assert_eq!(layout.visible_count(layout.width(count) - 1), count - 1);
            }
            assert_eq!(layout.visible_count(0), 0);
        }
    }

    #[test]
    fn charging_mark_has_a_solid_green_core_at_every_scale() {
        for scale in [1.0, 1.25, 1.5, 2.0] {
            for light in [true, false] {
                let mut data = item(100, TrayKind::Keyboard);
                data.charging = true;
                let layout = Layout::new(&content(vec![data]), light, scale).unwrap();
                let mark = layout.items[0].charge.as_ref().unwrap();
                assert_eq!((mark.width, mark.height), (px(8.0, scale), px(12.0, scale)));
                assert!(mark.alpha.iter().filter(|&&a| a == 255).count() >= (12.0 * scale * scale) as usize);
                let raster = layout.raster(1, px(40.0, scale), false).unwrap();
                assert!(raster.pixels.contains(&layout.charge_color));
                let color = layout.charge_color;
                assert!((color >> 8) & 255 > (color >> 16) & 255);
                assert!((color >> 8) & 255 > color & 255);
            }
        }
    }

    #[test]
    fn native_font_rasters_keep_size_alpha_and_center_at_each_taskbar_scale() {
        for scale in [1.0, 1.25, 1.5, 2.0] {
            for light in [true, false] {
                for value in [5, 11, 75, 100] {
                    let mut data = item(value, TrayKind::Mouse);
                    data.charging = value == 100;
                    data.level.as_mut().unwrap().approximate = value == 5;
                    let layout = Layout::new(&content(vec![data]), light, scale).unwrap();
                    let label = &layout.items[0].label;
                    assert!(label.height <= px(11.0, scale) + 1);
                    assert!(label.height >= px(7.0, scale));
                    let height = px(40.0, scale);
                    let raster = layout.raster(1, height, false).unwrap();
                    let first = layout.padding + layout.items[0].icon.width + layout.icon_gap;
                    let rows: Vec<_> = (0..height).filter(|y| (first..first + label.width)
                        .any(|x| raster.pixels[(y * raster.width + x) as usize] >> 24 > 32)).collect();
                    let center = (rows.first().unwrap() + rows.last().unwrap() + 1) as f32 / 2.0;
                    assert!((center - height as f32 / 2.0).abs() <= 1.0);
                    for pixel in &raster.pixels {
                        assert!([0, 8, 16].into_iter().all(|s| (pixel >> s) & 255 <= pixel >> 24));
                    }
                    // Empty space is a hit target too; clicks must not fall through to Explorer.
                    assert!(raster.pixels.iter().all(|pixel| pixel >> 24 != 0));
                    let bitmap = raster.bitmap().expect("native DIB");
                    unsafe { crate::win32::DeleteObject(bitmap); }
                }
            }
        }
    }

    #[test]
    fn empty_placeholder_renders_muted_icon_and_label_at_every_taskbar_scale() {
        assert!(Layout::new(&content(Vec::new()), true, 1.0).is_none());
        for label in ["暂无设备", "No devices", "未选择设备", "No devices selected", "暂无电量", "Battery unavailable"] {
            let empty = StripContent {
                items: Vec::new(),
                empty_label: Some(label.into()),
            };
            for scale in [1.0, 1.25, 1.5, 2.0] {
                for light in [true, false] {
                    let layout = Layout::new(&empty, light, scale).expect("empty placeholder");
                    assert_eq!(layout.visible_count(layout.width(1)), 1);
                    assert_eq!(layout.visible_count(layout.width(1) - 1), 0);
                    let raster = layout.raster(1, px(40.0, scale), false).unwrap();
                    assert!(raster.pixels.iter().all(|pixel| pixel >> 24 != 0));
                    let bitmap = raster.bitmap().expect("native DIB");
                    unsafe { crate::win32::DeleteObject(bitmap); }
                }
            }
        }
    }

    #[test]
    fn hover_pill_and_custom_low_threshold_render_cleanly() {
        let mut mouse = item(25, TrayKind::Mouse);
        mouse.low_threshold = 30;
        let mut keyboard = item(18, TrayKind::Keyboard);
        keyboard.low_threshold = 10;
        let custom = StripContent {
            items: vec![mouse, keyboard],
            empty_label: None,
        };
        let layout = Layout::new(&custom, false, 1.0).unwrap();
        assert_eq!(layout.items[0].color, 0xffff_6b6b);
        assert_eq!(layout.items[1].color, 0xfff2_f5f1);

        for light in [true, false] {
            let layout = Layout::new(&custom, light, 1.25).unwrap();
            let idle = layout.raster(2, px(40.0, 1.25), false).unwrap();
            let hovered = layout.raster(2, px(40.0, 1.25), true).unwrap();
            assert_ne!(idle.pixels, hovered.pixels);
            for pixel in &hovered.pixels {
                assert_ne!(pixel >> 24, 0);
                assert!([0, 8, 16].into_iter().all(|s| (pixel >> s) & 255 <= pixel >> 24));
            }
        }
    }
}
