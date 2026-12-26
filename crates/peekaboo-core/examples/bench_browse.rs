//! Deterministic 100k-image fixture benchmark for BRW-01.
//!
//! Measures the core browsing model only: index-backed filtering, 6-way grouping
//! and 2D virtualised wall geometry. No thumbnail decode, no GPU compositing.
//! Run through `python3 benches/browse_wall.py`.

use std::path::PathBuf;
use std::time::Instant;

use peekaboo_core::browse::{
    BrowseFilter, BrowseItem, BrowseModel, BrowseView, DEFAULT_CELL_H, DEFAULT_CELL_W,
    DEFAULT_OVERSCAN_ROWS, columns_for_width,
};
use peekaboo_core::sort::SortMode;

const FIXTURE_SIZE: usize = 100_000;
const VIEWPORT_W: f32 = 1440.0;
const VIEWPORT_H: f32 = 900.0;
const SCROLL_STEPS: usize = 120;

fn fixture() -> Vec<BrowseItem> {
    let formats = ["JPEG", "PNG", "HEIC", "TIFF", "CR2"];
    let cameras = ["Canon EOS R5", "Sony A7 IV", "Nikon Z8", "iPhone 15 Pro"];
    (0..FIXTURE_SIZE)
        .map(|i| {
            let folder = format!("/fixture/library/album-{:03}/sub-{:02}", i % 200, i % 32);
            let format = formats[(i / 5) % formats.len()];
            let camera = cameras[i % cameras.len()];
            let width = [1200u32, 2000, 4000, 6000, 8000][i % 5];
            let height = (width * 2) / 3;
            let captured_ns = i as u64 * 1_000_000_000 * 3600;
            BrowseItem {
                path: PathBuf::from(format!("{folder}/img_{i:06}.{}.jpg", format.to_lowercase())),
                folder: PathBuf::from(folder),
                size: 1_000_000 + (i as u64 % 9_000_000),
                mtime_ns: 1_700_000_000_000_000_000 + captured_ns,
                captured_ns: Some(1_600_000_000_000_000_000 + captured_ns),
                width: Some(width),
                height: Some(height),
                format: format.to_string(),
                camera: Some(camera.to_string()),
                tags: vec![
                    format!("album-{:03}", i % 200),
                    format.to_string(),
                    camera.to_string(),
                ],
            }
        })
        .collect()
}

fn median(values: &mut [f64]) -> f64 {
    values.sort_by(|a, b| a.total_cmp(b));
    values[values.len() / 2]
}

fn percentile(values: &mut [f64], p: f64) -> f64 {
    values.sort_by(|a, b| a.total_cmp(b));
    let idx = ((values.len() - 1) as f64 * p).round() as usize;
    values[idx.min(values.len() - 1)]
}

