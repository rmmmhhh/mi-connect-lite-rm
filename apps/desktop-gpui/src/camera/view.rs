//! Phone camera preview window: live video canvas + bottom control bar
//! (lens switching, horizontal mirror, aspect crop/rotation, pin on top,
//! and local loopback HTTP MPEG-TS stream for OBS Media Source).

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    Bounds, Context, Corners, InteractiveElement, IntoElement, ParentElement, Render, SharedString,
    Size, StatefulInteractiveElement, Styled, Window, canvas, div, point, px, rgba, size,
};
use mc_core::camera::{CameraOrientationMode, CameraPresentation};
use mc_daemon::native_camera::{CameraSessionCommand, CameraStreamEvent};
use mc_mirror::input::fit_rect;

use crate::mirror::decoder::FrameTransform;
use crate::ui::{self, argb};

use super::{CameraLink, CameraSession};

const TICK_MS: u64 = 33;

/// Writes camera lifecycle lines to the persistent app log; headless tests
/// must not append to the user's real log file.
fn camera_log(level: &str, message: &str) {
    #[cfg(not(test))]
    crate::logger::write_line(level, message);
    #[cfg(test)]
    let _ = (level, message);
}

/// One lens advertised by the phone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LensEntry {
    /// Numeric camera ID.
    pub camera_id: u32,
    /// `"front"` or `"back"`.
    pub facing: String,
}

impl LensEntry {
    fn label(&self) -> String {
        match self.facing.as_str() {
            "front" => format!("前置 #{}", self.camera_id),
            "back" => format!("后置 #{}", self.camera_id),
            other => format!("{other} #{}", self.camera_id),
        }
    }
}

/// Lifecycle phase of the camera preview window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CameraPhase {
    /// Handshaking with the phone.
    Connecting,
    /// Actively receiving camera frames.
    Streaming {
        /// Active camera ID.
        camera_id: u32,
        /// Lens facing label.
        facing: String,
        /// Coded width.
        width: u32,
        /// Coded height.
        height: u32,
    },
    /// Stream stopped or errored.
    Stopped(String),
}

/// Root GPUI view for a live phone camera window.
pub struct CameraView {
    title: String,
    link: CameraLink,
    owner: Option<CameraSession>,
    phase: CameraPhase,
    lenses: Vec<LensEntry>,
    active_lens_id: Option<u32>,
    mirror_horizontal: bool,
    pinned: bool,
    presentation: CameraPresentation,
    local_stream_url: Option<String>,
    status_hint: Option<String>,
    video: Size<u32>,
    fitted_for: Rc<Cell<Size<u32>>>,
    painted: Rc<Cell<Option<Arc<gpui::RenderImage>>>>,
    painted_seq: Rc<Cell<u64>>,
    hevc_available: bool,
    hevc_warning_dismissed: bool,
    first_frame_logged: bool,
}

