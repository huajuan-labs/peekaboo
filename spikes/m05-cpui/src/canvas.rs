use std::collections::HashMap;
use std::io;
use std::path::PathBuf;

use crate::prep::Manifest;
use crate::viewport::Viewport;

pub const DEFAULT_CACHE_QUOTA_BYTES: usize = 32 * 1024 * 1024;

pub struct Tile {
    pub rgba: memmap2::Mmap,
    pub tw: u32,
    pub th: u32,
    last_used: u64,
}

/// Bounded byte-quota LRU tile cache. Exceeding the quota evicts LRU tiles, never swaps.
pub struct TileCache {
    cache_dir: PathBuf,
    quota_bytes: usize,
    used_bytes: usize,
    tick: u64,
    pub peak_bytes: usize,
    pub evictions: u64,
    pub hits: u64,
    pub misses: u64,
    map: HashMap<(u32, u32), Tile>,
}

impl TileCache {
    pub fn new(cache_dir: PathBuf, quota_bytes: usize) -> Self {
        Self {
            cache_dir,
            quota_bytes,
            used_bytes: 0,
            tick: 0,
            peak_bytes: 0,
            evictions: 0,
            hits: 0,
            misses: 0,
            map: HashMap::new(),
        }
    }

    pub fn with_tile<R>(
        &mut self,
        manifest: &Manifest,
        key: (u32, u32),
        f: impl FnOnce(&Tile) -> R,
    ) -> io::Result<R> {
        self.ensure(manifest, key)?;
        let tile = self
            .map
            .get(&key)
            .expect("tile must be present right after ensure");
        Ok(f(tile))
    }

    pub fn peak_mb(&self) -> f64 {
        self.peak_bytes as f64 / (1024.0 * 1024.0)
    }

    fn ensure(&mut self, manifest: &Manifest, key: (u32, u32)) -> io::Result<()> {
        self.tick += 1;
        let tick = self.tick;
        if let Some(tile) = self.map.get_mut(&key) {
            tile.last_used = tick;
            self.hits += 1;
            return Ok(());
        }
        self.misses += 1;
        let path = manifest.tile_path(&self.cache_dir, key.0, key.1);
        let file = std::fs::File::open(&path)?;
        // SAFETY: read-only mapping of an immutable tile file; never mutated.
        let rgba = unsafe { memmap2::MmapOptions::new().map(&file)? };
        let x0 = key.0 * manifest.tile_size;
        let y0 = key.1 * manifest.tile_size;
        let tw = (manifest.image_w - x0).min(manifest.tile_size);
        let th = (manifest.image_h - y0).min(manifest.tile_size);

        while self.used_bytes + rgba.len() > self.quota_bytes {
            let oldest_key = self
                .map
                .iter()
                .min_by_key(|(_, tile)| tile.last_used)
                .map(|(k, _)| *k);
            let Some(oldest) = oldest_key else { break };
            if let Some(evicted) = self.map.remove(&oldest) {
                self.used_bytes = self.used_bytes.saturating_sub(evicted.rgba.len());
                self.evictions += 1;
            }
        }
        self.used_bytes += rgba.len();
        self.peak_bytes = self.peak_bytes.max(self.used_bytes);
        self.map.insert(
            key,
            Tile {
                rgba,
                tw,
                th,
                last_used: tick,
            },
        );
        Ok(())
    }
}

pub struct SoftwareCanvas {
    width: u32,
    height: u32,
    pub rgba: Vec<u8>,
}

impl Default for SoftwareCanvas {
    fn default() -> Self {
        Self::new()
    }
}

