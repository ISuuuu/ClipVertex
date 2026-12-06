//! Bounded LRU bitmap caches for clipboard thumbnails and source app icons.
//!
//! Large clipboard thumbnails and small source app icons live in separate LRU
//! pools so viewing many large images never evicts cached app icons. Both load
//! synchronously so offscreen golden renders stay deterministic.

use std::collections::HashMap;
use std::path::Path;

use windows::Win32::Graphics::Direct2D::{ID2D1Bitmap, ID2D1RenderTarget};

use super::{load_d2d_bitmap_scaled, GfxContext};

struct CacheEntry {
    bitmap: ID2D1Bitmap,
    width: u32,
    height: u32,
    bytes: usize,
    tick: u64,
}

struct LruBitmapPool {
    map: HashMap<String, CacheEntry>,
    tick: u64,
    total_bytes: usize,
    max_bytes: usize,
    max_entries: usize,
}

impl LruBitmapPool {
    fn new(max_bytes: usize, max_entries: usize) -> Self {
        Self {
            map: HashMap::new(),
            tick: 0,
            total_bytes: 0,
            max_bytes,
            max_entries,
        }
    }

    fn clear(&mut self) {
        self.map.clear();
        self.total_bytes = 0;
        self.tick = 0;
    }

    fn get_or_load(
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
            CacheEntry {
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

pub struct ThumbCache {
    thumbs: LruBitmapPool,
    icons: LruBitmapPool,
}

impl Default for ThumbCache {
    fn default() -> Self {
        Self::new()
    }
}

impl ThumbCache {
    pub fn new() -> Self {
        Self {
            thumbs: LruBitmapPool::new(64 * 1024 * 1024, 64),
            icons: LruBitmapPool::new(8 * 1024 * 1024, 256),
        }
    }

    pub fn with_budget(max_bytes: usize, max_entries: usize) -> Self {
        Self {
            thumbs: LruBitmapPool::new(max_bytes, max_entries),
            icons: LruBitmapPool::new(8 * 1024 * 1024, 256),
        }
    }

    pub fn clear(&mut self) {
        self.thumbs.clear();
        self.icons.clear();
    }

    pub fn len(&self) -> usize {
        self.thumbs.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.thumbs.map.is_empty()
    }

    pub fn icon_len(&self) -> usize {
        self.icons.map.len()
    }

    pub fn get_or_load(
        &mut self,
        gfx: &GfxContext,
        rt: &ID2D1RenderTarget,
        path: &str,
        max_w: u32,
    ) -> Option<(ID2D1Bitmap, u32, u32)> {
        self.thumbs.get_or_load(gfx, rt, path, max_w)
    }

    /// Loads or fetches a source app icon from the dedicated icon LRU pool so
    /// large clipboard thumbnails cannot evict cached app icons.
    pub fn get_or_load_icon(
        &mut self,
        gfx: &GfxContext,
        rt: &ID2D1RenderTarget,
        path: &str,
        max_w: u32,
    ) -> Option<(ID2D1Bitmap, u32, u32)> {
        self.icons.get_or_load(gfx, rt, path, max_w)
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use win::app_icon::extract_exe_icon_png;
    use win::clipboard::encode_bgra_to_png;
    use windows::Win32::Graphics::Direct2D::Common::{
        D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_PIXEL_FORMAT,
    };
    use windows::Win32::Graphics::Direct2D::{
        D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_DEFAULT,
    };
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
    use windows::Win32::Graphics::Imaging::{
        GUID_WICPixelFormat32bppPBGRA, WICBitmapCacheOnDemand,
    };
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};

    use super::*;

    fn temp_file(ext: &str, bytes: &[u8]) -> PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let p = std::env::temp_dir().join(format!(
            "clipvertex_cache_{}_{}.{ext}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::write(&p, bytes).expect("write temp");
        p
    }

    #[test]
    fn thumbnail_eviction_does_not_evict_app_icons() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        let exe = [
            r"C:\Windows\System32\notepad.exe",
            r"C:\Windows\System32\cmd.exe",
        ]
        .into_iter()
        .find(|p| Path::new(p).is_file())
        .expect("windows exe");
        let icon_bytes = extract_exe_icon_png(exe).expect("icon");
        let icon_file = temp_file("png", &icon_bytes);
        let thumb_bytes = encode_bgra_to_png(8, 8, &vec![200u8; 8 * 8 * 4]).expect("thumb");
        let thumb1 = temp_file("png", &thumb_bytes);
        let thumb2 = temp_file("png", &thumb_bytes);

        let gfx = GfxContext::new().expect("gfx");
        let bmp = unsafe {
            gfx.wic
                .CreateBitmap(
                    32,
                    32,
                    &GUID_WICPixelFormat32bppPBGRA,
                    WICBitmapCacheOnDemand,
                )
                .expect("wic bmp")
        };
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            ..Default::default()
        };
        let rt = unsafe {
            gfx.d2d
                .CreateWicBitmapRenderTarget(&bmp, &props)
                .expect("rt")
        };

        let mut cache = ThumbCache::with_budget(1024 * 1024, 1);
        assert!(cache
            .get_or_load_icon(&gfx, &rt, &icon_file.to_string_lossy(), 48)
            .is_some());
        assert_eq!(cache.icon_len(), 1);

        assert!(cache
            .get_or_load(&gfx, &rt, &thumb1.to_string_lossy(), 64)
            .is_some());
        assert!(cache
            .get_or_load(&gfx, &rt, &thumb2.to_string_lossy(), 64)
            .is_some());
        assert_eq!(cache.len(), 1, "thumb budget capped at 1");
        assert_eq!(
            cache.icon_len(),
            1,
            "icon pool must remain intact despite thumb eviction"
        );

        let _ = std::fs::remove_file(icon_file);
        let _ = std::fs::remove_file(thumb1);
        let _ = std::fs::remove_file(thumb2);
        unsafe {
            CoUninitialize();
        }
    }
}