impl CameraView {
    /// Creates a camera view backed by `link`.
    pub fn new(title: String, link: CameraLink, cx: &mut Context<Self>) -> Self {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(TICK_MS))
                    .await;
                if this
                    .update(cx, |view, cx| {
                        let changed = view.fold_events();
                        let new_frame = view.new_frame_arrived();
                        if new_frame && !view.first_frame_logged {
                            view.first_frame_logged = true;
                            camera_log(
                                "INFO",
                                &format!(
                                    "手机相机已收到首帧画面（{}×{}）",
                                    view.video.width, view.video.height
                                ),
                            );
                        }
                        if changed || new_frame {
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        let default_presentation = mc_core::camera::CameraLayoutState::default().presentation();
        Self {
            title,
            link,
            owner: None,
            phase: CameraPhase::Connecting,
            lenses: Vec::new(),
            active_lens_id: None,
            mirror_horizontal: false,
            pinned: false,
            presentation: default_presentation,
            local_stream_url: None,
            status_hint: None,
            video: size(1920, 1080),
            fitted_for: Rc::new(Cell::new(size(0, 0))),
            painted: Rc::new(Cell::new(None)),
            painted_seq: Rc::new(Cell::new(0)),
            hevc_available: true,
            hevc_warning_dismissed: false,
            first_frame_logged: false,
        }
    }

    /// Creates a camera view that owns `session` until the window closes.
    pub fn with_session(
        title: String,
        session: CameraSession,
        hevc_available: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut view = Self::new(title, session.link(), cx);
        view.owner = Some(session);
        view.hevc_available = hevc_available;
        view
    }

    /// Current phase (for headless tests).
    #[cfg(all(test, feature = "headless-tests"))]
    #[must_use]
    pub fn phase(&self) -> &CameraPhase {
        &self.phase
    }

    fn fold_events(&mut self) -> bool {
        let events = self
            .link
            .events
            .lock()
            .map(|mut q| std::mem::take(&mut *q))
            .unwrap_or_default();
        let mut changed = !events.is_empty();
        for event in events {
            match event {
                CameraStreamEvent::Connecting => {
                    self.phase = CameraPhase::Connecting;
                    camera_log("INFO", &format!("{}：正在连接手机相机…", self.title));
                }
                CameraStreamEvent::Streaming {
                    camera_id,
                    facing,
                    width,
                    height,
                    lenses,
                } => {
                    camera_log(
                        "INFO",
                        &format!(
                            "{}：手机相机已开始取流（{facing} #{camera_id}，{width}×{height}）",
                            self.title
                        ),
                    );
                    self.active_lens_id = Some(camera_id);
                    self.lenses = lenses
                        .iter()
                        .filter_map(|v| {
                            Some(LensEntry {
                                camera_id: u32::try_from(v.get("cameraId")?.as_u64()?).ok()?,
                                facing: v.get("facing")?.as_str()?.to_owned(),
                            })
                        })
                        .collect();
                    self.phase = CameraPhase::Streaming {
                        camera_id,
                        facing,
                        width,
                        height,
                    };
                }
                CameraStreamEvent::LocalStreamChanged { url } => {
                    self.local_stream_url = url;
                    self.status_hint = self
                        .local_stream_url
                        .as_ref()
                        .map(|u| format!("OBS 媒体源地址：{u}"));
                }
                CameraStreamEvent::OrientationChanged { presentation, .. } => {
                    self.presentation = presentation;
                    self.push_transform();
                }
                CameraStreamEvent::Stopped { reason } => {
                    camera_log("INFO", &format!("{}：手机相机已停止：{reason}", self.title));
                    self.phase = CameraPhase::Stopped(reason);
                }
                CameraStreamEvent::Error { message } => {
                    camera_log("WARN", &format!("{}：手机相机失败：{message}", self.title));
                    self.phase = CameraPhase::Stopped(message);
                }
            }
        }
        if let Ok(sz) = self.link.video_size.lock()
            && *sz != self.video
        {
            self.video = *sz;
            changed = true;
        }
        changed
    }

    fn new_frame_arrived(&self) -> bool {
        self.link
            .frame
            .lock()
            .ok()
            .and_then(|g| g.as_ref().map(|f| f.seq))
            .is_some_and(|seq| seq != self.painted_seq.get())
    }

    fn push_transform(&self) {
        (self.link.set_transform)(FrameTransform {
            rotation_degrees: self.presentation.rotation_degrees,
            crop: self.presentation.crop_rect,
            mirror_horizontal: self.mirror_horizontal,
        });
    }

    fn switch_next_lens(&mut self, cx: &mut Context<Self>) {
        if self.lenses.len() < 2 {
            return;
        }
        let next_idx = self
            .active_lens_id
            .and_then(|id| self.lenses.iter().position(|l| l.camera_id == id))
            .map_or(0, |idx| (idx + 1) % self.lenses.len());
        let next = self.lenses[next_idx].camera_id;
        (self.link.send)(CameraSessionCommand::SwitchLens(next));
        self.status_hint = Some(format!("正在切换到 {}…", self.lenses[next_idx].label()));
        cx.notify();
    }

    fn cycle_orientation_mode(&mut self, cx: &mut Context<Self>) {
        let next = match self.presentation.mode {
            CameraOrientationMode::Auto => CameraOrientationMode::Portrait,
            CameraOrientationMode::Portrait => CameraOrientationMode::Landscape,
            CameraOrientationMode::Landscape => CameraOrientationMode::Auto,
        };
        self.presentation.mode = next;
        (self.link.send)(CameraSessionCommand::SetOrientationMode(next));
        cx.notify();
    }

    fn toggle_mirror(&mut self, cx: &mut Context<Self>) {
        self.mirror_horizontal = !self.mirror_horizontal;
        self.push_transform();
        cx.notify();
    }

    fn rotate_clockwise(&mut self, cx: &mut Context<Self>) {
        self.presentation.rotation_degrees = (self.presentation.rotation_degrees + 90) % 360;
        self.push_transform();
        (self.link.send)(CameraSessionCommand::RotateClockwise);
        cx.notify();
    }

    fn reset_rotation(&mut self, cx: &mut Context<Self>) {
        self.presentation.rotation_degrees = 0;
        self.push_transform();
        (self.link.send)(CameraSessionCommand::ResetRotation);
        cx.notify();
    }

    fn toggle_pin(&mut self, cx: &mut Context<Self>) {
        self.pinned = !self.pinned;
        let _ = crate::tray::set_window_topmost_by_title(&self.title, self.pinned);
        cx.notify();
    }

    fn toggle_local_stream(&mut self, cx: &mut Context<Self>) {
        let enable = self.local_stream_url.is_none();
        (self.link.send)(CameraSessionCommand::SetLocalStream(enable));
        if !enable {
            self.local_stream_url = None;
            self.status_hint = Some("已关闭本地 MPEG-TS 流".to_owned());
        }
        cx.notify();
    }

    fn copy_stream_url(&mut self, cx: &mut Context<Self>) {
        if let Some(url) = &self.local_stream_url {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(url.clone()));
            self.status_hint = Some(format!("已复制 OBS 媒体源地址：{url}"));
            cx.notify();
        }
    }
}

fn bar_button(
    p: &ui::Palette,
    id: &'static str,
    label: impl Into<SharedString>,
    active: bool,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> gpui::AnyElement {
    let (bg, hover, pressed, fg) = if active {
        (p.accent, p.accent_hover, p.accent_pressed, p.on_accent)
    } else {
        (p.control, p.control_hover, p.control_pressed, p.text)
    };
    div()
        .id(id)
        .debug_selector(move || id.into())
        .px(px(10.))
        .h(px(28.))
        .rounded(px(4.))
        .bg(argb(bg))
        .border_1()
        .border_color(argb(p.control_stroke))
        .hover(move |s| s.bg(argb(hover)))
        .active(move |s| s.bg(argb(pressed)))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .text_size(px(12.))
        .text_color(argb(fg))
        .on_click(on_click)
        .child(label.into())
        .into_any_element()
}

impl Render for CameraView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = ui::palette(_window.appearance());
        self.fold_events();
        let frame = self
            .link
            .frame
            .lock()
            .ok()
            .and_then(|g| g.as_ref().cloned());
        let has_frame = frame.is_some();
        let video = self.video;
        let fitted_for = Rc::clone(&self.fitted_for);
        let painted = Rc::clone(&self.painted);
        let painted_seq = Rc::clone(&self.painted_seq);
        let link = self.link.clone();

        let picture = canvas(
            move |bounds, _window, _cx| {
                let vw = f32::from(bounds.size.width).max(1.0) as u32;
                let vh = f32::from(bounds.size.height).max(1.0) as u32;
                if fitted_for.get().width != vw || fitted_for.get().height != vh {
                    fitted_for.set(size(vw, vh));
                    (link.resize)(size(vw, vh));
                }
                video
            },
            move |bounds, video, window, _cx| {
                if video.width == 0 || video.height == 0 {
                    return;
                }
                let Some(frame) = frame else {
                    return;
                };
                let fit = fit_rect(
                    f32::from(bounds.size.width),
                    f32::from(bounds.size.height),
                    video.width,
                    video.height,
                );
                let target = Bounds {
                    origin: point(bounds.origin.x + px(fit.x), bounds.origin.y + px(fit.y)),
                    size: size(px(fit.w), px(fit.h)),
                };
                let Some(image) = frame.image else {
                    return;
                };
                let _ = window.paint_image(
                    target,
                    target,
                    Corners::default(),
                    Arc::clone(&image),
                    0,
                    false,
                );
                painted_seq.set(frame.seq);
                if let Some(prev) = painted.replace(Some(image)) {
                    let _ = window.drop_image(prev);
                }
            },
        );

        let overlay: Option<gpui::AnyElement> = if !(matches!(
            self.phase,
            CameraPhase::Streaming { .. }
        ) && has_frame)
        {
            let (title, detail) = match &self.phase {
                CameraPhase::Connecting => (
                    "正在连接手机相机…".to_owned(),
                    Some("请在手机上允许跨设备相机调用（同账号设备）".to_owned()),
                ),
                CameraPhase::Streaming {
                    width,
                    height,
                    facing,
                    ..
                } => (
                    "等待相机画面…".to_owned(),
                    Some(format!("{facing} · {width} × {height}")),
                ),
                CameraPhase::Stopped(reason) => ("手机相机已停止".to_owned(), Some(reason.clone())),
            };
            let is_hevc_err = matches!(&self.phase, CameraPhase::Stopped(r) if crate::mirror::decoder::is_hevc_missing_error(r));
            Some(
                div()
                    .debug_selector(|| "camera-overlay".into())
                    .absolute()
                    .top(px(0.))
                    .left(px(0.))
                    .size_full()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(6.))
                    .child(
                        div()
                            .text_size(px(18.))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(rgba(0xFFFFFFFF))
                            .child(title),
                    )
                    .children(detail.map(|d| {
                        div()
                            .text_size(px(13.))
                            .text_color(rgba(0xC8C8C8FF))
                            .text_center()
                            .max_w(px(400.))
                            .child(d)
                    }))
                    .children(is_hevc_err.then(|| {
                        div().pt(px(8.)).child(bar_button(
                            p,
                            "cam-overlay-install-hevc",
                            "前往 Microsoft Store 安装 HEVC 扩展（OEM）",
                            true,
                            cx.listener(|_, _, _, _| {
                                crate::mirror::decoder::open_hevc_extension_store();
                            }),
                        ))
                    }))
                    .into_any_element(),
            )
        } else {
            None
        };

