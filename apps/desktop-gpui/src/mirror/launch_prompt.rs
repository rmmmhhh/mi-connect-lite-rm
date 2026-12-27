//! Centered main-screen prompt shown when launching a standalone phone app
//! encounters a locked phone, pending Windows Hello confirmation, or launch error.
//!
//! Direct app launches (from the picker or a lock-screen notification toast)
//! happen while the tray panel may be hidden in the corner. Surfacing a
//! prominent, centered Fluent dialog right on the primary monitor ensures the
//! user immediately sees the lock-screen notice and can trigger Windows Hello
//! unlock/binding directly instead of silently waiting for a 25-second timeout.

use std::rc::Rc;
use std::sync::{Arc, Mutex};

use gpui::prelude::FluentBuilder as _;
use gpui::{
    App, Context, InteractiveElement, IntoElement, ParentElement, Render, Styled, Window, div, px,
};

use crate::ui::{self, argb};

/// Width of the centered main-screen launch prompt window.
pub const PROMPT_WIDTH: f32 = 432.0;
/// Height of the centered main-screen launch prompt window.
pub const PROMPT_HEIGHT: f32 = 224.0;

/// Visual state of the standalone-app launch prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchPromptKind {
    /// Waiting for the user to unlock the phone (or bind Windows Hello).
    WaitingUnlock,
    /// Windows Hello or phone-side unlock verification is in progress.
    Authenticating,
    /// Launch failed or timed out.
    Error,
}

/// Content rendered inside [`AppLaunchPromptView`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchPromptState {
    /// Visual tone (warning / attention / error).
    pub kind: LaunchPromptKind,
    /// Short heading shown beside the status badge.
    pub title: String,
    /// Secondary subtitle (usually the peer device name and app label).
    pub subtitle: String,
    /// Detailed guidance shown in the card body.
    pub detail: String,
    /// Whether the primary Windows Hello unlock/bind button should be shown.
    pub can_trust_action: bool,
    /// Whether the host already has a bound cross-device unlock key.
    pub bound: bool,
}

/// Computes centered window bounds on the primary display.
#[must_use]
pub fn centered_bounds(cx: &App) -> gpui::Bounds<gpui::Pixels> {
    cx.primary_display().map_or_else(
        || {
            gpui::Bounds::new(
                gpui::point(px(260.), px(220.)),
                gpui::size(px(PROMPT_WIDTH), px(PROMPT_HEIGHT)),
            )
        },
        |display| {
            let visible = display.visible_bounds();
            gpui::Bounds::new(
                gpui::point(
                    visible.origin.x + (visible.size.width - px(PROMPT_WIDTH)) / 2.,
                    visible.origin.y + (visible.size.height - px(PROMPT_HEIGHT)) / 2.,
                ),
                gpui::size(px(PROMPT_WIDTH), px(PROMPT_HEIGHT)),
            )
        },
    )
}

/// Callback fired when the user cancels a pending app launch prompt.
pub type CancelCallback = Rc<dyn Fn(&mut App)>;

/// Standalone main-screen Fluent prompt for locked/failed app launches.
pub struct AppLaunchPromptView {
    shared: Arc<Mutex<LaunchPromptState>>,
    state: LaunchPromptState,
    on_trust_action: Option<Rc<dyn Fn(bool)>>,
    on_cancel: Option<CancelCallback>,
}

impl AppLaunchPromptView {
    /// Creates a prompt bound to `shared`, firing optional unlock and cancel callbacks.
    #[must_use]
    pub fn new(
        shared: Arc<Mutex<LaunchPromptState>>,
        on_trust_action: Option<Rc<dyn Fn(bool)>>,
        on_cancel: Option<CancelCallback>,
    ) -> Self {
        let state = shared
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_else(|_| LaunchPromptState {
                kind: LaunchPromptKind::WaitingUnlock,
                title: "等待手机解锁".to_owned(),
                subtitle: String::new(),
                detail: "请解锁手机以继续打开独立应用".to_owned(),
                can_trust_action: false,
                bound: false,
            });
        Self {
            shared,
            state,
            on_trust_action,
            on_cancel,
        }
    }

