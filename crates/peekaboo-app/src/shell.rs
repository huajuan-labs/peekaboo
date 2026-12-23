//! GPUI shell: window, toolbar, info sidebar and discoverable shortcuts.
//!
//! The shell is a view layer only. It owns the core [`Framebuffer`] and core [`Viewport`]
//! (through [`ShellState`]), paints the framebuffer through a GPUI `RenderImage`, and
//! forwards key presses and toolbar clicks to core viewport operations.

use std::error::Error;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui::{
    AnyElement, App, Application, Bounds, ClickEvent, Context, FocusHandle, FontWeight,
    KeyDownEvent, ObjectFit, Render, RenderImage, TitlebarOptions, Window, WindowBounds,
    WindowOptions, div, img, prelude::*, px, rgb, size,
};
use image::{Frame, ImageBuffer, Rgba};
use peekaboo_core::{PixelRect, Profile};

use crate::state::{Command, SHORTCUTS, ShellState};
use crate::theme;

/// Launches the GPUI shell, optionally opening a prepared tile directory.
pub fn run(profile: Profile, cache_dir: Option<PathBuf>) -> Result<(), Box<dyn Error>> {
    let mut state = ShellState::new(profile);
    if let Some(dir) = &cache_dir {
        state.open_prepared(dir)?;
    }
    Application::new().run(move |cx: &mut App| {
        cx.on_window_closed(|cx| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();

        let bounds = Bounds::centered(
            None,
            size(px(theme::WINDOW_DEFAULT_W), px(theme::WINDOW_DEFAULT_H)),
            cx,
        );
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitlebarOptions {
                    title: Some("秒看 — Peekaboo".into()),
                    appears_transparent: true,
                    traffic_light_position: None,
                }),
                ..Default::default()
            },
            |window, cx| {
                cx.new(|cx| {
                    let view = ShellView::new(state, cx);
                    view.focus_handle.focus(window);
                    view
                })
            },
        )
        .expect("open window");
        cx.activate(true);
    });
    Ok(())
}

struct ShellView {
    state: ShellState,
    image: Option<Arc<RenderImage>>,
    /// BGRA staging frame handed to GPUI; only the dirty rows are rewritten per upload.
    staging: Vec<u8>,
    focus_handle: FocusHandle,
}

impl ShellView {
    fn new(state: ShellState, cx: &mut Context<Self>) -> Self {
        Self {
            state,
            image: None,
            staging: Vec::new(),
            focus_handle: cx.focus_handle(),
        }
    }

    fn dispatch(&mut self, command: Command, window: &mut Window, cx: &mut Context<Self>) {
        if command == Command::Quit {
            cx.quit();
            return;
        }
        if self.state.apply(command) {
            if let Some(dirty) = self.state.render_frame() {
                self.upload(dirty, window);
            }
            cx.notify();
        }
    }

    /// Hands the dirty region of the core framebuffer to GPUI as a `RenderImage`
    /// (RGBA → BGRA byte swap, the channel order GPUI's image cache expects).
    ///
    /// Only rows inside `dirty` are converted; idle frames never reach this function.
    /// GPUI 0.2.2 `RenderImage` is immutable (no partial texture update), so the staged
    /// frame is cloned into a fresh image and the previous texture is dropped.
    fn upload(&mut self, dirty: PixelRect, window: &mut Window) {
        let (width, height) = (
            self.state.framebuffer.width(),
            self.state.framebuffer.height(),
        );
        if width == 0 || height == 0 {
            return;
        }
        let stride = width as usize * 4;
        let total = stride * height as usize;
        if self.staging.len() != total {
            self.staging.resize(total, 0);
        }
        let fb = self.state.framebuffer.rgba();
        for y in dirty.y0..dirty.y1 {
            let start = y as usize * stride + dirty.x0 as usize * 4;
            let end = y as usize * stride + dirty.x1 as usize * 4;
            let dst = &mut self.staging[start..end];
            dst.copy_from_slice(&fb[start..end]);
            for px in dst.as_chunks_mut::<4>().0 {
                px.swap(0, 2);
            }
        }
        let pixels = self.staging.clone();
        let buffer = ImageBuffer::<Rgba<u8>, Vec<u8>>::from_raw(width, height, pixels)
            .expect("framebuffer size matches dimensions");
        let new_image = Arc::new(RenderImage::new(vec![Frame::new(buffer)]));
        // GPUI keeps one GPU texture per RenderImage id; drop the previous frame's entry.
        if let Some(old) = self.image.replace(new_image) {
            let _ = window.drop_image(old);
        }
    }

