//! Internal WinUI-flavoured component kit for the GPUI shell.
//!
//! One palette for both appearances, the Fluent 2 type ramp, and the small
//! reusable control set (titlebar strip, buttons, navigation tabs, cards,
//! InfoBar, status bar) so the panel and any future windows share exactly one
//! implementation. The flyout uses a vertical navigation rail and a shared content width.

use std::time::Duration;

use gpui::{
    Animation, AnimationExt, App, ClickEvent, FontWeight, InteractiveElement, IntoElement,
    ParentElement, SharedString, StatefulInteractiveElement, Styled, Window, WindowAppearance, div,
    ease_out_quint, px, radians, rgb, rgba,
};

/// Renders a WinUI `#AARRGGBB` colour value.
///
/// WinUI theme resources write alpha first; gpui's `rgba` reads alpha *last*
/// (`0xRRGGBBAA`). Passing the tokens straight through turned
/// `ControlFillColorDefault #B3FFFFFF` into opaque cyan and
/// `TextFillColorPrimary #FF19253A` into fully transparent, which is exactly
/// how the panel lost its text. Every token in [`Palette`] goes through here.
/// Plain `#RRGGBB` literals must use [`opaque`] instead: `argb(0xffffff)`
/// reads as alpha 0, which is how the logo glyph, the stop button label and
/// the login QR code all once turned invisible.
pub fn argb(argb: u32) -> gpui::Rgba {
    rgba(argb.rotate_left(8))
}

/// Renders an opaque `#RRGGBB` literal (alpha forced to 1).
pub fn opaque(literal: u32) -> gpui::Rgba {
    rgb(literal)
}

/// One rung of the Fluent 2 type ramp.
#[derive(Debug, Clone, Copy)]
pub struct TextStyle {
    /// Font size in DIPs.
    pub size: f32,
    /// Line height in DIPs.
    pub line: f32,
    /// Font weight.
    pub weight: FontWeight,
}

/// `CaptionTextBlockStyle`: 12/16 Regular.
pub const CAPTION: TextStyle = TextStyle {
    size: 12.0,
    line: 16.0,
    weight: FontWeight::NORMAL,
};
/// `BodyTextBlockStyle`: 14/20 Regular.
pub const BODY: TextStyle = TextStyle {
    size: 14.0,
    line: 20.0,
    weight: FontWeight::NORMAL,
};
/// `BodyStrongTextBlockStyle`: 14/20 SemiBold.
pub const BODY_STRONG: TextStyle = TextStyle {
    size: 14.0,
    line: 20.0,
    weight: FontWeight::SEMIBOLD,
};
/// The device name and caption together fit the 40px logo height.
const DEVICE_TITLE: TextStyle = TextStyle {
    size: 16.0,
    line: 22.0,
    weight: FontWeight::SEMIBOLD,
};
/// `SubtitleTextBlockStyle`: 20/28 SemiLight.
pub const SUBTITLE: TextStyle = TextStyle {
    size: 20.0,
    line: 28.0,
    weight: FontWeight(350.0),
};

/// An empty text run styled with one rung of the type ramp.
pub(crate) fn text(style: TextStyle) -> gpui::Div {
    div()
        .text_size(px(style.size))
        .line_height(px(style.line))
        .font_weight(style.weight)
}

/// Title and supporting text for a compact, flexible row.
pub(crate) fn label_pair(title: &str, detail: &str, p: &Palette) -> gpui::Div {
    div()
        .flex_1()
        .min_w(px(0.))
        .flex()
        .flex_col()
        .gap(px(2.))
        .child(
            text(BODY_STRONG)
                .text_color(argb(p.text))
                .child(title.to_owned()),
        )
        .child(
            text(CAPTION)
                .text_color(argb(p.text_secondary))
                .child(detail.to_owned()),
        )
}

/// One colour scheme for every surface the panel paints.
///
/// Based on WinUI 3 theme resources with lighter card outlines and distinct
/// pointer states. Colours are stored as `0xAARRGGBB` and rendered through `argb`,
/// because most of them are semi-transparent overlays on the window
/// background.
///
/// The accent is Windows 11's default blue ramp; Fluent fills with Dark1 in
/// the light theme and Light2 in the dark one, with hover and pressed as the
/// same colour at 0.9 and 0.8 opacity (`AccentFillColorSecondary` /
/// `Tertiary` are defined exactly that way).
#[allow(dead_code)]
#[derive(Debug, Clone, Copy)]
pub struct Palette {
    /// `SolidBackgroundFillColorBase` — the window background.
    pub bg: u32,
    /// `SolidBackgroundFillColorSecondary` — a slightly recessed band.
    pub bg_secondary: u32,
    /// `SolidBackgroundFillColorTertiary` — the most raised solid background.
    pub bg_tertiary: u32,
    /// `LayerFillColorDefault` — a card or flyout surface over the background.
    pub layer: u32,
    /// `LayerFillColorAlt` — the alternate (nearly transparent) layer.
    pub layer_alt: u32,
    /// `CardStrokeColorDefault` — a card's outline.
    pub card_stroke: u32,
    /// `DividerStrokeColorDefault` — hairline separators.
    pub divider: u32,
    /// `ControlFillColorDefault` — a control at rest.
    pub control: u32,
    /// `ControlFillColorSecondary` — a control the pointer is over.
    pub control_hover: u32,
    /// `ControlFillColorTertiary` — a control being pressed.
    pub control_pressed: u32,
    /// `ControlFillColorDisabled`.
    pub control_disabled: u32,
    /// `ControlAltFillColorSecondary` — an empty checkbox / switch at rest.
    pub control_alt: u32,
    /// `ControlAltFillColorTertiary` — an empty checkbox under the pointer.
    pub control_alt_hover: u32,
    /// `ControlAltFillColorQuarternary` — an empty checkbox being pressed.
    pub control_alt_pressed: u32,
    /// `ControlStrokeColorDefault` — a control's outline at rest.
    pub control_stroke: u32,
    /// `ControlStrongStrokeColorDefault` — an empty checkbox / unfocused field.
    pub control_strong_stroke: u32,
    /// `ControlStrongFillColorDefault` — the scrollbar thumb fill.
    pub control_strong_fill: u32,
    /// `SubtleFillColorSecondary` — an icon button / hyperlink under the pointer.
    pub subtle_hover: u32,
    /// `SubtleFillColorTertiary` — an icon button being pressed.
    pub subtle_pressed: u32,
    /// `TextFillColorPrimary`.
    pub text: u32,
    /// `TextFillColorSecondary` — captions and secondary text.
    pub text_secondary: u32,
    /// `TextFillColorTertiary` — placeholders and the most de-emphasised text.
    pub text_tertiary: u32,
    /// `TextFillColorDisabled`.
    pub text_disabled: u32,
    /// `AccentFillColorDefault` — the accent fill at rest.
    pub accent: u32,
    /// `AccentFillColorSecondary` / `Hover` — accent at 0.9 opacity.
    pub accent_hover: u32,
    /// `AccentFillColorTertiary` / `Pressed` — accent at 0.8 opacity.
    pub accent_pressed: u32,
    /// `AccentTextFillColorPrimary` — accent *text* such as a hyperlink.
    pub accent_text: u32,
    /// `AccentTextFillColorSecondary` — accent text under the pointer.
    pub accent_text_hover: u32,
    /// `AccentTextFillColorTertiary` — accent text being pressed.
    pub accent_text_pressed: u32,
    /// `TextOnAccentFillColorPrimary` — text on an accent fill.
    pub on_accent: u32,
    /// `SystemFillColorSuccess`.
    pub success: u32,
    /// `SystemFillColorCritical`.
    pub critical: u32,
    /// `SystemFillColorCaution`.
    pub caution: u32,
    /// `SystemFillColorAttention` — the accent in its status role.
    pub attention: u32,
    /// `SystemFillColorSuccessBackground` — tint behind a success badge / InfoBar.
    pub success_bg: u32,
    /// `SystemFillColorCriticalBackground`.
    pub critical_bg: u32,
    /// `SystemFillColorCautionBackground`.
    pub caution_bg: u32,
    /// `SystemFillColorAttentionBackground`.
    pub attention_bg: u32,
    /// `FocusStrokeColorOuter` — the outer ring of a focused control.
    pub focus_outer: u32,
    /// `FocusStrokeColorInner` — the inner ring of a focused control.
    pub focus_inner: u32,
}

/// Dark surfaces and controls.
const DARK: Palette = Palette {
    bg: 0xFF202020,
    bg_secondary: 0xFF1C1C1C,
    bg_tertiary: 0xFF282828,
    layer: 0x0DFFFFFF,
    layer_alt: 0x0DFFFFFF,
    card_stroke: 0x10000000,
    divider: 0x15FFFFFF,
    control: 0x0FFFFFFF,
    control_hover: 0x1AFFFFFF,
    control_pressed: 0x23FFFFFF,
    control_disabled: 0x0BFFFFFF,
    control_alt: 0xFF313D50,
    control_alt_hover: 0x0BFFFFFF,
    control_alt_pressed: 0x12FFFFFF,
    control_stroke: 0x12FFFFFF,
    control_strong_stroke: 0x8BFFFFFF,
    control_strong_fill: 0x8BFFFFFF,
    subtle_hover: 0x12FFFFFF,
    subtle_pressed: 0x1DFFFFFF,
    text: 0xFFFFFFFF,
    text_secondary: 0xC5FFFFFF,
    text_tertiary: 0x87FFFFFF,
    text_disabled: 0x5DFFFFFF,
    accent: 0xFF60CDFF,
    accent_hover: 0xE660CDFF,
    accent_pressed: 0xCC60CDFF,
    accent_text: 0xFF80DDFF,
    accent_text_hover: 0xFF60CDFF,
    accent_text_pressed: 0xFF60CDFF,
    on_accent: 0xFF000000,
    success: 0xFF61DEAF,
    critical: 0xFFFF99A4,
    caution: 0xFFFCE100,
    attention: 0xFF60CDFF,
    success_bg: 0xFF163E37,
    critical_bg: 0xFF442726,
    caution_bg: 0xFF433519,
    attention_bg: 0xFF243D59,
    focus_outer: 0xFFFFFFFF,
    focus_inner: 0xB3000000,
};

/// Light surfaces and controls.
const LIGHT: Palette = Palette {
    bg: 0xFFF3F3F3,
    bg_secondary: 0xFFEEEEEE,
    bg_tertiary: 0xFFF9F9F9,
    layer: 0xCCFFFFFF,
    layer_alt: 0xFFFFFFFF,
    card_stroke: 0x0A000000,
    divider: 0x0F000000,
    control: 0xB3FFFFFF,
    control_hover: 0x0A000000,
    control_pressed: 0x14000000,
    control_disabled: 0x4DF9F9F9,
    control_alt: 0x06000000,
    control_alt_hover: 0x0F000000,
    control_alt_pressed: 0x18000000,
    control_stroke: 0xFFD8E0EB,
    control_strong_stroke: 0x72000000,
    control_strong_fill: 0x72000000,
    subtle_hover: 0x0B000000,
    subtle_pressed: 0x14000000,
    text: 0xE4000000,
    text_secondary: 0x9E000000,
    text_tertiary: 0x72000000,
    text_disabled: 0x5C000000,
    accent: 0xFF2563DB,
    accent_hover: 0xE62563DB,
    accent_pressed: 0xCC2563DB,
    accent_text: 0xFF2059C8,
    accent_text_hover: 0xFF001A68,
    accent_text_pressed: 0xFF2563DB,
    on_accent: 0xFFFFFFFF,
    success: 0xFF087654,
    critical: 0xFFC42B1C,
    caution: 0xFF9D5D00,
    attention: 0xFF2563DB,
    success_bg: 0xFFDEF7EB,
    critical_bg: 0xFFFDE7E9,
    caution_bg: 0xFFFFF4CE,
    attention_bg: 0xFFE6EFFF,
    focus_outer: 0xFF19253A,
    focus_inner: 0xB3FFFFFF,
};

