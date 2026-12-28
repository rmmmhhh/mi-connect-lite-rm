//! Custom Fluent overlay notification stack for Windows.
//!
//! Renders AirDrop-style bottom-right cards supporting live transfer speed and
//! progress bars, coalesced file-receive completion cards (click to select the
//! files in Explorer), and phone lock-screen notification cards (click to open
//! the phone app window directly).

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui::{
    Animation, AnimationExt, App, Bounds, Context, FontWeight, InteractiveElement, IntoElement,
    ParentElement, Pixels, Render, SharedString, StatefulInteractiveElement, Styled, Window, div,
    point, px, size,
};
use mc_core::file_notification::{FileReceiveNotification, TransferDirection, TransferProgress};
use mc_core::notification_center::NotificationCategory;

use crate::tray::ToastActivation;
use crate::ui::{self, argb};

/// Width of the custom notification overlay window in DIPs.
///
/// The window hugs the card directly with no outer transparent gutter so
/// Windows DWM paints the native rounded corners and drop shadow right around
/// the notification surface.
pub const NOTIFY_W: f32 = 340.0;
/// Height of a single notification card in DIPs.
const CARD_H: f32 = 96.0;
/// Hairline divider height between stacked cards inside the same window.
const DIVIDER_H: f32 = 1.0;
/// Maximum simultaneously visible cards.
const MAX_CARDS: usize = 4;

/// Kind of custom notification card rendered in [`CustomNotifyView`].
#[derive(Debug, Clone)]
pub enum NoticeKind {
    /// Active file receive or send with live byte rate and progress bar.
    Transfer(TransferProgress),
    /// Completed or informational notice with optional click activation.
    Message {
        /// Category tag shown as a subtle badge.
        category: NotificationCategory,
        /// Primary heading.
        title: String,
        /// Optional highlighted subtitle (e.g. click hint or verification code).
        subtitle: Option<String>,
        /// Secondary detail text.
        body: String,
        /// Leading Fluent icon.
        icon: ui::Icon,
        /// Accent tone (`true` = success green, `false` = system accent).
        success: bool,
    },
    /// Incoming file offer waiting for explicit Accept / Reject on this computer.
    Approval {
        /// Correlation ID matching `ServiceCommand::RespondFileOffer`.
        offer_id: u64,
        /// Primary heading (e.g. `"Xiaomi 16 请求发送文件"`).
        title: String,
        /// Secondary detail text (e.g. `"photo.jpg 等 2 个文件（4.2 MB）"`).
        body: String,
    },
}

/// One card stored inside the shared custom notification queue.
#[derive(Debug, Clone)]
pub struct NoticeItem {
    /// Stable identifier for in-place updates (progress or coalesced batches).
    pub id: String,
    /// Card payload.
    pub kind: NoticeKind,
    /// Action triggered when the user clicks the card.
    pub activation: Option<ToastActivation>,
    /// Optional deadline when the card auto-dismisses.
    pub expires_at: Option<Instant>,
}

/// Message card payload passed to [`CustomNotifyStore::post_message`].
#[derive(Debug, Clone)]
pub struct CustomMessage {
    /// Stable identifier for deduplication or in-place updates.
    pub id: String,
    /// Category badge shown on the card.
    pub category: NotificationCategory,
    /// Primary heading.
    pub title: String,
    /// Optional accent subtitle (e.g. verification code or click hint).
    pub subtitle: Option<String>,
    /// Secondary detail body text.
    pub body: String,
    /// Leading Fluent icon.
    pub icon: ui::Icon,
    /// Accent tone (`true` = success green, `false` = system accent).
    pub success: bool,
    /// Action triggered when the user clicks the card.
    pub activation: Option<ToastActivation>,
    /// Optional custom auto-dismiss duration (falls back to default 6s).
    pub ttl: Option<Duration>,
}

/// Shared state backing [`CustomNotifyView`] and [`crate::app::RootView`].
#[derive(Debug, Default)]
pub struct CustomNotifyStore {
    /// Cards ordered newest-first.
    pub items: Vec<NoticeItem>,
    /// Activations queued by clicking cards, drained by `RootView::poll`.
    pub pending_activations: Vec<ToastActivation>,
}

