//! Compact bottom-right quick-send shelf shown while a file is dragged from
//! Explorer or the desktop.
//!
//! Uses adaptive Plan C layout driven by `mc_core::peers::DROP_SHELF_DIRECT_CARD_MAX`:
//! - 1–3 nearby devices: side-by-side direct-drop cards; dragging over any card
//!   immediately switches the target and dropping sends straight to that device.
//! - 4+ nearby devices: compact hover-to-switch device pills (dragging over a
//!   pill switches target immediately and dropping directly on a pill sends to
//!   it) paired with a spacious unified dropzone below.

use std::path::PathBuf;

use gpui::{
    Animation, AnimationExt, AnyElement, Context, Entity, FontWeight, InteractiveElement,
    IntoElement, ParentElement, Render, SharedString, StatefulInteractiveElement, Styled, Window,
    div, px,
};
use mc_core::peers::DROP_SHELF_DIRECT_CARD_MAX;

use crate::app::RootView;
use crate::service::Discovered;
use crate::ui::{self, argb};

/// Shelf design width in DIPs.
pub const SHELF_W: f32 = 448.0;
/// Shelf design height in DIPs.
pub const SHELF_H: f32 = 224.0;
/// Inner content width: shelf width minus the 1px border and 14px padding.
pub const CORNER_RADIUS: f32 = 12.0;
const CONTENT_W: f32 = SHELF_W - 30.0;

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
    active_did: Option<String>,
    hovered_did: Option<String>,
    drop_over: bool,
    drag_epoch: usize,
}

impl DropShelfView {
    /// Builds the shelf on top of the resident panel's state.
    pub fn new(root: Entity<RootView>, _window: &mut Window, _cx: &mut Context<Self>) -> Self {
        Self {
            root,
            phase: ShelfPhase::Awaiting,
            active_did: None,
            hovered_did: None,
            drop_over: false,
            drag_epoch: 0,
        }
    }

    /// Clears any previous send/error state when a new drag shows the shelf.
    pub(crate) fn reset(&mut self) {
        self.drag_epoch = self.drag_epoch.wrapping_add(1);
        self.phase = ShelfPhase::Awaiting;
        self.active_did = None;
        self.hovered_did = None;
        self.drop_over = false;
    }