impl Palette {
    /// Accent fill at the requested opacity, shared by drag targets and badges.
    pub(crate) const fn accent_tint(&self, alpha: u8) -> u32 {
        (self.accent & 0x00FF_FFFF) | ((alpha as u32) << 24)
    }
}

/// Picks the palette for the current window appearance.
#[must_use]
pub fn palette(appearance: WindowAppearance) -> &'static Palette {
    match appearance {
        WindowAppearance::Dark | WindowAppearance::VibrantDark => &DARK,
        _ => &LIGHT,
    }
}

/// Titlebar height in DIPs (standard Win11 caption strip).
pub const TITLEBAR_H: f32 = 32.0;
/// Caption button width in DIPs.
pub const CAPTION_W: f32 = 46.0;
/// Panel design width in DIPs (used for titlebar hit tests).
pub const PANEL_W: f32 = 576.0;
/// Panel design height in DIPs.
pub const PANEL_H: f32 = 640.0;
/// Height of the bottom status bar.
pub const STATUS_BAR_H: f32 = 36.0;
/// Shorter work areas keep a margin above the tray and scroll the page body.
pub const PANEL_MIN_H: f32 = 480.;
pub fn panel_height(work_area: f32) -> f32 {
    (work_area - 24.).floor().clamp(PANEL_MIN_H, PANEL_H)
}
/// Horizontal padding shared by page content and fixed toolbars.
pub const PAGE_PAD: f32 = 18.0;

/// Asset path for the embedded brand mark PNG.
pub const BRAND_LOGO_PATH: &str = "brand/logo.png";

/// Image source for the embedded brand mark.
///
/// Constructed as `Resource::Embedded` explicitly: `gpui::ImageSource::from(&str)`
/// treats any string accepted by `http::Uri::from_str` — including relative paths
/// like `"brand/logo.png"` — as `Resource::Uri` and tries to fetch it over HTTP,
/// which silently leaves the logo blank.
fn brand_logo_source() -> gpui::ImageSource {
    gpui::ImageSource::Resource(gpui::Resource::Embedded(SharedString::from(
        BRAND_LOGO_PATH,
    )))
}

/// The brand mark: the same orange squircle with the bidirectional transfer
/// arrows that `scripts/generate-app-icon.swift` draws for macOS, rendered
/// from `assets/logo.png` (see `scripts/generate-windows-icon.py`).
pub fn brand_logo(key: &'static str, size: f32) -> gpui::AnyElement {
    // A div carries the box and the test selector: an `img` whose asset has
    // not loaded yet never reaches the prepaint step that records selectors.
    // `key` tells the header logo from the one on the About card in tests.
    div()
        .debug_selector(move || key.into())
        .w(px(size))
        .h(px(size))
        .flex_shrink_0()
        .child(
            gpui::img(brand_logo_source())
                .w_full()
                .h_full()
                .into_any_element(),
        )
        .into_any_element()
}

/// The shared titlebar strip: drag zone + close window control.
///
/// Window control areas are declared on the divs so gpui reports them
/// through WM_NCHITTEST and the OS handles dragging/closing natively.
/// `close_hovered` is state driven through `on_close_hover`: gpui hover
/// refinements do not cascade colour into child text runs, so the white
/// glyph on the red hover background has to come from render state.
pub fn titlebar(
    status: &str,
    running: bool,
    p: &Palette,
    close_hovered: bool,
    on_close_hover: impl Fn(&bool, &mut Window, &mut App) + 'static,
    on_close: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> gpui::AnyElement {
    let dot = if running { p.success } else { p.text_secondary };
    let glyph = if close_hovered {
        p.text
    } else {
        p.text_secondary
    };
    div()
        .h(px(TITLEBAR_H))
        .flex_shrink_0()
        .bg(argb(p.layer))
        .flex()
        .flex_row()
        .child(
            div()
                .window_control_area(gpui::WindowControlArea::Drag)
                .flex_1()
                .h_full()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.))
                .pl(px(PAGE_PAD))
                .child(div().w(px(8.)).h(px(8.)).rounded_full().bg(argb(dot)))
                .child(
                    div()
                        .text_size(px(CAPTION.size))
                        .line_height(px(CAPTION.line))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("MiConnectLite"),
                )
                .child(
                    text(CAPTION)
                        .text_color(argb(p.text_secondary))
                        .child(status.to_owned()),
                ),
        )
        .child(
            // Win11 caption close: no backdrop while idle, the glyph alone
            // brightens under the pointer.
            div()
                .id("caption-close")
                .debug_selector(|| "caption-close".into())
                .window_control_area(gpui::WindowControlArea::Close)
                .w(px(CAPTION_W))
                .h_full()
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .on_hover(on_close_hover)
                // Fallback for the OS path: if the caption hit-test delivers
                // the press as a client click, this still dismisses the panel
                // (both paths end in `request_close`, which is guarded).
                .on_click(on_close)
                .child(icon(Icon::Dismiss, 12.0, glyph, false)),
        )
        .into_any_element()
}

/// Colour of a log line's level tag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogLevel {
    /// Routine progress.
    Info,
    /// A transfer or login completed.
    Success,
    /// Something the user should notice.
    Warn,
    /// A failure.
    Error,
}

impl LogLevel {
    /// Short tag rendered before the message.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Info => "信息",
            Self::Success => "完成",
            Self::Warn => "注意",
            Self::Error => "错误",
        }
    }

    /// Pill background for this level.
    fn pill_bg(self, p: &Palette) -> u32 {
        match self {
            Self::Info => p.control,
            Self::Success => p.success_bg,
            Self::Warn => p.caution_bg,
            Self::Error => p.critical_bg,
        }
    }

    /// Pill text colour for this level.
    fn pill_fg(self, p: &Palette) -> u32 {
        match self {
            Self::Info => p.text_secondary,
            Self::Success => p.success,
            Self::Warn => p.caution,
            Self::Error => p.critical,
        }
    }
}

/// One log row: a small coloured level pill followed by the message.
///
/// The row centres vertically so the pill and the message text share one
/// baseline regardless of the pill's padding.
pub fn log_row(level: LogLevel, message: &str, p: &Palette) -> gpui::AnyElement {
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.))
        .child(
            div()
                .flex_shrink_0()
                .px(px(5.))
                .py(px(1.))
                .rounded(px(3.))
                .bg(argb(level.pill_bg(p)))
                .child(
                    div()
                        .text_size(px(11.))
                        .line_height(px(16.))
                        .text_color(argb(level.pill_fg(p)))
                        .child(level.label()),
                ),
        )
        .child(
            text(CAPTION)
                .flex_1()
                .text_color(argb(p.text_secondary))
                .child(message.to_owned()),
        )
        .into_any_element()
}

/// A numbered, guided step list (e.g. the login instructions).
pub fn step_list(steps: &[&str], p: &Palette) -> gpui::AnyElement {
    let items: Vec<gpui::AnyElement> = steps
        .iter()
        .enumerate()
        .map(|(i, text_str)| {
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.))
                .child(
                    div()
                        .size(px(20.))
                        .flex_shrink_0()
                        .rounded_full()
                        .bg(argb(p.accent_tint(0x18)))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_color(argb(p.accent_text))
                        .text_size(px(CAPTION.size))
                        .font_weight(FontWeight::SEMIBOLD)
                        .line_height(px(16.))
                        .child((i + 1).to_string()),
                )
                .child(
                    text(BODY)
                        .text_color(argb(p.text))
                        .child((*text_str).to_owned()),
                )
                .into_any_element()
        })
        .collect();
    div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .children(items)
        .into_any_element()
}

/// Win11 `ToggleSwitch` metrics from `ToggleSwitch_themeresources.xaml`:
/// a 40x20 track with a 10px radius; a knob 12x12 at rest, 14x14 under the
/// pointer and 17x14 while pressed (the hover/pressed storyboards on
/// `SwitchKnobOn`/`SwitchKnobOff`, `ControlFasterAnimationDuration` =
/// 167ms), always 3px in from its active edge. Off is
/// `ControlAltFillColorSecondary` with a `ControlStrongStrokeColorDefault`
/// hairline, on is `AccentFillColorDefault` with none; both step to the
/// hover/pressed fills of the same family. The knob follows the same rule:
/// `TextFillColorSecondary` off, `TextOnAccentFillColorPrimary` on.
const SWITCH_W: f32 = 40.0;
const SWITCH_H: f32 = 20.0;
const SWITCH_KNOB: f32 = 12.0;
const SWITCH_KNOB_HOVER: f32 = 14.0;
const SWITCH_KNOB_PRESSED: f32 = 17.0;
const SWITCH_KNOB_INSET: f32 = 3.0;
const SWITCH_ANIM_MS: u64 = 167;

/// The state a switch frame is painted for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SwitchVisual {
    /// Toggled on.
    pub on: bool,
    /// The pointer is over the row.
    pub hovered: bool,
    /// The switch is being pressed.
    pub pressed: bool,
}

/// A transition the knob and fills should play: they start at `from` and end
/// at the current state. `gen` identifies the transition, so the animation
/// runs while the state changes and rests at its target afterwards.
#[derive(Debug, Clone, Copy)]
pub struct SwitchTransition {
    /// Changes whenever the visual state changes.
    pub epoch: u32,
    /// The state the animation starts from.
    pub from: SwitchVisual,
}

/// What the switch's parts do.
pub struct SwitchHandlers {
    /// Pressed the row: toggles.
    pub click: ClickHandler,
    /// Pointer entered or left the row.
    pub hover: HoverHandler,
    /// Pressed the switch (the knob stretches).
    pub press: MouseDownHandler,
    /// Released over the switch.
    pub release: MouseUpHandler,
    /// Released outside the switch.
    pub release_out: MouseUpHandler,
}

/// Knob geometry for a state: `(left, top, width, height)` in track pixels.
fn switch_knob(v: SwitchVisual) -> (f32, f32, f32, f32) {
    let (w, h) = if v.pressed {
        (SWITCH_KNOB_PRESSED, SWITCH_KNOB_HOVER)
    } else if v.hovered {
        (SWITCH_KNOB_HOVER, SWITCH_KNOB_HOVER)
    } else {
        (SWITCH_KNOB, SWITCH_KNOB)
    };
    // Anchored to the active edge: 3px from the left when off, 3px from the
    // right when on, so growing the knob keeps that gap and eats into the
    // middle — the WinUI storyboards move the margins to the same effect.
    let left = if v.on {
        SWITCH_W - SWITCH_KNOB_INSET - w
    } else {
        SWITCH_KNOB_INSET
    };
    (left, (SWITCH_H - h) / 2.0, w, h)
}

/// Track fill for a state.
fn switch_track(v: SwitchVisual, p: &Palette) -> u32 {
    match (v.on, v.pressed, v.hovered) {
        (true, true, _) => p.accent_pressed,
        (true, false, true) => p.accent_hover,
        (true, false, false) => p.accent,
        (false, true, _) => p.control_alt_pressed,
        (false, false, true) => p.control_alt_hover,
        (false, false, false) => p.control_alt,
    }
}

