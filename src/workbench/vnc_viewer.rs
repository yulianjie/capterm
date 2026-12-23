mod input;
mod toolbar;
pub(super) use toolbar::Fullscreen;

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::base::ElementExt;
use gpui_kit::component::Theme;
use gpui_kit::prelude::*;
use gpui_kit::*;
use image::{Frame as ImageFrame, RgbaImage};
use tokio::runtime::Handle;
use tokio::sync::{mpsc, watch};

use super::Phase;
use super::ui::{Palette, col, primary};
use crate::vnc::{self, Frame, Input, Layout, Status};

pub(super) enum ViewerEvent {
    Changed,
    Reconnect,
    ToggleFullscreen,
    Clipboard(String),
}

pub(super) struct VncViewer {
    runtime: Handle,
    focus: FocusHandle,
    phase: Phase,
    error: Option<String>,
    transport: Option<tokio::task::AbortHandle>,
    status_task: Option<Task<()>>,
    desktop: Option<(u16, u16)>,
    original_size: Option<(u16, u16)>,
    layout: Layout,
    auto_resize: bool,
    resize_target: Option<(u16, u16)>,
    resize_timer: Option<Task<()>>,
    share_clipboard: bool,
    notice: Option<&'static str>,
    notice_timer: Option<Task<()>>,
    input: Option<mpsc::Sender<Input>>,
    controls: input::Controls,
    pending_frame: Option<Frame>,
    image: Option<DisplayedFrame>,
    viewport: Rc<Cell<Option<Viewport>>>,
    renderer_subscriptions: Option<[Subscription; 3]>,
}

struct DisplayedFrame {
    image: Arc<RenderImage>,
    width: u16,
    height: u16,
}

impl EventEmitter<ViewerEvent> for VncViewer {}

impl VncViewer {
    pub(super) fn new(runtime: Handle, cx: &mut Context<Self>) -> Self {
        cx.on_release(|viewer, cx| viewer.clear_frame(cx)).detach();
        Self {
            runtime,
            focus: cx.focus_handle(),
            phase: Phase::Disconnected,
            error: None,
            transport: None,
            status_task: None,
            desktop: None,
            original_size: None,
            layout: Layout::Fixed,
            auto_resize: true,
            resize_target: None,
            resize_timer: None,
            share_clipboard: true,
            notice: None,
            notice_timer: None,
            input: None,
            controls: input::Controls::default(),
            pending_frame: None,
            image: None,
            viewport: Rc::new(Cell::new(None)),
            renderer_subscriptions: None,
        }
    }

    pub(super) fn focus(&self, window: &mut Window, cx: &mut App) {
        self.focus.focus(window, cx);
    }

    pub(super) fn is_focused(&self, window: &Window) -> bool {
        self.focus.is_focused(window)
    }

    pub(super) fn phase(&self) -> Phase {
        self.phase
    }

    pub(super) fn connect(
        &mut self,
        host: String,
        port: u16,
        password: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.stop(cx);
        self.error = None;
        self.set_phase(Phase::Connecting, cx);

        let (input, receiver) = mpsc::channel(256);
        let (status, mut updates) = watch::channel(Status::Connecting);
        let (events, mut event_rx) = mpsc::channel(8);
        self.input = Some(input);
        if !self.share_clipboard {
            self.send_control(Input::ResetClipboard { enabled: false }, cx);
        }
        self.transport = Some(
            self.runtime
                .spawn(async move {
                    let result = vnc::run(
                        &host,
                        port,
                        password.as_deref(),
                        receiver,
                        status.clone(),
                        events,
                    )
                    .await;
                    status.send_replace(Status::Closed(result.err().map(|err| format!("{err:#}"))));
                })
                .abort_handle(),
        );
        self.status_task = Some(cx.spawn(async move |viewer, cx| {
            loop {
                tokio::select! {
                    Some(event) = event_rx.recv() => {
                        if viewer.update(cx, |viewer, cx| viewer.handle_event(event, cx)).is_err() {
                            return;
                        }
                        continue;
                    }
                    changed = updates.changed() => if changed.is_err() { break; }
                }
                let status = updates.borrow_and_update().clone();
                let closed = matches!(status, Status::Closed(_));
                if viewer
                    .update(cx, |viewer, cx| viewer.update_status(status, cx))
                    .is_err()
                    || closed
                {
                    return;
                }
            }
            let _ = viewer.update(cx, |viewer, cx| {
                viewer.finish(Some("VNC 连接意外结束".into()), cx);
            });
        }));
    }

    pub(super) fn disconnect(&mut self, cx: &mut Context<Self>) {
        self.stop(cx);
        self.error = None;
        self.set_phase(Phase::Disconnected, cx);
    }

