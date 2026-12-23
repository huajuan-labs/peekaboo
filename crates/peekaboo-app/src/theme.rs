//! UI shell tokens, mirroring the subset of `design/tokens.json` the shell uses.
//!
//! Hand-synced draft: M1-10 replaces this with a module generated from
//! `design/tokens.json`. UI shell only — `peekaboo-core` must never import it.
#![allow(dead_code)]

// Color (design/tokens.json §color)
pub const BG_CANVAS: u32 = 0x050506;
pub const BG_APP: u32 = 0x070708;
pub const BG_PANEL: u32 = 0x0B0B0D;
pub const BG_CONTROL: u32 = 0x101013;
pub const BG_CONTROL_ACTIVE: u32 = 0x1A1A1F;
pub const BORDER_SUBTLE: u32 = 0x1A1A1F;
pub const BORDER_STRONG: u32 = 0x27272A;
pub const TEXT_PRIMARY: u32 = 0xF5F5F7;
pub const TEXT_SECONDARY: u32 = 0xA1A1AA;
pub const TEXT_TERTIARY: u32 = 0x6E6E77;
pub const ACCENT: u32 = 0xF5F5F7;
pub const ON_ACCENT: u32 = 0x070708;
pub const STATUS_OK: u32 = 0x22C55E;

// Typography (design/tokens.json §font, §typography)
pub const FONT_UI: &str = "PingFang SC";
pub const FONT_MONO: &str = "SF Mono";
pub const TYPE_METRIC: f32 = 20.0;
pub const TYPE_TITLE: f32 = 16.0;
pub const TYPE_HEADING: f32 = 14.0;
pub const TYPE_BODY: f32 = 13.0;
pub const TYPE_CAPTION: f32 = 12.0;
pub const TYPE_MICRO: f32 = 11.0;

// Spacing (design/tokens.json §space)
pub const SPACE_1: f32 = 4.0;
pub const SPACE_2: f32 = 8.0;
pub const SPACE_3: f32 = 12.0;
pub const SPACE_4: f32 = 16.0;
pub const SPACE_5: f32 = 20.0;

// Radius (design/tokens.json §radius)
pub const RADIUS_SM: f32 = 4.0;
pub const RADIUS_MD: f32 = 6.0;
pub const RADIUS_LG: f32 = 8.0;

// Sizes (design/tokens.json §size)
pub const WINDOW_DEFAULT_W: f32 = 1440.0;
pub const WINDOW_DEFAULT_H: f32 = 900.0;
pub const TITLEBAR_HEIGHT: f32 = 44.0;
pub const SIDEBAR_INFO_WIDTH: f32 = 300.0;
pub const THUMBNAIL_STRIP_HEIGHT: f32 = 96.0;
pub const THUMBNAIL_SIZE: f32 = 72.0;
pub const THUMBNAIL_GAP: f32 = 10.0;
pub const THUMBNAIL_LABEL_WIDTH: f32 = 76.0;
pub const THUMBNAIL_PADDING: f32 = 16.0;
pub const CANVAS_OVERLAY_INSET: f32 = 16.0;
pub const CONTROL_LG: f32 = 28.0;
pub const CONTROL_MD: f32 = 26.0;
pub const CONTROL_XS: f32 = 20.0;
pub const STATUS_DOT: f32 = 6.0;
pub const ZOOM_VALUE_WIDTH: f32 = 44.0;
/// Left inset that leaves room for the macOS traffic lights in the custom title bar.
pub const TRAFFIC_LIGHT_INSET: f32 = 78.0;