/// A settings-style row with a Win11 toggle switch on the right.
///
/// The whole row is the click target, so the pointer over the row is the
/// switch's hover state. The knob is a circle at rest, grows to 14px on
/// hover and stretches to 17x14 while pressed, sliding between the two ends
/// over 167ms; the track fill steps through the Fluent hover/pressed tokens.
pub fn switch_row(
    id: &'static str,
    title: &str,
    subtitle: &str,
    visual: SwitchVisual,
    transition: Option<SwitchTransition>,
    p: &Palette,
    handlers: SwitchHandlers,
) -> gpui::AnyElement {
    let SwitchHandlers {
        click,
        hover,
        press,
        release,
        release_out,
    } = handlers;
    let (kl, kt, kw, kh) = switch_knob(visual);
    let knob = div()
        .id(SharedString::from(format!("{id}-knob")))
        .debug_selector(move || format!("{id}-knob"))
        .absolute()
        .left(px(kl))
        .top(px(kt))
        .w(px(kw))
        .h(px(kh))
        .rounded(px(kh / 2.0))
        .bg(argb(if visual.on {
            p.on_accent
        } else {
            p.text_secondary
        }));
    let knob: gpui::AnyElement = match transition {
        None => knob.into_any_element(),
        Some(t) => {
            let (fl, ft, fw, fh) = switch_knob(t.from);
            knob.with_animation(
                (
                    "switch-knob",
                    stable_hash(id).wrapping_mul(7) ^ t.epoch as usize,
                ),
                Animation::new(Duration::from_millis(SWITCH_ANIM_MS)).with_easing(ease_out_quint()),
                move |el, delta| {
                    let h = fh + (kh - fh) * delta;
                    el.left(px(fl + (kl - fl) * delta))
                        .top(px(ft + (kt - ft) * delta))
                        .w(px(fw + (kw - fw) * delta))
                        .h(px(h))
                        .rounded(px(h / 2.0))
                },
            )
            .into_any_element()
        }
    };
    div()
        .id(id)
        .debug_selector(move || id.into())
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(12.))
        .min_h(px(32.))
        .cursor_pointer()
        .on_hover(hover)
        .on_click(click)
        .child(label_pair(title, subtitle, p))
        .child(
            // No border on the track: the off-state hairline is an absolute
            // overlay so the track is exactly 40x20 and the knob's
            // coordinates are track coordinates, not content-box ones.
            div()
                .id(SharedString::from(format!("{id}-track")))
                .debug_selector(move || format!("{id}-track"))
                .relative()
                .w(px(SWITCH_W))
                .h(px(SWITCH_H))
                .flex_shrink_0()
                .rounded(px(SWITCH_H / 2.0))
                .bg(argb(switch_track(visual, p)))
                .on_mouse_down(gpui::MouseButton::Left, press)
                .on_mouse_up(gpui::MouseButton::Left, release)
                .on_mouse_up_out(gpui::MouseButton::Left, release_out)
                .children((!visual.on).then(|| {
                    div()
                        .absolute()
                        .size_full()
                        .rounded(px(SWITCH_H / 2.0))
                        .border_1()
                        .border_color(argb(p.control_strong_stroke))
                        .into_any_element()
                }))
                .child(knob),
        )
        .into_any_element()
}

/// The Win11 button flavours.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ButtonVariant {
    /// `AccentFillColorDefault` — the one recommended action.
    Accent,
    /// `ControlFillColorDefault` with a `ControlStrokeColorDefault` outline.
    Standard,
    /// `SystemFillColorCritical` background — a destructive action.
    Critical,
}

impl ButtonVariant {
    /// `(fill, text, outline)` at rest.
    const fn rest(self, p: &Palette) -> (u32, u32, Option<u32>) {
        match self {
            Self::Accent => (p.accent, p.on_accent, None),
            Self::Standard => (p.control, p.text, Some(p.control_stroke)),
            Self::Critical => (p.critical, p.on_accent, None),
        }
    }

    /// Fill under the pointer.
    const fn hover(self, p: &Palette) -> u32 {
        match self {
            Self::Accent => p.accent_hover,
            Self::Standard => p.control_hover,
            Self::Critical => (p.critical & 0x00FF_FFFF) | (0xE6_u32 << 24),
        }
    }

    /// Fill while pressed.
    const fn pressed(self, p: &Palette) -> u32 {
        match self {
            Self::Accent => p.accent_pressed,
            Self::Standard => p.control_pressed,
            Self::Critical => (p.critical & 0x00FF_FFFF) | (0xCC_u32 << 24),
        }
    }
}

/// Win11 `Button` metrics from `Button_themeresources.xaml`: 32px tall,
/// 11px horizontal padding, 4px corner radius, 14px text on a 20px line.
const BTN_H: f32 = 32.0;
const BTN_RADIUS: f32 = 7.0;

/// A Win11 button sized to its label, so an action beside a text field or
/// in a section header never eats half the row.
pub fn button(
    id: &'static str,
    label: &str,
    variant: ButtonVariant,
    p: &Palette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> gpui::AnyElement {
    let (bg, fg, outline) = variant.rest(p);
    let bg_hover = variant.hover(p);
    let bg_pressed = variant.pressed(p);
    let mut b = div()
        .id(id)
        .debug_selector(move || id.into())
        .h(px(BTN_H))
        .px(px(11.))
        .min_w(px(48.))
        .rounded(px(BTN_RADIUS))
        .bg(argb(bg))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .hover(move |s| s.bg(argb(bg_hover)))
        .active(move |s| s.bg(argb(bg_pressed)))
        .on_click(on_click)
        .child(text(BODY).text_color(argb(fg)).child(label.to_owned()));
    if let Some(outline) = outline {
        b = b.border_1().border_color(argb(outline));
    }
    b.flex_shrink_0().into_any_element()
}

/// Header card: brand, name + status, and the start/stop button.
///
/// The macOS app puts the service identity at the very top of every tab; this
/// is the same block in Fluent clothing: the brand mark, a device
/// name with the live status, a `Caption` detail line, and a real `Button`
/// (Standard while running, Accent while stopped) as the one action.
pub fn status_header(
    title: &str,
    online: bool,
    detail: &str,
    running: bool,
    p: &Palette,
    on_action: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> gpui::AnyElement {
    let (label, variant) = if running {
        ("停止服务", ButtonVariant::Standard)
    } else {
        ("启动服务", ButtonVariant::Accent)
    };
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(12.))
        .child(brand_logo("brand-logo", 40.0))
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
                        .gap(px(8.))
                        .child(
                            text(DEVICE_TITLE)
                                .debug_selector(|| "header-name".into())
                                .min_w(px(0.))
                                .text_ellipsis()
                                .child(title.to_owned()),
                        )
                        .child(
                            text(CAPTION)
                                .debug_selector(|| "header-state".into())
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .gap(px(4.))
                                .text_color(argb(p.text_secondary))
                                .child(div().size(px(7.)).rounded_full().bg(argb(if online {
                                    p.success
                                } else {
                                    p.control_strong_fill
                                })))
                                .child(if online { "在线" } else { "未运行" }),
                        ),
                )
                .child(
                    text(CAPTION)
                        .text_color(argb(p.text_secondary))
                        .text_ellipsis()
                        .child(detail.to_owned()),
                ),
        )
        .child(button("header-action", label, variant, p, on_action))
        .into_any_element()
}

/// Shared geometry for the fixed navigation rail and scrolling workspace.
pub const RAIL_W: f32 = 84.;
pub const RAIL_INSET: f32 = 10.;
pub const NAV_ITEM_H: f32 = 58.;
pub const NAV_STEP: f32 = NAV_ITEM_H + 6.;
pub const NAV_MARK_H: f32 = 24.;
pub const WORKSPACE_W: f32 = PANEL_W - RAIL_W;
pub const HEADER_PAD: f32 = 12.;

fn marker_top(index: u8) -> f32 {
    HEADER_PAD + f32::from(index) * NAV_STEP + (NAV_ITEM_H - NAV_MARK_H) / 2.
}

/// A stable click target per page, with a sliding marker along the outside edge.
pub fn navigation(
    selected: u8,
    previous: u8,
    p: &Palette,
    on_select: impl Fn(u8, &mut Window, &mut App) + 'static,
) -> gpui::AnyElement {
    let on_select = std::rc::Rc::new(on_select);
    let tabs = [
        ("互传", Icon::Transfer),
        ("剪贴板", Icon::Clipboard),
        ("通知", Icon::Notifications),
        ("账号", Icon::Account),
        ("设置", Icon::Settings),
    ];
    let items = tabs.into_iter().zip(0_u8..).map(|((label, glyph), index)| {
        let active = index == selected;
        let tint = if active {
            p.accent_text
        } else {
            p.text_secondary
        };
        let on_select = on_select.clone();
        let hover = if active {
            p.attention_bg
        } else {
            p.subtle_hover
        };
        div()
            .id(SharedString::from(format!("seg-{index}")))
            .debug_selector(move || format!("seg-{index}"))
            .w(px(RAIL_W - 2. * RAIL_INSET))
            .h(px(NAV_ITEM_H))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(5.))
            .rounded(px(CARD_RADIUS))
            .cursor_pointer()
            .bg(argb(if active { p.attention_bg } else { p.layer }))
            .hover(move |style| style.bg(argb(hover)))
            .active(move |style| style.bg(argb(p.subtle_pressed)))
            .on_click(move |_, window, cx| on_select(index, window, cx))
            .child(icon(glyph, 21., tint, false))
            .child(
                text(CAPTION)
                    .font_weight(if active {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(argb(tint))
                    .child(label),
            )
    });
    let from = marker_top(previous);
    let to = marker_top(selected);
    let marker = div()
        .id("seg-indicator")
        .debug_selector(|| "seg-indicator".into())
        .absolute()
        .left(px(0.))
        .w(px(3.))
        .h(px(NAV_MARK_H))
        .rounded(px(2.))
        .bg(argb(p.accent))
        .with_animation(
            ("seg-indicator", usize::from(selected)),
            Animation::new(Duration::from_millis(220)).with_easing(ease_out_quint()),
            move |el, delta| el.top(px(from + (to - from) * delta)),
        );
    div()
        .relative()
        .flex_shrink_0()
        .w(px(RAIL_W))
        .bg(argb(p.layer))
        .border_r_1()
        .border_color(argb(p.divider))
        .child(
            div()
                .pl(px(RAIL_INSET))
                .pt(px(HEADER_PAD))
                .flex()
                .flex_col()
                .gap(px(NAV_STEP - NAV_ITEM_H))
                .children(items),
        )
        .child(marker)
        .into_any_element()
}

/// A click handler boxed so it can be stored in a struct.
pub type ClickHandler = Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>;

/// Section title with optional trailing actions, like a Win11 Settings
/// group header: a `BodyStrong` title on the left and the actions (hyperlink
/// buttons, or one Accent button for the group's primary action) on the right.
pub fn section_header(
    title: &str,
    actions: impl IntoIterator<Item = gpui::AnyElement>,
) -> gpui::AnyElement {
    div()
        .flex()
        .flex_row()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .min_h(px(BTN_H))
        .child(
            text(BODY_STRONG)
                .text_size(px(16.))
                .line_height(px(22.))
                .child(title.to_owned()),
        )
        .child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(4.))
                .children(actions),
        )
        .into_any_element()
}

/// Win11 `HyperlinkButton`: accent *text* colour, no fill at rest, and the
/// `Subtle` fills only while hovered or pressed (`HyperlinkButton_themeresources`).
///
/// A 16px icon leads the label, per the Fluent icon-and-label convention;
/// disabled links keep their place but use the disabled accent.
pub fn hyperlink_button(
    id: SharedString,
    glyph: Option<Icon>,
    label: &str,
    enabled: bool,
    p: &Palette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> gpui::AnyElement {
    let fg = if enabled {
        p.accent_text
    } else {
        p.text_disabled
    };
    link_button(id, glyph, label, fg, p, move |event, window, cx| {
        if enabled {
            on_click(event, window, cx);
        }
    })
}

fn link_button(
    id: SharedString,
    glyph: Option<Icon>,
    label: &str,
    fg: u32,
    p: &Palette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> gpui::AnyElement {
    let mut link = div()
        .id(id.clone())
        .debug_selector(move || id.to_string())
        .h(px(28.))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.))
        .px(px(8.))
        .rounded(px(BTN_RADIUS))
        .cursor_pointer()
        .on_click(move |event, window, cx| {
            cx.stop_propagation();
            on_click(event, window, cx);
        })
        // Only the fill responds: a hover refinement cannot cascade a new
        // colour into the label's own text run.
        .hover(move |style| style.bg(argb(p.subtle_hover)))
        .active(move |style| style.bg(argb(p.subtle_pressed)));
    if let Some(glyph) = glyph {
        link = link.child(icon(glyph, 16.0, fg, false));
    }
    link.child(text(BODY).text_color(argb(fg)).child(label.to_owned()))
        .into_any_element()
}

