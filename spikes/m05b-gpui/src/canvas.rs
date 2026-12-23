use std::collections::HashMap;
use std::io;
use std::path::PathBuf;

use crate::prep::Manifest;
use crate::viewport::Viewport;

pub const DEFAULT_CACHE_QUOTA_BYTES: usize = 32 * 1024 * 1024;

pub struct Tile {
    pub rgba: Vec<u8>,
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
        let rgba = std::fs::read(path)?;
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

    /// Moves the rendered RGBA framebuffer out (for upload to the shell). The next
    /// render re-allocates it; width/height reset to 0 until then.
    pub fn take_frame(&mut self) -> (u32, u32, Vec<u8>) {
        let w = self.width;
        let h = self.height;
        self.width = 0;
        self.height = 0;
        (w, h, std::mem::take(&mut self.rgba))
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
        // Load and draw one tile at a time through `with_tile`: the tile stays pinned
        // while it is copied into the framebuffer, so evicting it for the next tile can
        // never leave a hole (the old ensure-all-then-draw loop did exactly that).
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
    use std::path::Path;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(tag: &str) -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("m05b-canvas-{tag}-{stamp}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn manifest_2x2() -> Manifest {
        Manifest {
            image_w: 1024,
            image_h: 1024,
            tile_size: 512,
            overview_w: 128,
            overview_h: 128,
            overview_file: "overview.png".to_string(),
            source_file: "synthetic".to_string(),
        }
    }

    /// 2x2 tiles, 1 MiB each, each tile a unique solid colour: R = tx*100+20, G = ty*100+30.
    fn write_tiles(manifest: &Manifest, dir: &Path) {
        for ty in 0..2 {
            for tx in 0..2 {
                let mut data = vec![0_u8; 512 * 512 * 4];
                for px in data.as_chunks_mut::<4>().0.iter_mut() {
                    px[0] = (tx * 100 + 20) as u8;
                    px[1] = (ty * 100 + 30) as u8;
                    px[2] = 200;
                    px[3] = 255;
                }
                std::fs::write(manifest.tile_path(dir, tx, ty), data).unwrap();
            }
        }
    }

    fn pixel(canvas: &SoftwareCanvas, w: usize, x: usize, y: usize) -> [u8; 4] {
        let i = (y * w + x) * 4;
        [
            canvas.rgba[i],
            canvas.rgba[i + 1],
            canvas.rgba[i + 2],
            canvas.rgba[i + 3],
        ]
    }

    fn count_background(canvas: &SoftwareCanvas) -> usize {
        canvas
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|p| p[0] == 24 && p[1] == 28 && p[2] == 34)
            .count()
    }

    #[test]
    fn pattern_and_tile_render_respect_canvas_size_and_quota() {
        let dir = temp_dir("pattern");
        let manifest = manifest_2x2();
        write_tiles(&manifest, &dir);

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
        assert_eq!(count_background(&canvas), 0);
        assert_eq!(pixel(&canvas, 900, 225, 225), [20, 30, 200, 255]);
        assert_eq!(pixel(&canvas, 900, 675, 675), [120, 130, 200, 255]);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Regression for the 1 px dark seam bug: right/bottom bounds used `floor` while the
    /// next tile's left/top used `ceil`, leaving background pixels between tiles at
    /// fractional pan offsets. Both bounds are `ceil` now; no background pixel may remain.
    #[test]
    fn no_seams_between_tiles_at_fractional_offsets() {
        let dir = temp_dir("seams");
        let manifest = manifest_2x2();
        write_tiles(&manifest, &dir);

        for (cx, cy) in [
            (512.13_f32, 512.07_f32),
            (511.99, 512.01),
            (512.5, 512.5),
            (480.3, 540.7),
        ] {
            let mut canvas = SoftwareCanvas::new();
            let mut cache = TileCache::new(dir.clone(), 32 * 1024 * 1024);
            let vp = Viewport {
                zoom: 3.0,
                center_x: cx,
                center_y: cy,
            };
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
            assert_eq!(
                count_background(&canvas),
                0,
                "background seam left at center ({cx}, {cy})"
            );
            assert!(
                canvas.rgba.as_chunks::<4>().0.iter().all(|p| p[3] == 255),
                "uncovered transparent pixel at center ({cx}, {cy})"
            );
        }

        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Regression for LRU eviction-before-draw holes: 4 visible tiles in a 2-tile quota.
    /// Each tile must be drawn right after it is loaded (`with_tile`), so evicting it for
    /// the next tile never leaves a hole — all four quadrant colours must be present.
    #[test]
    fn visible_tiles_larger_than_quota_are_all_drawn() {
        let dir = temp_dir("evict");
        let manifest = manifest_2x2();
        write_tiles(&manifest, &dir);

        let mut canvas = SoftwareCanvas::new();
        let mut cache = TileCache::new(dir.clone(), 2 * 1024 * 1024);
        let vp = Viewport {
            zoom: 3.0,
            center_x: 512.13,
            center_y: 512.07,
        };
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

        assert!(cache.peak_bytes <= 2 * 1024 * 1024, "quota exceeded");
        assert!(cache.evictions > 0, "quota must force evictions");
        assert_eq!(count_background(&canvas), 0, "eviction left holes");
        // One probe per tile quadrant: top-left, top-right, bottom-left, bottom-right.
        assert_eq!(pixel(&canvas, 900, 225, 225), [20, 30, 200, 255]);
        assert_eq!(pixel(&canvas, 900, 675, 225), [120, 30, 200, 255]);
        assert_eq!(pixel(&canvas, 900, 225, 675), [20, 130, 200, 255]);
        assert_eq!(pixel(&canvas, 900, 675, 675), [120, 130, 200, 255]);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn take_frame_hands_off_the_framebuffer_and_reallocates_next_render() {
        let mut canvas = SoftwareCanvas::new();
        canvas.render_pattern(64, 48, &Viewport::new(1000, 1000), 1.0);
        let (w, h, rgba) = canvas.take_frame();
        assert_eq!((w, h, rgba.len()), (64, 48, 64 * 48 * 4));
        assert_eq!((canvas.width(), canvas.height()), (0, 0));
        canvas.render_pattern(64, 48, &Viewport::new(1000, 1000), 1.0);
        assert_eq!(canvas.rgba.len(), 64 * 48 * 4);
    }
}
