//! Windows mirror controls. Native video is always confined to the canvas.
use super::*;
use crate::ui::{Icon, Palette};

pub(super) const RAIL: f32 = 48.;

struct Hint {
    text: SharedString,
    bounds: Option<Rc<Cell<Option<Bounds<Pixels>>>>>,
}

impl Render for Hint {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let p = ui::palette(window.appearance());
        let slot = self.bounds.clone();
        div()
            .debug_selector(|| "mirror-tooltip".into())
            .relative()
            .rounded(px(5.))
            .border_1()
            .border_color(argb(p.control_stroke))
            .bg(argb(p.bg_tertiary))
            .px(px(9.))
            .py(px(5.))
            .text_size(px(12.))
            .text_color(argb(p.text))
            .child(self.text.clone())
            .child(
                canvas(
                    move |bounds, _, _| {
                        if let Some(slot) = slot {
                            slot.set(Some(bounds));
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0()
                .size_full(),
            )
    }
}

fn control(
    id: &'static str,
    icon: Icon,
    tip: impl Into<SharedString>,
    selected: bool,
    p: &Palette,
    click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> gpui::AnyElement {
    let tip = tip.into();
    let (fill, hover, pressed, ink) = if selected {
        (
            p.accent_tint(0x20),
            p.accent_tint(0x30),
            p.accent_tint(0x40),
            p.accent_text,
        )
    } else {
        (0, p.subtle_hover, p.subtle_pressed, p.text)
    };
    let navigation = matches!(icon, Icon::Back | Icon::Home | Icon::Recents);
    div()
        .id(id)
        .debug_selector(move || id.into())
        .size(px(if navigation { 40. } else { 36. }))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(6.))
        .cursor_pointer()
        .bg(argb(fill))
        .hover(move |s| s.bg(argb(hover)))
        .active(move |s| s.bg(argb(pressed)))
        .child(ui::icon(
            icon,
            if navigation { 22. } else { 20. },
            ink,
            false,
        ))
        .tooltip(move |window, cx| {
            let bounds = window
                .root::<MirrorView>()
                .flatten()
                .map(|view| view.read(cx).tooltip_bounds.clone());
            cx.new(|_| Hint {
                text: tip.clone(),
                bounds,
            })
            .into()
        })
        .on_click(click)
        .into_any_element()
}

impl MirrorView {
    pub(super) fn show_volume(&mut self, cx: &Context<Self>) {
        self.sound_until = Some(cx.background_executor().now() + Duration::from_secs(2));
    }

    fn sound_button(&self, p: &Palette, cx: &Context<Self>) -> gpui::AnyElement {
        let muted = self.volume.gain() == 0.;
        div()
            .id("mirror-sound-wheel")
            .flex_shrink_0()
            .on_scroll(cx.listener(Self::volume_wheel))
            .child(control(
                "mirror-vol-toggle",
                if muted { Icon::Muted } else { Icon::Speaker },
                format!(
                    "投屏音量 {}% · 滚轮调节",
                    crate::settings::mirror_volume_percent(self.volume.gain())
                ),
                self.sound_until.is_some(),
                p,
                cx.listener(|this, _, _, cx| {
                    if this.sound_until.take().is_none() {
                        this.show_volume(cx);
                    }
                    cx.notify();
                }),
            ))
            .into_any_element()
    }

    fn volume_wheel(&mut self, e: &gpui::ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        let step = match e.delta {
            ScrollDelta::Lines(lines) => lines.y * 0.02,
            ScrollDelta::Pixels(pixels) => f32::from(pixels.y) / 900.,
        };
        self.apply_volume(self.volume.gain() + step);
        self.show_volume(cx);
        cx.stop_propagation();
        cx.notify();
    }

    fn set_gain_at(&mut self, x: Pixels, cx: &mut Context<Self>) {
        if let Some(track) = self.sound_track.get() {
            let t =
                (f32::from(x - track.left()) / f32::from(track.size.width).max(1.)).clamp(0., 1.);
            self.apply_volume((t * 100.).round() / 100.);
            cx.notify();
        }
    }

    // Use the dock's reserved space. Neither the slider nor a popup should
    // overlap the native video window or change the phone's touch transform.
    fn volume_bar(&self, p: &Palette, cx: &Context<Self>) -> gpui::AnyElement {
        let level = self.volume.gain();
        let muted = level == 0.;
        let track = self.sound_track.clone();
        let slider = div()
            .id("mirror-slider")
            .debug_selector(|| "mirror-slider".into())
            .relative()
            .flex_1()
            .min_w(px(40.))
            .h(px(34.))
            .flex()
            .items_center()
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &gpui::MouseDownEvent, _, cx| {
                    this.sound_drag = true;
                    this.set_gain_at(event.position.x, cx);
                }),
            )
            .on_mouse_move(cx.listener(|this, event: &gpui::MouseMoveEvent, _, cx| {
                if this.sound_drag && event.pressed_button == Some(MouseButton::Left) {
                    this.set_gain_at(event.position.x, cx);
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.sound_drag {
                        this.sound_drag = false;
                        this.show_volume(cx);
                    }
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, event: &gpui::MouseUpEvent, _, cx| {
                    if this.sound_drag {
                        this.set_gain_at(event.position.x, cx);
                        this.show_volume(cx);
                    }
                    this.sound_drag = false;
                }),
            )
            .child(
                canvas(move |bounds, _, _| track.set(Some(bounds)), |_, _, _, _| {})
                    .absolute()
                    .size_full(),
            )
            .child(
                div()
                    .w_full()
                    .h(px(4.))
                    .rounded(px(2.))
                    .bg(argb(p.control_strong_fill))
                    .child(
                        div()
                            .w(gpui::relative(level))
                            .h_full()
                            .rounded(px(2.))
                            .bg(argb(p.accent)),
                    ),
            )
            .child(
                div()
                    .absolute()
                    .left(gpui::relative(level))
                    .ml(-px(8.))
                    .size(px(16.))
                    .rounded_full()
                    .bg(argb(p.accent))
                    .border_2()
                    .border_color(argb(p.bg_tertiary)),
            );
        div()
            .id("mirror-volume")
            .debug_selector(|| "mirror-volume".into())
            .w_full()
            .h(px(MIRROR_CHROME_H))
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap(px(12.))
            .pl(px(8.))
            .pr(px(if self.config.is_app_window { 8. } else { 6. }))
            .bg(argb(p.bg_tertiary))
            .border_t_1()
            .border_color(argb(p.divider))
            .on_scroll(cx.listener(Self::volume_wheel))
            .child(control(
                "mirror-mute-btn",
                if muted { Icon::Muted } else { Icon::Speaker },
                if muted { "取消静音" } else { "静音" },
                muted,
                p,
                cx.listener(|this, _, _, cx| this.toggle_mute(cx)),
            ))
            .child(slider)
            .child(
                div()
                    .w(px(40.))
                    .text_right()
                    .text_size(px(12.))
                    .text_color(argb(p.text))
                    .child(format!(
                        "{}%",
                        crate::settings::mirror_volume_percent(level)
                    )),
            )
            .child(control(
                "mirror-volume-close",
                Icon::Dismiss,
                "关闭音量",
                false,
                p,
                cx.listener(|this, _, _, cx| {
                    this.sound_until = None;
                    cx.notify();
                }),
            ))
            .children((!self.config.is_app_window).then(|| self.rail_toggle(p, cx)))
            .into_any_element()
    }

    fn pin_button(&self, p: &Palette, cx: &Context<Self>) -> gpui::AnyElement {
        control(
            "mirror-pin",
            Icon::Pin,
            if self.pinned {
                "取消置顶"
            } else {
                "窗口置顶"
            },
            self.pinned,
            p,
            cx.listener(|this, _, window, cx| this.toggle_pin(window, cx)),
        )
    }

    fn rail_toggle(&self, p: &Palette, cx: &Context<Self>) -> gpui::AnyElement {
        control(
            "mirror-rail-toggle",
            Icon::Panel,
            if self.rail_hidden {
                "展开工具栏"
            } else {
                "收起工具栏"
            },
            false,
            p,
            cx.listener(|this, _, window, cx| this.toggle_rail(window, cx)),
        )
    }

    pub(super) fn rail(&self, p: &Palette, cx: &Context<Self>) -> gpui::AnyElement {
        div()
            .id("mirror-rail")
            .w(px(RAIL))
            .h_full()
            .pt(px(8.))
            .pb(px(5.))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .items_center()
            .bg(argb(p.bg_tertiary))
            .debug_selector(|| "mirror-rail".into())
            .gap(px(6.))
            .overflow_y_scroll()
            .border_l_1()
            .border_color(argb(p.divider))
            .child(self.pin_button(p, cx))
            .child(self.sound_button(p, cx))
            .children(self.trust.locked.then(|| {
                control(
                    "mirror-lock",
                    Icon::Lock,
                    "跨设备解锁",
                    !self.trust_dismissed,
                    p,
                    cx.listener(|this, _, _, cx| {
                        this.trust_dismissed = !this.trust_dismissed;
                        cx.notify();
                    }),
                )
            }))
            .into_any_element()
    }

    pub(super) fn dock(&self, p: &Palette, cx: &Context<Self>) -> gpui::AnyElement {
        if self.sound_until.is_some() {
            return self.volume_bar(p, cx);
        }
        let app = self.config.is_app_window;
        let mut buttons = vec![control(
            "mirror-nav-back",
            Icon::Back,
            "返回  ·  右键",
            false,
            p,
            cx.listener(|this, _, _, _| this.send_nav_button(CommandType::Back)),
        )];
        if app {
            let next = match self.config.display_scale {
                AppDisplayScale::Native => AppDisplayScale::Tablet,
                AppDisplayScale::Tablet => AppDisplayScale::Compact,
                AppDisplayScale::Compact => AppDisplayScale::HighRes,
                AppDisplayScale::HighRes => AppDisplayScale::Native,
            };
            buttons.push(ui::button(
                "mirror-density",
                &format!("密度 {}", scale_label(self.config.display_scale)),
                ui::ButtonVariant::Standard,
                p,
                cx.listener(move |this, _, _, cx| this.apply_display_scale(next, cx)),
            ));
            buttons.push(self.sound_button(p, cx));
            if let Some(show_main) = self.config.on_show_main.clone() {
                buttons.push(control(
                    "mirror-show-main",
                    Icon::Cast,
                    "查看投屏",
                    false,
                    p,
                    cx.listener(move |_, _, _, _| show_main()),
                ));
            }
            buttons.push(self.pin_button(p, cx));
        } else {
            buttons.push(control(
                "mirror-nav-home",
                Icon::Home,
                "主页",
                false,
                p,
                cx.listener(|this, _, _, _| this.send_nav_button(CommandType::Home)),
            ));
            buttons.push(control(
                "mirror-nav-menu",
                Icon::Recents,
                "多任务",
                false,
                p,
                cx.listener(|this, _, _, _| this.send_nav_button(CommandType::Menu)),
            ));
        }
        div()
            .debug_selector(|| "mirror-dock".into())
            .relative()
            .w_full()
            .h(px(MIRROR_CHROME_H))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(argb(p.bg_tertiary))
            .border_t_1()
            .border_color(argb(p.divider))
            .child(
                div()
                    .debug_selector(|| "mirror-nav-bar".into())
                    .flex()
                    .items_center()
                    .gap(px(if app { 4. } else { 20. }))
                    .children(buttons),
            )
            .children((!app).then(|| {
                div()
                    .absolute()
                    .right(px(6.))
                    .child(self.rail_toggle(p, cx))
            }))
            .into_any_element()
    }
}