        let mode_label = match self.presentation.mode {
            CameraOrientationMode::Auto => "比例：自动",
            CameraOrientationMode::Portrait => "比例：竖屏 9:16",
            CameraOrientationMode::Landscape => "比例：横屏 16:9",
        };
        let lens_label = self
            .active_lens_id
            .and_then(|id| self.lenses.iter().find(|l| l.camera_id == id))
            .map_or_else(|| "切换镜头".to_owned(), |l| format!("镜头：{}", l.label()));
        let rot_label = if self.presentation.rotation_degrees == 0 {
            "旋转 90°".to_owned()
        } else {
            format!("旋转 {}°", self.presentation.rotation_degrees)
        };

        let mut controls = vec![
            bar_button(
                p,
                "cam-switch-lens",
                lens_label,
                false,
                cx.listener(|this, _, _, cx| this.switch_next_lens(cx)),
            ),
            bar_button(
                p,
                "cam-mirror",
                if self.mirror_horizontal {
                    "镜像：开"
                } else {
                    "镜像"
                },
                self.mirror_horizontal,
                cx.listener(|this, _, _, cx| this.toggle_mirror(cx)),
            ),
            bar_button(
                p,
                "cam-mode",
                mode_label,
                self.presentation.mode != CameraOrientationMode::Auto,
                cx.listener(|this, _, _, cx| this.cycle_orientation_mode(cx)),
            ),
            bar_button(
                p,
                "cam-rotate",
                rot_label,
                self.presentation.rotation_degrees != 0,
                cx.listener(|this, _, _, cx| this.rotate_clockwise(cx)),
            ),
        ];
        if self.presentation.rotation_degrees != 0 {
            controls.push(bar_button(
                p,
                "cam-reset-rot",
                "重置旋转",
                false,
                cx.listener(|this, _, _, cx| this.reset_rotation(cx)),
            ));
        }
        controls.push(bar_button(
            p,
            "cam-pin",
            if self.pinned { "已置顶" } else { "置顶" },
            self.pinned,
            cx.listener(|this, _, _, cx| this.toggle_pin(cx)),
        ));
        controls.push(bar_button(
            p,
            "cam-local-stream",
            if self.local_stream_url.is_some() {
                "关闭本地流"
            } else {
                "OBS 本地流"
            },
            self.local_stream_url.is_some(),
            cx.listener(|this, _, _, cx| this.toggle_local_stream(cx)),
        ));
        if self.local_stream_url.is_some() {
            controls.push(bar_button(
                p,
                "cam-copy-url",
                "复制流地址",
                true,
                cx.listener(|this, _, _, cx| this.copy_stream_url(cx)),
            ));
        }