    /// Pulls the latest state from the shared slot before repainting.
    pub fn sync_from_shared(&mut self) {
        if let Ok(guard) = self.shared.lock() {
            self.state = guard.clone();
        }
    }

    /// Updates the prompt directly (e.g. when transitioning to an error state).
    pub fn set_state(&mut self, state: LaunchPromptState) {
        if let Ok(mut guard) = self.shared.lock() {
            *guard = state.clone();
        }
        self.state = state;
    }
}

impl Render for AppLaunchPromptView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = ui::palette(window.appearance());
        let (accent_fg, badge_bg, glyph, badge_text) = match self.state.kind {
            LaunchPromptKind::WaitingUnlock => {
                (p.caution, p.caution_bg, ui::Icon::Lock, "手机已锁屏")
            }
            LaunchPromptKind::Authenticating => {
                (p.attention, p.attention_bg, ui::Icon::Phone, "正在验证")
            }
            LaunchPromptKind::Error => (p.critical, p.critical_bg, ui::Icon::Lock, "打开失败"),
        };

        let mut actions = div()
            .flex()
            .flex_row()
            .items_center()
            .justify_end()
            .gap(px(8.));

        if self.state.can_trust_action && self.on_trust_action.is_some() {
            let bound = self.state.bound;
            actions = actions.child(ui::button(
                "launch-prompt-trust-action",
                if bound {
                    "Windows Hello 解锁"
                } else {
                    "绑定 Windows Hello"
                },
                ui::ButtonVariant::Accent,
                p,
                cx.listener(move |this, _, _window, cx| {
                    if let Some(cb) = this.on_trust_action.as_ref() {
                        cb(bound);
                    }
                    this.state.kind = LaunchPromptKind::Authenticating;
                    this.state.can_trust_action = false;
                    this.state.detail = if bound {
                        "请完成 Windows Hello 验证，解锁后将自动打开应用…".to_owned()
                    } else {
                        "请在手机上确认跨端解锁绑定…".to_owned()
                    };
                    if let Ok(mut guard) = this.shared.lock() {
                        *guard = this.state.clone();
                    }
                    cx.notify();
                }),
            ));
        }

        let dismiss_label = if matches!(self.state.kind, LaunchPromptKind::Error) {
            "知道了"
        } else {
            "取消"
        };
        actions = actions.child(ui::button(
            "launch-prompt-dismiss",
            dismiss_label,
            if matches!(self.state.kind, LaunchPromptKind::Error) {
                ui::ButtonVariant::Accent
            } else {
                ui::ButtonVariant::Standard
            },
            p,
            cx.listener(|this, _, window, cx| {
                if !matches!(this.state.kind, LaunchPromptKind::Error)
                    && let Some(cb) = this.on_cancel.as_ref()
                {
                    cb(cx);
                }
                window.remove_window();
            }),
        ));

        div()
            .debug_selector(|| "launch-prompt-root".into())
            .size_full()
            .bg(argb(p.bg))
            .text_color(argb(p.text))
            .flex()
            .flex_col()
            .child(div().h(px(4.)).w_full().bg(argb(accent_fg)))
            .child(
                div()
                    .flex_1()
                    .p(px(20.))
                    .flex()
                    .flex_col()
                    .justify_between()
                    .gap(px(12.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(10.))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(10.))
                                    .child(
                                        div()
                                            .size(px(36.))
                                            .rounded(px(8.))
                                            .bg(argb(badge_bg))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .flex_shrink_0()
                                            .child(ui::icon(glyph, 18., accent_fg, true)),
                                    )
                                    .child(
                                        div()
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
                                                            .text_size(px(15.))
                                                            .font_weight(gpui::FontWeight::SEMIBOLD)
                                                            .text_color(argb(p.text))
                                                            .child(self.state.title.clone()),
                                                    )
                                                    .child(
                                                        div()
                                                            .px(px(6.))
                                                            .py(px(1.))
                                                            .rounded(px(4.))
                                                            .bg(argb(badge_bg))
                                                            .text_size(px(11.))
                                                            .font_weight(gpui::FontWeight::MEDIUM)
                                                            .text_color(argb(accent_fg))
                                                            .child(badge_text),
                                                    ),
                                            )
                                            .when(!self.state.subtitle.is_empty(), |el| {
                                                el.child(
                                                    div()
                                                        .text_size(px(12.))
                                                        .text_color(argb(p.text_secondary))
                                                        .child(self.state.subtitle.clone()),
                                                )
                                            }),
                                    ),
                            )
                            .child(
                                div()
                                    .p(px(10.))
                                    .rounded(px(6.))
                                    .bg(argb(p.layer))
                                    .border_1()
                                    .border_color(argb(p.card_stroke))
                                    .text_size(px(13.))
                                    .text_color(argb(p.text))
                                    .child(self.state.detail.clone()),
                            ),
                    )
                    .child(actions),
            )
    }
}