/// A Win11 subtle icon button (`SubtleButton`): a bare glyph at rest,
/// `SubtleFillColorSecondary` under the pointer and `Tertiary` while pressed.
///
/// `SubtleFillColor` rather than `ControlFillColor` is what distinguishes an
/// icon button from a filled one in Fluent — a bare glyph must not look like a
/// box until the pointer is over it.
pub fn icon_button(
    id: SharedString,
    glyph: Icon,
    glyph_size: f32,
    box_size: f32,
    colour: u32,
    p: &Palette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> gpui::AnyElement {
    div()
        .id(id.clone())
        .debug_selector({
            let id = id.clone();
            move || id.to_string()
        })
        .w(px(box_size))
        .h(px(box_size))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(BTN_RADIUS))
        .cursor_pointer()
        .hover(move |style| style.bg(argb(p.subtle_hover)))
        .active(move |style| style.bg(argb(p.subtle_pressed)))
        .on_click(on_click)
        .child(icon(glyph, glyph_size, colour, false))
        .into_any_element()
}

/// Hover state for a fading layer.
///
/// The three states matter because the fade direction is encoded in the
/// animation id: a layer that is *shown* fades in from its first frame, a
/// layer that is *leaving* fades out, and a layer at *rest* is simply
/// invisible. Without `Rest` a freshly rendered layer would start its
/// "leaving" animation — fully visible — and flash for 150ms.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HoverState {
    /// Hidden; never shown, or already faded out.
    #[default]
    Rest,
    /// Visible; fading in or fully shown.
    Shown,
    /// Fading out after the pointer left.
    Leaving,
}

/// Shared hover flag for the fading layers.
#[derive(Debug, Clone, Default)]
pub struct HoverFlag(std::rc::Rc<std::cell::Cell<HoverState>>);

impl HoverFlag {
    /// A flag at rest.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The raw state, for the layer's render.
    #[must_use]
    pub fn state(&self) -> HoverState {
        self.0.get()
    }

    /// Whether the layer should be at full strength (`Shown`).
    #[must_use]
    pub fn get(&self) -> bool {
        self.0.get() == HoverState::Shown
    }

    /// Records a hover change: shown → `Shown`; hidden → `Leaving` if it was
    /// `Shown`, otherwise stays at `Rest`.
    pub fn set(&self, shown: bool) {
        let next = if shown {
            HoverState::Shown
        } else if self.0.get() == HoverState::Shown {
            HoverState::Leaving
        } else {
            HoverState::Rest
        };
        self.0.set(next);
    }
}

/// A new hover flag, initially at rest.
#[must_use]
pub fn hover_flag() -> HoverFlag {
    HoverFlag::new()
}

/// Stable 64-bit hash of a string, for deriving element ids from borrowed keys.
fn stable_hash(key: &str) -> usize {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    key.hash(&mut hasher);
    hasher.finish() as usize
}

/// A Fluent tint that *fades* in and out instead of snapping.
///
/// gpui's `.hover()` pseudo-class applies instantly, which reads as a flicker
/// next to Win11's ~100ms transitions. This paints a tinted layer and
/// animates its opacity; the animation id carries the [`HoverState`], so
/// showing plays the fade-in, leaving plays the fade-out and rest is simply
/// invisible (see `HoverState` for why rest must be its own state).
///
/// Place it as the *first* child of a `relative()` container that has **no
/// padding**, before the content, so it sits underneath and never intercepts
/// clicks. The padding rule matters: Taffy positions an absolutely placed
/// child at the content-box origin, so inside a padded container the layer
/// came out shifted by the padding and hanging over the edge — the "crooked
/// shadow" on the device card. Put the padding on an inner content div
/// instead. The caller owns the flag.
pub fn fade_layer(
    key: &str,
    flag: &HoverFlag,
    fill: u32,
    border: Option<u32>,
    radius: f32,
) -> gpui::AnyElement {
    let state = flag.state();
    // Element ids must be stable across frames for the animation to be
    // tracked; hash the key so callers can pass borrowed strings.
    let id = stable_hash(key);
    let mut layer = div()
        .id(SharedString::from(format!("fade-{id}")))
        .debug_selector(move || format!("fade-{key}"))
        .absolute()
        .size_full()
        .rounded(px(radius))
        .bg(argb(fill));
    if let Some(border) = border {
        // A dashed outline in the same colour: drawn over the base dashed
        // outline, so only the dash segments change colour.
        layer = layer.border_1().border_dashed().border_color(argb(border));
    }
    let duration = Duration::from_millis(150);
    match state {
        HoverState::Rest => layer.opacity(0.0).into_any_element(),
        HoverState::Shown => layer
            .with_animation(
                fade_animation_id(key, HoverState::Shown),
                Animation::new(duration).with_easing(ease_out_quint()),
                |el, delta| el.opacity(delta),
            )
            .into_any_element(),
        HoverState::Leaving => layer
            .with_animation(
                fade_animation_id(key, HoverState::Leaving),
                Animation::new(duration).with_easing(ease_out_quint()),
                |el, delta| el.opacity(1.0 - delta),
            )
            .into_any_element(),
    }
}

/// Animation id for a [`fade_layer`] in `Shown` or `Leaving`.
///
/// The direction has to live in the id: with one id for both states a
/// re-hover or a leave kept the finished animation state (delta = 1) and the
/// tint snapped instead of fading. Each state's id also drops out of the
/// element tree while the *other* state is on screen, so returning to it
/// later restarts from delta 0; `Rest` renders no animation element at all.
fn fade_animation_id(key: &str, state: HoverState) -> (&'static str, usize) {
    let code = match state {
        HoverState::Rest => 0,
        HoverState::Shown => 1,
        HoverState::Leaving => 2,
    };
    ("fade", stable_hash(key).wrapping_mul(3) + code)
}

/// [`fade_layer`] with a fill only — a hover tint.
pub fn hover_fill(key: &str, flag: &HoverFlag, colour: u32, radius: f32) -> gpui::AnyElement {
    fade_layer(key, flag, colour, None, radius)
}

/// A Win11 `InfoBadge`: a fully rounded 20px pill in a `SystemFillColor*`
/// background with matching 12px SemiBold text.
pub fn info_badge(text_str: &str, bg: u32, fg: u32) -> gpui::AnyElement {
    div()
        .h(px(20.))
        .px(px(6.))
        .flex_shrink_0()
        .rounded(px(10.))
        .bg(argb(bg))
        .flex()
        .items_center()
        .child(
            text(CAPTION)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(argb(fg))
                .child(text_str.to_owned()),
        )
        .into_any_element()
}

/// What a device card needs to know about its peer.
pub struct PeerCardInfo<'a> {
    /// Short device id.
    pub did: &'a str,
    /// Advertised model or name.
    pub name: &'a str,
    /// `ip:port` shown as secondary text.
    pub addr: &'a str,
    /// Whether the peer shares the signed-in Xiaomi account.
    pub same_account: bool,
    /// Whether this peer is another computer rather than a phone or tablet.
    pub is_computer: bool,
    /// Whether this device is pinned as the preferred target.
    pub pinned: bool,
    /// Whether clicking would send (files staged, nothing in flight).
    pub enabled: bool,
    /// Pins or unpins this phone as the preferred target.
    pub on_pin: Option<ClickHandler>,
    /// Starts mirroring this phone in its own window, when offered.
    pub on_mirror: Option<ClickHandler>,
    /// Opens mirroring with the recent-apps drawer so the user can pick a phone
    /// app to launch in its own desktop window.
    pub on_independent_apps: Option<ClickHandler>,
    /// Starts app relay (moving the current phone foreground app into a standalone window).
    pub on_app_relay: Option<ClickHandler>,
    /// Starts the live native phone camera preview window.
    pub on_camera: Option<ClickHandler>,
}

/// Cards and their interaction layers share a larger radius than buttons.
pub const CARD_RADIUS: f32 = 8.0;

/// One nearby-device card, clickable to send the picked files to it.
///
/// A Win11 `Card` with a device icon, the advertised model name in
/// `BodyStrong`, the address in `Caption`, and `InfoBadge`s for same-account
/// and pinned peers. Cast and send stay in the header above the secondary actions.
pub fn peer_card(
    info: PeerCardInfo<'_>,
    p: &Palette,
    hover: (&HoverFlag, impl Fn(&bool, &mut Window, &mut App) + 'static),
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> gpui::AnyElement {
    let PeerCardInfo {
        did,
        name,
        addr,
        same_account,
        is_computer,
        pinned,
        enabled,
        on_pin,
        on_mirror,
        on_independent_apps,
        on_app_relay,
        on_camera,
    } = info;
    let mut title = div().flex().flex_row().items_center().gap(px(4.)).child(
        text(BODY_STRONG)
            .min_w(px(0.))
            .text_ellipsis()
            .text_color(argb(p.text))
            .child(name.to_owned()),
    );
    if same_account {
        title = title.child(info_badge("同账号", p.success_bg, p.success));
    }
    if is_computer {
        title = title.child(info_badge("电脑", p.control_hover, p.text_secondary));
    }
    if pinned {
        title = title.child(info_badge("首选", p.accent_tint(0x18), p.accent_text));
    }
    let mut header = div()
        .w_full()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(12.))
        .child(
            div()
                .size(px(36.))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(CARD_RADIUS))
                .bg(argb(p.accent_tint(0x16)))
                .child(icon(
                    if is_computer {
                        Icon::Panel
                    } else {
                        Icon::Phone
                    },
                    20.,
                    p.accent_text,
                    false,
                )),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(title)
                .child(
                    text(CAPTION)
                        .text_ellipsis()
                        .text_color(argb(p.text_secondary))
                        .child(addr.to_owned()),
                ),
        );
    // The shell carries the chrome, the inner div the padding: the fade layer
    // is absolutely placed and must not sit inside a padded container.
    let mut card = div()
        .id(SharedString::from(format!("peer-{did}")))
        .debug_selector(move || format!("peer-{did}"))
        .relative()
        .w_full()
        .rounded(px(CARD_RADIUS))
        .bg(argb(p.layer))
        .border_1()
        .border_color(argb(if pinned { p.accent } else { p.card_stroke }))
        .on_hover(hover.1);
    if let Some(on_mirror) = on_mirror {
        header = header.child(ui_mirror_link(did, p, on_mirror));
    }
    if enabled {
        card = card.cursor_pointer().child(hover_fill(
            &format!("peer-{did}"),
            hover.0,
            p.subtle_hover,
            CARD_RADIUS,
        ));
        header = header.child(
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(6.))
                .flex_shrink_0()
                .child(icon(Icon::ArrowUpload, 16.0, p.accent_text, false))
                .child(text(BODY).text_color(argb(p.accent_text)).child("发送")),
        );
    }

    let pin_label = if pinned {
        "取消首选"
    } else {
        "设为首选"
    };
    let actions = [
        ("independent", "独立应用", on_independent_apps),
        ("relay", "接力", on_app_relay),
        ("camera", "手机相机", on_camera),
        ("pin", pin_label, on_pin),
    ];

    let mut content = div()
        .w_full()
        .flex()
        .flex_col()
        .gap(px(8.))
        .px(px(12.))
        .pt(px(12.))
        .pb(px(8.))
        .child(header);
    if actions.iter().any(|(_, _, action)| action.is_some()) {
        content = content.child(
            div()
                .w_full()
                .pt(px(4.))
                .border_t_1()
                .border_color(argb(p.divider))
                .flex()
                .flex_row()
                .flex_wrap()
                .justify_between()
                .items_center()
                .gap(px(4.))
                .children(actions.into_iter().filter_map(|(key, label, action)| {
                    Some(link_button(
                        SharedString::from(format!("{key}-{did}")),
                        None,
                        label,
                        p.text_secondary,
                        p,
                        action?,
                    ))
                })),
        );
    }
    if enabled {
        card = card.on_click(on_click);
    }
    card.child(content).into_any_element()
}

/// The `投屏` link on a device card: a `HyperlinkButton` with the cast glyph.
fn ui_mirror_link(did: &str, p: &Palette, on_click: ClickHandler) -> gpui::AnyElement {
    hyperlink_button(
        SharedString::from(format!("mirror-{did}")),
        Some(Icon::Cast),
        "投屏",
        true,
        p,
        on_click,
    )
}