    fn release_input(&mut self, cx: &mut Context<Self>) {
        self.release_controls(cx);
        self.send_control(
            Input::ResetClipboard {
                enabled: self.share_clipboard,
            },
            cx,
        );
    }

    pub(super) fn deactivate(&mut self, cx: &mut Context<Self>) {
        if self.resize_timer.is_some() {
            self.cancel_resize();
        }
        self.release_input(cx);
    }

    fn cancel_resize(&mut self) {
        self.resize_timer = None;
        self.resize_target = None;
    }

    fn select_resolution(&mut self, preset: Option<(u16, u16)>, cx: &mut Context<Self>) {
        if !matches!(self.layout, Layout::Single(_)) {
            return;
        }
        self.cancel_resize();
        self.auto_resize = preset.is_none();
        if let Some(size) = preset {
            self.request_resize(size, cx);
        }
        cx.emit(ViewerEvent::Changed);
        cx.notify();
    }

    fn request_resize(&mut self, (width, height): (u16, u16), cx: &mut Context<Self>) {
        if let Layout::Single(screen) = self.layout {
            self.send_control(
                Input::Resize {
                    width,
                    height,
                    screen,
                },
                cx,
            );
        }
    }

    fn fit_window(&mut self, size: Size<Pixels>, scale: f32, cx: &mut Context<Self>) {
        let target = vnc::window_resolution(
            f32::from(size.width) * scale,
            f32::from(size.height) * scale,
        );
        if self.resize_target == target {
            return;
        }
        self.cancel_resize();
        let Some(size) = target else {
            return;
        };
        if self.desktop == target {
            return;
        }
        // Remember the measured size even after the timer fires. A server that
        // rounds or rejects it must not get a new request on every frame.
        self.resize_target = target;
        self.resize_timer = Some(cx.spawn(async move |viewer, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(200))
                .await;
            let _ = viewer.update(cx, |viewer, cx| {
                if viewer.auto_resize && viewer.resize_target == target {
                    viewer.resize_timer = None;
                    if viewer.desktop != target {
                        viewer.request_resize(size, cx);
                    }
                }
            });
        }));
    }

    fn handle_event(&mut self, event: vnc::Event, cx: &mut Context<Self>) {
        match event {
            vnc::Event::Desktop {
                width,
                height,
                layout,
            } => {
                self.desktop = Some((width, height));
                self.original_size.get_or_insert((width, height));
                self.layout = layout;
                if !matches!(layout, Layout::Single(_)) {
                    self.cancel_resize();
                }
                cx.emit(ViewerEvent::Changed);
                cx.notify();
            }
            vnc::Event::Notice(message) => self.show_notice(message, cx),
            vnc::Event::Clipboard(text) if self.share_clipboard => {
                cx.emit(ViewerEvent::Clipboard(text));
            }
            _ => {}
        }
    }

    fn show_notice(&mut self, message: &'static str, cx: &mut Context<Self>) {
        self.notice = Some(message);
        self.notice_timer = Some(cx.spawn(async |viewer, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_secs(4))
                .await;
            let _ = viewer.update(cx, |viewer, cx| {
                viewer.notice = None;
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn update_status(&mut self, status: Status, cx: &mut Context<Self>) {
        match status {
            Status::Connecting => self.set_phase(Phase::Connecting, cx),
            Status::Connected => self.set_phase(Phase::Connected, cx),
            Status::Frame(frame) => {
                if let Some(frame) = frame.take() {
                    self.pending_frame = Some(frame);
                }
                self.set_phase(Phase::Connected, cx);
            }
            Status::Closed(error) => self.finish(error, cx),
        }
    }

    fn set_phase(&mut self, phase: Phase, cx: &mut Context<Self>) {
        if self.phase != phase {
            self.phase = phase;
            cx.emit(ViewerEvent::Changed);
        }
        cx.notify();
    }

    fn clear_frame(&mut self, cx: &mut App) {
        self.pending_frame = None;
        self.viewport.set(None);
        if let Some(frame) = self.image.take() {
            // GPUI may still have the viewer's window on its update stack.
            cx.defer(move |cx| cx.drop_image(frame.image, None));
        }
    }

    fn stop_transport(&mut self) {
        self.cancel_resize();
        self.input = None;
        self.desktop = None;
        self.original_size = None;
        self.layout = Layout::Fixed;
        self.notice = None;
        self.notice_timer = None;
        self.controls = input::Controls::default();
        if let Some(task) = self.transport.take() {
            task.abort();
        }
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        self.status_task = None;
        self.stop_transport();
        self.clear_frame(cx);
    }

    fn finish(&mut self, error: Option<String>, cx: &mut Context<Self>) {
        self.stop_transport();
        self.clear_frame(cx);
        self.error = error;
        let phase = if self.error.is_some() {
            Phase::Failed
        } else {
            Phase::Disconnected
        };
        self.set_phase(phase, cx);
    }

    fn fail(&mut self, error: String, cx: &mut Context<Self>) {
        self.status_task = None;
        self.finish(Some(error), cx);
    }

    fn prepare_frame(&mut self, cx: &mut Context<Self>) {
        let Some(frame) = self.pending_frame.take() else {
            return;
        };
        // GPUI consumes BGRA bytes through image::Frame's four-channel storage.
        let Some(pixels) =
            RgbaImage::from_raw(u32::from(frame.width), u32::from(frame.height), frame.bgra)
        else {
            self.fail("无法读取 VNC 画面".into(), cx);
            return;
        };
        let image = Arc::new(RenderImage::new([ImageFrame::new(pixels)]));
        if let Some(previous) = self.image.replace(DisplayedFrame {
            image,
            width: frame.width,
            height: frame.height,
        }) {
            cx.defer(move |cx| cx.drop_image(previous.image, None));
        }
    }

    fn render_frame(&self, frame: &DisplayedFrame, cx: &Context<Self>) -> impl IntoElement {
        let viewport = self.viewport.clone();
        let width = frame.width;
        let height = frame.height;
        let image = frame.image.clone();
        let viewer = cx.weak_entity();
        canvas(
            move |bounds, _, _| {
                let area = Viewport::fit(bounds, width, height);
                viewport.set(area);
                area
            },
            move |bounds, area, window, cx| {
                let Some(area) = area else { return };
                let dragging_viewer = viewer.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                    if phase == DispatchPhase::Capture
                        && let Some(viewer) = dragging_viewer.upgrade()
                        && viewer.read(cx).controls.dragging()
                    {
                        viewer.update(cx, |viewer, cx| viewer.mouse_move(event, cx));
                    }
                });
                if let Err(error) = window.paint_image(
                    bounds,
                    area.bounds,
                    Corners::default(),
                    image.clone(),
                    0,
                    false,
                ) {
                    let viewer = viewer.clone();
                    let id = image.id;
                    window.defer(cx, move |_, cx| {
                        let _ = viewer.update(cx, |viewer, cx| {
                            if viewer
                                .image
                                .as_ref()
                                .is_some_and(|frame| frame.image.id == id)
                            {
                                viewer.fail(format!("无法绘制 VNC 画面：{error:#}"), cx);
                            }
                        });
                    });
                }
            },
        )
        .size_full()
    }

    fn render_status(&self, palette: Palette, cx: &Context<Self>) -> impl IntoElement {
        let (label, color) = match self.phase {
            Phase::Connecting => ("正在连接 VNC", palette.ink),
            Phase::Connected => ("正在等待远程画面", palette.ink),
            Phase::Disconnected => ("VNC 未连接", palette.ink),
            Phase::Failed => ("VNC 连接失败", palette.danger),
        };
        col()
            .size_full()
            .justify_center()
            .items_center()
            .gap(px(10.))
            .p(px(20.))
            .child(
                div()
                    .text_color(color)
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(label),
            )
            .when_some(self.error.as_ref(), |body, error| {
                body.child(
                    div()
                        .max_w(px(500.))
                        .max_h(px(120.))
                        .id("vnc-error")
                        .overflow_y_scroll()
                        .text_center()
                        .text_color(palette.muted)
                        .child(error.clone()),
                )
            })
            .when(self.can_reconnect(), |body| {
                body.child(
                    primary("vnc-reconnect", "重新连接", palette)
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(ViewerEvent::Reconnect))),
                )
            })
    }

    fn can_reconnect(&self) -> bool {
        matches!(self.phase, Phase::Failed | Phase::Disconnected)
    }
}