    fn on_key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let command = Command::from_key(event.keystroke.key.as_str()).or_else(|| {
            event
                .keystroke
                .key_char
                .as_deref()
                .and_then(Command::from_key)
        });
        if let Some(command) = command {
            self.dispatch(command, window, cx);
        }
    }

    fn titlebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let (title, subtitle) = match &self.state.info {
            Some(info) => (
                file_name(&info.path),
                format!("{} × {} · {}", info.width, info.height, info.format),
            ),
            None => ("秒看".to_string(), "未打开图片".to_string()),
        };
        div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .w_full()
            .h(px(theme::TITLEBAR_HEIGHT))
            .flex_shrink_0()
            .bg(rgb(theme::BG_PANEL))
            .border_b_1()
            .border_color(rgb(theme::BORDER_SUBTLE))
            .pl(px(theme::TRAFFIC_LIGHT_INSET))
            .pr(px(theme::SPACE_4))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(theme::SPACE_3))
                    .child(
                        div()
                            .text_size(px(theme::TYPE_BODY))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(theme::TEXT_PRIMARY))
                            .child(title),
                    )
                    .child(
                        div()
                            .text_size(px(theme::TYPE_CAPTION))
                            .text_color(rgb(theme::TEXT_SECONDARY))
                            .child(subtitle),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(theme::SPACE_2))
                    .child(self.toolbar_button("fit", "适应", Command::Fit, cx))
                    .child(self.toolbar_button("actual", "1:1", Command::ActualSize, cx))
                    .child(self.toolbar_button("zoom-out", "−", Command::ZoomOut, cx))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_center()
                            .w(px(theme::ZOOM_VALUE_WIDTH))
                            .text_size(px(theme::TYPE_CAPTION))
                            .font_family(theme::FONT_MONO)
                            .text_color(rgb(theme::TEXT_PRIMARY))
                            .child(format!("{}%", self.state.zoom_percent())),
                    )
                    .child(self.toolbar_button("zoom-in", "+", Command::ZoomIn, cx))
                    .child(self.toolbar_button("rotate", "旋转", Command::RotateCw, cx)),
            )
    }

    fn toolbar_button(
        &self,
        id: &'static str,
        label: &'static str,
        command: Command,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .id(id)
            .flex()
            .items_center()
            .justify_center()
            .h(px(theme::CONTROL_LG))
            .min_w(px(theme::CONTROL_LG))
            .px(px(theme::SPACE_2))
            .rounded_md()
            .bg(rgb(theme::BG_CONTROL))
            .border_1()
            .border_color(rgb(theme::BORDER_SUBTLE))
            .cursor_pointer()
            .text_size(px(theme::TYPE_CAPTION))
            .text_color(rgb(theme::TEXT_SECONDARY))
            .hover(|style| style.bg(rgb(theme::BG_CONTROL_ACTIVE)))
            .on_click(cx.listener(move |this, _event: &ClickEvent, window, cx| {
                this.dispatch(command, window, cx);
            }))
            .child(label)
    }

    fn canvas(&self) -> impl IntoElement {
        let content: AnyElement = match &self.image {
            Some(image) => div()
                .size_full()
                .child(img(image.clone()).size_full().object_fit(ObjectFit::Fill))
                .into_any_element(),
            None => div()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(theme::SPACE_2))
                .child(
                    div()
                        .text_size(px(theme::TYPE_TITLE))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(theme::TEXT_SECONDARY))
                        .child("秒看"),
                )
                .child(
                    div()
                        .text_size(px(theme::TYPE_BODY))
                        .text_color(rgb(theme::TEXT_TERTIARY))
                        .child("没有打开图片 — 使用 --cache-dir 打开已准备的图片"),
                )
                .into_any_element(),
        };

        let mut canvas = div()
            .relative()
            .flex_1()
            .h_full()
            .min_w(px(0.0))
            .overflow_hidden()
            .bg(rgb(theme::BG_CANVAS))
            .child(content);

        if let Some(info) = &self.state.info {
            canvas = canvas.child(
                div()
                    .absolute()
                    .top(px(theme::CANVAS_OVERLAY_INSET))
                    .left(px(theme::CANVAS_OVERLAY_INSET))
                    .flex()
                    .flex_row()
                    .items_center()
                    .h(px(theme::CONTROL_MD))
                    .px(px(theme::SPACE_3))
                    .rounded_md()
                    .bg(rgb(theme::BG_PANEL))
                    .border_1()
                    .border_color(rgb(theme::BORDER_SUBTLE))
                    .text_size(px(theme::TYPE_CAPTION))
                    .font_family(theme::FONT_MONO)
                    .text_color(rgb(theme::TEXT_SECONDARY))
                    .child(format!(
                        "{} × {} · {} · {}",
                        info.width,
                        info.height,
                        info.format,
                        format_bytes(info.bytes)
                    )),
            );
        }

        canvas.child(
            div()
                .absolute()
                .bottom(px(theme::CANVAS_OVERLAY_INSET))
                .left(px(theme::CANVAS_OVERLAY_INSET))
                .text_size(px(theme::TYPE_CAPTION))
                .text_color(rgb(theme::TEXT_TERTIARY))
                .child("空格 适应窗口 · 1 实际大小 · R 旋转 · Esc 关闭"),
        )
    }

    fn sidebar(&self) -> impl IntoElement {
        let info_body: AnyElement = match &self.state.info {
            Some(info) => div()
                .flex()
                .flex_col()
                .gap(px(theme::SPACE_2))
                .child(info_row(
                    "尺寸",
                    format!("{} × {}", info.width, info.height),
                ))
                .child(info_row("格式", info.format.clone()))
                .child(info_row("大小", format_bytes(info.bytes)))
                .child(info_row("色彩", info.color_type.clone()))
                .into_any_element(),
            None => div()
                .text_size(px(theme::TYPE_BODY))
                .text_color(rgb(theme::TEXT_TERTIARY))
                .child("未打开图片")
                .into_any_element(),
        };

        let budget = &self.state.budget;
        let budget_body = div()
            .flex()
            .flex_col()
            .gap(px(theme::SPACE_2))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_end()
                    .gap(px(theme::SPACE_2))
                    .child(
                        div()
                            .text_size(px(theme::TYPE_METRIC))
                            .font_family(theme::FONT_MONO)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(theme::TEXT_PRIMARY))
                            .child(format!("{:.1} MB", self.state.framebuffer_mb())),
                    )
                    .child(
                        div()
                            .text_size(px(theme::TYPE_CAPTION))
                            .text_color(rgb(theme::TEXT_TERTIARY))
                            .child(format!("上限 {} MB", budget.total_mb)),
                    ),
            )
            .child(
                div()
                    .text_size(px(theme::TYPE_CAPTION))
                    .text_color(rgb(theme::TEXT_SECONDARY))
                    .child(format!(
                        "瓦片缓存 {} MB · 解码缓冲 {} MB · 界面外壳 {} MB",
                        budget.tile_cache_mb, budget.decode_buffers_mb, budget.ui_shell_mb
                    )),
            );

        let shortcut_rows = SHORTCUTS.iter().map(|shortcut| {
            div()
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .text_size(px(theme::TYPE_BODY))
                        .text_color(rgb(theme::TEXT_SECONDARY))
                        .child(shortcut.label),
                )
                .child(keycap(shortcut.key))
        });

        div()
            .flex()
            .flex_col()
            .w(px(theme::SIDEBAR_INFO_WIDTH))
            .h_full()
            .flex_shrink_0()
            .bg(rgb(theme::BG_PANEL))
            .border_l_1()
            .border_color(rgb(theme::BORDER_SUBTLE))
            .p(px(theme::SPACE_4))
            .gap(px(theme::SPACE_5))
            .child(section("图像信息", info_body))
            .child(section("内存预算", budget_body))
            .child(section(
                "快捷键",
                div()
                    .flex()
                    .flex_col()
                    .gap(px(theme::SPACE_2))
                    .children(shortcut_rows),
            ))
            .child(div().flex_1())
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(theme::SPACE_2))
                    .child(
                        div()
                            .size(px(theme::STATUS_DOT))
                            .rounded_full()
                            .bg(rgb(theme::STATUS_OK)),
                    )
                    .child(
                        div()
                            .text_size(px(theme::TYPE_CAPTION))
                            .text_color(rgb(theme::TEXT_TERTIARY))
                            .child("只读模式 · AI 侧车未启用"),
                    ),
            )
    }

    fn thumbnail_strip(&self) -> impl IntoElement {
        let count = if self.state.info.is_some() {
            "1 / 1"
        } else {
            "0 / 0"
        };
        div()
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .w_full()
            .h(px(theme::THUMBNAIL_STRIP_HEIGHT))
            .flex_shrink_0()
            .bg(rgb(theme::BG_PANEL))
            .border_t_1()
            .border_color(rgb(theme::BORDER_SUBTLE))
            .px(px(theme::SPACE_4))
            .child(
                div()
                    .text_size(px(theme::TYPE_CAPTION))
                    .text_color(rgb(theme::TEXT_TERTIARY))
                    .child("缩略图"),
            )
            .child(
                div()
                    .text_size(px(theme::TYPE_MICRO))
                    .font_family(theme::FONT_MONO)
                    .text_color(rgb(theme::TEXT_TERTIARY))
                    .child(count),
            )
    }
}

