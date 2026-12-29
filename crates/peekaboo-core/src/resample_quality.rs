//! Resample-quality regression test (BENCH-05).
//!
//! Guards the downscaled preview / overview path that feeds the zoomed-out overview blit:
//! [`thumbnail_rgba`] must stay close to an exact area (box) average of the source and
//! close to a separable Lanczos-3 reference, while a cheap point-sampled (nearest-neighbour)
//! shortcut must fail those tolerances — so a faster blit cannot silently degrade zoom
//! quality.

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::decode::DecodeLimits;
use crate::prepared::PreparedImage;
use crate::render::Framebuffer;
use crate::thumb::thumbnail_rgba;
use crate::viewport::Viewport;
use crate::{ImageInfo, Profile};

const SRC_W: u32 = 768;
const SRC_H: u32 = 512;
const TARGET_W: u32 = 192;
const TARGET_H: u32 = 128;

fn temp_dir(tag: &str) -> PathBuf {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("peekaboo-resample-{tag}-{stamp}"));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Deterministic RGBA test image with smooth gradients, a high-frequency checker, diagonal
/// stripes and a hard-edged colour bar — detail at several scales so point sampling and a
/// degraded filter both show up clearly.
fn synthetic_source(w: u32, h: u32) -> Vec<u8> {
    let mut rgba = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let fx = x as f32 / (w - 1) as f32;
            let fy = y as f32 / (h - 1) as f32;
            let checker = if ((x / 7 + y / 5) % 2) == 0 { 235 } else { 20 };
            let stripe = if ((x + 2 * y) / 11) % 2 == 0 { 210 } else { 40 };
            let bar = x >= w * 3 / 8 && x < w * 5 / 8 && y >= h / 4 && y < h * 3 / 4;
            let (r, g, b) = if bar {
                (255, 40, 40)
            } else {
                (
                    (fx * 180.0 + fy * 40.0) as i32 + checker / 4 + stripe / 5,
                    (fy * 200.0) as i32 + checker / 3 + stripe / 6,
                    ((1.0 - fx) * 160.0 + (1.0 - fy) * 60.0) as i32 + checker / 5,
                )
            };
            rgba.extend_from_slice(&[
                r.clamp(0, 255) as u8,
                g.clamp(0, 255) as u8,
                b.clamp(0, 255) as u8,
                255,
            ]);
        }
    }
    rgba
}

