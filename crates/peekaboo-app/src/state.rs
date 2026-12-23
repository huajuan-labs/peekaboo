//! Headless shell state: the shell owns only the core framebuffer and core viewport.
//!
//! Every input event is forwarded to a core operation (fit, 1:1, zoom, rotate, pan);
//! no decoding, caching or viewport math lives here.

use std::error::Error;
use std::path::Path;

use peekaboo_core::viewport::{MAX_ZOOM, MIN_ZOOM, PixelRect};
use peekaboo_core::{Budget, Framebuffer, ImageInfo, PreparedImage, Profile, Viewport, inspect};

/// A shell command, mapped 1:1 from a shortcut or a toolbar button.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Fit,
    ActualSize,
    ZoomIn,
    ZoomOut,
    RotateCw,
    Quit,
}

impl Command {
    /// Maps a GPUI keystroke `key` (lowercase name or typed character) to a command.
    pub fn from_key(key: &str) -> Option<Self> {
        match key {
            "space" | "f" => Some(Command::Fit),
            "1" => Some(Command::ActualSize),
            "=" | "+" => Some(Command::ZoomIn),
            "-" | "_" => Some(Command::ZoomOut),
            "r" => Some(Command::RotateCw),
            "escape" => Some(Command::Quit),
            _ => None,
        }
    }
}

/// One discoverable shortcut: displayed in the sidebar and dispatched by the shell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shortcut {
    pub key: &'static str,
    pub label: &'static str,
    pub command: Command,
}

/// Shortcuts shown in the sidebar and handled by the shell.
pub const SHORTCUTS: &[Shortcut] = &[
    Shortcut {
        key: "空格",
        label: "适应窗口",
        command: Command::Fit,
    },
    Shortcut {
        key: "1",
        label: "实际大小",
        command: Command::ActualSize,
    },
    Shortcut {
        key: "+",
        label: "放大",
        command: Command::ZoomIn,
    },
    Shortcut {
        key: "-",
        label: "缩小",
        command: Command::ZoomOut,
    },
    Shortcut {
        key: "R",
        label: "旋转",
        command: Command::RotateCw,
    },
    Shortcut {
        key: "Esc",
        label: "关闭",
        command: Command::Quit,
    },
];

/// Shell state: document metadata, the core viewport and the core framebuffer.
pub struct ShellState {
    pub info: Option<ImageInfo>,
    pub viewport: Viewport,
    pub framebuffer: Framebuffer,
    pub budget: Budget,
    pub dirty: bool,
    pub zoom_initialized: bool,
    pub scale_factor: f32,
    image: Option<PreparedImage>,
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
impl ShellState {
    pub fn new(profile: Profile) -> Self {
        Self {
            info: None,
            viewport: Viewport::new(1, 1),
            framebuffer: Framebuffer::new(0, 0),
            budget: Budget::for_profile(profile),
            dirty: true,
            zoom_initialized: false,
            scale_factor: 1.0,
            image: None,
        }
    }

    /// Opens a prepared tile directory (manifest + raw tiles + overview) through core.
    pub fn open_prepared(&mut self, dir: &Path) -> Result<(), Box<dyn Error>> {
        let quota_bytes = self.budget.tile_cache_mb as usize * 1024 * 1024;
        let prepared = PreparedImage::open(dir, quota_bytes)?;
        let grid = prepared.grid();
        let info = prepared
            .source_file()
            .and_then(|path| inspect(path).ok())
            .unwrap_or_else(|| ImageInfo {
                path: prepared
                    .source_file()
                    .map(|path| path.display().to_string())
                    .unwrap_or_else(|| dir.display().to_string()),
                format: "Prepared".to_string(),
                width: grid.image_w,
                height: grid.image_h,
                color_type: "Rgba8".to_string(),
                bytes: prepared
                    .source_file()
                    .and_then(|path| std::fs::metadata(path).ok())
                    .map_or(0, |meta| meta.len()),
            });
        self.info = Some(info);
        self.viewport = Viewport::new(grid.image_w, grid.image_h);
        self.image = Some(prepared);
        self.zoom_initialized = false;
        self.dirty = true;
        Ok(())
    }

    /// True when the core framebuffer needs to be re-rendered and re-uploaded.
    pub fn needs_render(&self) -> bool {
        self.dirty
    }

    /// Records the canvas size in physical pixels. The first laid-out canvas fits the image.
    pub fn set_canvas(&mut self, fb_w: u32, fb_h: u32, scale_factor: f32) {
        let size_changed = self.framebuffer.width() != fb_w || self.framebuffer.height() != fb_h;
        if size_changed {
            self.framebuffer.resize(fb_w, fb_h);
            self.dirty = true;
        }
        if scale_factor != self.scale_factor {
            self.scale_factor = scale_factor;
            self.dirty = true;
        }
        if !self.zoom_initialized
            && size_changed
            && fb_w >= 64
            && fb_h >= 64
            && let Some(info) = &self.info
        {
            self.viewport
                .fit(info.width, info.height, fb_w, fb_h, scale_factor);
            self.zoom_initialized = true;
            self.dirty = true;
        }
    }

