//! Bounded LRU thumbnail cache.
//!
//! The reference implementation used an unbounded `HashMap` that was simply
//! cleared after 48 entries. This cache enforces both an entry budget and a
//! decoded-byte budget, while loading synchronously so offscreen golden renders
//! stay deterministic (no background thread race).

use std::collections::HashMap;
use std::path::Path;

use windows::Win32::Graphics::Direct2D::{ID2D1Bitmap, ID2D1RenderTarget};

use super::{load_d2d_bitmap_scaled, GfxContext};

struct ThumbEntry {
    bitmap: ID2D1Bitmap,
    width: u32,
    height: u32,
    bytes: usize,
    tick: u64,
}

pub struct ThumbCache {
    map: HashMap<String, ThumbEntry>,
    tick: u64,
    total_bytes: usize,
    max_bytes: usize,
    max_entries: usize,
}

impl Default for ThumbCache {
    fn default() -> Self {
        Self::new()
    }
}

impl ThumbCache {
    pub fn new() -> Self {
        Self {
            map: HashMap::new(),
            tick: 0,
            total_bytes: 0,
            max_bytes: 64 * 1024 * 1024,
            max_entries: 64,
        }
    }

    pub fn with_budget(max_bytes: usize, max_entries: usize) -> Self {
        Self {
            max_bytes,
            max_entries,
            ..Self::new()
        }
    }

    pub fn clear(&mut self) {
        self.map.clear();
        self.total_bytes = 0;
        self.tick = 0;
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    pub fn get_or_load(
        &mut self,
        gfx: &GfxContext,
        rt: &ID2D1RenderTarget,
        path: &str,
        max_w: u32,
    ) -> Option<(ID2D1Bitmap, u32, u32)> {
        if path.is_empty() {
            return None;
        }
        let key = format!("{path}@{max_w}");
        self.tick += 1;
        if let Some(hit) = self.map.get_mut(&key) {
            hit.tick = self.tick;
            return Some((hit.bitmap.clone(), hit.width, hit.height));
        }
        if !Path::new(path).exists() {
            return None;
        }
        let (bitmap, width, height) = load_d2d_bitmap_scaled(&gfx.wic, rt, Path::new(path), max_w)?;
        let bytes = width as usize * height as usize * 4;
        self.evict_until_budget(bytes);
        self.map.insert(
            key,
            ThumbEntry {
                bitmap: bitmap.clone(),
                width,
                height,
                bytes,
                tick: self.tick,
            },
        );
        self.total_bytes += bytes;
        Some((bitmap, width, height))
    }

    fn evict_until_budget(&mut self, incoming: usize) {
        while !self.map.is_empty()
            && (self.map.len() >= self.max_entries || self.total_bytes + incoming > self.max_bytes)
        {
            let oldest = self
                .map
                .iter()
                .min_by_key(|(_, e)| e.tick)
                .map(|(k, _)| k.clone());
            let Some(k) = oldest else { break };
            if let Some(removed) = self.map.remove(&k) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.bytes);
            }
        }
    }
}
