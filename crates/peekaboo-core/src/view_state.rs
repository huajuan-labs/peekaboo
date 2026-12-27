//! Shared view-state contract between the human viewer and agents (VIEW-05).
//!
//! docs/VIEWING.md §4 defines one JSON object that both the human and the agent
//! read and write: path, image shape, viewport (centre, scale, rotation), the
//! selection and display information, all in source-image pixels after EXIF
//! orientation normalisation. The type is pure data in `core` so the GUI control
//! channel (`peekaboo-gui --control stdio`), tests and future CLI surfaces share
//! one implementation. Coordinates and scale semantics:
//!
//! - `viewport.center_x / center_y` are image-space floats clamped to the image.
//! - `viewport.scale` is **device pixels per source pixel** (1:1 on a 2× display
//!   is `2.0`), matching [`Viewport::pixels_per_image`].
//! - `rotation_deg` is restricted to `0 | 90 | 180 | 270`.
//! - `selection` is `x, y, w, h` with `w, h ≥ 1`; out-of-bounds values are a
//!   structured `invalid_argument` error, never a silent clamp.

use serde::{Deserialize, Serialize};

use crate::viewport::{Rotation, Viewport};

/// Version of the view-state JSON contract (VIEW-05). Additive changes bump the
/// minor contract note in docs/VIEWING.md; removals or renames bump this number.
pub const VIEW_STATE_SCHEMA_VERSION: u32 = 1;

/// Structured error for malformed or out-of-bounds view-state values.
/// The code is part of the JSON contract (`invalid_argument` today).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewStateError {
    pub code: &'static str,
    pub message: String,
}

impl ViewStateError {
    fn invalid(message: impl Into<String>) -> Self {
        Self {
            code: "invalid_argument",
            message: message.into(),
        }
    }
}

impl std::fmt::Display for ViewStateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for ViewStateError {}

/// Image shape as reported in the view state: display dimensions (already
/// EXIF-orientation normalised, M1-20) and the raw orientation value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageShape {
    pub width: u32,
    pub height: u32,
    #[serde(default)]
    pub orientation: u32,
}

/// Viewport part of the view state. `fit: true` marks that the current zoom is
/// the fit-to-window zoom rather than a custom one; `scale` still carries the
/// concrete device-pixels-per-source-pixel value so the object is self-contained.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ViewportState {
    pub center_x: f32,
    pub center_y: f32,
    pub scale: f32,
    pub rotation_deg: u32,
    #[serde(default)]
    pub fit: bool,
}

impl ViewportState {
    /// Reads the viewport into the shared contract. `scale_factor` is the
    /// device pixel ratio; `is_fit` reports the shell's fit-state flag.
    pub fn from_viewport(vp: &Viewport, scale_factor: f32, is_fit: bool) -> Self {
        Self {
            center_x: vp.center_x,
            center_y: vp.center_y,
            scale: vp.pixels_per_image(scale_factor),
            rotation_deg: u32::from(vp.rotation.turns_cw()) * 90,
            fit: is_fit,
        }
    }

    fn validate(&self) -> Result<(), ViewStateError> {
        if !self.scale.is_finite() || self.scale <= 0.0 {
            return Err(ViewStateError::invalid(format!(
                "viewport.scale must be a finite value > 0, got {}",
                self.scale
            )));
        }
        if !self.center_x.is_finite() || !self.center_y.is_finite() {
            return Err(ViewStateError::invalid(
                "viewport.center_x / center_y must be finite",
            ));
        }
        if !self.rotation_deg.is_multiple_of(90) || self.rotation_deg > 270 {
            return Err(ViewStateError::invalid(format!(
                "rotation_deg must be one of 0, 90, 180, 270, got {}",
                self.rotation_deg
            )));
        }
        Ok(())
    }
}

/// Selection rectangle in source-image pixels (`w, h ≥ 1`). Separate from
/// [`crate::viewport::ImageRect`] so the JSON field names stay exactly
/// `x, y, w, h` per the draft contract in docs/VIEWING.md §4.1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SelectionRect {
    pub x: i64,
    pub y: i64,
    pub w: i64,
    pub h: i64,
}