impl Drop for VncViewer {
    fn drop(&mut self) {
        self.stop_transport();
    }
}

impl Render for VncViewer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.renderer_subscriptions.is_none() {
            self.renderer_subscriptions = Some([
                cx.on_focus(&self.focus, window, |viewer, window, _| {
                    viewer.controls.capslock = Some(window.capslock().on);
                }),
                cx.on_blur(&self.focus, window, |viewer, _, cx| {
                    viewer.release_input(cx)
                }),
                cx.observe_window_activation(window, |viewer, window, cx| {
                    if window.is_window_active() && viewer.is_focused(window) {
                        viewer.controls.capslock = Some(window.capslock().on);
                    } else {
                        viewer.release_input(cx);
                    }
                }),
            ]);
        }
        self.prepare_frame(cx);
        let palette = Palette::new(!Theme::global(cx).is_dark());
        let mut viewport = div()
            .id("vnc-desktop")
            .relative()
            .size_full()
            .min_h_0()
            .min_w_0()
            .overflow_hidden()
            .track_focus(&self.focus)
            .tab_stop(true)
            .aria_label("VNC 远程桌面")
            .on_key_down(cx.listener(Self::key_down))
            .on_key_up(cx.listener(Self::key_up))
            .on_modifiers_changed(cx.listener(Self::modifiers_changed));
        if self.auto_resize && matches!(self.layout, Layout::Single(_)) {
            // Measure the whole desktop area, including any letterboxing.
            // A server can report its screen layout before the first frame.
            let viewer = cx.entity();
            viewport = viewport.on_prepaint(move |bounds, window, cx| {
                viewer.update(cx, |viewer, cx| {
                    viewer.fit_window(bounds.size, window.scale_factor(), cx);
                });
            });
        }
        if let Some(frame) = self.image.as_ref() {
            viewport = viewport
                .bg(rgb(0x0b0e12))
                .on_any_mouse_down(cx.listener(Self::mouse_down))
                .on_mouse_move(cx.listener(|viewer, event, _, cx| {
                    if !viewer.controls.dragging() {
                        viewer.mouse_move(event, cx);
                    }
                }))
                .on_scroll(cx.listener(Self::scroll))
                .child(self.render_frame(frame, cx));
            for button in [MouseButton::Left, MouseButton::Middle, MouseButton::Right] {
                viewport = viewport
                    .on_mouse_up(button, cx.listener(Self::mouse_up))
                    .on_mouse_up_out(button, cx.listener(Self::mouse_up));
            }
        } else {
            viewport = viewport
                .bg(palette.base)
                .child(self.render_status(palette, cx));
        }
        viewport.when_some(self.notice, |el, notice| {
            el.child(
                div()
                    .absolute()
                    .bottom(px(12.))
                    .left(px(12.))
                    .right(px(12.))
                    .flex()
                    .justify_center()
                    .child(
                        div()
                            .rounded_md()
                            .bg(palette.panel)
                            .text_color(palette.ink)
                            .px(px(12.))
                            .py(px(6.))
                            .shadow_md()
                            .child(notice),
                    ),
            )
        })
    }
}