impl SoftwareCanvas {
    pub fn new() -> Self {
        Self {
            width: 0,
            height: 0,
            rgba: Vec::new(),
        }
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    fn resize(&mut self, width: u32, height: u32) {
        if self.width != width || self.height != height {
            self.width = width;
            self.height = height;
            self.rgba.resize(width as usize * height as usize * 4, 0);
        }
    }

    pub fn clear(&mut self, rgb: [u8; 3]) {
        for px in self.rgba.as_chunks_mut::<4>().0.iter_mut() {
            px[0] = rgb[0];
            px[1] = rgb[1];
            px[2] = rgb[2];
            px[3] = 255;
        }
    }

    /// Step 2 pattern renderer: synthetic high-frequency pattern painted into our own framebuffer.
    pub fn render_pattern(&mut self, fb_w: u32, fb_h: u32, viewport: &Viewport, scale: f32) {
        self.resize(fb_w, fb_h);
        let ppi = viewport.pixels_per_image(scale);
        let (left, top, _, _) = viewport.visible_rect(fb_w, fb_h, scale);
        for (py, row) in self.rgba.chunks_exact_mut(fb_w as usize * 4).enumerate() {
            let iy = (top + (py as f32 + 0.5) / ppi).floor() as i64;
            for (px, out) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let ix = (left + (px as f32 + 0.5) / ppi).floor() as i64;
                let checker = if ((ix.div_euclid(16) + iy.div_euclid(16)) & 1) == 0 {
                    230
                } else {
                    40
                };
                out[0] = ((ix.rem_euclid(256)) as u8) ^ checker;
                out[1] = ((iy.rem_euclid(256)) as u8) ^ checker;
                out[2] = 180;
                out[3] = 255;
            }
        }
    }

    /// Renders either the scaled overview (low zoom) or visible 1:1 tiles (high zoom) into the framebuffer.
    pub fn render_image(
        &mut self,
        fb_size: (u32, u32),
        viewport: &Viewport,
        scale: f32,
        manifest: &Manifest,
        overview_rgba: &[u8],
        cache: &mut TileCache,
    ) -> io::Result<()> {
        let (fb_w, fb_h) = fb_size;
        self.resize(fb_w, fb_h);
        self.clear([24, 28, 34]);
        if viewport.zoom < 0.6 {
            self.blit_overview(overview_rgba, manifest, viewport, scale);
            return Ok(());
        }

        let (left, top, right, bottom) = viewport.visible_rect(fb_w, fb_h, scale);
        let ts = manifest.tile_size;
        let tx_max = manifest.tile_count_x();
        let ty_max = manifest.tile_count_y();
        let tx0 = (left.max(0.0) as u32 / ts).min(tx_max.saturating_sub(1));
        let ty0 = (top.max(0.0) as u32 / ts).min(ty_max.saturating_sub(1));
        let tx1 = ((right.max(0.0) as u32) / ts).min(tx_max.saturating_sub(1));
        let ty1 = ((bottom.max(0.0) as u32) / ts).min(ty_max.saturating_sub(1));

        let mut keys = Vec::new();
        for ty in ty0..=ty1 {
            for tx in tx0..=tx1 {
                keys.push((tx, ty));
            }
        }
        for &key in &keys {
            cache.ensure(manifest, key)?;
        }
        let ppi = viewport.pixels_per_image(scale);
        let row_stride = fb_w as usize * 4;
        for &(tx, ty) in &keys {
            cache.with_tile(manifest, (tx, ty), |tile| {
                let img_x0 = tx * ts;
                let img_y0 = ty * ts;
                let img_x1 = img_x0 + tile.tw;
                let img_y1 = img_y0 + tile.th;

                let dx0 = (((img_x0 as f32 - left) * ppi).ceil() as i32).clamp(0, fb_w as i32);
                let dx1 = (((img_x1 as f32 - left) * ppi).ceil() as i32).clamp(0, fb_w as i32);
                let dy0 = (((img_y0 as f32 - top) * ppi).ceil() as i32).clamp(0, fb_h as i32);
                let dy1 = (((img_y1 as f32 - top) * ppi).ceil() as i32).clamp(0, fb_h as i32);
                if dx1 <= dx0 || dy1 <= dy0 {
                    return;
                }

                let col_src: Vec<usize> = (dx0..dx1)
                    .map(|dx| {
                        let ix = ((left + (dx as f32 + 0.5) / ppi).floor() as i32 - img_x0 as i32)
                            .clamp(0, tile.tw as i32 - 1) as usize;
                        ix * 4
                    })
                    .collect();

                for dy in dy0..dy1 {
                    let iy = ((top + (dy as f32 + 0.5) / ppi).floor() as i32 - img_y0 as i32)
                        .clamp(0, tile.th as i32 - 1) as usize;
                    let src_row = iy * tile.tw as usize * 4;
                    let dst_start = dy as usize * row_stride + dx0 as usize * 4;
                    for (idx, &src_col) in col_src.iter().enumerate() {
                        let s = src_row + src_col;
                        let d = dst_start + idx * 4;
                        self.rgba[d..d + 4].copy_from_slice(&tile.rgba[s..s + 4]);
                    }
                }
            })?;
        }
        Ok(())
    }