        let hevc_bar: Option<gpui::AnyElement> =
            (!self.hevc_available && !self.hevc_warning_dismissed).then(|| {
                div()
                    .w_full()
                    .px(px(10.))
                    .py(px(6.))
                    .bg(argb(p.caution_bg))
                    .border_b_1()
                    .border_color(argb(p.divider))
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .text_size(px(12.))
                            .text_color(argb(p.text))
                            .child(
                                "手机相机输出 HEVC 视频流，请先安装 Windows HEVC 视频扩展（OEM）",
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(px(4.))
                            .child(bar_button(
                                p,
                                "cam-install-hevc",
                                "前往商店安装",
                                true,
                                cx.listener(|_, _, _, _| {
                                    crate::mirror::decoder::open_hevc_extension_store();
                                }),
                            ))
                            .child(bar_button(
                                p,
                                "cam-dismiss-hevc",
                                "忽略",
                                false,
                                cx.listener(|this, _, _, cx| {
                                    this.hevc_warning_dismissed = true;
                                    cx.notify();
                                }),
                            )),
                    )
                    .into_any_element()
            });

        div()
            .id("camera-root")
            .size_full()
            .flex()
            .flex_col()
            .bg(rgba(0x101010FF))
            .children(hevc_bar)
            .child(
                div()
                    .debug_selector(|| "camera-screen".into())
                    .relative()
                    .flex_1()
                    .min_h(px(0.))
                    .w_full()
                    .child(picture.w_full().h_full())
                    .children(overlay),
            )
            .children(self.status_hint.as_ref().map(|hint| {
                div()
                    .w_full()
                    .px(px(12.))
                    .py(px(4.))
                    .bg(argb(p.bg_secondary))
                    .text_size(px(12.))
                    .text_color(argb(p.accent_text))
                    .child(hint.clone())
            }))
            .child(
                div()
                    .w_full()
                    .px(px(10.))
                    .py(px(8.))
                    .bg(argb(p.bg_tertiary))
                    .border_t_1()
                    .border_color(argb(p.divider))
                    .flex()
                    .flex_row()
                    .flex_wrap()
                    .items_center()
                    .justify_center()
                    .gap(px(6.))
                    .children(controls),
            )
    }
}

