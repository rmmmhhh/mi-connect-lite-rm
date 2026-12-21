//! Compact top-of-screen send shelf shown while a file is dragged from
//! Explorer or the desktop.
//!
//! The shelf is a separate non-activating GPUI popup window. It reads the
//! device list from the resident panel's [`RootView`] and starts the send on
//! the same in-process service, so no state is duplicated.

use std::path::PathBuf;

use gpui::{
    AnyElement, Context, Entity, FontWeight, InteractiveElement, IntoElement, ParentElement,
    Render, SharedString, Styled, Window, div, px,
};

use crate::app::RootView;
use crate::ui::{self, argb};

/// Shelf design width in DIPs.
pub const SHELF_W: f32 = 360.0;
/// Shelf design height in DIPs.
pub const SHELF_H: f32 = 158.0;
/// Inner content width: shelf width minus the 1px border and 14px padding.
const CONTENT_W: f32 = SHELF_W - 30.0;
/// Height left for the drop zone after the header, target line and gaps.
const DROP_H: f32 = 74.0;

/// Lifecycle of the current drag/send on the shelf.
enum ShelfPhase {
    /// Waiting for the dragged files to be dropped.
    Awaiting,
    /// Files were dropped and the in-process service is sending them.
    Sending { summary: String },
    /// The drop could not start a send.
    Failed { message: String },
}

/// The view rendered inside the compact drag-and-drop window.
pub struct DropShelfView {
    root: Entity<RootView>,
    phase: ShelfPhase,
    drag_over: bool,
}

impl DropShelfView {
    /// Builds the shelf on top of the resident panel's state.
    pub fn new(root: Entity<RootView>, _window: &mut Window, _cx: &mut Context<Self>) -> Self {
        Self {
            root,
            phase: ShelfPhase::Awaiting,
            drag_over: false,
        }
    }

    /// Clears any previous send/error state when a new drag shows the shelf.
    pub(crate) fn reset(&mut self) {
        self.phase = ShelfPhase::Awaiting;
        self.drag_over = false;
    }

    fn on_drop_files(&mut self, paths: &gpui::ExternalPaths, cx: &mut Context<Self>) {
        self.drag_over = false;
        let files: Vec<PathBuf> = mc_daemon::native_send::expand_send_paths(paths.paths());
        if files.is_empty() {
            self.phase = ShelfPhase::Failed {
                message: "未找到可发送的常规文件".to_owned(),
            };
            cx.notify();
            return;
        }
        let outcome = self
            .root
            .update(cx, |root, cx| root.shelf_send_files(files, cx));
        self.phase = match outcome {
            Ok(summary) => ShelfPhase::Sending { summary },
            Err(message) => ShelfPhase::Failed { message },
        };
        cx.notify();
    }
}

fn text(
    content: impl Into<SharedString>,
    size: f32,
    weight: FontWeight,
    color: gpui::Rgba,
) -> gpui::Div {
    div()
        .text_size(px(size))
        .line_height(px(size + 6.0))
        .font_weight(weight)
        .text_color(color)
        .child(content.into())
}

impl Render for DropShelfView {
    fn render(&mut self, window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let p = ui::palette(window.appearance());
        let (peer, missing, discovering, running) = {
            let root = self.root.read(_cx);
            (
                root.quick_target().cloned(),
                root.missing_target(),
                root.shelf_discovering(),
                root.shelf_is_running(),
            )
        };

        let target = if missing {
            "首选设备不在附近，请打开面板切换设备".to_owned()
        } else if let Some(peer) = peer {
            let tag = if peer.same_account {
                "同账号免确认"
            } else {
                "局域网直连"
            };
            format!("{} · {tag} · {}", peer.name, peer.ip)
        } else if discovering {
            "正在查找附近的小米设备…".to_owned()
        } else if !running {
            "接收服务未启动，请先从托盘打开主面板启动".to_owned()
        } else {
            "未发现设备，请先打开手机上的「小米互传」".to_owned()
        };

        let body: AnyElement = match &self.phase {
            ShelfPhase::Awaiting => div()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(2.))
                .child(ui::icon(
                    ui::Icon::ArrowUpload,
                    22.0,
                    if self.drag_over {
                        p.accent_text
                    } else {
                        p.text_secondary
                    },
                    false,
                ))
                .child(text(
                    if missing {
                        "快传已暂停"
                    } else if self.drag_over {
                        "松开立即发送"
                    } else {
                        "拖放文件到这里"
                    },
                    14.0,
                    FontWeight::SEMIBOLD,
                    argb(if self.drag_over {
                        p.accent_text
                    } else {
                        p.text
                    }),
                ))
                .child(text(
                    if missing {
                        "打开主面板，选择另一台设备"
                    } else {
                        "支持多个文件或文件夹，松开后发送到上方设备"
                    },
                    12.0,
                    FontWeight::NORMAL,
                    argb(p.text_secondary),
                ))
                .into_any_element(),
            ShelfPhase::Sending { summary } => div()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(6.))
                .child(ui::spinner(18.0, p.text_secondary))
                .child(text(
                    summary.clone(),
                    14.0,
                    FontWeight::SEMIBOLD,
                    argb(p.text),
                ))
                .into_any_element(),
            ShelfPhase::Failed { message } => div()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(4.))
                .px(px(12.))
                .child(text(
                    "无法发送",
                    14.0,
                    FontWeight::SEMIBOLD,
                    argb(p.critical),
                ))
                .child(text(
                    message.clone(),
                    12.0,
                    FontWeight::NORMAL,
                    argb(p.text_secondary),
                ))
                .into_any_element(),
        };

        let header = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.))
            .w(px(CONTENT_W))
            .child(ui::brand_logo("shelf-logo", 24.0))
            .child(div().flex_1().child(text(
                "MiConnectLite 快传",
                14.0,
                FontWeight::SEMIBOLD,
                argb(p.text),
            )))
            .child(text(
                if missing {
                    "请切换设备"
                } else {
                    "松开鼠标即可发送"
                },
                12.0,
                FontWeight::NORMAL,
                argb(p.text_tertiary),
            ));

        let border = if self.drag_over {
            p.accent
        } else {
            p.control_strong_stroke
        };
        let drop_area = div()
            .id("shelf-drop")
            .debug_selector(|| "shelf-drop".into())
            .w(px(CONTENT_W))
            .h(px(DROP_H))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(ui::CARD_RADIUS))
            .border_1()
            .border_dashed()
            .border_color(argb(border))
            .bg(argb(if self.drag_over {
                p.attention_bg
            } else {
                p.layer
            }))
            .on_drag_move(_cx.listener(
                |this, event: &gpui::DragMoveEvent<gpui::ExternalPaths>, _window, cx| {
                    let over = event.bounds.contains(&event.event.position);
                    if this.drag_over != over {
                        this.drag_over = over;
                        cx.notify();
                    }
                },
            ))
            .on_drop(
                _cx.listener(|this, paths: &gpui::ExternalPaths, _window, cx| {
                    this.on_drop_files(paths, cx);
                }),
            )
            .child(body);

        div()
            .size_full()
            .flex()
            .flex_col()
            .gap(px(6.))
            .p(px(14.))
            .rounded(px(14.))
            .bg(argb(p.bg))
            .border_1()
            .border_color(argb(p.card_stroke))
            .child(header)
            .child(
                text(
                    target,
                    12.0,
                    FontWeight::NORMAL,
                    argb(if missing {
                        p.critical
                    } else {
                        p.text_secondary
                    }),
                )
                .text_ellipsis(),
            )
            .child(drop_area)
    }
}