/// Compact horizontal hint for an empty list.
pub fn empty_state(
    key: &'static str,
    glyph: Icon,
    title: &str,
    body: &str,
    p: &Palette,
) -> gpui::AnyElement {
    // History is informational. Reserve the accented surface for device discovery.
    let (height, surface, circle, ink) = if glyph == Icon::History {
        (76., 0, p.layer, p.text_secondary)
    } else {
        (100., p.layer, p.accent_tint(0x16), p.accent_text)
    };
    div()
        .debug_selector(move || key.into())
        .w_full()
        .min_h(px(height))
        .rounded(px(CARD_RADIUS))
        .bg(argb(surface))
        .flex()
        .items_center()
        .p(px(16.))
        .gap(px(12.))
        .child(
            div()
                .size(px(40.))
                .flex_shrink_0()
                .rounded_full()
                .bg(argb(circle))
                .flex()
                .items_center()
                .justify_center()
                .child(icon(glyph, 20., ink, false)),
        )
        .child(label_pair(title, body, p).gap(px(4.)))
        .into_any_element()
}

/// A Win11 `ProgressRing` stand-in: the `arrow_clockwise` glyph spinning
/// about its own centre, one turn per 900ms, for short waits (discovery,
/// sending).
pub fn spinner(size: f32, colour: u32) -> gpui::AnyElement {
    gpui::svg()
        .path(Icon::ArrowClockwise.path(false))
        .w(px(size))
        .h(px(size))
        .flex_shrink_0()
        .text_color(argb(colour))
        .with_animation(
            "spinner",
            // No easing: a progress ring turns at a constant rate.
            Animation::new(Duration::from_millis(900)).repeat(),
            |svg, delta| {
                svg.with_transformation(gpui::Transformation::rotate(radians(
                    delta * std::f32::consts::TAU,
                )))
            },
        )
        .into_any_element()
}

/// Win11 `ScrollBar` metrics and motion from `ScrollBar_themeresources.xaml`:
/// a 12px column at the edge, an 8px thumb at rest inset `ScrollBarThumbOffset`
/// (2px) from the edge, a 30px minimum thumb length, a 3px corner radius, and
/// a thumb that grows to the full 12px (flush) once the column has been
/// hovered for 400ms over 167ms. The bar fades out 2s after the last scroll
/// or pointer activity; it is an overlay, so it never takes layout width from
/// the content. Thumb fill: `ControlStrongFillColorDefault`.
pub const SCROLLBAR_W: f32 = 12.0;
pub const SCROLLBAR_THUMB_W: f32 = 8.0;
pub const SCROLLBAR_THUMB_W_EXPANDED: f32 = 12.0;
pub const SCROLLBAR_THUMB_INSET: f32 = 2.0;
pub const SCROLLBAR_THUMB_MIN: f32 = 30.0;
pub const SCROLLBAR_RADIUS: f32 = 3.0;
/// `ScrollBarExpandBeginTime` — hover this long before the thumb widens.
pub const SCROLLBAR_EXPAND_DELAY_MS: u64 = 400;
/// `ScrollBarExpandDuration` / `ScrollBarContractDuration` — width/inset slide.
pub const SCROLLBAR_EXPAND_MS: u64 = 167;
/// `ScrollBarOpacityChangeDuration` — fade in/out of the whole bar.
pub const SCROLLBAR_FADE_MS: u64 = 100;
/// `ScrollBarContractBeginTime` — shrink back this long after the pointer leaves.
pub const SCROLLBAR_COLLAPSE_DELAY_MS: u64 = 500;
/// `ScrollBarContractDelay` — hide the bar this long after the last activity.
pub const SCROLLBAR_HIDE_DELAY_MS: u64 = 2000;

/// Where the scrollbar thumb sits for the handle's current offset.
#[derive(Debug, Clone, Copy)]
pub struct ScrollbarMetrics {
    /// Top of the thumb relative to the top of the scroll viewport.
    pub thumb_top: f32,
    /// Length of the thumb.
    pub thumb_h: f32,
    /// Height of the scroll viewport.
    pub viewport_h: f32,
    /// How far the content can still scroll.
    pub max: f32,
}

/// Computes the thumb geometry, or `None` when the content fits.
///
/// Reads the handle's state from the last painted frame (gpui fills it in
/// during prepaint), which is exactly the frame the thumb is drawn over.
#[must_use]
pub fn scrollbar_metrics(handle: &gpui::ScrollHandle) -> Option<ScrollbarMetrics> {
    let viewport_h = f32::from(handle.bounds().size.height);
    let max = f32::from(handle.max_offset().y);
    if viewport_h <= 0.0 || max <= 0.0 {
        return None;
    }
    let content_h = viewport_h + max;
    let thumb_h = (viewport_h * viewport_h / content_h)
        .max(SCROLLBAR_THUMB_MIN)
        .min(viewport_h);
    let travel = viewport_h - thumb_h;
    let scrolled = (-f32::from(handle.offset().y)).clamp(0.0, max);
    let thumb_top = if max > 0.0 {
        scrolled / max * travel
    } else {
        0.0
    };
    Some(ScrollbarMetrics {
        thumb_top,
        thumb_h,
        viewport_h,
        max,
    })
}

/// A hover listener for a scroll area.
pub type HoverHandler = Box<dyn Fn(&bool, &mut Window, &mut App) + 'static>;
/// A mouse-down listener (scrollbar track / thumb press).
pub type MouseDownHandler = Box<dyn Fn(&gpui::MouseDownEvent, &mut Window, &mut App) + 'static>;
/// A mouse-move listener (scrollbar thumb drag).
pub type MouseMoveHandler = Box<dyn Fn(&gpui::MouseMoveEvent, &mut Window, &mut App) + 'static>;
/// A mouse-up listener (scrollbar thumb drag end).
pub type MouseUpHandler = Box<dyn Fn(&gpui::MouseUpEvent, &mut Window, &mut App) + 'static>;

/// What the scrollbar's parts do.
pub struct ScrollbarHandlers {
    /// Pointer entered or left the scrollbar (expands the thumb).
    pub hover: HoverHandler,
    /// Pressed the track outside the thumb (pages up or down).
    pub track_press: MouseDownHandler,
    /// Pressed the thumb (starts a drag).
    pub thumb_press: MouseDownHandler,
    /// Pointer moved while dragging the thumb.
    pub drag_move: MouseMoveHandler,
    /// Mouse released over the scrollbar (ends a drag).
    pub drag_end: MouseUpHandler,
    /// Mouse released outside the scrollbar (ends a drag).
    pub drag_end_out: MouseUpHandler,
}

/// One scrollable page: the viewport plus its Win11 overlay scrollbar.
pub struct ScrollPage<'a> {
    /// Element id / test key of the page ("share-scroll", ...).
    pub key: &'static str,
    /// The scroll state; gpui fills it in and the scrollbar reads it back.
    pub handle: gpui::ScrollHandle,
    /// Whether the bar is visible (auto-hide): Rest, Shown, Leaving.
    pub show: HoverFlag,
    /// Whether the thumb is expanded (400ms hover): Rest, Shown, Leaving.
    pub expanded: HoverFlag,
    /// Scrollbar interactions.
    pub handlers: ScrollbarHandlers,
    /// Page content.
    pub children: Vec<gpui::AnyElement>,
    /// Optional pinned footer below the scrolling part.
    pub footer: Option<gpui::AnyElement>,
    /// Colours.
    pub p: &'a Palette,
}

/// The Win11 overlay scrollbar: a 12px column on the right edge of the
/// viewport with a rounded `ControlStrongFillColorDefault` thumb that
/// auto-hides.
///
/// Geometry and motion follow `ScrollBar_themeresources.xaml`:
/// - the thumb length is the content/viewport ratio (30px minimum) and it
///   slides with the offset;
/// - at rest it is 8px wide, inset `ScrollBarThumbOffset` = 2px from the edge;
/// - 400ms after the pointer enters the column it grows to the full 12px
///   (flush with the edge) over 167ms, and shrinks back 500ms after the
///   pointer leaves;
/// - the whole bar fades in on scroll or hover and fades out 2s after the
///   last scroll or pointer activity.
///
/// Pressing the track pages up or down; pressing the thumb drags it. The
/// column has no fill and takes no layout space, so the content keeps its
/// full width; it only exists when the content actually overflows.
fn scrollbar(
    key: &'static str,
    handle: &gpui::ScrollHandle,
    show: &HoverFlag,
    expanded: &HoverFlag,
    handlers: ScrollbarHandlers,
    palette: &Palette,
) -> gpui::AnyElement {
    let Some(metrics) = scrollbar_metrics(handle) else {
        return div().into_any_element();
    };
    let show_state = show.state();
    let expand_state = expanded.state();
    let fill = argb(palette.control_strong_fill);
    let id = stable_hash(key);
    let rest_w = SCROLLBAR_THUMB_W;
    let rest_inset = SCROLLBAR_THUMB_INSET;

    // The knob: 8px at rest, 2px in from the edge; grows to 12px flush after
    // the column has been hovered for 400ms, over 167ms.
    let knob_w = if expand_state == HoverState::Shown {
        SCROLLBAR_THUMB_W_EXPANDED
    } else {
        rest_w
    };
    let knob_inset = if expand_state == HoverState::Shown {
        0.0
    } else {
        rest_inset
    };
    let knob = div()
        .id(SharedString::from(format!("scroll-thumb-{key}")))
        .debug_selector(move || format!("scroll-thumb-{key}"))
        .absolute()
        .top(px(0.))
        .right(px(knob_inset))
        .w(px(knob_w))
        .h(px(metrics.thumb_h))
        .rounded(px(SCROLLBAR_RADIUS))
        .bg(fill)
        .on_mouse_down(gpui::MouseButton::Left, handlers.thumb_press);
    let anim = Duration::from_millis(SCROLLBAR_EXPAND_MS);
    let knob: gpui::AnyElement = match expand_state {
        HoverState::Rest => knob.into_any_element(),
        HoverState::Shown => knob
            .with_animation(
                ("scroll-thumb", id.wrapping_mul(5) + 3),
                Animation::new(anim).with_easing(ease_out_quint()),
                move |el, delta| {
                    el.w(px(rest_w + (SCROLLBAR_THUMB_W_EXPANDED - rest_w) * delta))
                        .right(px(rest_inset - rest_inset * delta))
                },
            )
            .into_any_element(),
        HoverState::Leaving => knob
            .with_animation(
                ("scroll-thumb", id.wrapping_mul(5) + 4),
                Animation::new(anim).with_easing(ease_out_quint()),
                move |el, delta| {
                    el.w(px(
                        SCROLLBAR_THUMB_W_EXPANDED - (SCROLLBAR_THUMB_W_EXPANDED - rest_w) * delta
                    ))
                    .right(px(rest_inset * delta))
                },
            )
            .into_any_element(),
    };
    // The slot is the thumb's travel band; the bar's opacity lives here so
    // the whole bar fades as one while the knob's width animation stays inside.
    let slot = div()
        .absolute()
        .top(px(metrics.thumb_top))
        .right(px(0.))
        .w(px(SCROLLBAR_W))
        .h(px(metrics.thumb_h))
        .child(knob);
    let fade = Duration::from_millis(SCROLLBAR_FADE_MS);
    let slot: gpui::AnyElement = match show_state {
        HoverState::Rest => slot.opacity(0.0).into_any_element(),
        HoverState::Shown => slot
            .with_animation(
                ("scroll-thumb-show", id.wrapping_mul(5) + 1),
                Animation::new(fade).with_easing(ease_out_quint()),
                |el, delta| el.opacity(delta),
            )
            .into_any_element(),
        HoverState::Leaving => slot
            .with_animation(
                ("scroll-thumb-show", id.wrapping_mul(5) + 2),
                Animation::new(fade).with_easing(ease_out_quint()),
                |el, delta| el.opacity(1.0 - delta),
            )
            .into_any_element(),
    };
    div()
        .id(SharedString::from(format!("scrollbar-{key}")))
        .debug_selector(move || format!("scrollbar-{key}"))
        .absolute()
        .top(px(0.))
        .bottom(px(0.))
        .right(px(0.))
        .w(px(SCROLLBAR_W))
        .on_hover(handlers.hover)
        .on_mouse_down(gpui::MouseButton::Left, handlers.track_press)
        .on_mouse_move(handlers.drag_move)
        .capture_any_mouse_up(handlers.drag_end)
        .on_mouse_up_out(gpui::MouseButton::Left, handlers.drag_end_out)
        .child(slot)
        .into_any_element()
}