    /// Forwards a shell command to the core viewport. Returns `true` when the view changed.
    pub fn apply(&mut self, command: Command) -> bool {
        if matches!(command, Command::Quit) {
            return false;
        }
        let Some(info) = &self.info else {
            return false;
        };
        let (image_w, image_h) = (info.width, info.height);
        let (fb_w, fb_h) = (
            self.framebuffer.width().max(1),
            self.framebuffer.height().max(1),
        );
        let before = self.viewport;
        match command {
            Command::Fit => self
                .viewport
                .fit(image_w, image_h, fb_w, fb_h, self.scale_factor),
            Command::ActualSize => self.viewport.actual_size(),
            Command::ZoomIn => self
                .viewport
                .zoom_at(1.25, None, (0.0, 0.0), MIN_ZOOM, MAX_ZOOM),
            Command::ZoomOut => self
                .viewport
                .zoom_at(0.8, None, (0.0, 0.0), MIN_ZOOM, MAX_ZOOM),
            Command::RotateCw => self.viewport.rotate_cw(),
            Command::Quit => unreachable!("quit is handled by the shell"),
        }
        self.viewport.clamp_center(image_w, image_h);
        let changed = self.viewport != before;
        if changed {
            self.dirty = true;
        }
        changed
    }

    /// Paints the core framebuffer through the dirty-rect renderer and returns the region
    /// that must be uploaded. An idle frame returns `None`: nothing is drawn and nothing is
    /// uploaded. With no image open the canvas stays cleared and the shell keeps showing
    /// its empty-state placeholder, so nothing is uploaded either.
    pub fn render_frame(&mut self) -> Option<PixelRect> {
        if let Some(image) = &mut self.image {
            let _ = image.render_dirty(&mut self.framebuffer, &self.viewport, self.scale_factor);
        } else {
            self.framebuffer.clear(peekaboo_core::BACKGROUND_RGB);
        }
        self.dirty = false;
        if self.image.is_some() {
            self.framebuffer.take_dirty_rect()
        } else {
            self.framebuffer.clear_dirty();
            None
        }
    }

    pub fn zoom_percent(&self) -> i32 {
        (self.viewport.zoom * 100.0).round() as i32
    }

