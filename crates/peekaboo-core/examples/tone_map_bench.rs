//! Deterministic before/after walk of a 50 MP-equivalent tile set with the M3-10
//! opt-in PQ → SDR tone map, using only the bounded derived tile cache (M3-09).
//!
//! Run: `cargo run --release -p peekaboo-core --example tone_map_bench`

use std::io;
use std::time::Instant;

use peekaboo_core::{
    ColorTag, DisplayColorPass, DisplayProfile, HdrMode, StreamRenderer, TileData, TileDecoder,
    TileGrid,
};

struct SynthDecoder;

impl TileDecoder for SynthDecoder {
    fn decode_tile(&mut self, grid: &TileGrid, tx: u32, ty: u32) -> io::Result<TileData> {
        let (x, y) = grid.tile_origin(tx, ty);
        let (width, height) = grid.tile_dims(tx, ty);
        let mut rgba = Vec::with_capacity(width as usize * height as usize * 4);
        for py in 0..height {
            for px in 0..width {
                let seed = (px.wrapping_mul(3) ^ py.wrapping_mul(7) ^ tx ^ ty) as u8;
                rgba.extend_from_slice(&[200_u8.wrapping_add(seed / 4), 160, 120, 255]);
            }
        }
        Ok(TileData {
            x,
            y,
            width,
            height,
            rgba: rgba.into(),
        })
    }
}

fn walk(renderer: &mut StreamRenderer<SynthDecoder>, grid: TileGrid) -> (f64, usize, usize) {
    let start = Instant::now();
    for ty in 0..grid.tile_count_y() {
        for tx in 0..grid.tile_count_x() {
            renderer.prepare_tile(tx, ty).unwrap();
        }
    }
    let ms = start.elapsed().as_secs_f64() * 1000.0;
    let resident = renderer.cache.used_bytes() + renderer.derived_used_bytes();
    (ms, resident, renderer.derived_tile_count())
}

fn main() {
    let grid = TileGrid::new(8688, 5792, 512); // 204 tiles, same geometry as the 50 MP baseline
    let quota = 48 * 1024 * 1024; // default profile tile-cache cap
    let mut renderer = StreamRenderer::new(grid, SynthDecoder, quota);
    let (off_ms, off_resident, off_derived) = walk(&mut renderer, grid);

    let tag = ColorTag {
        icc_hash: Some(0x504B_2020),
        icc_name: Some("PQ HDR".into()),
        color_space: Some("Rec.2020".into()),
        hdr_mode: HdrMode::Pq,
        bits_per_channel: Some(10),
    };
    let pass = DisplayColorPass::build_with_options(&tag, DisplayProfile::Srgb, 1, false, true);
    renderer.set_color_pass(pass);
    let (on_ms, on_resident, on_derived) = walk(&mut renderer, grid);

    println!(
        r#"{{"tiles": {}, "quota_bytes": {}, "tone_map_off_ms": {off_ms:.1}, "tone_map_on_ms": {on_ms:.1}, "off_resident_bytes": {off_resident}, "on_resident_bytes": {on_resident}, "off_derived_tiles": {off_derived}, "on_derived_tiles": {on_derived}}}"#,
        grid.tile_count(),
        quota
    );
}