/// Display part of the view state: canvas size in physical pixels and the
/// device pixel ratio used to derive `viewport.scale`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DisplayInfo {
    pub canvas_px: [u32; 2],
    pub device_pixel_ratio: f32,
}

/// The shared view-state object (docs/VIEWING.md §4.1). Every object carries
/// `schema_version`; field names are stable and changes are additive.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ViewState {
    pub schema_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<ImageShape>,
    pub viewport: ViewportState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection: Option<SelectionRect>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display: Option<DisplayInfo>,
}

impl ViewState {
    /// Validates the object in isolation (schema version, viewport limits).
    /// Selection bounds need the image size and are checked by
    /// [`ViewState::validate_selection`].
    pub fn validate(&self) -> Result<(), ViewStateError> {
        if self.schema_version != VIEW_STATE_SCHEMA_VERSION {
            return Err(ViewStateError::invalid(format!(
                "schema_version must be {VIEW_STATE_SCHEMA_VERSION}, got {}",
                self.schema_version
            )));
        }
        self.viewport.validate()
    }

    /// Validates the selection against display dimensions in source pixels.
    /// `None` (no selection) is always valid.
    pub fn validate_selection(&self, image: Option<ImageShape>) -> Result<(), ViewStateError> {
        let Some(sel) = self.selection else {
            return Ok(());
        };
        validate_selection_bounds(sel, image.map(|i| (i.width, i.height)))
    }
}

/// Validates raw selection bounds against the display dimensions. Out-of-bounds
/// or non-positive sizes are structured errors, never clamped (§4.2).
pub fn validate_selection_bounds(
    sel: SelectionRect,
    image_size: Option<(u32, u32)>,
) -> Result<(), ViewStateError> {
    if sel.w < 1 || sel.h < 1 {
        return Err(ViewStateError::invalid(format!(
            "selection.w and selection.h must be >= 1, got {}x{}",
            sel.w, sel.h
        )));
    }
    if sel.x < 0 || sel.y < 0 {
        return Err(ViewStateError::invalid(format!(
            "selection.x and selection.y must be >= 0, got {}, {}",
            sel.x, sel.y
        )));
    }
    let Some((image_w, image_h)) = image_size else {
        return Err(ViewStateError::invalid(
            "no image open: a selection needs an open image",
        ));
    };
    if sel
        .x
        .checked_add(sel.w)
        .is_none_or(|end| end > i64::from(image_w))
        || sel
            .y
            .checked_add(sel.h)
            .is_none_or(|end| end > i64::from(image_h))
    {
        return Err(ViewStateError::invalid(format!(
            "selection {}+{},{}+{} is out of bounds for the {}x{} image",
            sel.x, sel.w, sel.y, sel.h, image_w, image_h
        )));
    }
    Ok(())
}