#[cfg(all(test, feature = "headless-tests"))]
mod tests {
    use super::*;
    use crate::app::headless_serial;
    use gpui::{TestAppContext, VisualTestContext};
    use serde_json::json;
    use std::sync::Mutex;

    #[test]
    fn camera_connecting_state_lays_out_the_overlay_inside_the_video_area() {
        let _serial = headless_serial();
        let mut cx = TestAppContext::single();
        let link = CameraLink::detached();
        let (view, _) =
            cx.add_window_view(|_, cx| CameraView::new("手机相机".to_owned(), link, cx));
        let handle = cx.update(|app| app.windows().into_iter().next().expect("window"));
        let mut vcx = VisualTestContext::from_window(handle, &cx);
        vcx.simulate_resize(gpui::size(px(640.), px(420.)));
        vcx.update(|window, app| {
            view.update(app, |_, cx| cx.notify());
            let _ = window.draw(app);
        });
        let screen = vcx.debug_bounds("camera-screen");
        let overlay = vcx.debug_bounds("camera-overlay");
        let screen = screen.expect("camera screen bounds");
        let overlay = overlay.expect("camera overlay bounds");
        assert!(screen.size.height > px(100.), "screen {screen:?}");
        assert_eq!(
            overlay.origin, screen.origin,
            "overlay {overlay:?} vs {screen:?}"
        );
        assert_eq!(overlay.size.width, screen.size.width);
        assert_eq!(overlay.size.height, screen.size.height);
    }

