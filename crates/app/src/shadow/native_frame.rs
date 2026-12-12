//! Native frames share touching edges while keeping detached outer corners rounded.
use super::{Image, NativePlate, RECT, ring_band};

pub(super) fn contacts(body: RECT, others: impl Iterator<Item = RECT>) -> Vec<RECT> {
    let mut result: Vec<_> = others
        .filter(|r| {
            (((r.right - body.left).abs() <= 1 || (r.left - body.right).abs() <= 1)
                && r.top < body.bottom
                && r.bottom > body.top)
                || (((r.bottom - body.top).abs() <= 1 || (r.top - body.bottom).abs() <= 1)
                    && r.left < body.right
                    && r.right > body.left)
        })
        .collect();
    result.sort_by_key(|r| (r.left, r.top, r.right, r.bottom));
    result
}

pub(super) fn draw(
    img: &mut Image,
    body: RECT,
    pad: i32,
    scale: f32,
    radius_dip: f32,
    plate: NativePlate,
    contacts: &[RECT],
) {
    let w = body.right - body.left;
    let h = body.bottom - body.top;
    if w <= 0 || h <= 0 {
        return;
    }
    let sw = img.width as i32;
    let sh = img.height as i32;
    // A card must not cast its shadow over a touching card's body or its shared outline.
    for other in contacts {
        let x0 = (other.left - body.left + pad).clamp(0, sw);
        let x1 = (other.right - body.left + pad).clamp(0, sw);
        let y0 = (other.top - body.top + pad).clamp(0, sh);
        let y1 = (other.bottom - body.top + pad).clamp(0, sh);
        for y in y0..y1 {
            img.bgra[((y * sw + x0) * 4) as usize..((y * sw + x1) * 4) as usize].fill(0);
        }
    }
    let radius = (radius_dip * scale).min(w.min(h) as f32 * 0.5);
    let stroke = scale.floor().max(1.0) * 2.0;
    let reach = (radius + stroke).ceil() as i32 + 2;
    let left_at = |y: i32| {
        contacts
            .iter()
            .any(|r| (r.right - body.left).abs() <= 1 && y >= r.top && y < r.bottom)
    };
    let right_at = |y: i32| {
        contacts
            .iter()
            .any(|r| (r.left - body.right).abs() <= 1 && y >= r.top && y < r.bottom)
    };
    let top_at = |x: i32| {
        contacts
            .iter()
            .any(|r| (r.bottom - body.top).abs() <= 1 && x >= r.left && x < r.right)
    };
    let bottom_at = |x: i32| {
        contacts
            .iter()
            .any(|r| (r.top - body.bottom).abs() <= 1 && x >= r.left && x < r.right)
    };
    let joined = [
        left_at(body.top) || top_at(body.left),
        right_at(body.top) || top_at(body.right - 1),
        right_at(body.bottom - 1) || bottom_at(body.right - 1),
        left_at(body.bottom - 1) || bottom_at(body.left),
    ];
    let corner_r = |x: i32, y: i32| -> f32 {
        let idx = match (x < w / 2, y < h / 2) {
            (true, true) => 0,
            (false, true) => 1,
            (false, false) => 2,
            (true, false) => 3,
        };
        if joined[idx] { 0.0 } else { radius }
    };
    let sdf = |x: i32, y: i32| -> f32 {
        let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
        let r = corner_r(x, y);
        let dx = (fx - w as f32 * 0.5).abs() - (w as f32 * 0.5 - r);
        let dy = (fy - h as f32 * 0.5).abs() - (h as f32 * 0.5 - r);
        dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0) - r
    };

    // 1. Optional translucent plate fill clipped cleanly to the joined/rounded contour.
    if plate.fill_alpha > 0 || plate.tint.is_some() {
        let base_alpha = plate.fill_alpha as f32 / 255.0;
        let base_bgr: [f32; 3] = if plate.light {
            [252.0, 249.0, 245.0]
        } else {
            [40.0, 28.0, 20.0]
        };
        for y in 0..h {
            let in_title = y < plate.title_px;
            let (bgr, row_a) = match plate.tint {
                Some([tr, tg, tb]) if !plate.tint_title_only || in_title => {
                    let t = [tb as f32, tg as f32, tr as f32];
                    let mixed = [
                        base_bgr[0] * 0.62 + t[0] * 0.38,
                        base_bgr[1] * 0.62 + t[1] * 0.38,
                        base_bgr[2] * 0.62 + t[2] * 0.38,
                    ];
                    (mixed, base_alpha.max(0.16))
                }
                _ => (base_bgr, base_alpha),
            };
            if row_a <= 0.0 {
                continue;
            }
            let near_tb = y < reach || y >= h - reach;
            if !near_tb {
                let mid_l = reach.min(w);
                let mid_r = (w - reach).max(mid_l);
                let pa = (row_a * 255.0).round() as u8;
                let px = [
                    (bgr[0] * row_a).round() as u8,
                    (bgr[1] * row_a).round() as u8,
                    (bgr[2] * row_a).round() as u8,
                    pa,
                ];
                for x in mid_l..mid_r {
                    let i = (((y + pad) * sw + x + pad) * 4) as usize;
                    img.bgra[i..i + 4].copy_from_slice(&px);
                }
            }
            let spans = if near_tb {
                [(0, w), (0, 0)]
            } else {
                let mid_l = reach.min(w);
                let mid_r = (w - reach).max(mid_l);
                [(0, mid_l), (mid_r, w)]
            };
            for (from, to) in spans {
                for x in from..to {
                    let cov = (0.5 - sdf(x, y)).clamp(0.0, 1.0);
                    if cov <= 0.0 {
                        continue;
                    }
                    let a = row_a * cov;
                    let i = (((y + pad) * sw + x + pad) * 4) as usize;
                    let old_a = img.bgra[i + 3] as f32 / 255.0;
                    for c in 0..3 {
                        let v = (bgr[c] / 255.0) * a + (img.bgra[i + c] as f32 / 255.0) * (1.0 - a);
                        img.bgra[i + c] = (v * 255.0).round().clamp(0.0, 255.0) as u8;
                    }
                    img.bgra[i + 3] = ((a + old_a * (1.0 - a)) * 255.0).round().clamp(0.0, 255.0) as u8;
                }
            }
        }
    }

    // 2. Clear 2px adaptive border and a stronger shared partition seam.
    for y in 0..h {
        let spans = if y < reach || y >= h - reach {
            [(0, w), (0, 0)]
        } else {
            [(0, reach.min(w)), ((w - reach).max(reach.min(w)), w)]
        };
        let y_ratio = y as f32 / h.max(1) as f32;
        for (from, to) in spans {
            for x in from..to {
                let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
                let d = sdf(x, y);
                let band = ring_band(d, -stroke, 0.0);
                if band <= 0.0 {
                    continue;
                }
                // Right/bottom edges own a shared seam. The touching left/top edge yields.
                let vertical = fx.min(w as f32 - fx) < fy.min(h as f32 - fy);
                if (vertical && x < w / 2 && left_at(body.top + y))
                    || (!vertical && y < h / 2 && top_at(body.left + x))
                {
                    continue;
                }
                let shared_seam = (vertical && x >= w / 2 && right_at(body.top + y))
                    || (!vertical && y >= h / 2 && bottom_at(body.left + x));

                let (stroke_bgr, peak_alpha) = if plate.hovered && !shared_seam {
                    if plate.light {
                        ([210.0, 130.0, 62.0], 0.42)
                    } else {
                        ([255.0, 224.0, 168.0], 0.44)
                    }
                } else if shared_seam {
                    if plate.light {
                        ([168.0, 152.0, 138.0], 0.42)
                    } else {
                        ([242.0, 230.0, 218.0], 0.38)
                    }
                } else if plate.light {
                    let grad = 0.28 - 0.06 * y_ratio;
                    ([162.0, 146.0, 132.0], grad)
                } else {
                    let grad = 0.30 - 0.10 * y_ratio;
                    ([248.0, 236.0, 224.0], grad)
                };
                let alpha = peak_alpha * band;
                if alpha <= 0.0 {
                    continue;
                }
                let i = (((y + pad) * sw + x + pad) * 4) as usize;
                let old_alpha = img.bgra[i + 3] as f32 / 255.0;
                for c in 0..3 {
                    let v = (stroke_bgr[c] / 255.0) * alpha
                        + (img.bgra[i + c] as f32 / 255.0) * (1.0 - alpha);
                    img.bgra[i + c] = (v * 255.0).round().clamp(0.0, 255.0) as u8;
                }
                img.bgra[i + 3] =
                    ((alpha + old_alpha * (1.0 - alpha)) * 255.0).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn rect(x: i32, y: i32, w: i32, h: i32) -> RECT {
        RECT {
            left: x,
            top: y,
            right: x + w,
            bottom: y + h,
        }
    }
    fn frame(body: RECT, neighbors: &[RECT]) -> Image {
        let mut img = Image {
            width: (body.right - body.left + 16) as u32,
            height: (body.bottom - body.top + 16) as u32,
            bgra: vec![
                0;
                ((body.right - body.left + 16) * (body.bottom - body.top + 16) * 4) as usize
            ],
        };
        draw(
            &mut img,
            body,
            8,
            1.0,
            5.0,
            NativePlate::default(),
            &contacts(body, neighbors.iter().copied()),
        );
        img
    }
    fn alpha(img: &Image, x: i32, y: i32) -> u8 {
        img.bgra[(((y + 8) * img.width as i32 + x + 8) * 4 + 3) as usize]
    }
    #[test]
    fn touching_cards_have_one_straight_shared_edge() {
        let a = rect(0, 0, 100, 60);
        let b = rect(100, 0, 100, 100);
        let left = frame(a, &[b]);
        let right = frame(b, &[a]);
        assert!(alpha(&left, 99, 30) > 0);
        assert!(alpha(&left, 98, 30) > 0, "shared boundary spans two pixels");
        assert_eq!(alpha(&right, 0, 30), 0);
        assert!(alpha(&left, 99, 59) > 0);
        assert_eq!(alpha(&left, 100, 30), 0);
    }
    #[test]
    fn t_junction_keeps_different_heights_without_corner_notches() {
        let a = rect(0, 0, 100, 60);
        let b = rect(100, 0, 100, 100);
        let c = rect(0, 60, 100, 100);
        let upper = frame(a, &[b, c]);
        let lower = frame(c, &[a, b]);
        assert!(alpha(&upper, 99, 59) > 0);
        assert!(alpha(&lower, 99, 20) > 0);
        assert_eq!(alpha(&lower, 50, 0), 0);
    }
    #[test]
    fn detaching_restores_rounded_corners_and_keeps_the_center_clear() {
        let a = rect(0, 0, 100, 100);
        let img = frame(a, &[rect(103, 0, 100, 100)]);
        assert_eq!(alpha(&img, 0, 0), 0);
        assert!(alpha(&img, 0, 50) > 0);
        assert!(alpha(&img, 1, 50) > 0, "outer boundary spans two pixels");
        assert_eq!(alpha(&img, 50, 50), 0);
        assert!(contacts(a, [rect(100, 100, 100, 100)].into_iter()).is_empty());
    }
}
