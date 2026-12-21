//! The Explorer recipient chooser has its own window and file selection.
use super::*;
use gpui::{
    AnyElement, Bounds, FontWeight, Pixels, StatefulInteractiveElement, linear_color_stop,
    linear_gradient, size,
};
use std::path::PathBuf;

pub(super) struct Batch {
    pub(super) files: Rc<[PathBuf]>,
    phase: Phase,
}

enum Phase {
    Ready,
    Sending(String),
    Sent(String),
    Failed(String),
}

impl Batch {
    pub(super) fn new(files: Vec<PathBuf>) -> Self {
        Self {
            files: files.into(),
            phase: Phase::Ready,
        }
    }

    pub(super) fn finish(&mut self, result: Result<&str, &str>) {
        // A different Explorer selection may have replaced the displayed batch.
        if matches!(self.phase, Phase::Sending(_)) {
            self.phase = match result {
                Ok(peer) => Phase::Sent(peer.into()),
                Err(error) => Phase::Failed(error.into()),
            };
        }
    }
}

pub(super) struct Picker {
    root: Entity<RootView>,
}

impl Render for Picker {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.root
            .read(cx)
            .recipient_content(self.root.clone(), ui::palette(window.appearance()))
    }
}

pub(super) fn ideal_size() -> gpui::Size<Pixels> {
    size(px(840.), px(500.))
}

fn centered(work: Bounds<Pixels>) -> Bounds<Pixels> {
    let ideal = ideal_size();
    let available = size(
        (work.size.width - px(32.)).max(px(1.)),
        (work.size.height - px(32.)).max(px(1.)),
    );
    Bounds::centered_at(
        work.center(),
        size(
            ideal.width.min(available.width),
            ideal.height.min(available.height),
        ),
    )
}

