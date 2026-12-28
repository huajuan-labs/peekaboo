//! Deterministic 50 MP-equivalent histogram accumulation micro-benchmark (M1-32).
//!
//! Feeds 204 synthetic 512x512 RGBA tiles through [`histogram_from_tiles`] with a
//! one-tile cache quota, so every tile is decoded once and released before the next.
//! Reports a channel checksum so before/after optimisations can be verified identical.
//!
//! Run: `cargo run --release -p peekaboo-core --example histogram_bench`

use std::io;
use std::time::Instant;

use peekaboo_core::cache::TilePixels;
use peekaboo_core::{TileCache, TileData, TileDecoder, TileGrid, histogram_from_tiles};

struct SynthDecoder {
    tile: Vec<u8>,
}

impl TileDecoder for SynthDecoder {
    fn decode_tile(&mut self, grid: &TileGrid, tx: u32, ty: u32) -> io::Result<TileData> {
        let (x, y) = grid.tile_origin(tx, ty);
        let (width, height) = grid.tile_dims(tx, ty);
        if width == 512 && height == 512 {
            Ok(TileData {
                x,
                y,
                width,
                height,
                rgba: TilePixels::Owned(self.tile.clone()),
            })
        } else {
            let mut rgba = vec![0_u8; width as usize * height as usize * 4];
            for (i, px) in rgba.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                px[0] = (i.wrapping_mul(7) ^ tx as usize) as u8;
                px[1] = (i.wrapping_mul(13) ^ ty as usize) as u8;
                px[2] = (i.wrapping_mul(29)) as u8;
                px[3] = 255;
            }
            Ok(TileData {
                x,
                y,
                width,
                height,
                rgba: TilePixels::Owned(rgba),
            })
        }
    }
}

fn main() {
    let grid = TileGrid::new(8688, 5792, 512); // 204 tiles, 50,331,648 px
    let quota = 512 * 512 * 4;
    let mut tile = vec![0_u8; quota];
    for (i, px) in tile.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        px[0] = (i.wrapping_mul(7) ^ i >> 8) as u8;
        px[1] = (i.wrapping_mul(13) ^ i >> 11) as u8;
        px[2] = (i.wrapping_mul(29) ^ i >> 5) as u8;
        px[3] = 255;
    }

    let mut results = Vec::new();
    for stride in [1, 4] {
        let mut cache = TileCache::new(grid, SynthDecoder { tile: tile.clone() }, quota);
        let start = Instant::now();
        let hist = histogram_from_tiles(&mut cache, stride).unwrap();
        let ms = start.elapsed().as_secs_f64() * 1000.0;
        // Strong order-independent checksum of the four 256-bin channels.
        let mut checksum: u64 = 0;
        for (weight, channel) in [1_u64, 257, 65537, 16777217].into_iter().zip([
            &hist.red,
            &hist.green,
            &hist.blue,
            &hist.luma,
        ]) {
            for (bin, &count) in channel.iter().enumerate() {
                checksum = checksum
                    .wrapping_add((bin as u64 + 1).wrapping_mul(count).wrapping_mul(weight));
            }
        }
        results.push(format!(
            "{{\"stride\": {stride}, \"ms\": {ms:.1}, \"sampled_pixels\": {}, \"peak_bytes\": {}, \"checksum\": {checksum}}}",
            hist.sampled_pixels, hist.peak_bytes
        ));
    }
    println!(
        r#"{{"tiles": {}, "grid_pixels": {}, "quota_bytes": {}, "runs": [{}]}}"#,
        grid.tile_count(),
        u64::from(grid.image_w) * u64::from(grid.image_h),
        quota,
        results.join(", ")
    );
}