fn main() {
    let items = fixture();
    let columns = columns_for_width(VIEWPORT_W, DEFAULT_CELL_W);
    let mut results = serde_json::Map::new();

    // Filter timings: 7 runs each, median reported.
    let mut filter_query = Vec::new();
    let mut filter_composite = Vec::new();
    for _ in 0..7 {
        let t = Instant::now();
        let m = BrowseModel::from_items(
            items.clone(),
            BrowseView::Folder,
            SortMode::Natural,
            BrowseFilter {
                query: "img_008".into(),
                ..Default::default()
            },
            None,
        );
        filter_query.push(t.elapsed().as_secs_f64() * 1000.0);
        assert_eq!(m.items.len(), 1000);

        let t = Instant::now();
        let m = BrowseModel::from_items(
            items.clone(),
            BrowseView::Timeline,
            SortMode::Captured,
            BrowseFilter {
                format: Some("JPEG".into()),
                min_pixels: Some(4_000_000),
                date_from: Some(1_650_000_000_000_000_000),
                ..Default::default()
            },
            None,
        );
        filter_composite.push(t.elapsed().as_secs_f64() * 1000.0);
        assert!(m.items.len() > 1000);
    }
    let query_ms = median(&mut filter_query);
    let composite_ms = median(&mut filter_composite);

    // Six view switches on the full 100k fixture: cold from_items rebuild (includes
    // sorting) and the O(n) set_view_only path used by the GUI.
    let mut group_ms = serde_json::Map::new();
    let mut view_only_ms = serde_json::Map::new();
    let mut reusable = BrowseModel::from_items(
        items.clone(),
        BrowseView::Folder,
        SortMode::Natural,
        BrowseFilter::default(),
        None,
    );
    for view in BrowseView::ALL {
        let t = Instant::now();
        let m = BrowseModel::from_items(
            items.clone(),
            view,
            SortMode::Natural,
            BrowseFilter::default(),
            None,
        );
        let elapsed = t.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(m.items.len(), FIXTURE_SIZE);

        let t2 = Instant::now();
        reusable.set_view_only(view);
        let elapsed2 = t2.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(reusable.view, view);

        group_ms.insert(view.token().to_string(), serde_json::json!(elapsed));
        view_only_ms.insert(view.token().to_string(), serde_json::json!(elapsed2));
    }

    // Wall scrolling: only visible_range + cell_position + group lookup per step.
    let model = BrowseModel::from_items(
        items.clone(),
        BrowseView::Folder,
        SortMode::Natural,
        BrowseFilter::default(),
        None,
    );
    let mut scroll_ms = Vec::with_capacity(SCROLL_STEPS);
    let mut visible_cells = 0usize;
    for step in 0..SCROLL_STEPS {
        let scroll = step as f32 * DEFAULT_CELL_H;
        let t = Instant::now();
        let range = model.visible_range(
            scroll,
            VIEWPORT_H,
            DEFAULT_CELL_H,
            columns,
            DEFAULT_OVERSCAN_ROWS,
        );
        let mut touched = 0usize;
        for index in range.clone() {
            let _ = model.cell_position(index, columns, DEFAULT_CELL_W, DEFAULT_CELL_H);
            let _ = model.group_at(index);
            touched += 1;
        }
        scroll_ms.push(t.elapsed().as_secs_f64() * 1000.0);
        visible_cells = visible_cells.max(touched);
    }
    let scroll_p50 = median(&mut scroll_ms);
    let scroll_p95 = percentile(&mut scroll_ms, 0.95);
    let scroll_max = *scroll_ms.iter().max_by(|a, b| a.total_cmp(b)).unwrap();

    results.insert("schema_version".into(), serde_json::json!(1));
    results.insert("requirement".into(), serde_json::json!("BRW-01"));
    results.insert("fixture_images".into(), serde_json::json!(FIXTURE_SIZE));
    results.insert("columns".into(), serde_json::json!(columns));
    results.insert(
        "viewport_px".into(),
        serde_json::json!([VIEWPORT_W, VIEWPORT_H]),
    );
    results.insert(
        "overscan_rows".into(),
        serde_json::json!(DEFAULT_OVERSCAN_ROWS),
    );
    results.insert("max_visible_cells".into(), serde_json::json!(visible_cells));
    results.insert("filter_query_ms_median".into(), serde_json::json!(query_ms));
    results.insert(
        "filter_composite_ms_median".into(),
        serde_json::json!(composite_ms),
    );
    results.insert("view_group_ms".into(), serde_json::Value::Object(group_ms));
    results.insert(
        "view_only_ms".into(),
        serde_json::Value::Object(view_only_ms),
    );
    results.insert("wall_scroll_ms_p50".into(), serde_json::json!(scroll_p50));
    results.insert("wall_scroll_ms_p95".into(), serde_json::json!(scroll_p95));
    results.insert("wall_scroll_ms_max".into(), serde_json::json!(scroll_max));
    results.insert(
        "gate".into(),
        serde_json::json!({
            "filter_under_100ms": query_ms < 100.0 && composite_ms < 100.0,
            "scroll_p95_under_16ms": scroll_p95 < 16.0,
        }),
    );
    println!("{}", serde_json::to_string_pretty(&results).unwrap());
}