/// Exact area (box) average reference in f64, matching the area weights of a box filter.
fn reference_box(rgba: &[u8], w: u32, h: u32, tw: u32, th: u32) -> Vec<u8> {
    let mut out = vec![255_u8; (tw * th * 4) as usize];
    for ty in 0..th {
        let y0 = ty as f64 * h as f64 / th as f64;
        let y1 = (ty + 1) as f64 * h as f64 / th as f64;
        for tx in 0..tw {
            let x0 = tx as f64 * w as f64 / tw as f64;
            let x1 = (tx + 1) as f64 * w as f64 / tw as f64;
            let mut acc = [0.0_f64; 3];
            let mut weight = 0.0_f64;
            for sy in (y0.floor() as u32)..(y1.ceil() as u32).min(h) {
                let wy = (sy as f64 + 1.0).min(y1) - (sy as f64).max(y0);
                if wy <= 0.0 {
                    continue;
                }
                for sx in (x0.floor() as u32)..(x1.ceil() as u32).min(w) {
                    let wx = (sx as f64 + 1.0).min(x1) - (sx as f64).max(x0);
                    if wx <= 0.0 {
                        continue;
                    }
                    let i = ((sy * w + sx) * 4) as usize;
                    let wgt = wx * wy;
                    for c in 0..3 {
                        acc[c] += wgt * f64::from(rgba[i + c]);
                    }
                    weight += wgt;
                }
            }
            let d = ((ty * tw + tx) * 4) as usize;
            for c in 0..3 {
                out[d + c] = (acc[c] / weight).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    out
}

fn sinc(x: f64) -> f64 {
    if x.abs() < 1e-9 {
        1.0
    } else {
        let px = std::f64::consts::PI * x;
        px.sin() / px
    }
}

fn lanczos_kernel(x: f64, a: f64) -> f64 {
    if x.abs() >= a {
        0.0
    } else {
        sinc(x) * sinc(x / a)
    }
}

/// Separable Lanczos-3 reference resampler in f64 (scaled kernel for downscaling).
fn reference_lanczos(rgba: &[u8], w: u32, h: u32, tw: u32, th: u32) -> Vec<u8> {
    let a = 3.0_f64;
    let scale_x = w as f64 / tw as f64;
    let scale_y = h as f64 / th as f64;
    let support_x = a * scale_x;
    let mut horiz = vec![0.0_f64; (tw * h * 3) as usize];
    for y in 0..h {
        for tx in 0..tw {
            let center = (tx as f64 + 0.5) * scale_x;
            let start = ((center - support_x).floor() as i64).max(0) as u32;
            let end = ((center + support_x).ceil() as i64).min(w as i64) as u32;
            let mut acc = [0.0_f64; 3];
            let mut weight_sum = 0.0_f64;
            for sx in start..end {
                let weight = lanczos_kernel((sx as f64 + 0.5 - center) / scale_x, a);
                if weight == 0.0 {
                    continue;
                }
                let i = ((y * w + sx) * 4) as usize;
                for c in 0..3 {
                    acc[c] += weight * f64::from(rgba[i + c]);
                }
                weight_sum += weight;
            }
            let d = ((y * tw + tx) * 3) as usize;
            for c in 0..3 {
                horiz[d + c] = if weight_sum.abs() > 1e-12 {
                    acc[c] / weight_sum
                } else {
                    0.0
                };
            }
        }
    }
    let mut out = vec![255_u8; (tw * th * 4) as usize];
    let support_y = a * scale_y;
    for ty in 0..th {
        let center = (ty as f64 + 0.5) * scale_y;
        let start = ((center - support_y).floor() as i64).max(0) as u32;
        let end = ((center + support_y).ceil() as i64).min(h as i64) as u32;
        for tx in 0..tw {
            let mut acc = [0.0_f64; 3];
            let mut weight_sum = 0.0_f64;
            for sy in start..end {
                let weight = lanczos_kernel((sy as f64 + 0.5 - center) / scale_y, a);
                if weight == 0.0 {
                    continue;
                }
                let i = ((sy * tw + tx) * 3) as usize;
                for c in 0..3 {
                    acc[c] += weight * horiz[i + c];
                }
                weight_sum += weight;
            }
            let d = ((ty * tw + tx) * 4) as usize;
            for c in 0..3 {
                out[d + c] = (acc[c] / weight_sum).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    out
}

/// Negative control: point-sampled (nearest-neighbour) downscale, the cheap shortcut a
/// "faster blit" would introduce.
fn nearest_downscale(rgba: &[u8], w: u32, h: u32, tw: u32, th: u32) -> Vec<u8> {
    let mut out = vec![255_u8; (tw * th * 4) as usize];
    for ty in 0..th {
        let sy = (((ty as f64 + 0.5) * h as f64 / th as f64).floor() as u32).min(h - 1);
        for tx in 0..tw {
            let sx = (((tx as f64 + 0.5) * w as f64 / tw as f64).floor() as u32).min(w - 1);
            let s = ((sy * w + sx) * 4) as usize;
            let d = ((ty * tw + tx) * 4) as usize;
            out[d..d + 4].copy_from_slice(&rgba[s..s + 4]);
        }
    }
    out
}

fn mean_abs_error(a: &[u8], b: &[u8]) -> f64 {
    assert_eq!(a.len(), b.len());
    let total: u64 = a
        .as_chunks::<4>()
        .0
        .iter()
        .zip(b.as_chunks::<4>().0.iter())
        .map(|(pa, pb)| {
            (0..3)
                .map(|c| u64::from(pa[c].abs_diff(pb[c])))
                .sum::<u64>()
        })
        .sum();
    total as f64 / (a.len() / 4 * 3) as f64
}

fn max_abs_error(a: &[u8], b: &[u8]) -> u8 {
    a.as_chunks::<4>()
        .0
        .iter()
        .zip(b.as_chunks::<4>().0.iter())
        .flat_map(|(pa, pb)| (0..3).map(move |c| pa[c].abs_diff(pb[c])))
        .max()
        .unwrap_or(0)
}

fn psnr(a: &[u8], b: &[u8]) -> f64 {
    let mse: f64 = a
        .as_chunks::<4>()
        .0
        .iter()
        .zip(b.as_chunks::<4>().0.iter())
        .map(|(pa, pb)| {
            (0..3)
                .map(|c| {
                    let d = f64::from(pa[c]) - f64::from(pb[c]);
                    d * d
                })
                .sum::<f64>()
        })
        .sum::<f64>()
        / (a.len() / 4 * 3) as f64;
    if mse <= 0.0 {
        f64::INFINITY
    } else {
        10.0 * (255.0_f64 * 255.0 / mse).log10()
    }
}

#[test]
fn downscaled_preview_matches_box_and_lanczos_references_and_rejects_point_sampling() {
    let dir = temp_dir("preview");
    let src_path = dir.join("source.png");
    let source = synthetic_source(SRC_W, SRC_H);
    image::RgbaImage::from_raw(SRC_W, SRC_H, source.clone())
        .unwrap()
        .save(&src_path)
        .unwrap();

    let preview = thumbnail_rgba(
        &src_path,
        TARGET_W,
        DecodeLimits::for_profile(Profile::Default),
    )
    .unwrap();
    assert_eq!((preview.width, preview.height), (TARGET_W, TARGET_H));
    assert_eq!(preview.rgba.len(), (TARGET_W * TARGET_H * 4) as usize);

    let box_ref = reference_box(&source, SRC_W, SRC_H, TARGET_W, TARGET_H);
    let lanczos_ref = reference_lanczos(&source, SRC_W, SRC_H, TARGET_W, TARGET_H);
    let nearest = nearest_downscale(&source, SRC_W, SRC_H, TARGET_W, TARGET_H);

    let prod_box = mean_abs_error(&preview.rgba, &box_ref);
    let prod_lanczos = mean_abs_error(&preview.rgba, &lanczos_ref);
    let prod_psnr = psnr(&preview.rgba, &lanczos_ref);
    let nearest_box = mean_abs_error(&nearest, &box_ref);
    let nearest_lanczos = mean_abs_error(&nearest, &lanczos_ref);

    // Production box filter matches the exact area average closely (f32 weights + rounding).
    assert!(
        prod_box <= 0.75,
        "production vs box reference mean abs error {prod_box:.3} (max {})",
        max_abs_error(&preview.rgba, &box_ref)
    );
    assert!(
        max_abs_error(&preview.rgba, &box_ref) <= 2,
        "production vs box reference max abs error {}",
        max_abs_error(&preview.rgba, &box_ref)
    );
    // It stays close to a high-quality Lanczos-3 result on this multi-scale pattern.
    assert!(
        prod_lanczos <= 6.0,
        "production vs Lanczos-3 mean abs error {prod_lanczos:.3}, PSNR {prod_psnr:.2} dB"
    );
    assert!(
        prod_psnr >= 30.0,
        "production vs Lanczos-3 PSNR {prod_psnr:.2} dB"
    );
    // A point-sampled shortcut is clearly worse than the production downscale, so replacing
    // the filter with nearest-neighbour fails the quality bar above.
    assert!(
        nearest_lanczos > 3.0 * prod_lanczos && nearest_box > 3.0 * prod_box,
        "nearest-neighbour must fail the quality tolerance: box {nearest_box:.3} vs {prod_box:.3}, \
         Lanczos {nearest_lanczos:.3} vs {prod_lanczos:.3}"
    );

    // The same downscale through PreparedImage's overview blit at 1:1 display scale keeps
    // the reference quality (no degraded blit path in between).
    let info = ImageInfo {
        path: src_path.display().to_string(),
        format: "Png".into(),
        width: SRC_W,
        height: SRC_H,
        color_type: "Rgba8".into(),
        bytes: std::fs::metadata(&src_path).unwrap().len(),
    };
    let mut prepared = PreparedImage::preview(&info, preview.clone(), 4 * 1024 * 1024);
    let mut fb = Framebuffer::new(TARGET_W, TARGET_H);
    let mut viewport = Viewport::new(SRC_W, SRC_H);
    viewport.zoom = TARGET_W as f32 / SRC_W as f32;
    viewport.center_x = SRC_W as f32 * 0.5;
    viewport.center_y = SRC_H as f32 * 0.5;
    let report = prepared.render(&mut fb, &viewport, 1.0);
    assert!(report.overview_used, "fit view must sample the overview");
    let fb_box = mean_abs_error(fb.rgba(), &box_ref);
    let fb_lanczos = mean_abs_error(fb.rgba(), &lanczos_ref);
    assert!(
        fb_box <= 1.0 && fb_lanczos <= 6.5,
        "overview blit quality degraded: box {fb_box:.3}, Lanczos {fb_lanczos:.3}"
    );

    std::fs::remove_dir_all(&dir).unwrap();
}
