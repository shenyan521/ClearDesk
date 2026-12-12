//! Fence options draft, transparency live-preview lifecycle, and property validation.

use serde_json::{Value, json};

/// Tracks global transparency live-preview so navigating away cancels unapplied previews cleanly.
#[derive(Clone, Debug, Default)]
pub struct TransparencyLifecycle {
    pub baseline: u8,
    pub draft: u8,
    pub previewing: bool,
}

impl TransparencyLifecycle {
    pub fn sync_from_state(&mut self, value: u8) {
        if !self.previewing {
            self.baseline = value.min(100);
            self.draft = self.baseline;
        }
    }

    pub fn preview(&mut self, value: u8) -> Value {
        self.previewing = true;
        self.draft = value.min(100);
        json!({ "type": "previewTransparency", "value": self.draft })
    }

    pub fn save(&mut self) -> Option<Value> {
        if !self.previewing {
            return None;
        }
        self.previewing = false;
        self.baseline = self.draft;
        Some(json!({ "type": "saveTransparency", "value": self.draft }))
    }

    pub fn cancel(&mut self) -> Option<Value> {
        if !self.previewing {
            return None;
        }
        self.previewing = false;
        self.draft = self.baseline;
        Some(json!({ "type": "cancelTransparency" }))
    }
}

pub fn parse_signed_bounds(
    x: &str,
    y: &str,
    w: &str,
    h: &str,
) -> Result<(i32, i32, i32, i32), &'static str> {
    let parse = |s: &str| s.trim().parse::<i32>();
    let xv = parse(x).map_err(|_| "X 坐标格式无效")?;
    let yv = parse(y).map_err(|_| "Y 坐标格式无效")?;
    let wv = parse(w).map_err(|_| "宽度格式无效")?;
    let hv = parse(h).map_err(|_| "高度格式无效")?;
    if wv < 120 || hv < 80 {
        return Err("最小尺寸不能低于 120 × 80");
    }
    Ok((xv, yv, wv, hv))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn global_slider_previews_then_applies_or_cancels_on_navigation() {
        let mut lc = TransparencyLifecycle::default();
        lc.sync_from_state(80);
        assert_eq!(lc.baseline, 80);

        let msg = lc.preview(45);
        assert_eq!(msg["type"], "previewTransparency");
        assert_eq!(msg["value"], 45);
        assert!(lc.previewing);

        // Navigating away before saving must cancel cleanly back to baseline 80
        let cancel_msg = lc.cancel().expect("cancel message");
        assert_eq!(cancel_msg["type"], "cancelTransparency");
        assert!(!lc.previewing);
        assert_eq!(lc.draft, 80);

        // Preview again and commit
        let _ = lc.preview(30);
        let save_msg = lc.save().expect("save message");
        assert_eq!(save_msg["type"], "saveTransparency");
        assert_eq!(save_msg["value"], 30);
        assert_eq!(lc.baseline, 30);
        assert!(!lc.previewing);
    }

    #[test]
    fn hosted_portal_retains_scope_and_preview_lifecycle() {
        let mut lc = TransparencyLifecycle::default();
        lc.sync_from_state(65);
        let p = lc.preview(20);
        assert_eq!(p["value"], 20);
        let c = lc.cancel().unwrap();
        assert_eq!(c["type"], "cancelTransparency");
        assert_eq!(lc.draft, 65);
        assert_eq!(parse_signed_bounds("-1200", "40", "320", "420"), Ok((-1200, 40, 320, 420)));
    }
}
