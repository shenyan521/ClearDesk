//! GPU bitmap cache: CPU `Image`s uploaded once per D2D device and reused across frames.

use crate::backdrop::Image;
use std::collections::{HashMap, VecDeque};
use windows_canvas::{Bitmap, DrawingSession};
use windows_core::Result;

const MAX_BITMAPS: usize = 256;

#[derive(Default)]
pub struct BitmapCache {
    map: HashMap<String, Bitmap>,
    order: VecDeque<String>,
}

impl BitmapCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get(&self, key: &str) -> Option<Bitmap> {
        self.map.get(key).cloned()
    }

    /// Returns the cached bitmap for `key`, uploading `image` on first use.
    pub fn get_or_upload(
        &mut self,
        session: &DrawingSession<'_>,
        key: &str,
        image: &Image,
    ) -> Result<Bitmap> {
        if let Some(b) = self.map.get(key) {
            return Ok(b.clone());
        }
        while self.map.len() >= MAX_BITMAPS {
            let Some(old) = self.order.pop_front() else {
                break;
            };
            self.map.remove(&old);
        }
        let bitmap = session.create_bitmap(&image.bgra, image.width, image.height)?;
        self.order.push_back(key.to_string());
        self.map.insert(key.to_string(), bitmap.clone());
        Ok(bitmap)
    }

    /// Drops every bitmap whose key starts with `prefix` (an icon key at any size / variant).
    pub fn remove_prefix(&mut self, prefix: &str) {
        self.map.retain(|k, _| !k.starts_with(prefix));
        self.order.retain(|k| self.map.contains_key(k));
    }

    pub fn remove(&mut self, key: &str) {
        self.map.remove(key);
        self.order.retain(|k| k != key);
    }

    /// Keeps the keyed bitmaps `keep` accepts (wallpaper uploads are not keyed).
    pub fn retain(&mut self, mut keep: impl FnMut(&str) -> bool) {
        self.map.retain(|k, _| keep(k));
        self.order.retain(|k| self.map.contains_key(k));
    }

    /// Drops the keyed bitmaps (icons, crops) but keeps wallpaper uploads: those are keyed
    /// by their backdrop set and cost a full decode to redo once their pixels are released.
    pub fn clear_keyed(&mut self) {
        self.map.clear();
        self.order.clear();
    }

    /// Drops everything (e.g. after device loss).
    pub fn clear(&mut self) {
        self.map.clear();
        self.order.clear();
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }
}