    pub fn framebuffer_mb(&self) -> f64 {
        self.framebuffer.rgba().len() as f64 / (1024.0 * 1024.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use peekaboo_core::Rotation;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(tag: &str) -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("peekaboo-app-{tag}-{stamp}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// 1024x1024 prepared image: 512 px tiles, 64x48 green overview, solid-colour tiles.
    fn prepared_fixture(tag: &str) -> PathBuf {
        let dir = temp_dir(tag);
        let manifest = serde_json::json!({
            "image_w": 1024,
            "image_h": 1024,
            "tile_size": 512,
            "overview_w": 64,
            "overview_h": 48,
            "overview_file": "overview.png",
            "source_file": ""
        });
        std::fs::write(dir.join("manifest.json"), manifest.to_string()).unwrap();
        image::RgbImage::from_pixel(64, 48, image::Rgb([0, 200, 0]))
            .save(dir.join("overview.png"))
            .unwrap();
        for (tx, ty, color) in [
            (0, 0, [10, 20, 30, 255]),
            (1, 0, [40, 50, 60, 255]),
            (0, 1, [70, 80, 90, 255]),
            (1, 1, [100, 110, 120, 255]),
        ] {
            let mut pixels = Vec::with_capacity(512 * 512 * 4);
            for _ in 0..(512 * 512) {
                pixels.extend_from_slice(&color);
            }
            std::fs::write(dir.join(format!("tile_{tx}_{ty}.rgba")), pixels).unwrap();
        }
        dir
    }

    #[test]
    fn shortcuts_cover_every_command_and_map_keys() {
        for command in [
            Command::Fit,
            Command::ActualSize,
            Command::ZoomIn,
            Command::ZoomOut,
            Command::RotateCw,
            Command::Quit,
        ] {
            assert!(
                SHORTCUTS.iter().any(|shortcut| shortcut.command == command),
                "{command:?} has no discoverable shortcut"
            );
        }
        assert_eq!(Command::from_key("space"), Some(Command::Fit));
        assert_eq!(Command::from_key("1"), Some(Command::ActualSize));
        assert_eq!(Command::from_key("="), Some(Command::ZoomIn));
        assert_eq!(Command::from_key("+"), Some(Command::ZoomIn));
        assert_eq!(Command::from_key("-"), Some(Command::ZoomOut));
        assert_eq!(Command::from_key("r"), Some(Command::RotateCw));
        assert_eq!(Command::from_key("escape"), Some(Command::Quit));
        assert_eq!(Command::from_key("q"), None);
    }

    #[test]
    fn shell_state_paints_the_core_framebuffer_and_forwards_commands() {
        let dir = prepared_fixture("state");
        let mut state = ShellState::new(Profile::Default);
        state.open_prepared(&dir).unwrap();
        let info = state.info.as_ref().unwrap();
        assert_eq!((info.width, info.height), (1024, 1024));
        assert_eq!(info.format, "Prepared");
        assert!(state.needs_render());

        // First laid-out canvas fits the image and paints the overview from core.
        state.set_canvas(400, 300, 1.0);
        let expected_fit = state.viewport.fit_zoom(1024, 1024, 400, 300, 1.0);
        assert!((state.viewport.zoom - expected_fit).abs() < 1e-5);
        assert!(state.zoom_initialized);
        state.render_frame();
        assert!(!state.needs_render());
        assert_eq!(state.framebuffer.pixel(200, 150), Some([0, 200, 0, 255]));

        // 1:1 forwards to core and the stream renderer draws the visible tile.
        assert!(state.apply(Command::ActualSize));
        assert_eq!(state.viewport.zoom, 1.0);
        assert!(state.needs_render());
        state.render_frame();
        assert_eq!(
            state.framebuffer.pixel(200, 150),
            Some([100, 110, 120, 255])
        );

        // Zoom, rotate and fit all go through core viewport operations.
        let zoom_before = state.viewport.zoom;
        assert!(state.apply(Command::ZoomIn));
        assert!(state.viewport.zoom > zoom_before);
        assert!(state.apply(Command::ZoomOut));
        assert!((state.viewport.zoom - zoom_before).abs() < 1e-5);
        assert!(state.apply(Command::RotateCw));
        assert_eq!(state.viewport.rotation, Rotation::Cw90);
        assert!(state.apply(Command::Fit));
        assert!((state.viewport.zoom - expected_fit).abs() < 1e-5);
        assert_eq!(state.zoom_percent(), (expected_fit * 100.0).round() as i32);

        // Quit is handled by the shell, not the state.
        assert!(!state.apply(Command::Quit));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn empty_state_clears_to_the_canvas_backdrop_and_ignores_view_commands() {
        let mut state = ShellState::new(Profile::Lean);
        assert_eq!(state.budget.total_mb, 96);
        state.set_canvas(120, 80, 1.0);
        assert_eq!(
            state.render_frame(),
            None,
            "the empty canvas is never uploaded over the placeholder"
        );
        assert_eq!(state.framebuffer.pixel(10, 10), Some([5, 5, 6, 255]));
        assert!(!state.apply(Command::Fit));
        assert!(!state.apply(Command::ActualSize));
    }

    #[test]
    fn idle_frames_and_unchanged_commands_do_no_work() {
        let dir = prepared_fixture("idle");
        let mut state = ShellState::new(Profile::Default);
        state.open_prepared(&dir).unwrap();
        state.set_canvas(1400, 1000, 1.0);

        let first = state
            .render_frame()
            .expect("first frame repaints the whole canvas");
        assert_eq!(first, PixelRect::full(1400, 1000).unwrap());
        assert_eq!(state.render_frame(), None, "idle frame uploads nothing");

        // Fit when already fitted changes nothing: no repaint, no upload.
        assert!(!state.apply(Command::Fit));
        assert!(!state.needs_render());
        assert_eq!(state.render_frame(), None);

        // 1:1 changes the viewport and yields a dirty region; repeating it is idle.
        assert!(state.apply(Command::ActualSize));
        let dirty = state.render_frame().expect("1:1 repaints the canvas");
        assert!(dirty.width() <= 1400 && dirty.height() <= 1000);
        assert!(!state.apply(Command::ActualSize));
        assert_eq!(state.render_frame(), None);

        // Zoom clamps at the maximum: the command stops reporting changes.
        while state.apply(Command::ZoomIn) {
            assert!(state.render_frame().is_some());
        }
        assert!(!state.apply(Command::ZoomIn));
        assert_eq!(state.render_frame(), None);

        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Acceptance: the shell contains no decoding, caching or viewport math.
    #[test]
    fn shell_has_no_decoding_caching_or_viewport_math() {
        // Only the non-test source counts: the tests below call core helpers directly.
        let state_src = include_str!("state.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap_or_default();
        let shell_src = include_str!("shell.rs");
        let forbidden = [
            concat!("zune", "_jpeg"),
            concat!("image", "::open"),
            concat!("Image", "Reader"),
            concat!("Tile", "Cache"),
            concat!("Raw", "TileDecoder"),
            concat!("Stream", "Renderer"),
            concat!("decode", "_tile"),
            concat!("blit", "_tile"),
            concat!("image", "_to_fb"),
            concat!("fb", "_to_image"),
            concat!("visible", "_tile_range"),
            concat!("fit", "_zoom"),
        ];
        for token in forbidden {
            assert!(
                !state_src.contains(token),
                "shell state must not contain {token}"
            );
            assert!(
                !shell_src.contains(token),
                "shell view must not contain {token}"
            );
        }
    }
}