impl RootView {
    pub(super) fn open_recipient_window(&mut self, cx: &mut Context<Self>) {
        if self.explorer_opening {
            return;
        }
        // Each activation is centred again, even after dragging the previous
        // chooser to a different monitor. No second copy of the old batch remains.
        if let Some(old) = self.explorer_window.take() {
            let _ = old.update(cx, |_, window, _| window.remove_window());
        }
        let pointer = crate::tray::pointer_display();
        let screen = cx
            .displays()
            .into_iter()
            .find(|d| Some(d.id()) == pointer)
            .or_else(|| cx.primary_display());
        let bounds = screen.as_ref().map_or_else(
            || Bounds::centered(None, ideal_size(), cx),
            |d| centered(d.visible_bounds()),
        );
        let root = cx.entity();
        self.explorer_opening = true;
        let opened = cx.open_window(
            gpui::WindowOptions {
                display_id: screen.map(|d| d.id()),
                window_bounds: Some(gpui::WindowBounds::Windowed(bounds)),
                is_resizable: false,
                is_minimizable: false,
                titlebar: Some(gpui::TitlebarOptions {
                    title: Some("发送到手机 · MiConnectLite".into()),
                    appears_transparent: true,
                    ..Default::default()
                }),
                ..Default::default()
            },
            move |_, cx| {
                cx.new(|cx| {
                    cx.observe(&root, |_, _, cx| cx.notify()).detach();
                    Picker { root }
                })
            },
        );
        cx.spawn(async move |this, cx| {
            let result = opened.await;
            let _ = this.update(cx, |view, cx| {
                view.explorer_opening = false;
                match result {
                    Ok(handle) => {
                        if let Ok(entity) = handle.entity(cx) {
                            cx.observe_release(&entity, move |view, _, _| {
                                if view.explorer_window == Some(handle) {
                                    view.explorer_window = None;
                                    view.explorer_batch = None;
                                }
                            })
                            .detach();
                            view.explorer_window = Some(handle);
                            let _ = handle
                                .update(cx, |_, window, _| crate::tray::reveal_recipient(window));
                        }
                    }
                    Err(error) => {
                        view.push_log(LogEntry::error(format!("无法打开设备选择窗口：{error}")));
                        if let Some(batch) = view.explorer_batch.take() {
                            view.picked = batch.files.to_vec();
                        }
                        view.tab = Tab::Share;
                        view.banner = Some(Banner::error(
                            "设备选择窗口打开失败，请在互传页选择接收设备",
                        ));
                        crate::tray::show_panel();
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn choose_recipient(&mut self, files: &Rc<[PathBuf]>, peer: &Peer, cx: &mut Context<Self>) {
        let Some(batch) = self.explorer_batch.as_mut() else {
            return;
        };
        if !Rc::ptr_eq(files, &batch.files)
            || files.is_empty()
            || !matches!(batch.phase, Phase::Ready | Phase::Failed(_))
        {
            return;
        }
        // Verify that a refresh hasn't reassigned the address under a visible tile.
        let current = self
            .peers
            .iter()
            .find(|p| p.did == peer.did && p.ip == peer.ip && p.port == peer.port);
        if current.is_none() {
            batch.phase = Phase::Failed("设备已变化，请刷新后重新选择".into());
        } else if self.service.is_busy() || !self.pending_send_name.is_empty() {
            batch.phase = Phase::Failed("正在查找设备或发送文件，请稍后重试".into());
        } else if self.service.send(peer, files.to_vec()) {
            self.pending_send_name = file_name(&files[0]);
            batch.phase = Phase::Sending(peer.name.clone());
        } else {
            batch.phase = Phase::Failed("暂时无法发送，请检查接收服务并刷新设备".into());
        }
        cx.notify();
    }

    pub(super) fn recipient_content(&self, root: Entity<RootView>, p: &ui::Palette) -> AnyElement {
        let Some(batch) = &self.explorer_batch else {
            return div().into_any_element();
        };
        let online = self.online();
        let busy = self.service.is_busy() || self.discovering || !self.pending_send_name.is_empty();
        let can_send = online
            && !busy
            && !batch.files.is_empty()
            && matches!(batch.phase, Phase::Ready | Phase::Failed(_));
        let refresh_root = root.clone();
        let refresh = ui::hyperlink_button(
            "recipient-refresh".into(),
            Some(ui::Icon::ArrowClockwise),
            if !online {
                "启动服务"
            } else if self.discovering {
                "查找中…"
            } else {
                "刷新"
            },
            !busy,
            p,
            move |_, _, cx| {
                refresh_root.update(cx, |view, cx| {
                    if view.online() {
                        view.refresh_devices(cx);
                    } else {
                        view.toggle_service();
                        cx.notify();
                    }
                })
            },
        );
        let top = div()
            .h(px(54.))
            .flex_shrink_0()
            .flex()
            .items_center()
            .pr(px(14.))
            .gap(px(6.))
            .child(
                div()
                    .flex_1()
                    .h_full()
                    .window_control_area(gpui::WindowControlArea::Drag)
                    .flex()
                    .items_center()
                    .pl(px(24.))
                    .text_size(px(14.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("选择接收设备"),
            )
            .child(refresh)
            .child(ui::icon_button(
                "recipient-close".into(),
                ui::Icon::Dismiss,
                16.,
                32.,
                p.text_secondary,
                p,
                |_, window, _| window.remove_window(),
            ));
        let mut grid = div()
            .debug_selector(|| "recipient-grid".into())
            .w_full()
            .flex()
            .flex_wrap()
            .justify_center()
            .items_center()
            .gap(px(8.));
        let tile_width = if self.peers.len() > 4 { 178. } else { 136. };
        for peer in self.switch_order() {
            let target = peer.clone();
            let files = batch.files.clone();
            let root = root.clone();
            let duplicate = self
                .peers
                .iter()
                .filter(|p| p.name == peer.name)
                .nth(1)
                .is_some();
            let kind = if peer.same_account {
                "我的"
            } else {
                "附近设备"
            };
            let key = format!("recipient-{}", peer.did);
            let mut tile = div()
                .id(SharedString::from(key.clone()))
                .debug_selector(move || key.clone())
                .w(px(tile_width))
                .h(px(158.))
                .rounded(px(16.))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .child(device_image(&peer.name, p))
                .child(
                    div()
                        .mt(px(15.))
                        .text_size(px(14.))
                        .line_height(px(21.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(kind),
                )
                .child(
                    div()
                        .mt(px(3.))
                        .max_w(px(tile_width - 4.))
                        .text_ellipsis()
                        .text_size(px(13.))
                        .line_height(px(19.))
                        .text_color(argb(p.text_secondary))
                        .child(peer.name.clone()),
                );
            if duplicate {
                tile = tile.child(
                    div()
                        .text_color(argb(p.text_secondary))
                        .text_size(px(12.))
                        .child(peer.ip.clone()),
                );
            }
            if can_send {
                let hover = p.attention_bg;
                tile = tile
                    .cursor_pointer()
                    .hover(move |s| s.bg(argb(hover)))
                    .on_click(move |_, _, cx| {
                        root.update(cx, |view, cx| view.choose_recipient(&files, &target, cx));
                    });
            } else {
                tile = tile.opacity(0.55);
            }
            grid = grid.child(tile);
        }
        let body = if batch.files.is_empty() {
            ui::empty_state(
                "recipient-no-files",
                ui::Icon::Warning,
                "未找到可发送的文件",
                "请检查文件是否存在或文件夹是否为空",
                p,
            )
        } else if !online {
            ui::empty_state(
                "recipient-offline",
                ui::Icon::Power,
                "接收服务未启动",
                "请点击右上角的「启动服务」",
                p,
            )
        } else if self.peers.is_empty() {
            ui::empty_state(
                "recipient-no-peers",
                ui::Icon::Phone,
                if self.discovering {
                    "正在查找附近设备…"
                } else {
                    "暂未发现附近设备"
                },
                "请开启手机互传，连接同一 Wi-Fi 后刷新",
                p,
            )
        } else {
            grid.into_any_element()
        };
        let (status, color) = match &batch.phase {
            Phase::Ready if busy && online => (
                if self.discovering {
                    "正在查找附近设备…"
                } else {
                    "正在处理其他任务，请稍候"
                }
                .to_string(),
                p.text_secondary,
            ),
            Phase::Ready => (
                format!("本机名称　{}", self.settings.device_name),
                p.text_secondary,
            ),
            Phase::Sending(name) => (format!("正在发送到 {name}…"), p.accent_text),
            Phase::Sent(name) => (format!("已发送到 {name}"), p.success),
            Phase::Failed(text) => (text.clone(), p.critical),
        };
        let footer = div()
            .flex_shrink_0()
            .min_h(px(56.))
            .flex()
            .items_center()
            .gap(px(12.))
            .px(px(20.))
            .py(px(10.))
            .border_t_1()
            .border_color(argb(p.divider))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .text_size(px(12.))
                    .line_height(px(18.))
                    .text_ellipsis()
                    .text_color(argb(color))
                    .child(status),
            )
            .child(
                div()
                    .id("recipient-done")
                    .debug_selector(|| "recipient-done".into())
                    .cursor_pointer()
                    .w(px(84.))
                    .h(px(30.))
                    .rounded_full()
                    .bg(argb(p.bg))
                    .hover(move |s| s.bg(argb(p.attention_bg)))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(13.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(if matches!(batch.phase, Phase::Sending(_)) {
                        "后台发送"
                    } else {
                        "完成"
                    })
                    .on_click(|_, window, _| window.remove_window()),
            );
        div()
            .debug_selector(|| "recipient-root".into())
            .size_full()
            .flex()
            .bg(argb(p.layer))
            .text_color(argb(p.text))
            .child(file_preview(&batch.files, p))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .flex_col()
                    .child(top)
                    .child(
                        div()
                            .id("recipient-scroll")
                            .flex_1()
                            .min_h(px(0.))
                            .overflow_y_scroll()
                            .child(
                                div()
                                    .min_h_full()
                                    .flex()
                                    .flex_col()
                                    .justify_center()
                                    .px(px(12.))
                                    .child(body),
                            ),
                    )
                    .child(footer),
            )
            .into_any_element()
    }
}

fn file_name(path: &std::path::Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

fn file_preview(files: &[PathBuf], p: &ui::Palette) -> AnyElement {
    let first = files.first();
    let ext = first
        .and_then(|path| path.extension())
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty() && s.chars().count() <= 5)
        .unwrap_or("文件")
        .to_uppercase();
    let name = first.map_or_else(|| "未选择文件".to_owned(), |path| file_name(path));
    let mut pane = div()
        .debug_selector(|| "recipient-files".into())
        .w(gpui::relative(2. / 7.))
        .flex_shrink_0()
        .bg(argb(p.bg))
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .px(px(16.))
        .child(
            div()
                .relative()
                .flex_shrink_0()
                .w(px(78.))
                .h(px(92.))
                .flex()
                .items_center()
                .justify_center()
                .child(ui::icon(ui::Icon::DocumentText, 76., p.accent_text, false))
                .child(
                    div()
                        .absolute()
                        .bottom(px(2.))
                        .px(px(9.))
                        .py(px(3.))
                        .rounded(px(6.))
                        .bg(argb(p.accent))
                        .text_color(argb(p.on_accent))
                        .text_size(px(12.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(ext),
                ),
        )
        .child(
            div()
                .mt(px(18.))
                .w_full()
                .text_center()
                .text_size(px(15.))
                .line_height(px(22.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_ellipsis()
                .child(name),
        );
    if files.len() > 1 {
        pane = pane.child(
            div()
                .mt(px(6.))
                .text_size(px(13.))
                .text_color(argb(p.text_secondary))
                .child(format!("共 {} 个文件", files.len())),
        );
        let mut rest = div()
            .id("recipient-file-list")
            .max_h(px(122.))
            .w_full()
            .mt(px(14.))
            .overflow_y_scroll();
        for path in files.iter().skip(1).take(99) {
            rest = rest.child(
                div()
                    .text_center()
                    .text_ellipsis()
                    .text_size(px(12.))
                    .line_height(px(23.))
                    .text_color(argb(p.text_secondary))
                    .child(file_name(path)),
            );
        }
        if files.len() > 100 {
            rest = rest.child(
                div()
                    .text_center()
                    .text_size(px(12.))
                    .child(format!("另有 {} 个文件", files.len() - 100)),
            );
        }
        pane = pane.child(rest);
    }
    pane.into_any_element()
}

fn device_image(name: &str, p: &ui::Palette) -> AnyElement {
    let kind = ui::device_icon(name);
    let (w, h, a, b) = match kind {
        ui::Icon::Computer => (38., 25., 0x87ddff, 0x1944c4),
        ui::Icon::Tablet => (43., 32., 0x91eddb, 0x2659d6),
        _ => (22., 39., 0xb1dcff, 0x5636dd),
    };
    div()
        .size(px(60.))
        .flex_shrink_0()
        .rounded_full()
        .bg(argb(p.layer))
        .shadow_md()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .child(
            div()
                .w(px(w))
                .h(px(h))
                .rounded(px(4.))
                .border_2()
                .border_color(gpui::rgb(0x29324a))
                .bg(linear_gradient(
                    145.,
                    linear_color_stop(gpui::rgb(a), 0.),
                    linear_color_stop(gpui::rgb(b), 1.),
                ))
                .flex()
                .items_end()
                .justify_center()
                .pb(px(2.))
                .children(
                    (kind != ui::Icon::Computer)
                        .then(|| div().w(px(9.)).h(px(1.)).bg(gpui::rgb(0xffffff))),
                ),
        )
        .children((kind == ui::Icon::Computer).then(|| {
            div()
                .w(px(48.))
                .h(px(3.))
                .rounded(px(2.))
                .bg(gpui::rgb(0x758399))
        }))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn transfer_results_only_update_the_batch_that_started_sending() {
        let mut batch = Batch::new(vec!["new.txt".into()]);
        batch.finish(Ok("old"));
        assert!(matches!(batch.phase, Phase::Ready));
        batch.phase = Phase::Sending("phone".into());
        batch.finish(Err("offline"));
        assert!(matches!(batch.phase, Phase::Failed(_)));
        batch.phase = Phase::Sending("phone".into());
        batch.finish(Ok("phone"));
        assert!(matches!(batch.phase, Phase::Sent(_)));
    }

    #[test]
    fn centered_in_work_area_even_on_secondary_display() {
        for (x, y, w, h) in [
            (0., 0., 1706., 1018.),
            (-1280., 48., 1280., 675.),
            (1920., -20., 720., 480.),
        ] {
            let work = Bounds::new(gpui::point(px(x), px(y)), size(px(w), px(h)));
            let bounds = centered(work);
            assert_eq!(bounds.center(), work.center());
            assert!(bounds.size.width <= px(w - 32.) && bounds.size.height <= px(h - 32.));
        }
    }
}