    fn resolve_target<'a>(&self, peers: &'a [Discovered]) -> Option<&'a Discovered> {
        let did = self.hovered_did.as_deref().or(self.active_did.as_deref())?;
        peers.iter().find(|p| p.did.eq_ignore_ascii_case(did))
    }

    fn on_drop_files(
        &mut self,
        paths: &gpui::ExternalPaths,
        target_did: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.drop_over = false;
        self.hovered_did = None;
        if let Some(did) = target_did.as_ref() {
            self.active_did = Some(did.clone());
        }
        let files: Vec<PathBuf> = mc_daemon::native_send::expand_send_paths(paths.paths());
        if files.is_empty() {
            self.phase = ShelfPhase::Failed {
                message: "未找到可发送的常规文件".to_owned(),
            };
            cx.notify();
            return;
        }
        let chosen = target_did.or_else(|| self.active_did.clone());
        let outcome = self.root.update(cx, |root, cx| {
            root.shelf_send_files_to(files, chosen.as_deref(), cx)
        });
        self.phase = match outcome {
            Ok(summary) => ShelfPhase::Sending { summary },
            Err(message) => ShelfPhase::Failed { message },
        };
        cx.notify();
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        self.root.update(cx, |root, cx| root.dismiss_shelf(cx));
    }

    fn render_direct_cards(
        &self,
        peers: &[Discovered],
        p: &ui::Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let active = self.resolve_target(peers).map(|peer| peer.did.as_str());
        let mut row = div()
            .flex()
            .flex_row()
            .gap(px(8.))
            .w(px(CONTENT_W))
            .flex_1()
            .min_h(px(0.));

        for (index, peer) in peers.iter().enumerate() {
            let did = peer.did.clone();
            let did_hover = did.clone();
            let did_drop = did.clone();
            let is_hovered = self
                .hovered_did
                .as_deref()
                .is_some_and(|h| h.eq_ignore_ascii_case(&peer.did));
            let is_active = is_hovered || active.is_some_and(|a| a.eq_ignore_ascii_case(&peer.did));
            let is_computer = peer.is_computer();
            let icon = if is_computer {
                ui::Icon::Cast
            } else {
                ui::Icon::Phone
            };
            let border = if is_hovered {
                p.accent
            } else if is_active {
                p.accent_tint(0x88)
            } else {
                p.card_stroke
            };
            let bg = if is_hovered {
                p.accent_tint(0x2A)
            } else if is_active {
                p.accent_tint(0x10)
            } else {
                p.layer
            };

            let mut badges = div().flex().flex_row().items_center().gap(px(4.));
            if is_computer {
                badges = badges.child(
                    div()
                        .px(px(5.))
                        .py(px(1.))
                        .rounded(px(4.))
                        .bg(argb(p.attention_bg))
                        .text_size(px(10.))
                        .line_height(px(14.))
                        .text_color(argb(p.attention))
                        .child("电脑"),
                );
            }
            badges = badges.child(
                div()
                    .px(px(5.))
                    .py(px(1.))
                    .rounded(px(4.))
                    .bg(argb(if peer.same_account {
                        p.success_bg
                    } else {
                        p.caution_bg
                    }))
                    .text_size(px(10.))
                    .line_height(px(14.))
                    .text_color(argb(if peer.same_account {
                        p.success
                    } else {
                        p.caution
                    }))
                    .child(if peer.same_account {
                        "同账号"
                    } else {
                        "局域网"
                    }),
            );

            let selector = format!("shelf-card-{index}");
            let selector_dbg = selector.clone();
            let name_selector = format!("shelf-card-{index}-name");
            let card = div()
                .id(SharedString::from(selector))
                .debug_selector(move || selector_dbg.clone())
                .flex_1()
                .min_w(px(0.))
                .h_full()
                .overflow_hidden()
                .p(px(10.))
                .rounded(px(10.))
                .border_1()
                .border_color(argb(border))
                .bg(argb(bg))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(5.))
                .on_drag_move(cx.listener(
                    move |this, event: &gpui::DragMoveEvent<gpui::ExternalPaths>, _window, cx| {
                        let over = event.bounds.contains(&event.event.position);
                        if over {
                            let changed = this.hovered_did.as_deref() != Some(did_hover.as_str())
                                || this.active_did.as_deref() != Some(did_hover.as_str());
                            if changed {
                                this.hovered_did = Some(did_hover.clone());
                                this.active_did = Some(did_hover.clone());
                                cx.notify();
                            }
                        } else if this.hovered_did.as_deref() == Some(did_hover.as_str()) {
                            this.hovered_did = None;
                            cx.notify();
                        }
                    },
                ))
                .on_drop(
                    cx.listener(move |this, paths: &gpui::ExternalPaths, _window, cx| {
                        this.on_drop_files(paths, Some(did_drop.clone()), cx);
                    }),
                )
                .child(ui::icon(
                    icon,
                    20.0,
                    if is_hovered {
                        p.accent_text
                    } else {
                        p.text_secondary
                    },
                    is_hovered,
                ))
                .child(
                    div()
                        .debug_selector(move || name_selector.clone())
                        .w_full()
                        .overflow_hidden()
                        .text_ellipsis()
                        .whitespace_nowrap()
                        .text_center()
                        .text_size(px(13.))
                        .line_height(px(18.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(argb(if is_hovered { p.accent_text } else { p.text }))
                        .child(peer.name.clone()),
                )
                .child(badges)
                .child(text(
                    if is_hovered {
                        "松开发送"
                    } else {
                        "拖到此处"
                    },
                    11.0,
                    if is_hovered {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::NORMAL
                    },
                    argb(if is_hovered {
                        p.accent_text
                    } else {
                        p.text_tertiary
                    }),
                ));

            row = row.child(card);
        }

        row.into_any_element()
    }

    fn render_pills_and_dropzone(
        &self,
        peers: &[Discovered],
        p: &ui::Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let target = self.resolve_target(peers);
        let active_did = target.map(|peer| peer.did.as_str());
        let mut pills = div()
            .id("shelf-targets")
            .max_h(px(60.))
            .overflow_y_scroll()
            .flex()
            .flex_row()
            .flex_wrap()
            .gap(px(6.))
            .w(px(CONTENT_W));

        for (index, peer) in peers.iter().enumerate() {
            let did = peer.did.clone();
            let did_click = did.clone();
            let did_hover = did.clone();
            let did_drop = did.clone();
            let is_selected = active_did.is_some_and(|a| a.eq_ignore_ascii_case(&peer.did));
            let is_hovered = self
                .hovered_did
                .as_deref()
                .is_some_and(|h| h.eq_ignore_ascii_case(&peer.did));
            let dot_color = if peer.same_account {
                p.success
            } else {
                p.caution
            };
            let selector = format!("shelf-pill-{index}");
            let selector_dbg = selector.clone();

            let mut pill = div()
                .id(SharedString::from(selector))
                .debug_selector(move || selector_dbg.clone())
                .w(px(if peers.len() == 4 { 206. } else { 135. }))
                .h(px(26.))
                .overflow_hidden()
                .px(px(8.))
                .py(px(3.))
                .rounded(px(999.))
                .border_1()
                .border_color(argb(if is_hovered || is_selected {
                    p.accent
                } else {
                    p.card_stroke
                }))
                .bg(argb(if is_hovered {
                    p.accent_tint(0x2E)
                } else if is_selected {
                    p.accent_tint(0x18)
                } else {
                    p.layer
                }))
                .flex()
                .flex_row()
                .items_center()
                .gap(px(5.))
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.active_did = Some(did_click.clone());
                    cx.notify();
                }))
                .on_drag_move(cx.listener(
                    move |this, event: &gpui::DragMoveEvent<gpui::ExternalPaths>, _window, cx| {
                        let over = event.bounds.contains(&event.event.position);
                        if over {
                            let changed = this.hovered_did.as_deref() != Some(did_hover.as_str())
                                || this.active_did.as_deref() != Some(did_hover.as_str());
                            if changed {
                                this.hovered_did = Some(did_hover.clone());
                                this.active_did = Some(did_hover.clone());
                                cx.notify();
                            }
                        } else if this.hovered_did.as_deref() == Some(did_hover.as_str()) {
                            this.hovered_did = None;
                            cx.notify();
                        }
                    },
                ))
                .on_drop(
                    cx.listener(move |this, paths: &gpui::ExternalPaths, _window, cx| {
                        this.on_drop_files(paths, Some(did_drop.clone()), cx);
                    }),
                )
                .child(div().size(px(6.)).rounded(px(3.)).bg(argb(dot_color)))
                .child(text(
                    peer.name.clone(),
                    11.0,
                    if is_selected {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::NORMAL
                    },
                    argb(if is_selected { p.accent_text } else { p.text }),
                ));

            if peer.is_computer() {
                pill = pill.child(text("电脑", 10.0, FontWeight::NORMAL, argb(p.attention)));
            }
            pills = pills.child(pill);
        }

        let target_name = target.map_or("设备", |peer| peer.name.as_str());
        let drop_zone = self.render_single_dropzone(
            if self.drop_over {
                format!("松开立即发送到 {target_name}")
            } else {
                format!("拖放到此处发送到 {target_name}")
            },
            "拖过上方设备自动切换，或直接松手在设备胶囊上",
            72.0,
            p,
            cx,
        );

        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .flex_1()
            .min_h(px(0.))
            .w(px(CONTENT_W))
            .child(pills)
            .child(drop_zone)
            .into_any_element()
    }

    fn render_single_dropzone(
        &self,
        primary: impl Into<SharedString>,
        secondary: impl Into<SharedString>,
        min_height: f32,
        p: &ui::Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let border = if self.drop_over {
            p.accent
        } else {
            p.accent_tint(0x70)
        };
        div()
            .id("shelf-drop")
            .debug_selector(|| "shelf-drop".into())
            .w(px(CONTENT_W))
            .min_h(px(min_height))
            .flex_1()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(3.))
            .rounded(px(10.))
            .border_1()
            .border_dashed()
            .border_color(argb(border))
            .bg(argb(if self.drop_over {
                p.accent_tint(0x29)
            } else {
                p.accent_tint(0x0A)
            }))
            .on_drag_move(cx.listener(
                |this, event: &gpui::DragMoveEvent<gpui::ExternalPaths>, _window, cx| {
                    let over = event.bounds.contains(&event.event.position);
                    if this.drop_over != over {
                        this.drop_over = over;
                        cx.notify();
                    }
                },
            ))
            .on_drop(
                cx.listener(|this, paths: &gpui::ExternalPaths, _window, cx| {
                    this.on_drop_files(paths, None, cx);
                }),
            )
            .child(ui::icon(ui::Icon::ArrowUpload, 20.0, p.accent_text, false))
            .child(text(
                primary,
                13.0,
                FontWeight::SEMIBOLD,
                argb(if self.drop_over {
                    p.accent_text
                } else {
                    p.text
                }),
            ))
            .child(text(
                secondary,
                11.0,
                FontWeight::NORMAL,
                argb(p.text_secondary),
            ))
            .into_any_element()
    }
}