impl CustomNotifyStore {
    /// Inserts or replaces a live transfer progress card in place.
    pub fn upsert_transfer(&mut self, progress: TransferProgress) {
        let finished = progress.total_bytes > 0
            && progress.transferred_bytes >= progress.total_bytes
            && progress.bytes_per_sec == 0;
        let ttl = if finished {
            Duration::from_millis(1200)
        } else {
            Duration::from_secs(8)
        };
        let item = NoticeItem {
            id: progress.transfer_id.clone(),
            kind: NoticeKind::Transfer(progress),
            activation: None,
            expires_at: Some(Instant::now() + ttl),
        };
        self.upsert(item);
    }

    /// Removes active transfer cards matching `direction`.
    pub fn clear_direction(&mut self, direction: TransferDirection) {
        self.items.retain(
            |item| !matches!(&item.kind, NoticeKind::Transfer(p) if p.direction == direction),
        );
    }

    /// Posts or updates a coalesced received-file notification card.
    pub fn post_file_received(&mut self, notif: &FileReceiveNotification, ttl: Duration) {
        self.clear_direction(TransferDirection::Receive);
        let paths = notif.paths.iter().map(std::path::PathBuf::from).collect();
        let fallback_dir = std::path::PathBuf::from(&notif.fallback_dir);
        self.upsert(NoticeItem {
            id: notif.notification_id.clone(),
            kind: NoticeKind::Message {
                category: NotificationCategory::FileReceive,
                title: notif.title.clone(),
                subtitle: Some("点击在资源管理器中定位并选中文件".to_owned()),
                body: notif.body.clone(),
                icon: ui::Icon::ArrowDownload,
                success: true,
            },
            activation: Some(ToastActivation::RevealFiles {
                paths,
                fallback_dir,
            }),
            expires_at: Some(Instant::now() + ttl),
        });
    }

    /// Posts a general, connection, clipboard, or phone-app notification card.
    pub fn post_message(&mut self, msg: CustomMessage) {
        let ttl = msg.ttl.unwrap_or(Duration::from_secs(6));
        self.upsert(NoticeItem {
            id: msg.id,
            kind: NoticeKind::Message {
                category: msg.category,
                title: msg.title,
                subtitle: msg.subtitle,
                body: msg.body,
                icon: msg.icon,
                success: msg.success,
            },
            activation: msg.activation,
            expires_at: Some(Instant::now() + ttl),
        });
    }

    /// Posts an interactive incoming file-transfer approval card with Accept/Reject buttons.
    pub fn post_approval(&mut self, offer_id: u64, title: String, body: String) {
        self.upsert(NoticeItem {
            id: format!("offer-{offer_id}"),
            kind: NoticeKind::Approval {
                offer_id,
                title,
                body,
            },
            activation: None,
            // Give the user generous time to decide; resolving removes it immediately.
            expires_at: Some(Instant::now() + Duration::from_secs(45)),
        });
    }

    /// Removes a pending approval card once decided from either the popup or history tab.
    pub fn resolve_approval(&mut self, offer_id: u64) {
        self.dismiss(&format!("offer-{offer_id}"));
    }

    /// Removes a single card by id.
    pub fn dismiss(&mut self, id: &str) {
        self.items.retain(|item| item.id != id);
    }

    /// Drops expired cards; returns whether anything changed.
    pub fn prune_expired(&mut self, now: Instant) -> bool {
        let before = self.items.len();
        self.items
            .retain(|item| item.expires_at.is_none_or(|exp| now < exp));
        self.items.len() != before
    }

    fn upsert(&mut self, item: NoticeItem) {
        if let Some(existing) = self.items.iter_mut().find(|cur| cur.id == item.id) {
            *existing = item;
        } else {
            self.items.insert(0, item);
            self.items.truncate(MAX_CARDS);
        }
    }
}

/// Computes the overlay window height in DIPs for `count` visible cards.
#[must_use]
pub fn overlay_height(count: usize) -> f32 {
    let cards = count.clamp(1, MAX_CARDS) as f32;
    cards * CARD_H + (cards - 1.0).max(0.0) * DIVIDER_H
}