/// A page body: a scrolling column of content above an optional `footer`
/// that stays pinned to the bottom, with the Win11 overlay scrollbar on the
/// right edge of the viewport.
///
/// Two layout facts are baked in here. The column never shrinks: a flex child
/// of a scroll container is compressed to fit the viewport otherwise, so once
/// the content grew taller than the page every row was squashed instead of the
/// page scrolling. And the column has an *absolute* width: Taffy resolves a
/// percentage width against a flex container that is merely stretched, or
/// itself sized by a percentage, as `auto` — so every `w_full` card inside
/// shrink-wrapped its content (the settings cards came out 157px wide) until
/// the column was given a width in pixels. The panel is a fixed-size window,
/// so the column can simply be as wide as the panel.
pub fn scroll_page(page: ScrollPage<'_>) -> gpui::AnyElement {
    let ScrollPage {
        key,
        handle,
        show,
        expanded,
        handlers,
        children,
        footer,
        p,
    } = page;
    let bar = scrollbar(key, &handle, &show, &expanded, handlers, p);
    let footer = footer.map(|footer| {
        div()
            .px(px(PAGE_PAD))
            .pt(px(4.))
            .pb(px(PAGE_PAD))
            .child(footer)
            .into_any_element()
    });
    div()
        .debug_selector(move || key.into())
        .flex_1()
        .min_h(px(0.))
        .flex()
        .flex_col()
        .child(
            // The viewport's host: relative so the overlay scrollbar anchors
            // to the visible area rather than to the footer too.
            div()
                .relative()
                .flex_1()
                .min_h(px(0.))
                .flex()
                .flex_col()
                .child(
                    div()
                        .id(key)
                        .flex_1()
                        .min_h(px(0.))
                        .overflow_y_scroll()
                        .track_scroll(&handle)
                        .child(
                            div()
                                // Absolute, not 100%: see the type comment.
                                .w(px(WORKSPACE_W))
                                .flex_shrink_0()
                                .flex()
                                .flex_col()
                                .gap(px(8.))
                                .pt(px(4.))
                                .pb(px(PAGE_PAD))
                                .px(px(PAGE_PAD))
                                .children(children),
                        ),
                )
                .child(bar),
        )
        .children(footer)
        .into_any_element()
}

/// An empty row doubles the page's 8px gap between adjacent groups.
pub fn section_gap() -> gpui::AnyElement {
    div().into_any_element()
}

/// Pointer movement while files are dragged from Explorer. gpui reports
/// every move of the drag, inside or outside the element, so the receiver
/// decides containment itself.
pub type DragMoveHandler =
    Box<dyn Fn(&gpui::DragMoveEvent<gpui::ExternalPaths>, &mut Window, &mut App) + 'static>;

/// Files dropped from Explorer.
pub type DropHandler = Box<dyn Fn(&gpui::ExternalPaths, &mut Window, &mut App) + 'static>;

/// What the send box does when the user interacts with it.
pub struct SendBoxHandlers {
    /// The box was clicked: open the file picker.
    pub pick: ClickHandler,
    /// Pointer entered or left the box.
    pub hover: HoverHandler,
    /// Tracks whether the dragged files are over the box.
    pub drag_move: DragMoveHandler,
    /// Files were dropped on the box.
    pub drop: DropHandler,
}

/// The send box: the one place files come from. Click it to pick, or drop
/// files on it.
///
/// Rest is a 1px dashed `ControlStrongStroke` outline (Win11's drop-target
/// convention) over `ControlAltFillColorSecondary`. Hovering the box fades
/// the same dashed frame to accent over 150ms and adds a faint accent tint —
/// it never turns solid. While files are being dragged over it, a second
/// layer fades in a stronger accent tint (the frame is already accent), so a
/// drag reads as "more" than a hover.
pub fn send_box(
    picked: &[String],
    drop_hint: &'static str,
    busy: bool,
    hover: &HoverFlag,
    drag_over: &HoverFlag,
    p: &Palette,
    handlers: SendBoxHandlers,
) -> gpui::AnyElement {
    let body: gpui::AnyElement = if busy {
        div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.))
            .child(spinner(16.0, p.text_secondary))
            .child(
                text(BODY)
                    .text_color(argb(p.text_secondary))
                    .child("正在发送…"),
            )
            .into_any_element()
    } else if picked.is_empty() {
        div()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(4.))
            .child(icon(Icon::ArrowUpload, 20.0, p.accent_text, false))
            .child(
                text(BODY_STRONG)
                    .text_color(argb(p.accent_text))
                    .child("拖入文件或点击选择"),
            )
            .child(
                text(CAPTION)
                    .text_color(argb(p.text_secondary))
                    .child(drop_hint),
            )
            .into_any_element()
    } else {
        const SHOWN: usize = 4;
        let mut rows: Vec<gpui::AnyElement> = picked
            .iter()
            .take(SHOWN)
            .map(|name| {
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.))
                    .child(icon(Icon::DocumentText, 16.0, p.accent_text, false))
                    .child(text(BODY).text_ellipsis().child(name.clone()))
                    .into_any_element()
            })
            .collect();
        if picked.len() > SHOWN {
            rows.push(
                text(CAPTION)
                    .text_color(argb(p.text_secondary))
                    .child(format!("… 以及另外 {} 个文件", picked.len() - SHOWN))
                    .into_any_element(),
            );
        }
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(4.))
            .children(rows)
            .into_any_element()
    };
    let SendBoxHandlers {
        pick,
        hover: on_hover,
        drag_move,
        drop,
    } = handlers;
    div()
        .id("drop-target")
        .debug_selector(|| "send-box".into())
        .relative()
        .w_full()
        .min_h(px(84.))
        .rounded(px(CARD_RADIUS))
        .bg(argb(p.accent_tint(0x0A)))
        .cursor_pointer()
        .on_hover(on_hover)
        .on_click(pick)
        .on_drag_move(drag_move)
        .on_drop(drop)
        // No border and no padding on the shell: absolutely placed children
        // are positioned from the shell's content-box origin, so either would
        // shrink and shift every overlay below by that amount. The resting
        // dashed outline is therefore its own full-size layer, and the two
        // fade layers stack on top of it, aligned to the pixel. Hover first,
        // drag on top: both draw the accent dashed outline, the drag adds a
        // stronger tint.
        .child(
            div()
                .debug_selector(|| "send-box-outline".into())
                .absolute()
                .size_full()
                .rounded(px(CARD_RADIUS))
                .border_1()
                .border_dashed()
                .border_color(argb(p.accent_tint(0x70))),
        )
        .child(fade_layer(
            "send-box-hover",
            hover,
            p.accent_tint(0x12),
            Some(p.accent),
            CARD_RADIUS,
        ))
        .child(fade_layer(
            "send-box-drag",
            drag_over,
            p.accent_tint(0x29),
            Some(p.accent),
            CARD_RADIUS,
        ))
        .child(
            div()
                .w_full()
                .min_h(px(84.))
                .py(px(12.))
                .px(px(12.))
                .flex()
                .flex_col()
                .justify_center()
                .items_center()
                .child(body),
        )
        .into_any_element()
}

fn direction_icon(inbound: bool, p: &Palette) -> gpui::AnyElement {
    let (circle_bg, glyph_fg, glyph) = if inbound {
        (p.success_bg, p.success, Icon::ArrowDownload)
    } else {
        (p.accent_tint(0x18), p.accent_text, Icon::ArrowUpload)
    };
    div()
        .size(px(28.))
        .flex_shrink_0()
        .rounded_full()
        .bg(argb(circle_bg))
        .flex()
        .items_center()
        .justify_center()
        .child(icon(glyph, 16., glyph_fg, false))
        .into_any_element()
}

/// Shared separator for groups of settings.
pub(crate) fn divider(p: &Palette) -> gpui::AnyElement {
    div()
        .h(px(1.))
        .w_full()
        .bg(argb(p.divider))
        .into_any_element()
}

/// One row of the transfer history, laid out like a Win11 list item: a
/// 28px tinted circle with the direction glyph (success tint for a download,
/// attention tint for an upload), the file name in `BodyStrong`, a `Caption`
/// detail line, and optionally a trailing subtle button that reveals the
/// received file in Explorer. `row_key` must be unique per row: it keys the
/// button's element state, and the same file name can appear twice.
pub fn transfer_row(
    inbound: bool,
    name: &str,
    detail: &str,
    row_key: &str,
    reveal: Option<ClickHandler>,
    p: &Palette,
) -> gpui::AnyElement {
    let trailing = reveal.map(|handler| {
        icon_button(
            SharedString::from(format!("transfer-open-{row_key}")),
            Icon::FolderOpen,
            16.0,
            28.0,
            p.text_secondary,
            p,
            handler,
        )
    });
    div()
        .w_full()
        .rounded(px(CARD_RADIUS))
        .bg(argb(p.layer))
        .flex()
        .flex_row()
        .items_center()
        .gap(px(12.))
        .px(px(12.))
        .py(px(8.))
        .child(direction_icon(inbound, p))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(text(BODY_STRONG).text_ellipsis().child(name.to_owned()))
                .child(
                    text(CAPTION)
                        .text_ellipsis()
                        .text_color(argb(p.text_secondary))
                        .child(detail.to_owned()),
                ),
        )
        .children(trailing)
        .into_any_element()
}

/// One row of the clipboard sync log: a tinted direction badge, the sync
/// summary in `Caption`, and up to three lines of the synced text in
/// `Body` — the same summary + content preview the macOS page shows.
/// `row_key` must be unique per row: it becomes the row's test selector suffix.
pub fn clipboard_log_row(
    inbound: bool,
    summary: &str,
    detail: &str,
    row_key: &str,
    p: &Palette,
    copy_action: Option<gpui::AnyElement>,
) -> gpui::AnyElement {
    let selector = format!("clip-log-{row_key}");
    div()
        .debug_selector(move || selector)
        .w_full()
        .rounded(px(CARD_RADIUS))
        .bg(argb(p.layer))
        .flex()
        .flex_row()
        .items_start()
        .gap(px(12.))
        .px(px(12.))
        .py(px(7.))
        .child(direction_icon(inbound, p))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(
                    text(CAPTION)
                        .text_ellipsis()
                        .text_color(argb(p.text_secondary))
                        .child(summary.to_owned()),
                )
                .child(
                    text(BODY)
                        .line_height(px(18.))
                        .line_clamp(3)
                        .text_color(argb(p.text))
                        .child(detail.to_owned()),
                ),
        )
        .children(copy_action)
        .into_any_element()
}

/// Win11 `TextBox` metrics: 32px tall with a 4px corner radius.
const FIELD_H: f32 = 32.0;
const FIELD_RADIUS: f32 = 4.0;

/// A read-only Win11 text field.
///
/// Fluent's text fields have no plain outline: `TextControlElevationBorderBrush`
/// is a 2px vertical gradient from `ControlStrokeColorDefault` to
/// `ControlStrongStrokeColorDefault`, which reads as a slightly heavier line
/// along the bottom edge. A uniform border cannot express that, so this paints
/// the light stroke all round and overlays a 1px strong stroke on the bottom.
pub fn text_field(value: &str, p: &Palette) -> gpui::AnyElement {
    div()
        .relative()
        .w_full()
        .h(px(FIELD_H))
        .px(px(11.))
        .rounded(px(FIELD_RADIUS))
        .bg(argb(p.control))
        .border_1()
        .border_color(argb(p.control_stroke))
        .flex()
        .items_center()
        .child(
            text(BODY)
                .text_ellipsis()
                .text_color(argb(p.text))
                .child(value.to_owned()),
        )
        // The heavier bottom edge.
        .child(
            div()
                .absolute()
                .bottom(px(0.))
                .left(px(1.))
                .right(px(1.))
                .h(px(1.))
                .bg(argb(p.control_strong_stroke)),
        )
        .into_any_element()
}