#[cfg(all(test, feature = "headless-tests"))]
mod tests {
    use super::*;
    use crate::app::headless_serial;
    use gpui::{Modifiers, TestAppContext, VisualTestContext};
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn launch_prompt_renders_and_triggers_unlock_and_cancel() {
        let _serial = headless_serial();
        let mut cx = TestAppContext::single();
        let state = Arc::new(Mutex::new(LaunchPromptState {
            kind: LaunchPromptKind::WaitingUnlock,
            title: "正在打开 小紅書".to_owned(),
            subtitle: "Xiaomi 16".to_owned(),
            detail: "手机处于锁屏状态，请解锁手机或点击下方按钮在手机上完成跨端解锁绑定".to_owned(),
            can_trust_action: true,
            bound: false,
        }));
        let trust_called = Arc::new(AtomicBool::new(false));
        let cancel_called = Arc::new(AtomicBool::new(false));
        let trust_flag = Arc::clone(&trust_called);
        let cancel_flag = Arc::clone(&cancel_called);

        let (view, _) = cx.add_window_view(move |_, _| {
            let trust_flag = Arc::clone(&trust_flag);
            let cancel_flag = Arc::clone(&cancel_flag);
            AppLaunchPromptView::new(
                Arc::clone(&state),
                Some(Rc::new(move |bound| {
                    assert!(!bound);
                    trust_flag.store(true, Ordering::SeqCst);
                })),
                Some(Rc::new(move |_| {
                    cancel_flag.store(true, Ordering::SeqCst);
                })),
            )
        });
        let handle = cx.update(|app| app.windows().into_iter().next().expect("window"));
        let mut vcx = VisualTestContext::from_window(handle, &cx);
        vcx.simulate_resize(gpui::size(px(PROMPT_WIDTH), px(PROMPT_HEIGHT)));
        vcx.update(|window, app| {
            view.update(app, |_, cx| cx.notify());
            let _ = window.draw(app);
        });

        let root = vcx
            .debug_bounds("launch-prompt-root")
            .expect("launch prompt root must paint");
        let trust_btn = vcx
            .debug_bounds("launch-prompt-trust-action")
            .expect("trust action button must be visible when locked");
        let dismiss_btn = vcx
            .debug_bounds("launch-prompt-dismiss")
            .expect("dismiss button must be visible");
        assert!(root.contains(&trust_btn.center()));
        assert!(root.contains(&dismiss_btn.center()));

        vcx.simulate_click(trust_btn.center(), Modifiers::none());
        vcx.update(|window, app| {
            let _ = window.draw(app);
        });
        assert!(trust_called.load(Ordering::SeqCst));
        assert!(
            vcx.debug_bounds("launch-prompt-trust-action").is_none(),
            "trust button hides while authenticating"
        );

        let dismiss_btn = vcx
            .debug_bounds("launch-prompt-dismiss")
            .expect("dismiss button remains visible");
        vcx.simulate_click(dismiss_btn.center(), Modifiers::none());
        assert!(cancel_called.load(Ordering::SeqCst));
    }
}