impl Render for ShellView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let scale = window.scale_factor();
        let viewport = window.viewport_size();
        let win_w = viewport.width.to_f64() as f32;
        let win_h = viewport.height.to_f64() as f32;
        let canvas_w = (win_w - theme::SIDEBAR_INFO_WIDTH).max(1.0);
        let canvas_h = (win_h - theme::TITLEBAR_HEIGHT - theme::THUMBNAIL_STRIP_HEIGHT).max(1.0);
        let fb_w = (canvas_w * scale).round().max(1.0) as u32;
        let fb_h = (canvas_h * scale).round().max(1.0) as u32;
        self.state.set_canvas(fb_w, fb_h, scale);
        if self.state.needs_render()
            && let Some(dirty) = self.state.render_frame()
        {
            self.upload(dirty, window);
        }

        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(rgb(theme::BG_APP))
            .font_family(theme::FONT_UI)
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key_down))
            .child(self.titlebar(cx))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_1()
                    .w_full()
                    .min_h(px(0.0))
                    .overflow_hidden()
                    .child(self.canvas())
                    .child(self.sidebar()),
            )
            .child(self.thumbnail_strip())
    }
}

fn section(title: &'static str, body: impl IntoElement) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .gap(px(theme::SPACE_2))
        .child(
            div()
                .text_size(px(theme::TYPE_CAPTION))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(theme::TEXT_TERTIARY))
                .child(title),
        )
        .child(body)
}

fn info_row(label: &'static str, value: String) -> impl IntoElement {
    div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .child(
            div()
                .text_size(px(theme::TYPE_BODY))
                .text_color(rgb(theme::TEXT_SECONDARY))
                .child(label),
        )
        .child(
            div()
                .text_size(px(theme::TYPE_BODY))
                .font_family(theme::FONT_MONO)
                .text_color(rgb(theme::TEXT_PRIMARY))
                .child(value),
        )
}

fn keycap(key: &'static str) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .justify_center()
        .h(px(theme::CONTROL_XS))
        .px(px(theme::SPACE_2))
        .rounded_sm()
        .bg(rgb(theme::BG_CONTROL))
        .border_1()
        .border_color(rgb(theme::BORDER_SUBTLE))
        .text_size(px(theme::TYPE_MICRO))
        .font_family(theme::FONT_MONO)
        .text_color(rgb(theme::TEXT_SECONDARY))
        .child(key)
}

fn file_name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string())
}

fn format_bytes(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    let value = bytes as f64;
    if value >= MB {
        format!("{:.1} MB", value / MB)
    } else if value >= KB {
        format!("{:.1} KB", value / KB)
    } else {
        format!("{bytes} B")
    }
}