/// A Win11 `Card` (`Card.xaml`): `LayerFillColorDefault` fill,
/// `CardStrokeColorDefault` outline, 12px radius and 16px padding — the
/// container every settings group on this page is built from.
pub fn card(
    key: &'static str,
    p: &Palette,
    children: impl IntoIterator<Item = gpui::AnyElement>,
) -> gpui::AnyElement {
    div()
        .debug_selector(move || key.into())
        .w_full()
        .p(px(16.))
        .rounded(px(CARD_RADIUS))
        .bg(argb(p.layer))
        .border_1()
        .border_color(argb(p.card_stroke))
        .flex()
        .flex_col()
        .gap(px(12.))
        .children(children)
        .into_any_element()
}

/// Severity of an InfoBar, WinUI's `InfoBarSeverity` (the shell has no
/// purely informational message, so that level is not modelled).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    /// `Success` — `SystemFillColorSuccess`.
    Success,
    /// `Warning` — `SystemFillColorCaution`.
    Warning,
    /// `Error` — `SystemFillColorCritical`.
    Error,
}

impl Severity {
    /// `(background, icon circle)` colours.
    fn colours(self, p: &Palette) -> (u32, u32) {
        match self {
            Self::Success => (p.success_bg, p.success),
            Self::Warning => (p.caution_bg, p.caution),
            Self::Error => (p.critical_bg, p.critical),
        }
    }

    /// The glyph WinUI's standard icon paints inside the severity circle.
    const fn glyph(self) -> (Icon, bool) {
        match self {
            Self::Success => (Icon::Checkmark, true),
            Self::Error => (Icon::Dismiss, true),
            Self::Warning => (Icon::Warning, false),
        }
    }
}

/// A WinUI `InfoBar` (`InfoBar.xaml`): 48px minimum height, the shared
/// `ControlCornerRadius`, the `SystemFillColor*Background` tint with a
/// `CardStrokeColorDefault` outline, a 16px severity circle whose glyph is
/// the inverse text colour 14px after the 16px left inset, a `BodyStrong`
/// title and a `Body` message, and a 38px subtle close button.
pub fn info_bar(
    severity: Severity,
    title: Option<&str>,
    message: &str,
    action: Option<(&str, ClickHandler)>,
    p: &Palette,
    on_close: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> gpui::AnyElement {
    let (bg, circle) = severity.colours(p);
    let (glyph, filled) = severity.glyph();
    let badge = div()
        .w(px(16.))
        .h(px(16.))
        .flex_shrink_0()
        .rounded_full()
        .bg(argb(circle))
        .flex()
        .items_center()
        .justify_center()
        .child(icon(glyph, 12.0, p.on_accent, filled));
    let action_el = action.map(|(label, handler)| {
        div().pt(px(2.)).child(hyperlink_button(
            SharedString::from("info-bar-action"),
            None,
            label,
            true,
            p,
            handler,
        ))
    });
    div()
        .debug_selector(|| "info-bar".into())
        .w_full()
        .min_h(px(48.))
        .flex()
        .flex_row()
        .items_center()
        .pl(px(16.))
        .rounded(px(BTN_RADIUS))
        .bg(argb(bg))
        .border_1()
        .border_color(argb(p.card_stroke))
        .child(badge)
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .flex()
                .flex_col()
                .py(px(8.))
                .pl(px(14.))
                .pr(px(16.))
                .gap(px(2.))
                .children(title.map(|t| {
                    text(BODY_STRONG)
                        .text_color(argb(p.text))
                        .child(t.to_owned())
                        .into_any_element()
                }))
                .child(
                    text(BODY)
                        .text_color(argb(p.text))
                        .child(message.to_owned()),
                )
                .children(action_el),
        )
        .child(icon_button(
            SharedString::from("info-bar-close"),
            Icon::Dismiss,
            16.0,
            38.0,
            p.text,
            p,
            on_close,
        ))
        .into_any_element()
}

/// Bottom status bar as a WinUI compact footer / `CommandBar` strip: a 36px
/// `SolidBackgroundFillColorSecondary` band separated by `DividerStrokeColorDefault`,
/// holding 28px subtle items (14px icon + 12px `Caption` label, 7px radius)
/// and a 1x14 `DividerStrokeColorDefault` vertical separator between version
/// and the quit icon button.
pub fn status_bar(
    version: &str,
    log_open: bool,
    p: &Palette,
    on_log: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    on_quit: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> gpui::AnyElement {
    div()
        .debug_selector(|| "status-bar".into())
        .h(px(STATUS_BAR_H))
        .flex_shrink_0()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(4.))
        .px(px(8.))
        .bg(argb(p.bg_secondary))
        .border_t_1()
        .border_color(argb(p.divider))
        .child(status_bar_item(
            SharedString::from("status-log"),
            Icon::DocumentText,
            "日志",
            log_open,
            p,
            on_log,
        ))
        .child(div().flex_1())
        .child(
            div().px(px(8.)).child(
                text(CAPTION)
                    .text_color(argb(p.text_secondary))
                    .child(format!("v{version}")),
            ),
        )
        .child(
            div()
                .w(px(1.))
                .h(px(14.))
                .flex_shrink_0()
                .bg(argb(p.divider)),
        )
        .child(icon_button(
            SharedString::from("status-quit"),
            Icon::Power,
            14.0,
            28.0,
            p.text_secondary,
            p,
            on_quit,
        ))
        .into_any_element()
}

/// One interactive WinUI `StatusBarItem`.
fn status_bar_item(
    id: SharedString,
    glyph: Icon,
    caption: &str,
    active: bool,
    p: &Palette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> gpui::AnyElement {
    // An open drawer keeps its toggle tinted, like a selected tab.
    let rest = if active {
        p.subtle_pressed
    } else {
        0x0000_0000
    };
    let fg = if active { p.text } else { p.text_secondary };
    div()
        .id(id.clone())
        .debug_selector({
            let id = id.clone();
            move || id.to_string()
        })
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.))
        .px(px(8.))
        .h(px(28.))
        .rounded(px(BTN_RADIUS))
        .cursor_pointer()
        .bg(argb(rest))
        .hover(move |style| style.bg(argb(p.subtle_hover)))
        .active(move |style| style.bg(argb(p.subtle_pressed)))
        .on_click(on_click)
        .child(icon(glyph, 14.0, fg, active))
        .child(text(CAPTION).text_color(argb(fg)).child(caption.to_owned()))
        .into_any_element()
}

/// The set of Fluent System Icons the shell uses.
///
/// These are Microsoft's own icons (MIT), vendored under `assets/icons`. The
/// Regular weight is the resting state and the Filled weight marks an active
/// or selected control, which is the Fluent convention.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Icon {
    Notifications,
    Transfer,
    Clipboard,
    Account,
    Settings,
    /// Mirror lock control.
    Lock,
    /// Mirror panel control.
    Panel,
    /// Mirror muted control.
    Muted,
    /// Mirror speaker control.
    Speaker,
    /// Mirror pin control.
    Pin,
    /// Mirror recents control.
    Recents,
    /// Mirror home control.
    Home,
    /// Mirror back control.
    Back,
    /// A tick, for checked boxes and success states.
    Checkmark,
    /// Power, for quitting.
    Power,
    /// A page, for the log drawer and staged files.
    DocumentText,
    /// A single circular arrow, for refresh and busy states.
    ArrowClockwise,
    /// An X, for dismissing.
    Dismiss,
    /// A phone, for a discovered device.
    Phone,
    Computer,
    Tablet,
    /// An up arrow, for sending.
    ArrowUpload,
    /// A down arrow, for receiving.
    ArrowDownload,
    /// An open folder, for revealing a file.
    FolderOpen,
    /// A clock with an arrow, for history.
    History,
    /// A warning triangle.
    Warning,
    /// A screen casting to a display, for mirroring the phone.
    Cast,
}

/// Display-only fallback for advertisements with a name but no model.
/// Never use it to determine protocol capabilities or account membership.
pub fn device_icon(name: &str) -> Icon {
    let name = name.trim();
    let lower = name.to_ascii_lowercase();
    if lower.contains("book")
        || lower.contains("thinkpad")
        || lower.contains("laptop")
        || lower.contains("电脑")
        || lower.contains("笔记本")
        || lower.contains("windows")
        || name == "小米设备"
    {
        Icon::Computer
    } else if lower.contains("pad") || lower.contains("tablet") || name.contains("平板") {
        Icon::Tablet
    } else if mc_core::peers::xiaomi_model(name).is_some()
        || name.contains("手机")
        || lower.contains("phone")
    {
        Icon::Phone
    } else {
        Icon::Computer
    }
}

impl Icon {
    /// Asset path of this icon in the requested weight. Icons without a
    /// filled variant are only vendored in the Regular weight.
    #[must_use]
    pub const fn path(self, filled: bool) -> &'static str {
        match (self, filled) {
            (Self::Lock, _) => "icons/mirror-lock.svg",
            (Self::Panel, _) => "icons/mirror-panel.svg",
            (Self::Muted, _) => "icons/mirror-muted.svg",
            (Self::Speaker, _) => "icons/mirror-speaker.svg",
            (Self::Pin, _) => "icons/mirror-pin.svg",
            (Self::Recents, _) => "icons/mirror-recents.svg",
            (Self::Home, _) => "icons/mirror-home.svg",
            (Self::Back, _) => "icons/mirror-back.svg",
            (Self::Checkmark, false) => "icons/checkmark-regular.svg",
            (Self::Checkmark, true) => "icons/checkmark-filled.svg",
            (Self::Power, false) => "icons/power-regular.svg",
            (Self::Power, true) => "icons/power-filled.svg",
            (Self::DocumentText, false) => "icons/document-text-regular.svg",
            (Self::DocumentText, true) => "icons/document-text-filled.svg",
            (Self::ArrowClockwise, _) => "icons/arrow-clockwise-regular.svg",
            (Self::Dismiss, false) => "icons/dismiss-regular.svg",
            (Self::Dismiss, true) => "icons/dismiss-filled.svg",
            (Self::Computer, _) => "icons/computer.svg",
            (Self::Tablet, _) => "icons/tablet.svg",
            (Self::Phone, false) => "icons/phone-regular.svg",
            (Self::Phone, true) => "icons/phone-filled.svg",
            (Self::ArrowUpload, false) => "icons/arrow-upload-regular.svg",
            (Self::ArrowUpload, true) => "icons/arrow-upload-filled.svg",
            (Self::ArrowDownload, _) => "icons/arrow-download-regular.svg",
            (Self::FolderOpen, _) => "icons/folder-open-regular.svg",
            (Self::History, _) => "icons/history-regular.svg",
            (Self::Warning, _) => "icons/warning-regular.svg",
            (Self::Notifications, _) => "icons/nav-notifications.svg",
            (Self::Transfer, _) => "icons/nav-transfer.svg",
            (Self::Clipboard, _) => "icons/nav-clipboard.svg",
            (Self::Account, _) => "icons/nav-account.svg",
            (Self::Settings, _) => "icons/nav-settings.svg",
            (Self::Cast, _) => "icons/cast-regular.svg",
        }
    }
}