/// Computes bottom-right bounds on the primary display for `count` cards.
#[must_use]
pub fn overlay_bounds(cx: &App, count: usize) -> Bounds<Pixels> {
    let h = overlay_height(count);
    cx.primary_display().map_or_else(
        || Bounds::new(point(px(900.), px(600.)), size(px(NOTIFY_W), px(h))),
        |display| {
            let visible = display.visible_bounds();
            let x = visible.origin.x + visible.size.width - px(NOTIFY_W) - px(14.);
            let y = visible.origin.y + visible.size.height - px(h) - px(14.);
            Bounds::new(point(x, y), size(px(NOTIFY_W), px(h)))
        },
    )
}

/// GPUI view rendering the stacked custom Fluent notification cards.
pub struct CustomNotifyView {
    store: Arc<Mutex<CustomNotifyStore>>,
}

impl CustomNotifyView {
    /// Creates a view backed by `store`.
    #[must_use]
    pub fn new(store: Arc<Mutex<CustomNotifyStore>>) -> Self {
        Self { store }
    }

    fn dismiss_card(&self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let empty = if let Ok(mut guard) = self.store.lock() {
            guard.dismiss(id);
            guard.items.is_empty()
        } else {
            true
        };
        if empty {
            window.remove_window();
        } else {
            cx.notify();
        }
    }

    fn respond_approval(
        &self,
        offer_id: u64,
        accept: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let empty = if let Ok(mut guard) = self.store.lock() {
            guard
                .pending_activations
                .push(ToastActivation::RespondFileOffer { offer_id, accept });
            guard.resolve_approval(offer_id);
            guard.items.is_empty()
        } else {
            true
        };
        if empty {
            window.remove_window();
        } else {
            cx.notify();
        }
    }

    fn activate_card(&self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let empty = if let Ok(mut guard) = self.store.lock() {
            if let Some(act) = guard
                .items
                .iter()
                .find(|item| item.id == id)
                .and_then(|item| item.activation.clone())
            {
                guard.pending_activations.push(act);
            }
            guard.dismiss(id);
            guard.items.is_empty()
        } else {
            true
        };
        if empty {
            window.remove_window();
        } else {
            cx.notify();
        }
    }
}