fn text(
    content: impl Into<SharedString>,
    size: f32,
    weight: FontWeight,
    color: gpui::Rgba,
) -> gpui::Div {
    div()
        .min_w(px(0.))
        .max_w(px(CONTENT_W - 24.))
        .overflow_hidden()
        .text_ellipsis()
        .whitespace_nowrap()
        .text_size(px(size))
        .line_height(px(size + 5.0))
        .font_weight(weight)
        .text_color(color)
        .child(content.into())
}

impl Render for DropShelfView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Keep the shelf viewport locked to its design size: hidden `show: false`
        // Win32 windows start at `CW_USEDEFAULT`, and synchronous `SetWindowPos`
        // can race with GPUI's resize callback.
        let design = gpui::size(px(SHELF_W), px(SHELF_H));
        if window.bounds().size != design {
            window.resize(design);
        }

        let p = ui::palette(window.appearance());
        let (peers, discovering, running) = {
            let root = self.root.read(cx);
            (
                root.shelf_peers(),
                root.shelf_discovering(),
                root.shelf_is_running(),
            )
        };

        if self.active_did.is_none() {
            self.active_did = self
                .root
                .read(cx)
                .quick_target()
                .map(|peer| peer.did.clone());
        }
        let target_peer = self.resolve_target(&peers);
        let subtitle = if let Some(peer) = target_peer {
            format!("目标：{}", peer.name)
        } else if !peers.is_empty() {
            "目标设备不在附近，请重新选择设备".to_owned()
        } else if discovering {
            "正在查找附近的小米设备…".to_owned()
        } else if !running {
            "接收服务未启动，请先从托盘打开主面板启动".to_owned()
        } else {
            "未发现设备，请先打开手机上的「小米互传」".to_owned()
        };

        let header = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.))
            .w(px(CONTENT_W))
            .flex_shrink_0()
            .child(ui::brand_logo("shelf-logo", 24.0))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .flex_col()
                    .child(text(
                        "MiConnectLite 快传接收框",
                        13.0,
                        FontWeight::SEMIBOLD,
                        argb(p.text),
                    ))
                    .child(
                        div()
                            .w_full()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_size(px(11.))
                            .line_height(px(16.))
                            .text_color(argb(p.text_secondary))
                            .child(subtitle),
                    ),
            )
            .child(ui::icon_button(
                SharedString::from("shelf-close"),
                ui::Icon::Dismiss,
                14.0,
                28.0,
                p.text_secondary,
                p,
                cx.listener(|this, _, _, cx| this.close(cx)),
            ));

        let body: AnyElement = match &self.phase {
            ShelfPhase::Awaiting => {
                if peers.len() >= 2 && peers.len() <= DROP_SHELF_DIRECT_CARD_MAX {
                    self.render_direct_cards(&peers, p, cx)
                } else if peers.len() > DROP_SHELF_DIRECT_CARD_MAX {
                    self.render_pills_and_dropzone(&peers, p, cx)
                } else {
                    let prompt = if self.drop_over {
                        "松开立即发送"
                    } else {
                        "拖到这里，松开即发送"
                    };
                    self.render_single_dropzone(prompt, "支持多个文件或文件夹", 110.0, p, cx)
                }
            }
            ShelfPhase::Sending { summary } => div()
                .flex_1()
                .min_h(px(0.))
                .w(px(CONTENT_W))
                .rounded(px(10.))
                .bg(argb(p.layer))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(6.))
                .child(ui::spinner(18.0, p.text_secondary))
                .child(text(
                    summary.clone(),
                    13.0,
                    FontWeight::SEMIBOLD,
                    argb(p.text),
                ))
                .into_any_element(),
            ShelfPhase::Failed { message } => div()
                .flex_1()
                .min_h(px(0.))
                .w(px(CONTENT_W))
                .rounded(px(10.))
                .bg(argb(p.critical_bg))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(4.))
                .px(px(12.))
                .child(text(
                    "无法发送",
                    13.0,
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

        // Constrain the root explicitly to `SHELF_W x SHELF_H` so even if a
        // Win32 resize frame lags behind, flex children never stretch past the
        // physical popup window and push centered card content off-screen.
        // Windows 11 DWM supplies the native corner rounding and drop shadow.
        div()
            .w(px(SHELF_W))
            .h(px(SHELF_H))
            .rounded(px(CORNER_RADIUS))
            .overflow_hidden()
            .flex()
            .flex_col()
            .gap(px(10.))
            .p(px(14.))
            .bg(argb(p.bg))
            .border_1()
            .border_color(argb(p.control_stroke))
            .child(header)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h(px(0.))
                    .child(body)
                    .with_animation(
                        ("shelf-entry", self.drag_epoch),
                        Animation::new(std::time::Duration::from_millis(175))
                            .with_easing(ui::ease_motion),
                        |el, t| el.opacity(0.65 + 0.35 * t),
                    ),
            )
    }
}
