//! Alpha-only image buffer and helpers used for window shadows and icon effects.

/// A 32-bit BGRA image buffer (premultiplied alpha when transparent).
#[derive(Clone, Debug, Default)]
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

impl Image {
    pub fn solid(width: u32, height: u32, color: [u8; 3]) -> Self {
        let mut bgra = Vec::with_capacity((width * height * 4) as usize);
        for _ in 0..width * height {
            bgra.extend_from_slice(&[color[2], color[1], color[0], 255]);
        }
        Self {
            width,
            height,
            bgra,
        }
    }

    /// Icon Tint: pulls every pixel toward `tint` scaled by its own luminance (a colour wash that
    /// keeps the icon's shading), by `strength` (0..1). Premultiplied BGRA in, same out.
    pub fn colorize(&mut self, tint: [u8; 3], strength: f32) {
        let k = strength.clamp(0.0, 1.0);
        let (tr, tg, tb) = (
            tint[0] as f32 / 255.0,
            tint[1] as f32 / 255.0,
            tint[2] as f32 / 255.0,
        );
        for px in self.bgra.as_chunks_mut::<4>().0 {
            let (b, g, r) = (px[0] as f32, px[1] as f32, px[2] as f32);
            let lum = 0.2126 * r + 0.7152 * g + 0.0722 * b;
            px[2] = (r + (lum * tr - r) * k).round().clamp(0.0, 255.0) as u8;
            px[1] = (g + (lum * tg - g) * k).round().clamp(0.0, 255.0) as u8;
            px[0] = (b + (lum * tb - b) * k).round().clamp(0.0, 255.0) as u8;
        }
    }

    /// Chameleon: desaturate by `desat` (0..1) and multiply the opacity by `alpha`.
    pub fn fade(&mut self, desat: f32, alpha: f32) {
        let d = desat.clamp(0.0, 1.0);
        let a = alpha.clamp(0.0, 1.0);
        for px in self.bgra.as_chunks_mut::<4>().0 {
            let (b, g, r) = (px[0] as f32, px[1] as f32, px[2] as f32);
            let lum = 0.2126 * r + 0.7152 * g + 0.0722 * b;
            px[2] = ((r + (lum - r) * d) * a).round().clamp(0.0, 255.0) as u8;
            px[1] = ((g + (lum - g) * d) * a).round().clamp(0.0, 255.0) as u8;
            px[0] = ((b + (lum - b) * d) * a).round().clamp(0.0, 255.0) as u8;
            px[3] = (px[3] as f32 * a).round().clamp(0.0, 255.0) as u8;
        }
    }

    /// Three-pass box blur ≈ Gaussian on the alpha channel for black premultiplied shadow masks.
    pub fn blur_alpha(&mut self, sigma: f32) {
        if sigma <= 0.5 || self.width < 3 || self.height < 3 {
            return;
        }
        let w = self.width as usize;
        let h = self.height as usize;
        let mut alpha: Vec<u8> = self.bgra.as_chunks::<4>().0.iter().map(|p| p[3]).collect();
        let mut tmp = vec![0; alpha.len()];
        let mut sums = vec![0i32; w];
        for radius in gaussian_box_radii(sigma) {
            let norm = 1.0 / (2 * radius + 1) as f32;
            for y in 0..h {
                let row = y * w;
                let mut sum = 0i32;
                for x in -radius..=radius {
                    sum += alpha[row + x.clamp(0, w as i32 - 1) as usize] as i32;
                }
                for x in 0..w {
                    tmp[row + x] = (sum as f32 * norm).round() as u8;
                    let add = (x as i32 + radius + 1).min(w as i32 - 1) as usize;
                    let sub = (x as i32 - radius).max(0) as usize;
                    sum += alpha[row + add] as i32 - alpha[row + sub] as i32;
                }
            }
            sums.fill(0);
            for y in -radius..=radius {
                let row = y.clamp(0, h as i32 - 1) as usize * w;
                for x in 0..w {
                    sums[x] += tmp[row + x] as i32;
                }
            }
            for y in 0..h {
                let row = y * w;
                let add = (y as i32 + radius + 1).min(h as i32 - 1) as usize * w;
                let sub = (y as i32 - radius).max(0) as usize * w;
                for x in 0..w {
                    alpha[row + x] = (sums[x] as f32 * norm).round() as u8;
                    sums[x] += tmp[add + x] as i32 - tmp[sub + x] as i32;
                }
            }
        }
        for (pixel, alpha) in self.bgra.as_chunks_mut::<4>().0.iter_mut().zip(alpha) {
            pixel[3] = alpha;
        }
    }
}

fn gaussian_box_radii(sigma: f32) -> [i32; 3] {
    let n = 3.0f32;
    let ideal = (12.0 * sigma * sigma / n + 1.0).sqrt();
    let mut wl = ideal.floor() as i32;
    if wl % 2 == 0 {
        wl -= 1;
    }
    let wu = wl + 2;
    let m = ((12.0 * sigma * sigma - n * (wl * wl) as f32 - 4.0 * n * wl as f32 - 3.0 * n)
        / (-4.0 * wl as f32 - 4.0))
        .round() as i32;
    [0, 1, 2].map(|i| if i < m { (wl - 1) / 2 } else { (wu - 1) / 2 }.max(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blur_alpha_spreads_center_and_leaves_rgb_untouched() {
        let mut image = Image::solid(9, 9, [0; 3]);
        for p in image.bgra.as_chunks_mut::<4>().0 {
            p[3] = 0;
        }
        image.bgra[(4 * 9 + 4) * 4 + 3] = 255;
        image.blur_alpha(1.5);
        assert!(image.bgra[(4 * 9 + 4) * 4 + 3] < 255);
        assert!(image.bgra[(4 * 9 + 3) * 4 + 3] > 0);
        assert!(image.bgra.as_chunks::<4>().0.iter().all(|p| p[0] == 0 && p[1] == 0 && p[2] == 0));
    }
}