impl Render for CustomNotifyView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = ui::palette(window.appearance());
        let items = self
            .store
            .lock()
            .map(|guard| guard.items.clone())
            .unwrap_or_default();

        // Fill the entire popup window edge-to-edge with the opaque Fluent surface
        // so Windows DWM supplies the native rounded corners and drop shadow
        // directly around the notification card (no outer shadow halo).
        let mut stack = div()
            .debug_selector(|| "custom-notify-stack".into())
            .size_full()
            .bg(argb(p.bg))
            .border_1()
            .border_color(argb(p.control_stroke))
            .overflow_hidden()
            .flex()
            .flex_col();

        for (idx, item) in items.into_iter().enumerate() {
            if idx > 0 {
                stack = stack.child(
                    div()
                        .w_full()
                        .h(px(DIVIDER_H))
                        .flex_shrink_0()
                        .bg(argb(p.divider)),
                );
            }
            let id_tap = item.id.clone();
            let id_close = item.id.clone();
            let card_sel = format!("custom-notify-card-{idx}");
            let card_sel_dbg = card_sel.clone();
            let close_sel = format!("custom-notify-close-{idx}");
            let close_sel_dbg = close_sel.clone();

            let card_body = match &item.kind {
                NoticeKind::Transfer(progress) => {
                    let is_recv = matches!(progress.direction, TransferDirection::Receive);
                    let heading = if is_recv {
                        "正在接收文件"
                    } else {
                        "正在发送文件"
                    };
                    let speed_label = if progress.bytes_per_sec > 0 {
                        progress.speed_text.clone()
                    } else {
                        "计算中…".to_owned()
                    };
                    let ratio = (f32::from(progress.percent) / 100.0).clamp(0.0, 1.0);

                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(8.))
                                .child(ui::icon(
                                    if is_recv {
                                        ui::Icon::ArrowDownload
                                    } else {
                                        ui::Icon::ArrowUpload
                                    },
                                    16.0,
                                    p.accent_text,
                                    false,
                                ))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.))
                                        .flex()
                                        .flex_col()
                                        .child(
                                            div()
                                                .text_size(px(12.))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(argb(p.text))
                                                .child(heading),
                                        )
                                        .child(
                                            div()
                                                .w_full()
                                                .overflow_hidden()
                                                .text_ellipsis()
                                                .whitespace_nowrap()
                                                .text_size(px(11.))
                                                .text_color(argb(p.text_secondary))
                                                .child(progress.filename.clone()),
                                        ),
                                )
                                .child(
                                    div()
                                        .px(px(7.))
                                        .py(px(2.))
                                        .rounded(px(999.))
                                        .bg(argb(p.attention_bg))
                                        .text_size(px(11.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(argb(p.accent_text))
                                        .child(speed_label),
                                ),
                        )
                        .child(
                            div()
                                .w_full()
                                .h(px(5.))
                                .rounded(px(3.))
                                .bg(argb(p.control))
                                .overflow_hidden()
                                .child(
                                    div()
                                        .h_full()
                                        .debug_selector(move || format!("transfer-bar-{idx}"))
                                        .min_w(px(if progress.percent > 0 { 4. } else { 0. }))
                                        .rounded(px(3.))
                                        .bg(argb(p.accent))
                                        .with_spring(
                                            "transfer-fill",
                                            ui::spring(ratio, 32., 0.001),
                                            |el, fraction| {
                                                el.w(gpui::relative(fraction.clamp(0., 1.)))
                                            },
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .justify_between()
                                .text_size(px(11.))
                                .text_color(argb(p.text_secondary))
                                .child(progress.progress_text.clone())
                                .child(format!("{}%", progress.percent)),
                        )
                }
                NoticeKind::Message {
                    category,
                    title,
                    subtitle,
                    body,
                    icon,
                    success,
                } => {
                    let accent = if *success { p.success } else { p.accent_text };
                    let mut text_col = div()
                        .flex_1()
                        .min_w(px(0.))
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(
                            div()
                                .flex()
                                .flex_row()
                                .items_center()
                                .gap(px(6.))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.))
                                        .overflow_hidden()
                                        .text_ellipsis()
                                        .whitespace_nowrap()
                                        .text_size(px(12.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(argb(p.text))
                                        .child(title.clone()),
                                )
                                .child(
                                    div()
                                        .px(px(5.))
                                        .py(px(1.))
                                        .rounded(px(4.))
                                        .bg(argb(p.control))
                                        .text_size(px(10.))
                                        .line_height(px(14.))
                                        .text_color(argb(p.text_secondary))
                                        .flex_shrink_0()
                                        .child(category.label()),
                                ),
                        );
                    if let Some(sub) = subtitle {
                        text_col = text_col.child(
                            div()
                                .w_full()
                                .overflow_hidden()
                                .text_ellipsis()
                                .whitespace_nowrap()
                                .text_size(px(10.5))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(argb(accent))
                                .child(sub.clone()),
                        );
                    }
                    if !body.is_empty() {
                        text_col = text_col.child(
                            div()
                                .w_full()
                                .overflow_hidden()
                                .text_ellipsis()
                                .whitespace_nowrap()
                                .text_size(px(11.5))
                                .text_color(argb(p.text_secondary))
                                .child(body.clone()),
                        );
                    }
                    div()
                        .flex()
                        .flex_row()
                        .items_start()
                        .gap(px(10.))
                        .child(ui::icon(*icon, 18.0, accent, false))
                        .child(text_col)
                }
                NoticeKind::Approval {
                    offer_id,
                    title,
                    body,
                } => {
                    let accept_id = *offer_id;
                    let reject_id = *offer_id;
                    let accept_sel = format!("custom-notify-accept-{idx}");
                    let accept_sel_dbg = accept_sel.clone();
                    let reject_sel = format!("custom-notify-reject-{idx}");
                    let reject_sel_dbg = reject_sel.clone();
                    div()
                        .flex()
                        .flex_row()
                        .items_start()
                        .gap(px(10.))
                        .child(ui::icon(
                            ui::Icon::ArrowDownload,
                            18.0,
                            p.accent_text,
                            false,
                        ))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .flex()
                                .flex_col()
                                .gap(px(4.))
                                .child(
                                    div()
                                        .w_full()
                                        .overflow_hidden()
                                        .text_ellipsis()
                                        .whitespace_nowrap()
                                        .text_size(px(12.5))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(argb(p.text))
                                        .child(title.clone()),
                                )
                                .child(
                                    div()
                                        .w_full()
                                        .overflow_hidden()
                                        .text_ellipsis()
                                        .whitespace_nowrap()
                                        .text_size(px(11.))
                                        .text_color(argb(p.text_secondary))
                                        .child(body.clone()),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(6.))
                                        .child(
                                            div()
                                                .id(SharedString::from(accept_sel))
                                                .debug_selector(move || accept_sel_dbg.clone())
                                                .px(px(10.))
                                                .py(px(3.))
                                                .rounded(px(4.))
                                                .bg(argb(p.accent))
                                                .hover(|s| s.bg(argb(p.accent_hover)))
                                                .text_size(px(11.))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(argb(p.on_accent))
                                                .cursor_pointer()
                                                .on_click(cx.listener(
                                                    move |this, _, window, cx| {
                                                        cx.stop_propagation();
                                                        this.respond_approval(
                                                            accept_id, true, window, cx,
                                                        );
                                                    },
                                                ))
                                                .child("接受"),
                                        )
                                        .child(
                                            div()
                                                .id(SharedString::from(reject_sel))
                                                .debug_selector(move || reject_sel_dbg.clone())
                                                .px(px(10.))
                                                .py(px(3.))
                                                .rounded(px(4.))
                                                .bg(argb(p.control))
                                                .border_1()
                                                .border_color(argb(p.control_stroke))
                                                .hover(|s| s.bg(argb(p.control_hover)))
                                                .text_size(px(11.))
                                                .text_color(argb(p.text))
                                                .cursor_pointer()
                                                .on_click(cx.listener(
                                                    move |this, _, window, cx| {
                                                        cx.stop_propagation();
                                                        this.respond_approval(
                                                            reject_id, false, window, cx,
                                                        );
                                                    },
                                                ))
                                                .child("拒绝"),
                                        ),
                                ),
                        )
                }
            };

            let has_activation = item.activation.is_some();
            let mut card = div()
                .id(SharedString::from(format!("notice-{}", item.id)))
                .debug_selector(move || card_sel_dbg.clone())
                .w_full()
                .h(px(CARD_H))
                .flex_shrink_0()
                .px(px(12.))
                .py(px(10.))
                .flex()
                .flex_col()
                .justify_center()
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .items_start()
                        .gap(px(6.))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .child(card_body)
                                .with_animation(
                                    "notice-entry",
                                    Animation::new(Duration::from_millis(200))
                                        .with_easing(ui::ease_motion),
                                    |el, t| el.opacity(0.55 + 0.45 * t),
                                ),
                        )
                        .child(
                            div()
                                .id(SharedString::from(close_sel))
                                .debug_selector(move || close_sel_dbg.clone())
                                .size(px(20.))
                                .rounded(px(4.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .hover(|s| s.bg(argb(p.subtle_hover)))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    cx.stop_propagation();
                                    this.dismiss_card(&id_close, window, cx);
                                }))
                                .child(ui::icon(ui::Icon::Dismiss, 11.0, p.text_secondary, false)),
                        ),
                );
            if has_activation {
                card = card
                    .cursor_pointer()
                    .hover(|s| s.bg(argb(p.subtle_hover)))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.activate_card(&id_tap, window, cx);
                    }));
            }
            if !cx.reduce_motion()
                && let Some(expiry) = item.expires_at
            {
                let remaining = expiry
                    .saturating_duration_since(Instant::now())
                    .as_secs_f32();
                if remaining < 0.16 {
                    if remaining > 0. {
                        window.request_animation_frame();
                    }
                    card = card.opacity(ui::ease_motion(remaining / 0.16));
                }
            }
            stack = stack.child(card);
        }

        stack
    }
}