/// Applies a `ViewportState` to the live viewport.
///
/// - `fit: true` re-fits the whole image into the framebuffer (respecting the
///   shell's zoom bounds) and centres it; the requested centre is then ignored
///   because fit defines its own centre.
/// - Otherwise `scale` is converted back to logical zoom via `scale_factor` and
///   must land inside `zoom_range`, otherwise a structured error is returned —
///   the shell never silently rescales a request, so the round trip is stable.
/// - The requested centre is clamped to the image bounds through the same
///   M1-25 clamp the UI pan path uses (§4.2 explicitly allows this clamp).
#[allow(clippy::too_many_arguments)]
pub fn apply_viewport_state(
    state: &ViewportState,
    vp: &mut Viewport,
    image_size: (u32, u32),
    fb_size: (u32, u32),
    scale_factor: f32,
    zoom_range: (f32, f32),
) -> Result<(), ViewStateError> {
    state.validate()?;
    let (image_w, image_h) = image_size;
    let (fb_w, fb_h) = fb_size;
    let scale_factor = scale_factor.max(0.0001);
    if state.fit {
        vp.fit_bounded(image_w, image_h, fb_w, fb_h, scale_factor, zoom_range);
        return Ok(());
    }
    let zoom = state.scale / scale_factor;
    if zoom < zoom_range.0 || zoom > zoom_range.1 {
        return Err(ViewStateError::invalid(format!(
            "viewport.scale {} (logical zoom {:.4}) is outside the configured zoom range {:.2}x..{:.2}x",
            state.scale, zoom, zoom_range.0, zoom_range.1
        )));
    }
    vp.rotation = Rotation::from_turns((state.rotation_deg / 90) as u8);
    vp.zoom = zoom;
    vp.center_x = state.center_x;
    vp.center_y = state.center_y;
    vp.clamp_center(image_w, image_h, fb_w, fb_h, scale_factor);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const IMAGE: (u32, u32) = (8640, 5760);

    fn viewport() -> Viewport {
        Viewport::new(IMAGE.0, IMAGE.1)
    }

    #[test]
    fn from_viewport_reports_device_pixels_per_source_pixel() {
        let mut vp = viewport();
        vp.zoom = 2.0;
        let st = ViewportState::from_viewport(&vp, 2.0, false);
        assert!(
            (st.scale - 4.0).abs() < 1e-6,
            "1:1 logical zoom on a 2x display is 2.0 device px"
        );
        assert_eq!(st.rotation_deg, 0);
        assert!(!st.fit);
    }

    #[test]
    fn rotation_maps_to_quarter_turns() {
        let mut vp = viewport();
        vp.rotate_cw();
        let st = ViewportState::from_viewport(&vp, 1.0, false);
        assert_eq!(st.rotation_deg, 90);
        let mut back = viewport();
        apply_viewport_state(&st, &mut back, IMAGE, (1000, 800), 1.0, (0.1, 40.0)).unwrap();
        assert_eq!(back.rotation, vp.rotation);
    }

    #[test]
    fn round_trip_preserves_the_viewport_within_epsilon() {
        let mut vp = viewport();
        vp.zoom = 2.5;
        vp.center_x = 1234.5;
        vp.center_y = 2345.5;
        vp.rotate_cw();
        vp.rotate_cw();
        let st = ViewportState::from_viewport(&vp, 2.0, false);
        let mut out = viewport();
        apply_viewport_state(&st, &mut out, IMAGE, (1512, 982), 2.0, (0.05, 64.0)).unwrap();
        assert!((out.zoom - vp.zoom).abs() < 1e-5);
        assert_eq!(out.rotation, vp.rotation);
        // Centre is clamped to the visible extent, which for this zoom covers the
        // whole image on both axes, so it stays exactly equal here.
        assert!((out.center_x - vp.center_x).abs() < 1e-4);
        assert!((out.center_y - vp.center_y).abs() < 1e-4);
    }

    #[test]
    fn fit_refits_and_centres_instead_of_trusting_the_scale() {
        let mut vp = viewport();
        vp.zoom = 8.0;
        let st = ViewportState {
            center_x: 1.0,
            center_y: 1.0,
            scale: 8.0,
            rotation_deg: 0,
            fit: true,
        };
        apply_viewport_state(&st, &mut vp, IMAGE, (1000, 800), 1.0, (0.1, 40.0)).unwrap();
        let fit_zoom = vp.fit_zoom_bounded(IMAGE.0, IMAGE.1, 1000, 800, 1.0, (0.1, 40.0));
        assert!((vp.zoom - fit_zoom).abs() < 1e-6);
        assert!((vp.center_x - IMAGE.0 as f32 * 0.5).abs() < 1e-4);
        assert!((vp.center_y - IMAGE.1 as f32 * 0.5).abs() < 1e-4);
    }

    #[test]
    fn rejects_non_positive_or_non_finite_scale() {
        let mut vp = viewport();
        for scale in [0.0, -1.0, f32::NAN, f32::INFINITY] {
            let st = ViewportState {
                center_x: 10.0,
                center_y: 10.0,
                scale,
                rotation_deg: 0,
                fit: false,
            };
            let err = apply_viewport_state(&st, &mut vp, IMAGE, (100, 100), 1.0, (0.1, 40.0))
                .unwrap_err();
            assert_eq!(err.code, "invalid_argument");
        }
    }

    #[test]
    fn rejects_rotation_outside_the_quarter_turns() {
        let mut vp = viewport();
        let st = ViewportState {
            center_x: 10.0,
            center_y: 10.0,
            scale: 1.0,
            rotation_deg: 45,
            fit: false,
        };
        let err =
            apply_viewport_state(&st, &mut vp, IMAGE, (100, 100), 1.0, (0.1, 40.0)).unwrap_err();
        assert_eq!(err.code, "invalid_argument");
        let st = ViewportState {
            rotation_deg: 360,
            ..st
        };
        assert_eq!(
            apply_viewport_state(&st, &mut vp, IMAGE, (100, 100), 1.0, (0.1, 40.0))
                .unwrap_err()
                .code,
            "invalid_argument"
        );
    }

    #[test]
    fn rejects_scale_outside_the_zoom_range_instead_of_clamping() {
        let mut vp = viewport();
        let st = ViewportState {
            center_x: 10.0,
            center_y: 10.0,
            scale: 999.0,
            rotation_deg: 0,
            fit: false,
        };
        let err =
            apply_viewport_state(&st, &mut vp, IMAGE, (100, 100), 1.0, (0.1, 40.0)).unwrap_err();
        assert_eq!(err.code, "invalid_argument");
        assert!(err.message.contains("zoom range"));
    }

    #[test]
    fn selection_bounds_are_structured_errors_never_clamped() {
        let ok = SelectionRect {
            x: 0,
            y: 0,
            w: IMAGE.0 as i64,
            h: IMAGE.1 as i64,
        };
        validate_selection_bounds(ok, Some(IMAGE)).unwrap();

        let out = SelectionRect {
            x: IMAGE.0 as i64 - 5,
            y: 0,
            w: 10,
            h: 10,
        };
        let err = validate_selection_bounds(out, Some(IMAGE)).unwrap_err();
        assert_eq!(err.code, "invalid_argument");
        assert!(err.message.contains("out of bounds"));

        let non_positive = SelectionRect {
            x: 0,
            y: 0,
            w: 0,
            h: 10,
        };
        assert_eq!(
            validate_selection_bounds(non_positive, Some(IMAGE))
                .unwrap_err()
                .code,
            "invalid_argument"
        );

        let negative = SelectionRect {
            x: -1,
            y: 0,
            w: 10,
            h: 10,
        };
        assert_eq!(
            validate_selection_bounds(negative, Some(IMAGE))
                .unwrap_err()
                .code,
            "invalid_argument"
        );

        // Without an image there is nothing to validate against.
        assert_eq!(
            validate_selection_bounds(ok, None).unwrap_err().code,
            "invalid_argument"
        );
    }

    #[test]
    fn view_state_json_round_trips_field_names() {
        let json = serde_json::json!({
            "schema_version": 1,
            "path": "E:/photos/DSC_0001.jpg",
            "image": { "width": 8640, "height": 5760, "orientation": 1 },
            "viewport": { "center_x": 4320.0, "center_y": 2880.0, "scale": 2.0, "rotation_deg": 0, "fit": false },
            "selection": { "x": 4120, "y": 2790, "w": 800, "h": 600 },
            "display": { "canvas_px": [1512, 982], "device_pixel_ratio": 2.0 }
        });
        let parsed: ViewState = serde_json::from_value(json.clone()).unwrap();
        parsed.validate().unwrap();
        parsed
            .validate_selection(Some(ImageShape {
                width: 8640,
                height: 5760,
                orientation: 1,
            }))
            .unwrap();
        let re = serde_json::to_value(&parsed).unwrap();
        assert_eq!(re, json);
        // The draft object without the additive `fit` field still parses.
        let minimal: ViewState = serde_json::from_value(serde_json::json!({
            "schema_version": 1,
            "viewport": { "center_x": 4320.0, "center_y": 2880.0, "scale": 2.0, "rotation_deg": 0 }
        }))
        .unwrap();
        assert!(!minimal.viewport.fit);
    }

    #[test]
    fn schema_version_mismatch_is_an_error() {
        let st = ViewState {
            schema_version: 2,
            path: None,
            image: None,
            viewport: ViewportState {
                center_x: 0.0,
                center_y: 0.0,
                scale: 1.0,
                rotation_deg: 0,
                fit: false,
            },
            selection: None,
            display: None,
        };
        assert_eq!(st.validate().unwrap_err().code, "invalid_argument");
    }
}