    fn blit_overview(
        &mut self,
        overview: &[u8],
        manifest: &Manifest,
        viewport: &Viewport,
        scale: f32,
    ) {
        let ppi = viewport.pixels_per_image(scale);
        let (left, top, _, _) = viewport.visible_rect(self.width, self.height, scale);
        let ow = manifest.overview_w as usize;
        let oh = manifest.overview_h as usize;
        let sx = manifest.overview_w as f32 / manifest.image_w as f32;
        let sy = manifest.overview_h as f32 / manifest.image_h as f32;
        let col_ox: Vec<isize> = (0..self.width)
            .map(|dx| ((left + (dx as f32 + 0.5) / ppi) * sx).floor() as isize)
            .collect();

        for (py, row) in self
            .rgba
            .chunks_exact_mut(self.width as usize * 4)
            .enumerate()
        {
            let oy = ((top + (py as f32 + 0.5) / ppi) * sy).floor() as isize;
            if oy < 0 || oy >= oh as isize {
                continue;
            }
            for (px, out) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let ox = col_ox[px];
                if ox < 0 || ox >= ow as isize {
                    continue;
                }
                let s = (oy as usize * ow + ox as usize) * 4;
                out.copy_from_slice(&overview[s..s + 4]);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn pattern_and_tile_render_respect_canvas_size_and_quota() {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("m05-canvas-test-{stamp}"));
        std::fs::create_dir_all(&dir).unwrap();

        let manifest = Manifest {
            image_w: 1024,
            image_h: 1024,
            tile_size: 512,
            overview_w: 128,
            overview_h: 128,
            overview_file: "overview.png".to_string(),
            source_file: "synthetic".to_string(),
        };
        // 4 tiles x 1 MiB each; quota of 2 MiB must force LRU eviction.
        for ty in 0..2 {
            for tx in 0..2 {
                let mut data = vec![0_u8; 512 * 512 * 4];
                for px in data.as_chunks_mut::<4>().0.iter_mut() {
                    px[0] = (tx * 100 + 20) as u8;
                    px[1] = (ty * 100 + 30) as u8;
                    px[2] = 200;
                    px[3] = 255;
                }
                std::fs::write(manifest.tile_path(&dir, tx, ty), data).unwrap();
            }
        }

        let mut canvas = SoftwareCanvas::new();
        let vp = Viewport {
            zoom: 3.0,
            center_x: 512.13,
            center_y: 512.07,
        };
        canvas.render_pattern(320, 200, &vp, 1.0);
        assert_eq!(canvas.rgba.len(), 320 * 200 * 4);

        let mut cache = TileCache::new(dir.clone(), 2 * 1024 * 1024);
        canvas
            .render_image(
                (900, 900),
                &vp,
                1.0,
                &manifest,
                &vec![128; 128 * 128 * 4],
                &mut cache,
            )
            .unwrap();
        assert!(cache.peak_bytes <= 2 * 1024 * 1024);
        assert!(cache.evictions > 0);
        assert!(
            canvas
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .any(|p| p[0] == 20 || p[0] == 120)
        );
        assert!(
            !canvas
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .any(|p| p[0] == 24 && p[1] == 28),
            "tile rendering must not leave background seams or uncovered pixels"
        );

        std::fs::remove_dir_all(&dir).unwrap();
    }
}