#[cfg(all(test, feature = "headless-tests"))]
mod tests {
    use super::*;
    use crate::app::headless_serial;
    use gpui::{Modifiers, TestAppContext, VisualTestContext};

    #[test]
    fn transfer_fill_moves_between_updates_without_restarting() {
        let _serial = headless_serial();
        let mut cx = TestAppContext::single();
        let store = Arc::new(Mutex::new(CustomNotifyStore::default()));
        let update = |received| {
            store.lock().unwrap().upsert_transfer(TransferProgress::new(
                "rx",
                TransferDirection::Receive,
                "test.txt",
                received,
                100,
                10,
            ));
        };
        update(20);
        let shared = Arc::clone(&store);
        let (view, _) = cx.add_window_view(move |_, _| CustomNotifyView::new(shared));
        let handle = cx.update(|app| app.windows().into_iter().next().unwrap());
        let mut vcx = VisualTestContext::from_window(handle, &cx);
        vcx.simulate_resize(size(px(NOTIFY_W), px(overlay_height(1))));
        let mut sample = |ms| {
            vcx.executor().advance_clock(Duration::from_millis(ms));
            vcx.update(|window, app| {
                view.update(app, |_, cx| cx.notify());
                let _ = window.draw(app);
            });
            f32::from(vcx.debug_bounds("transfer-bar-0").unwrap().size.width)
        };
        let start = sample(0);
        assert!(start > 0.);
        update(80);
        assert_eq!(sample(0), start);
        let middle = sample(60);
        assert!(middle > start && middle < 4. * start);
        update(100);
        assert_eq!(sample(0), middle);
        assert!((sample(400) - 5. * start).abs() < 4.);
    }