#[derive(Clone, Copy)]
struct Viewport {
    bounds: Bounds<Pixels>,
    width: u16,
    height: u16,
}

impl Viewport {
    fn fit(bounds: Bounds<Pixels>, width: u16, height: u16) -> Option<Self> {
        if width == 0 || height == 0 || bounds.is_empty() {
            return None;
        }
        let remote_width = f32::from(width);
        let remote_height = f32::from(height);
        let scale = (f32::from(bounds.size.width) / remote_width)
            .min(f32::from(bounds.size.height) / remote_height);
        let fitted = size(px(remote_width * scale), px(remote_height * scale));
        let origin = point(
            bounds.origin.x + (bounds.size.width - fitted.width) / 2.,
            bounds.origin.y + (bounds.size.height - fitted.height) / 2.,
        );
        Some(Self {
            bounds: Bounds::new(origin, fitted),
            width,
            height,
        })
    }

    fn position(self, position: Point<Pixels>, clamp: bool) -> Option<(u16, u16)> {
        if !clamp && !self.bounds.contains(&position) {
            return None;
        }
        let offset = position - self.bounds.origin;
        let x = offset.x / self.bounds.size.width * f32::from(self.width);
        let y = offset.y / self.bounds.size.height * f32::from(self.height);
        Some((
            (x as u16).min(self.width - 1),
            (y as u16).min(self.height - 1),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::{Bounds, Viewport, point, px, size};

    #[test]
    fn scaled_desktops_map_input_to_remote_pixels() {
        let container = Bounds::new(point(px(0.), px(0.)), size(px(1280.), px(720.)));
        for (width, height) in [(2560, 1440), (3840, 2160)] {
            let view = Viewport::fit(container, width, height).unwrap();
            assert_eq!(
                view.position(point(px(640.), px(360.)), false),
                Some((width / 2, height / 2))
            );
            assert_eq!(
                view.position(point(px(1279.9), px(719.9)), false),
                Some((width - 1, height - 1))
            );
        }
    }

    #[test]
    fn pointer_uses_fitted_image_coordinates() {
        let container = Bounds::new(point(px(10.), px(20.)), size(px(800.), px(600.)));
        let viewport = Viewport::fit(container, 1920, 1080).unwrap();
        assert_eq!(viewport.bounds.origin, point(px(10.), px(95.)));
        assert_eq!(viewport.bounds.size, size(px(800.), px(450.)));
        assert_eq!(
            viewport.position(point(px(410.), px(320.)), false),
            Some((960, 540))
        );
        assert_eq!(viewport.position(point(px(410.), px(75.)), false), None);
        assert_eq!(
            viewport.position(point(px(910.), px(700.)), true),
            Some((1919, 1079))
        );
        assert_eq!(viewport.position(point(px(0.), px(0.)), true), Some((0, 0)));
    }
}
