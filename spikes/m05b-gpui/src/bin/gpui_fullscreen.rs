// M0.5b full-screen Retina window showing a 3024x1842 RGBA software framebuffer
// through GPUI (RenderImage -> GPU texture). Used for the footprint breakdown.

use gpui::{
    App, Application, Bounds, Context, ObjectFit, RenderImage, Window, WindowBounds, WindowOptions,
    div, img, point, prelude::*, px, size,
};
use image::{Frame, ImageBuffer, Rgba};
use std::sync::Arc;

const FB_W: u32 = 3024;
const FB_H: u32 = 1842;

struct FullscreenView {
    image: Arc<RenderImage>,
}

impl Render for FullscreenView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(
            img(self.image.clone())
                .size_full()
                .object_fit(ObjectFit::Fill),
        )
    }
}

/// Deterministic RGBA framebuffer (22.3 MB) in the BGRA byte order GPUI's image
/// cache expects, so the shell uploads it as a single texture without decoding.
fn make_framebuffer() -> Arc<RenderImage> {
    let mut pixels = vec![0u8; (FB_W * FB_H * 4) as usize];
    for y in 0..FB_H {
        let g = (y * 255 / (FB_H - 1)) as u8;
        for x in 0..FB_W {
            let r = (x * 255 / (FB_W - 1)) as u8;
            let i = ((y * FB_W + x) * 4) as usize;
            pixels[i] = 64; // B
            pixels[i + 1] = g; // G
            pixels[i + 2] = r; // R
            pixels[i + 3] = 255; // A
        }
    }
    let buffer = ImageBuffer::<Rgba<u8>, Vec<u8>>::from_raw(FB_W, FB_H, pixels)
        .expect("framebuffer size matches dimensions");
    Arc::new(RenderImage::new(vec![Frame::new(buffer)]))
}

fn main() {
    let image = make_framebuffer();
    Application::new().run(move |cx: &mut App| {
        // GPUI 0.2.2 always creates titled windows and WindowBounds::Fullscreen /
        // toggle_fullscreen() does not enter macOS full screen here, so use a
        // titlebar-less window sized to the whole Retina display (1512x982 pt =
        // 3024x1964 px) as the closest borderless full-screen equivalent to the
        // CPUI spike's Fullscreen::Borderless window.
        let bounds = Bounds::new(point(px(0.0), px(0.0)), size(px(1512.0), px(982.0)));
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: None,
                ..Default::default()
            },
            |_, cx| {
                cx.new(|_| FullscreenView {
                    image: image.clone(),
                })
            },
        )
        .unwrap();
        cx.activate(true);
    });
}