    #[test]
    fn custom_notify_renders_live_speed_progress_and_triggers_file_reveal_on_click() {
        let _serial = headless_serial();
        let mut cx = TestAppContext::single();
        let store = Arc::new(Mutex::new(CustomNotifyStore::default()));
        {
            let mut guard = store.lock().unwrap();
            guard.upsert_transfer(TransferProgress::new(
                "rx-1",
                TransferDirection::Receive,
                "movie.mp4",
                25 * 1024 * 1024,
                100 * 1024 * 1024,
                32 * 1024 * 1024,
            ));
            guard.post_file_received(
                &FileReceiveNotification {
                    notification_id: "batch-1".to_owned(),
                    title: "已接收 2 个文件".to_owned(),
                    body: "photo.jpg 等 2 个文件（4.2 MB）".to_owned(),
                    file_count: 2,
                    total_bytes: 4_404_019,
                    primary_path: "C:\\MiConnect\\photo.jpg".to_owned(),
                    paths: vec!["C:\\MiConnect\\photo.jpg".to_owned()],
                    fallback_dir: "C:\\MiConnect".to_owned(),
                    is_update: false,
                },
                Duration::from_secs(6),
            );
        }
        let store_for_view = Arc::clone(&store);
        let (view, _) = cx.add_window_view(move |_, _| CustomNotifyView::new(store_for_view));
        let handle = cx.update(|app| app.windows().into_iter().next().expect("window"));
        let mut vcx = VisualTestContext::from_window(handle, &cx);
        let h1 = overlay_height(1);
        assert_eq!(h1, CARD_H);
        assert_eq!(overlay_height(2), CARD_H * 2.0 + DIVIDER_H);
        vcx.simulate_resize(size(px(NOTIFY_W), px(h1)));
        vcx.update(|window, app| {
            view.update(app, |_, cx| cx.notify());
            let _ = window.draw(app);
        });

        let card = vcx
            .debug_bounds("custom-notify-card-0")
            .expect("completed receive card must paint");
        assert!(
            f32::from(card.origin.x) <= 2.0
                && f32::from(card.origin.y) <= 2.0
                && f32::from(card.right()) >= NOTIFY_W - 2.0
                && f32::from(card.bottom()) <= h1 + 1.0,
            "notification card must sit flush inside the window so Windows DWM provides the shadow directly: {card:?}"
        );
        vcx.simulate_click(card.center(), Modifiers::none());
        let guard = store.lock().unwrap();
        assert_eq!(guard.pending_activations.len(), 1);
        assert!(matches!(
            guard.pending_activations[0],
            ToastActivation::RevealFiles { .. }
        ));
    }
}