    #[test]
    fn camera_view_tracks_lenses_local_stream_and_commands() {
        let _serial = headless_serial();
        let commands: Arc<Mutex<Vec<CameraSessionCommand>>> = Arc::default();
        let mut link = CameraLink::detached();
        let rec = Arc::clone(&commands);
        link.send = Arc::new(move |cmd| {
            rec.lock().unwrap().push(cmd);
        });
        let mut cx = TestAppContext::single();
        let for_view = link.clone();
        let (view, _) =
            cx.add_window_view(|_, cx| CameraView::new("手机相机".to_owned(), for_view, cx));
        let handle = cx.update(|app| app.windows().into_iter().next().expect("window"));
        let mut vcx = VisualTestContext::from_window(handle, &cx);
        vcx.simulate_resize(gpui::size(px(640.), px(420.)));

        link.events.lock().unwrap().extend([
            CameraStreamEvent::Streaming {
                camera_id: 1,
                facing: "front".to_owned(),
                width: 1920,
                height: 1080,
                lenses: vec![
                    json!({"cameraId": 1, "facing": "front"}),
                    json!({"cameraId": 0, "facing": "back"}),
                ],
            },
            CameraStreamEvent::LocalStreamChanged {
                url: Some("http://127.0.0.1:45678/camera.ts".to_owned()),
            },
        ]);
        vcx.update(|window, app| {
            view.update(app, |_, cx| cx.notify());
            let _ = window.draw(app);
        });
        assert!(matches!(
            vcx.read(|app| view.read(app).phase().clone()),
            CameraPhase::Streaming { camera_id: 1, .. }
        ));
        for id in ["cam-switch-lens", "cam-mode", "cam-rotate"] {
            let button = vcx.debug_bounds(id).expect("camera control");
            vcx.simulate_click(button.center(), gpui::Modifiers::none());
            vcx.update(|window, app| {
                let _ = window.draw(app);
            });
        }
        let sent = commands.lock().unwrap().clone();
        assert_eq!(
            sent,
            vec![
                CameraSessionCommand::SwitchLens(0),
                CameraSessionCommand::SetOrientationMode(CameraOrientationMode::Portrait),
                CameraSessionCommand::RotateClockwise,
            ]
        );
    }
}