/// Renders a Fluent icon at `size`, tinted with `colour`.
///
/// gpui tints an SVG with the element's `text_color`, so the same asset works
/// in both themes without shipping per-theme copies.
pub fn icon(glyph: Icon, size: f32, colour: u32, filled: bool) -> gpui::AnyElement {
    gpui::svg()
        .path(glyph.path(filled))
        .w(px(size))
        .h(px(size))
        .flex_shrink_0()
        .text_color(argb(colour))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fade layer must play a fresh animation on every transition: the
    /// animation direction is part of the id, so showing and leaving cannot
    /// share one (which kept the finished state and snapped the tint).
    #[test]
    fn fade_animation_ids_differ_per_state() {
        let shown = fade_animation_id("send-box-hover", HoverState::Shown);
        let leaving = fade_animation_id("send-box-hover", HoverState::Leaving);
        let other = fade_animation_id("send-box-drag", HoverState::Shown);
        assert_ne!(shown, leaving, "showing and leaving must use different ids");
        assert_ne!(shown, other, "different layers must not share an id");
        assert_ne!(leaving, other);
    }

    /// The WinUI `ToggleSwitch` knob storyboards: 12x12 at rest, 14x14 on
    /// hover, 17x14 while pressed, always 3px in from its active edge inside
    /// the 40x20 track.
    #[test]
    fn switch_knob_geometry_matches_winui() {
        let v = |on, hovered, pressed| SwitchVisual {
            on,
            hovered,
            pressed,
        };
        assert_eq!(switch_knob(v(false, false, false)), (3.0, 4.0, 12.0, 12.0));
        assert_eq!(switch_knob(v(true, false, false)), (25.0, 4.0, 12.0, 12.0));
        assert_eq!(switch_knob(v(false, true, false)), (3.0, 3.0, 14.0, 14.0));
        assert_eq!(switch_knob(v(true, true, false)), (23.0, 3.0, 14.0, 14.0));
        assert_eq!(switch_knob(v(false, false, true)), (3.0, 3.0, 17.0, 14.0));
        assert_eq!(switch_knob(v(true, false, true)), (20.0, 3.0, 17.0, 14.0));
    }

    #[test]
    fn palette_follows_window_appearance() {
        assert_eq!(
            palette(WindowAppearance::Dark).bg,
            palette(WindowAppearance::VibrantDark).bg,
        );
        assert_ne!(
            palette(WindowAppearance::Dark).bg,
            palette(WindowAppearance::Light).bg
        );
    }

    /// Passing a relative asset path string straight to `gpui::img` turns it
    /// into `Resource::Uri` because `http::Uri::from_str` accepts relative
    /// paths. Pin that `brand_logo_source` stays `Resource::Embedded`.
    #[test]
    fn brand_logo_uses_embedded_resource() {
        assert!(matches!(
            brand_logo_source(),
            gpui::ImageSource::Resource(gpui::Resource::Embedded(path))
                if path.as_ref() == BRAND_LOGO_PATH
        ));
    }

    /// WinUI writes alpha first, gpui reads it last. Getting this backwards
    /// once turned the panel cyan and invisible, so it is pinned by tests.
    #[test]
    fn argb_keeps_alpha_in_the_last_byte() {
        // ControlFillColorDefault (light): 70% white.
        let c = argb(0xB3FF_FFFF);
        assert!((c.r - 1.0).abs() < 1e-6);
        assert!((c.a - 0xB3 as f32 / 255.0).abs() < 1e-6, "alpha {}", c.a);
    }

    #[test]
    fn argb_reads_text_primary_as_near_black() {
        // TextFillColorPrimary (light) is #FF19253A.
        let c = argb(0xE400_0000);
        assert!(c.r < 1e-6 && c.g < 1e-6 && c.b < 1e-6);
        assert!((c.a - 0xE4 as f32 / 255.0).abs() < 1e-6, "alpha {}", c.a);
    }

    /// `argb(0xffffff)` is alpha 0, which is how the logo glyph, the stop
    /// button label and the login QR code all once turned invisible. Opaque
    /// `#RRGGBB` literals must go through `opaque`, and this pins that: no
    /// call site may hand `argb` fewer than eight hex digits (the fully
    /// transparent "no fill at rest" value is the one exception).
    #[test]
    fn rgb_literals_never_go_through_argb() {
        let needle = format!("argb({}", "0x");
        for (file, source) in [
            ("ui.rs", include_str!("ui.rs")),
            ("app.rs", include_str!("app.rs")),
        ] {
            for (index, line) in source.lines().enumerate() {
                let code = line.split("//").next().unwrap_or("");
                for (at, _) in code.match_indices(&needle) {
                    let digits: String = code[at + needle.len()..]
                        .chars()
                        .take_while(|c| c.is_ascii_hexdigit() || *c == '_')
                        .filter(char::is_ascii_hexdigit)
                        .collect();
                    assert!(
                        digits.len() >= 8 || digits.chars().all(|c| c == '0'),
                        "{file}:{} hands argb an RGB literal: {}",
                        index + 1,
                        line.trim()
                    );
                }
            }
        }
        assert!((opaque(0xFF_FF_FF).a - 1.0).abs() < 1e-6);
    }

    /// Accent hover / pressed (`AccentFillColorSecondary` / `Tertiary`) are
    /// the same hue at 0.9 / 0.8 opacity — never a different ramp step.
    #[test]
    fn accent_hover_and_pressed_step_down_in_alpha() {
        for appearance in [WindowAppearance::Light, WindowAppearance::Dark] {
            let p = palette(appearance);
            for step in [p.accent_hover, p.accent_pressed] {
                assert_eq!(step & 0x00FF_FFFF, p.accent & 0x00FF_FFFF);
            }
            assert_eq!(p.accent_hover >> 24, 0xE6);
            assert_eq!(p.accent_pressed >> 24, 0xCC);
        }
    }

    /// Keep the status surfaces opaque in both themes.
    #[test]
    fn status_tints_match_the_panel_palette() {
        let light = palette(WindowAppearance::Light);
        assert_eq!(light.success_bg, 0xFFDE_F7EB);
        assert_eq!(light.critical_bg, 0xFFFD_E7E9);
        assert_eq!(light.caution_bg, 0xFFFF_F4CE);
        assert_eq!(light.attention, 0xFF25_63DB);
        let dark = palette(WindowAppearance::Dark);
        assert_eq!(dark.success_bg, 0xFF16_3E37);
        assert_eq!(dark.critical_bg, 0xFF44_2726);
        assert_eq!(dark.caution_bg, 0xFF43_3519);
    }

    /// The type ramp is the Fluent 2 ramp, unaltered: the Pivot-sized 24px
    /// labels that once made the tabs read as headlines must not come back.
    #[test]
    fn type_ramp_matches_fluent() {
        assert_eq!((CAPTION.size, CAPTION.line), (12.0, 16.0));
        assert_eq!((BODY.size, BODY.line), (14.0, 20.0));
        assert_eq!((BODY_STRONG.size, BODY_STRONG.line), (14.0, 20.0));
        assert_eq!(BODY_STRONG.weight, FontWeight::SEMIBOLD);
        assert_eq!((SUBTITLE.size, SUBTITLE.line), (20.0, 28.0));
    }

    #[test]
    fn unknown_model_uses_computer_icon() {
        for name in [
            "EMM",
            "emm",
            "小米设备",
            "",
            "MS-7D42",
            "Redmi Book Pro",
            "ThinkPad",
        ] {
            assert_eq!(device_icon(name), Icon::Computer);
        }
        assert_eq!(device_icon("Redmi K70 Pro"), Icon::Phone);
        assert_eq!(device_icon("Xiaomi Pad 6 Pro"), Icon::Tablet);
    }
    #[test]
    fn panel_fits_short_work_areas() {
        assert_eq!(panel_height(720.), PANEL_H);
        assert_eq!(panel_height(576.), 552.);
        assert_eq!(panel_height(504.), PANEL_MIN_H);
    }

    #[test]
    fn navigation_marker_stays_inside_each_item() {
        for index in 0_u8..5 {
            let top = HEADER_PAD + f32::from(index) * NAV_STEP;
            assert_eq!(marker_top(index) + NAV_MARK_H / 2., top + NAV_ITEM_H / 2.);
            assert!(top + NAV_ITEM_H < PANEL_H - STATUS_BAR_H - TITLEBAR_H);
        }
    }

    #[test]
    fn text_tokens_are_visible_in_both_themes() {
        for appearance in [WindowAppearance::Light, WindowAppearance::Dark] {
            let p = palette(appearance);
            for colour in [
                p.text,
                p.text_secondary,
                p.accent,
                p.on_accent,
                p.success,
                p.critical,
                p.attention,
            ] {
                assert_ne!(colour >> 24, 0, "token {colour:#010X} is fully transparent");
            }
        }
    }

    /// WCAG relative luminance of a token, after `argb` resolves its alpha.
    ///
    /// Compositing matters: a 70%-opaque white layer over the dark background
    /// is a different colour from solid white, so the contrast maths has to
    /// blend first. This is the check that would have caught the byte-order bug
    /// immediately, since invisible text has no contrast at all.
    /// Flattens a possibly semi-transparent colour over an opaque one.
    fn over(fg: (f32, f32, f32, f32), bg: (f32, f32, f32, f32)) -> (f32, f32, f32, f32) {
        let (fr, fg_, fb, fa) = fg;
        let (br, bg_, bb, _) = bg;
        (
            fr * fa + br * (1.0 - fa),
            fg_ * fa + bg_ * (1.0 - fa),
            fb * fa + bb * (1.0 - fa),
            1.0,
        )
    }

    fn channels(colour: u32) -> (f32, f32, f32, f32) {
        let c = argb(colour);
        (c.r, c.g, c.b, c.a)
    }

    fn relative_luminance(c: (f32, f32, f32, f32)) -> f32 {
        let linear = |v: f32| {
            if v <= 0.039_28 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * linear(c.0) + 0.7152 * linear(c.1) + 0.0722 * linear(c.2)
    }

    /// Contrast of `fg` on `surface`, where `surface` may itself be a
    /// semi-transparent layer over `base`.
    ///
    /// Both steps matter: a field's `ControlFillColorDefault` is only ~6%
    /// white, so treating it as an opaque colour would compare white text
    /// against white. Flattening it onto the window background first is what
    /// makes the number match what the screen shows.
    fn contrast(fg: u32, surface: u32, base: u32) -> f32 {
        let backdrop = over(channels(surface), channels(base));
        let front = over(channels(fg), backdrop);
        let (a, b) = (relative_luminance(front), relative_luminance(backdrop));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    /// Every text token must stay readable on the surface it sits on.
    ///
    /// Without this, a channel-order mistake can make text fully transparent
    /// while every unit test still passes — which is exactly what happened.
    #[test]
    fn text_stays_readable_on_every_background() {
        for appearance in [WindowAppearance::Light, WindowAppearance::Dark] {
            let p = palette(appearance);
            for (label, fg, surface, base) in [
                ("text on background", p.text, p.bg, p.bg),
                ("secondary text on background", p.text_secondary, p.bg, p.bg),
                (
                    "secondary text on footer",
                    p.text_secondary,
                    p.bg_secondary,
                    p.bg,
                ),
                ("text on a card", p.text, p.layer, p.bg),
                ("secondary text on a card", p.text_secondary, p.layer, p.bg),
                ("label on an accent fill", p.on_accent, p.accent, p.bg),
                ("accent text on background", p.accent_text, p.bg, p.bg),
                ("empty list icon", p.accent_text, p.accent_tint(0x16), p.bg),
                ("history icon", p.text_secondary, p.layer, p.bg),
                ("send box text", p.accent_text, p.accent_tint(0x0A), p.bg),
                ("selected badge", p.accent_text, p.accent_tint(0x18), p.bg),
                ("text in a field", p.text, p.control, p.bg),
                (
                    "InfoBar text on the success tint",
                    p.text,
                    p.success_bg,
                    p.bg,
                ),
                (
                    "InfoBar text on the error tint",
                    p.text,
                    p.critical_bg,
                    p.bg,
                ),
                (
                    "InfoBar text on the caution tint",
                    p.text,
                    p.caution_bg,
                    p.bg,
                ),
                (
                    "InfoBar glyph on the success circle",
                    p.on_accent,
                    p.success,
                    p.bg,
                ),
                (
                    "InfoBar glyph on the critical circle",
                    p.on_accent,
                    p.critical,
                    p.bg,
                ),
                (
                    "InfoBar glyph on the attention circle",
                    p.on_accent,
                    p.attention,
                    p.bg,
                ),
                (
                    "badge text on the success tint",
                    p.success,
                    p.success_bg,
                    p.bg,
                ),
                (
                    "direction glyph on the success tint",
                    p.success,
                    p.success_bg,
                    p.bg,
                ),
                (
                    "direction glyph on the attention tint",
                    p.attention,
                    p.attention_bg,
                    p.bg,
                ),
            ] {
                let ratio = contrast(fg, surface, base);
                assert!(
                    ratio >= 3.0,
                    "{appearance:?}: {label} has contrast {ratio:.2}:1"
                );
            }
        }
    }
}
