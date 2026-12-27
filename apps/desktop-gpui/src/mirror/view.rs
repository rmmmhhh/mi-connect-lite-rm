//! The mirror window: phone screen or standalone application window with
//! pointer/touch/scroll/pinch, keyboard & IME + paste, bottom navigation bar,
//! window pinning, local audio volume, display density presets, app relay, cross-device file drag-and-drop, and Windows Hello unlock.

mod chrome;

use std::cell::Cell;
use std::ops::Range;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use gpui::prelude::FluentBuilder;
use gpui::{
    App, AppContext, Bounds, Context, Corners, EntityInputHandler, FocusHandle, Focusable,
    InteractiveElement, IntoElement, KeyDownEvent, KeyUpEvent, MouseButton, ParentElement, Pixels,
    Render, ScrollDelta, SharedString, Size, StatefulInteractiveElement, Styled, UTF16Selection,
    Window, canvas, div, point, px, rgba, size,
};
use mc_clipboard::pasteboard::{Pasteboard, SystemPasteboard};
use mc_core::mirror::{AppDisplayScale, app_viewport_for_logical_size};
use mc_daemon::native_mirror::{DragFileEntry, MirrorInputCommand, MirrorStateEvent};
use mc_mirror::input::{
    FitRect, PhonePoint, PinchTransform, android_key, escape_command, fit_rect, to_phone_point,
    touchpad_scroll_pixels, trackpad_pinch_scale, trackpad_scroll_anchor,
    wheel_swipe_path_with_density,
};
use mc_mirror::wire::{
    CommandType, DragAction, FingerCoord, MouseAction, ProtoFinger, TouchAction,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

use crate::ui::{self, argb};

use super::{MirrorLink, MirrorSession, SubscreenSession};

/// How often the view polls for a new frame or state, in milliseconds.
///
/// A frame can only be painted after a tick has noticed it. With live 30–60 fps
/// mirror streams and a render pass that itself takes several milliseconds, a
/// 16 ms poll landed near 30–35 Hz painted frames; 4 ms leaves headroom for a
/// 60 Hz display and keeps the extra queueing delay small. The poll is cheap
/// when there is nothing new (it only locks the frame slot / event queue).
const TICK_MS: u64 = 4;
/// Wheel Moves are sent synchronously so the page reaches its target at once.
/// Only lifting is delayed: hold the endpoint for 128ms (> Android
/// VelocityTracker's ~100ms horizon) and re-send stationary Moves every 32ms.
const WHEEL_RELEASE_HOLD_TICKS: u32 = 32;
const WHEEL_RELEASE_STILL_TICKS: u32 = 8;
/// Height of the navigation strip, in logical pixels.
const MIRROR_CHROME_H: f32 = 46.0;
/// Match macOS's standalone canvas exactly (1080×720, 3:2). Device logs show
/// Xiaohongshu itself letterboxes its UI inside that frame, so shrinking the
/// window to 20:9 only changed the outer shape and was wrong. GPUI bounds are
/// the Windows client area, so add only the bottom dock.
pub(crate) const APP_WINDOW_WIDTH: f32 = 1080.0;
pub(crate) const APP_WINDOW_CANVAS_HEIGHT: f32 = 720.0;
pub(crate) const APP_WINDOW_HEIGHT: f32 = APP_WINDOW_CANVAS_HEIGHT + MIRROR_CHROME_H;
static NEXT_DRAG_SESSION_ID: AtomicU64 = AtomicU64::new(1);

/// State for the already-positioned wheel drag whose finger is still resting
/// on the endpoint waiting for zero velocity before a fling-free Up.
struct WheelRelease {
    endpoint: PhonePoint,
    hold_ticks: u32,
}

/// Live geometry for a continuous Windows Precision Touchpad pinch.
struct TrackpadPinchState {
    transform: PinchTransform,
    scale: f32,
    points: [PhonePoint; 2],
}

/// One continuously moving precision-touchpad scroll finger. Fractional phone
/// pixels accumulate between GPUI events instead of being rounded away.
struct TrackpadScrollState {
    x: f32,
    y: f32,
    /// Last delivered position; `None` until intentional movement crosses the
    /// start threshold and the finger is actually put Down.
    sent: Option<PhonePoint>,
}

/// Content size for a primary mirror window after the phone rotates.
///
/// Mirrors the macOS client's `fittedContentSize`: prefer the current canvas
/// height, preserve the phone aspect ratio, cap the width to 86% of the usable
/// display, and keep at least the normal window minimum for very narrow
/// phones. `restore` is the portrait content size captured before entering
/// landscape, restored verbatim (clamped to the display) on the way back.
fn fitted_mirror_content_size(
    phone_w: u32,
    phone_h: u32,
    rail_width: f32,
    current_h: f32,
    visible_w: f32,
    visible_h: f32,
    restore: Option<(f32, f32)>,
) -> (f32, f32) {
    let margin = 12.0;
    let max_w = (visible_w - 2.0 * margin).max(320.0);
    let max_h = (visible_h - 2.0 * margin).max(540.0);
    if let Some((w, h)) = restore {
        let scale = (max_w / w).min(max_h / h).min(1.0);
        return ((w * scale).round(), (h * scale).round());
    }
    let phone_ratio = phone_w as f32 / phone_h.max(1) as f32;
    let aspect = phone_ratio.clamp(0.25, 4.0);
    let max_canvas_w = (visible_w * 0.86 - rail_width).max(320.0 - rail_width);
    let max_canvas_h = (visible_h - 2.0 * margin - MIRROR_CHROME_H).max(300.0);
    let mut canvas_h = (current_h - MIRROR_CHROME_H).clamp(300.0, max_canvas_h);
    let mut canvas_w = canvas_h * aspect;
    if canvas_w > max_canvas_w {
        let scale = max_canvas_w / canvas_w;
        canvas_w *= scale;
        canvas_h *= scale;
    }
    (
        (canvas_w + rail_width).max(320.0).round(),
        (canvas_h + MIRROR_CHROME_H).max(540.0).round(),
    )
}

pub(crate) type ScaleChanged = Rc<dyn Fn(AppDisplayScale, &mut App)>;

/// Configuration describing what kind of mirror window [`MirrorView`] displays.
#[derive(Clone)]
pub struct MirrorWindowConfig {
    /// Window title before connection status is appended.
    pub title: String,
    /// Phone display name.
    pub peer_name: String,
    /// Initial local audio volume (`0.0` muted .. `1.0`).
    pub initial_volume: f32,
    /// Shared user-selected mouse wheel travel in phone pixels per scroll line.
    pub wheel_pixels_per_line: Arc<AtomicU32>,
    /// Explicit saves apply to every window, even if the default is unchanged.
    pub default_volume: Option<gpui::Entity<f32>>,
    /// Inbox directory where files dragged out from the phone are saved.
    pub inbox_dir: PathBuf,
    /// Whether this window is a standalone application / relay subscreen.
    pub is_app_window: bool,
    /// Active display scale preset for standalone app windows.
    pub display_scale: AppDisplayScale,
    /// Whether Windows Hello biometric unlock is enabled in Settings.
    pub windows_hello_enabled: Arc<AtomicBool>,
    /// Whether the Windows OEM HEVC Video Extension (or another HEVC MFT) is installed.
    pub hevc_available: bool,
    /// Updates the root panel's default scale for subsequent windows.
    pub on_scale_changed: Option<ScaleChanged>,
    /// Optional callback to show the main mirror window (used from app-relay windows).
    pub on_show_main: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl Default for MirrorWindowConfig {
    fn default() -> Self {
        Self {
            title: "投屏".to_owned(),
            peer_name: "小米手机".to_owned(),
            initial_volume: crate::settings::DEFAULT_MIRROR_VOLUME,
            wheel_pixels_per_line: Arc::new(AtomicU32::new(
                mc_mirror::input::DEFAULT_WHEEL_SWIPE_PIXELS_PER_LINE,
            )),
            default_volume: None,
            inbox_dir: crate::settings::Settings::default_inbox_dir(),
            is_app_window: false,
            display_scale: AppDisplayScale::default(),
            windows_hello_enabled: Arc::new(AtomicBool::new(true)),
            hevc_available: true,
            on_scale_changed: None,
            on_show_main: None,
        }
    }
}

/// Ownership of the underlying streaming session(s); held purely for RAII Drop.
#[allow(dead_code)]
pub enum SessionOwner {
    /// Primary phone screen mirror.
    Primary(MirrorSession),
    #[cfg(all(test, feature = "headless-tests"))]
    Detached,
    /// Standalone application or relay subscreen (optionally keeping a hidden primary session alive).
    Subscreen {
        /// Active subscreen session.
        subscreen: SubscreenSession,
        /// Optional primary session kept alive solely to host this subscreen.
        backing_primary: Option<MirrorSession>,
    },
}

/// What the window shows about the session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Phase {
    /// Connecting the control channel.
    Connecting,
    /// The phone is asking the user to allow mirroring.
    AwaitingPhone,
    /// Pictures are arriving.
    Streaming {
        /// Video width in pixels.
        width: u32,
        /// Video height in pixels.
        height: u32,
        /// `"h264"` or `"hevc"`.
        codec: String,
    },
    /// The session ended; carries the reason.
    Stopped(String),
}

impl Phase {
    /// Headline for the overlay.
    #[must_use]
    pub fn title(&self) -> &'static str {
        match self {
            Self::Connecting => "正在连接手机…",
            Self::AwaitingPhone => "请在手机上允许投屏",
            Self::Streaming { .. } => "等待画面…",
            Self::Stopped(_) => "投屏已结束",
        }
    }

    /// A line under the headline, if the state needs one.
    #[must_use]
    pub fn detail(&self) -> Option<String> {
        match self {
            Self::Connecting => Some("手机与电脑需在同一网络，并登录同一小米账号".to_owned()),
            Self::AwaitingPhone => Some("手机上会弹出「允许投屏」确认，点允许后开始".to_owned()),
            Self::Streaming {
                width,
                height,
                codec,
            } => Some(format!("{width} × {height} · {codec}")),
            Self::Stopped(reason) if reason == "stopped" => None,
            Self::Stopped(reason) => Some(reason.clone()),
        }
    }

    /// Folds one session event into the phase.
    fn apply(&mut self, event: &MirrorStateEvent) {
        match event {
            MirrorStateEvent::Connecting => *self = Self::Connecting,
            MirrorStateEvent::AwaitingPhoneConfirmation => *self = Self::AwaitingPhone,
            MirrorStateEvent::Configured { .. } => {
                if matches!(self, Self::Stopped(_)) {
                    *self = Self::Connecting;
                }
            }
            MirrorStateEvent::Streaming {
                width,
                height,
                codec,
            } => {
                *self = Self::Streaming {
                    width: *width,
                    height: *height,
                    codec: codec.clone(),
                };
            }
            MirrorStateEvent::Stopped { reason } => *self = Self::Stopped(reason.clone()),
            _ => {}
        }
    }
}

/// Trust / biometric lock state reported by the phone.
#[derive(Debug, Clone, Default)]
struct TrustUiState {
    locked: bool,
    bound: bool,
    authenticating: bool,
    message: String,
}

/// Active outgoing PC -> phone drag state.
struct ActiveDragIn {
    session_id: u64,
    files: Vec<DragFileEntry>,
    last_x: i32,
    last_y: i32,
}

/// Received dragged-out file notice from the phone.
struct DragOutNotice {
    filename: String,
    saved_path: PathBuf,
}

/// Owner handle and the last on-screen video rectangle in physical pixels.
type OverlayRect = (isize, i32, i32, u32, u32);
type Reconnect = Box<dyn Fn(&App, Size<u32>, f32) -> Option<(MirrorLink, SessionOwner)>>;

/// The mirror window's root view.
pub struct MirrorView {
    config: MirrorWindowConfig,
    focus_handle: FocusHandle,
    link: MirrorLink,
    /// The session this window owns, if any; dropped with the window.
    owner: Option<SessionOwner>,
    reconnect: Option<Reconnect>,
    phase: Phase,
    /// Phone video size as of the last render.
    video: Size<u32>,
    /// Whether the last observed phone shape was landscape (`None` before the
    /// first configured video size). Orientation changes trigger a window fit.
    last_auto_landscape: Option<bool>,
    /// Primary-mirror content size captured before rotating to landscape.
    portrait_content_size: Option<(f32, f32)>,
    /// Fitted picture rectangle inside the canvas, written by prepaint.
    fit: Rc<Cell<FitRect>>,
    /// Canvas bounds in window coordinates, written by prepaint.
    canvas: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// Canvas size last handed to the decoder, so resizes are forwarded once.
    fitted_for: Rc<Cell<Size<u32>>>,
    /// Physical-pixel canvas size last handed to the decoder. GPUI paints
    /// logical bounds, but at 150%/175% DPI those cover far more real pixels;
    /// the decoder must fit that physical box or the framebuffer is upscaled.
    decoder_fit: Rc<Cell<Size<u32>>>,
    /// Last logical canvas size reported to `ResizeApplication` (app windows only).
    last_app_resize: Rc<Cell<Size<u32>>>,
    /// Debounce timer for sending `ResizeApplication` after edge drag.
    pending_app_resize_at: Option<Instant>,
    /// Whether the first standalone-app stream has forced a tablet viewport
    /// correction (HyperOS may ignore the viewport in the initial Open request).
    initial_app_viewport_synced: bool,
    /// macOS `requestedLandscape`: the first portrait status only requests a
    /// landscape-shaped viewport; the saved scale is force-applied again once
    /// the phone actually reports landscape streaming dimensions.
    app_requested_landscape: bool,
    /// Delayed distinct-width nudge followed by the canonical viewport. HyperOS
    /// deduplicates an immediate identical second Resize; a real window drag
    /// works because it changes the requested width.
    app_viewport_retry_at: Option<Instant>,
    /// Number of scheduled nudge/canonical messages already sent (max 4).
    app_viewport_retry_stage: u8,
    /// The atlas image painted by the previous frame, dropped by the next.
    painted: Rc<Cell<Option<Arc<gpui::RenderImage>>>>,
    /// Sequence of the frame last painted.
    painted_seq: Rc<Cell<u64>>,
    /// Whether the left button is down on the phone.
    pressed: bool,
    /// Mouse-wheel touch whose movement finished synchronously; only its
    /// stationary release tail is driven by the ticker.
    wheel_release: Option<WheelRelease>,
    /// Continuous precision-touchpad scroll finger while GPUI reports Pixels.
    trackpad_scroll: Option<TrackpadScrollState>,
    /// Active native touchpad pinch transform, or `None` outside a gesture.
    trackpad_pinch: Option<TrackpadPinchState>,
    /// After an edge-triggered trackpad Up, ignore the rest of Windows'
    /// host-inertia stream until GPUI reports the gesture Ended.
    trackpad_scroll_finished_early: bool,
    /// Whether the window is pinned always-on-top.
    pinned: bool,
    rail_hidden: bool,
    /// Keep the canvas stable until Windows delivers the asynchronous resize.
    rail_resize_from: Option<Pixels>,
    last_normal: Option<[f32; 4]>,
    restored: bool,
    local_keys: Vec<String>,
    shown_title: String,
    /// Current local audio playback volume (`0.0` muted .. `1.0`).
    volume: mc_mirror::audio::PlaybackVolume,
    sound_until: Option<Instant>,
    sound_drag: bool,
    sound_track: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// Current lock/trust state from `Duo_Screen_Trust`.
    trust: TrustUiState,
    trust_dismissed: bool,
    /// Active outgoing PC -> phone drag-over session.
    active_drag: Option<ActiveDragIn>,
    /// Transient status banner inside the mirror window (drag status / app errors).
    notice: Option<(String, Instant)>,
    /// Most recent file dragged out from the phone, with "show in Explorer" shortcut.
    drag_out_file: Option<DragOutNotice>,
    /// A subscreen requested while the primary was still connecting or the
    /// phone was locked; opened automatically as soon as mirror is ready.
    pending_subscreen: Option<(String, String)>,
    /// Marked IME range (minimal stub so Windows IME commits reach `replace_text_in_range`).
    ime_marked: Option<String>,
    /// Text already committed by the WM_KEYDOWN path; consumes the duplicate
    /// WM_CHAR that Windows posts for the same printable key.
    pending_text_echo: Option<String>,
    /// Whether the missing-HEVC warning bar has been dismissed for this window.
    hevc_warning_dismissed: bool,
    /// Written by tooltip prepaint, before the root canvas is painted.
    tooltip_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    trust_bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    overlay_clip: Rc<Cell<Option<super::overlay::OverlayClip>>>,
    /// Last overlay geometry passed to `SetWindowPos`, avoiding per-frame churn.
    last_overlay_rect: Rc<Cell<Option<OverlayRect>>>,
    /// Last overlay visibility passed to `ShowWindow`, avoiding per-frame churn.
    last_overlay_visible: Rc<Cell<Option<(isize, bool)>>>,
}

impl Focusable for MirrorView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl MirrorView {
    /// Builds the view with explicit window configuration and starts the repaint ticker.
    pub fn new_with_config(
        link: MirrorLink,
        config: MirrorWindowConfig,
        cx: &mut Context<Self>,
    ) -> Self {
        let initial_volume = config.initial_volume.clamp(0.0, 1.0);
        if let Some(volume) = &config.default_volume {
            cx.observe(volume, |view, volume, cx| {
                view.apply_volume(*volume.read(cx));
                cx.notify();
            })
            .detach();
        }
        cx.spawn(async move |this, cx| {
            let mut last_report = Instant::now();
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(TICK_MS))
                    .await;
                if this
                    .update(cx, |view, cx| {
                        let mut dirty = view.fold_events();
                        if !view.sound_drag
                            && view
                                .sound_until
                                .is_some_and(|end| cx.background_executor().now() >= end)
                        {
                            view.sound_until = None;
                            dirty = true;
                        }
                        view.advance_wheel_release();
                        if view.try_open_pending_subscreen(cx) {
                            dirty = true;
                        }
                        if view.maybe_send_debounced_app_resize() {
                            dirty = true;
                        }
                        if view
                            .notice
                            .as_ref()
                            .is_some_and(|(_, exp)| Instant::now() >= *exp)
                        {
                            view.notice = None;
                            dirty = true;
                        }
                        if dirty || view.new_frame_arrived() {
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    break;
                }
                if last_report.elapsed() >= Duration::from_secs(2) {
                    last_report = Instant::now();
                    if let Some(line) = super::diag::take_summary() {
                        crate::logger::write_line("INFO", &line);
                    }
                }
            }
        })
        .detach();

        Self {
            config,
            focus_handle: cx.focus_handle(),
            link,
            owner: None,
            reconnect: None,
            phase: Phase::Connecting,
            video: size(0, 0),
            last_auto_landscape: None,
            portrait_content_size: None,
            fit: Rc::new(Cell::new(FitRect {
                x: 0.0,
                y: 0.0,
                w: 0.0,
                h: 0.0,
            })),
            canvas: Rc::new(Cell::new(None)),
            fitted_for: Rc::new(Cell::new(size(0, 0))),
            decoder_fit: Rc::new(Cell::new(size(0, 0))),
            last_app_resize: Rc::new(Cell::new(size(0, 0))),
            pending_app_resize_at: None,
            initial_app_viewport_synced: false,
            app_requested_landscape: false,
            app_viewport_retry_at: None,
            app_viewport_retry_stage: 0,
            painted: Rc::new(Cell::new(None)),
            painted_seq: Rc::new(Cell::new(0)),
            pressed: false,
            wheel_release: None,
            trackpad_scroll: None,
            trackpad_pinch: None,
            trackpad_scroll_finished_early: false,
            pinned: false,
            rail_hidden: false,
            rail_resize_from: None,
            last_normal: None,
            restored: false,
            local_keys: Vec::new(),
            shown_title: String::new(),
            volume: mc_mirror::audio::PlaybackVolume::new(initial_volume),
            sound_until: None,
            sound_drag: false,
            sound_track: Rc::default(),
            trust: TrustUiState::default(),
            trust_dismissed: false,
            active_drag: None,
            notice: None,
            drag_out_file: None,
            pending_subscreen: None,
            ime_marked: None,
            pending_text_echo: None,
            hevc_warning_dismissed: false,
            tooltip_bounds: Rc::default(),
            trust_bounds: Rc::default(),
            overlay_clip: Rc::default(),
            last_overlay_rect: Rc::new(Cell::new(None)),
            last_overlay_visible: Rc::new(Cell::new(None)),
        }
    }

    /// Fits the primary mirror window to a portrait/landscape phone rotation.
    ///
    /// The decoded picture already uses the new aspect through `fit_rect`; the
    /// missing piece was the window itself staying in its original tall shape,
    /// leaving a tiny landscape strip between huge black bars.
    fn maybe_fit_phone_orientation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.config.is_app_window || self.video.width == 0 || self.video.height == 0 {
            return;
        }
        let landscape = self.video.width > self.video.height;
        let first = self.last_auto_landscape.is_none();
        let previous = self.last_auto_landscape.replace(landscape);
        if first && self.restored {
            self.restored = false;
            return;
        }
        if !first && previous == Some(landscape) {
            return;
        }
        let size = window.viewport_size();
        let restore = if landscape {
            self.portrait_content_size = Some((f32::from(size.width), f32::from(size.height)));
            None
        } else if first {
            // First portrait frame: fit the opening window to the phone aspect
            // too, otherwise the default 420-wide window leaves side bars.
            None
        } else {
            self.portrait_content_size.take()
        };
        let phone = self.video;
        let rail = if self.rail_hidden { 0. } else { chrome::RAIL };
        window.defer(cx, move |window, cx| {
            let Some(display) = window.display(cx) else {
                return;
            };
            let visible = display.visible_bounds();
            let current = window.viewport_size();
            let (content_w, content_h) = fitted_mirror_content_size(
                phone.width,
                phone.height,
                rail,
                f32::from(current.height),
                f32::from(visible.size.width),
                f32::from(visible.size.height),
                restore,
            );
            crate::tray::fit_own_window_content(window, content_w, content_h, true);
        });
    }

    /// Keep window changes in memory and persist once, outside the frame loop.
    pub(crate) fn remember_layout(
        &mut self,
        layout: crate::settings::MirrorLayout,
        window: &mut Window,
        cx: &mut Context<Self>,
        save: impl FnOnce(crate::settings::MirrorLayout, &mut App) + 'static,
    ) {
        self.rail_hidden = layout.rail_hidden;
        self.restored = layout.bounds.is_some();
        self.last_normal = layout.bounds;
        cx.observe_window_bounds(window, |view, w, _| {
            if !w.is_fullscreen() && !w.is_maximized() {
                let b = w.bounds();
                if b.size.width >= px(320.)
                    && b.size.height >= px(540.)
                    && b.origin.x > px(-30000.)
                    && b.origin.y > px(-30000.)
                {
                    view.last_normal = Some([
                        b.origin.x.into(),
                        b.origin.y.into(),
                        b.size.width.into(),
                        b.size.height.into(),
                    ]);
                }
            }
        })
        .detach();
        cx.on_release(move |view, app| {
            let layout = crate::settings::MirrorLayout {
                bounds: view.last_normal,
                rail_hidden: view.rail_hidden,
                last_volume: Some(view.volume.gain()),
            };
            app.defer(move |app| save(layout, app));
        })
        .detach();
    }

    /// Builds the view around a live primary mirror session it owns.
    pub fn with_session(
        session: MirrorSession,
        config: MirrorWindowConfig,
        options: impl Fn(&App) -> Option<mc_daemon::native_mirror::MirrorOptions> + 'static,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut view = Self::new_with_config(session.link(), config, cx);
        view.owner = Some(SessionOwner::Primary(session));
        view.reconnect = Some(Box::new(move |app, fit, volume| {
            let session = MirrorSession::start(options(app)?, fit, volume);
            Some((session.link(), SessionOwner::Primary(session)))
        }));
        view
    }

    fn reconnect(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.phase, Phase::Stopped(_)) {
            return;
        }
        let Some(start) = &self.reconnect else { return };
        let Some((link, owner)) = start(cx, self.decoder_fit.get(), self.volume.gain()) else {
            self.phase = Phase::Stopped("暂时无法连接，请确认手机在线后重试".to_owned());
            cx.notify();
            return;
        };
        // The popup belongs to the window. Only the new decoder may present to it.
        let hwnd = self.link.overlay_hwnd.swap(0, Ordering::Relaxed);
        self.owner = Some(owner);
        link.overlay_hwnd.store(hwnd, Ordering::Relaxed);
        self.link = link;
        self.phase = Phase::Connecting;
        self.video = size(0, 0);
        self.painted_seq.set(0);
        self.trust = TrustUiState::default();
        self.trust_dismissed = false;
        self.pressed = false;
        self.wheel_release = None;
        self.trackpad_scroll = None;
        self.trackpad_pinch = None;
        self.active_drag = None;
        self.notice = None;
        cx.notify();
    }

    /// Builds the view around a standalone application or app-relay subscreen.
    pub fn with_subscreen(
        subscreen: SubscreenSession,
        backing_primary: Option<MirrorSession>,
        config: MirrorWindowConfig,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut view = Self::new_with_config(subscreen.link(), config, cx);
        view.owner = Some(SessionOwner::Subscreen {
            subscreen,
            backing_primary,
        });
        view
    }

    /// The phase as the last render saw it.
    #[cfg(all(test, feature = "headless-tests"))]
    #[must_use]
    pub fn phase(&self) -> &Phase {
        &self.phase
    }

    /// Folds pending session events into the phase, trust, and drag states.
    pub fn fold_events(&mut self) -> bool {
        let events = self
            .link
            .events
            .lock()
            .map(|mut queue| std::mem::take(&mut *queue))
            .unwrap_or_default();
        let mut changed = !events.is_empty();
        for event in &events {
            self.phase.apply(event);
            match event {
                MirrorStateEvent::TrustStatus {
                    locked,
                    bound,
                    authenticating,
                    message,
                    ..
                } => {
                    if !locked {
                        self.trust_dismissed = false;
                    }
                    self.trust = TrustUiState {
                        locked: *locked,
                        bound: *bound,
                        authenticating: *authenticating,
                        message: message.clone(),
                    };
                }
                MirrorStateEvent::TrustAuthRequest {
                    request_id,
                    operation,
                    payload_hex,
                    ..
                } => {
                    crate::mirror::spawn_trust_auth_response(
                        *request_id,
                        operation,
                        payload_hex,
                        Arc::clone(&self.config.windows_hello_enabled),
                        Arc::clone(&self.link.send),
                    );
                }
                MirrorStateEvent::DragStatus { phase, message, .. } => {
                    if phase == "failed" || phase == "cancelled" {
                        self.set_notice(message.clone());
                    }
                }
                MirrorStateEvent::DragFileReceived { filename, path, .. } => {
                    let src = PathBuf::from(path);
                    let dest = self.publish_dragged_file(&src, filename);
                    self.drag_out_file = Some(DragOutNotice {
                        filename: filename.clone(),
                        saved_path: dest,
                    });
                    self.set_notice(format!("已从手机拖出文件：{filename}"));
                }
                MirrorStateEvent::DragFromPhone {
                    action,
                    text: Some(text),
                    ..
                } if action == "start" && !text.is_empty() => {
                    let _ = SystemPasteboard::new().write_text_local_only(text);
                    self.set_notice("已将手机拖出文本复制到剪贴板".to_owned());
                }
                _ => {}
            }
        }
        if let Ok(current) = self.link.video_size.lock()
            && *current != self.video
        {
            self.video = *current;
            changed = true;
        }
        changed |= self.sync_initial_app_viewport();
        changed
    }

    fn publish_dragged_file(&self, staged: &std::path::Path, filename: &str) -> PathBuf {
        let dir = &self.config.inbox_dir;
        let _ = std::fs::create_dir_all(dir);
        let safe_name = std::path::Path::new(filename).file_name().map_or_else(
            || "dragged-file".to_owned(),
            |n| n.to_string_lossy().into_owned(),
        );
        let mut target = dir.join(&safe_name);
        if target.exists() {
            let stem = target
                .file_stem()
                .map_or_else(|| "file".to_owned(), |s| s.to_string_lossy().into_owned());
            let ext = target
                .extension()
                .map(|e| format!(".{}", e.to_string_lossy()))
                .unwrap_or_default();
            for n in 1..1000 {
                let candidate = dir.join(format!("{stem} ({n}){ext}"));
                if !candidate.exists() {
                    target = candidate;
                    break;
                }
            }
        }
        if std::fs::copy(staged, &target).is_ok() {
            let _ = std::fs::remove_file(staged);
            target
        } else {
            staged.to_path_buf()
        }
    }

    // The card is a sibling of the phone input area, so clicks stay local.
    fn unlock_card(&self, p: &ui::Palette, cx: &Context<Self>) -> gpui::AnyElement {
        let enabled = self.config.windows_hello_enabled.load(Ordering::Relaxed);
        let busy = self.trust.authenticating;
        let bound = self.trust.bound;
        let detail = if !enabled {
            "请在手机上解锁。可在设置中启用 Windows Hello。"
        } else if busy && bound {
            "请完成 Windows Hello 验证…"
        } else if busy {
            "请在手机上确认绑定…"
        } else if !self.trust.message.is_empty() {
            &self.trust.message
        } else {
            "可直接在手机上解锁"
        };
        let mut card = div()
            .debug_selector(|| "mirror-trust-card".into())
            .w_full()
            .flex_shrink_0()
            .p(px(10.))
            .bg(argb(p.bg))
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(ui::icon(ui::Icon::Phone, 20., p.accent_text, false))
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(14.))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(argb(p.text))
                            .child(if bound || !enabled {
                                "手机已锁定"
                            } else {
                                "设置跨设备解锁"
                            }),
                    )
                    .child(ui::icon_button(
                        "mirror-trust-dismiss".into(),
                        ui::Icon::Dismiss,
                        14.,
                        28.,
                        p.text_secondary,
                        p,
                        cx.listener(|this, _, _, cx| {
                            this.trust_dismissed = true;
                            cx.notify();
                        }),
                    )),
            )
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(argb(p.text_secondary))
                    .child(detail.to_owned()),
            );
        if enabled && !busy {
            card = card.child(div().flex().justify_end().child(ui::button(
                "mirror-trust-action",
                if bound {
                    "Windows Hello 解锁"
                } else {
                    "绑定 Windows Hello"
                },
                ui::ButtonVariant::Accent,
                p,
                cx.listener(|this, _, _, cx| {
                    if !this.trust.locked
                        || this.trust.authenticating
                        || !this.config.windows_hello_enabled.load(Ordering::Relaxed)
                    {
                        return;
                    }
                    this.send(if this.trust.bound {
                        MirrorInputCommand::TrustUnlock { unlock_ui: true }
                    } else {
                        MirrorInputCommand::TrustBind { unlock_ui: true }
                    });
                    this.trust.authenticating = true;
                    cx.notify();
                }),
            )));
        }
        let slot = self.trust_bounds.clone();
        div()
            .absolute()
            .top(px(0.))
            .w_full()
            .occlude()
            .on_children_prepainted(move |bounds, _, _| slot.set(bounds.first().copied()))
            .child(card)
            .into_any_element()
    }

    fn set_notice(&mut self, msg: String) {
        self.notice = Some((msg, Instant::now() + Duration::from_secs(5)));
    }

    /// Whether the state overlay is on screen: everything but a streaming
    /// session with a picture on it.
    #[must_use]
    pub fn shows_overlay(&self, has_frame: bool) -> bool {
        !(matches!(self.phase, Phase::Streaming { .. }) && has_frame)
    }

    /// Whether a frame newer than the painted one is waiting.
    #[must_use]
    pub fn new_frame_arrived(&self) -> bool {
        self.link
            .frame
            .lock()
            .ok()
            .and_then(|guard| guard.as_ref().map(|frame| frame.seq))
            .is_some_and(|seq| seq != self.painted_seq.get())
    }

    /// Phone pixel under a window point, or `None` outside the picture.
    #[must_use]
    pub fn phone_point(&self, position: gpui::Point<Pixels>) -> Option<(i32, i32)> {
        let canvas = self.canvas.get()?;
        let local_x = f32::from(position.x - canvas.origin.x);
        let local_y = f32::from(position.y - canvas.origin.y);
        let fit = self.fit.get();
        to_phone_point(local_x, local_y, fit, self.video.width, self.video.height)
            .map(|point| (point.x, point.y))
    }

    /// Canvas bounds in window coordinates (for tests).
    #[cfg(all(test, feature = "headless-tests"))]
    #[must_use]
    pub fn canvas_bounds(&self) -> Option<Bounds<Pixels>> {
        self.canvas.get()
    }

    fn send(&self, command: MirrorInputCommand) {
        if !matches!(self.phase, Phase::Stopped(_)) {
            (self.link.send)(command);
        }
    }

    /// Maps raw wheel lines to a touch drag that Android WebViews accept, but
    /// sends **every Move synchronously**. The page therefore jumps to its final
    /// offset during this call; no ticker animation moves it afterwards.
    ///
    /// Only the finger lift is deferred: Android would otherwise derive a fling
    /// from the just-finished movement. The endpoint stays down while stationary
    /// samples clear VelocityTracker, then Up releases without momentum.
    fn queue_wheel_scroll(&mut self, x: i32, y: i32, delta_x: f32, delta_y: f32) {
        if !delta_x.is_finite() || !delta_y.is_finite() || (delta_x == 0.0 && delta_y == 0.0) {
            return;
        }
        let active = self.wheel_release.as_ref().map(|state| state.endpoint);
        let anchor = active.unwrap_or(PhonePoint { x, y });
        let pixels_per_line = self.config.wheel_pixels_per_line.load(Ordering::Relaxed) as f32;
        let raw = wheel_swipe_path_with_density(
            anchor.x,
            anchor.y,
            delta_x,
            delta_y,
            self.video.width,
            self.video.height,
            pixels_per_line,
        );
        let Some((&entered, rest)) = raw.split_first() else {
            return;
        };
        if active.is_none() {
            self.send(MirrorInputCommand::Touch {
                action: TouchAction::Down,
                x: entered.x,
                y: entered.y,
            });
        }
        // For an already-down finger translate the new path so its first
        // sample is the current endpoint; for a new gesture raw already starts
        // at Down. Everything after the entered sample is moved right now.
        let offset_x = if active.is_some() {
            anchor.x - entered.x
        } else {
            0
        };
        let offset_y = if active.is_some() {
            anchor.y - entered.y
        } else {
            0
        };
        let mut endpoint = anchor;
        let mut moves = Vec::with_capacity(rest.len());
        for point in rest {
            let next = PhonePoint {
                x: point.x.saturating_add(offset_x),
                y: point.y.saturating_add(offset_y),
            };
            if next.x < 0
                || next.y < 0
                || next.x >= self.video.width as i32
                || next.y >= self.video.height as i32
            {
                // The endpoint reached the screen edge. Keep what was already
                // applied; further same-direction ticks cannot move content.
                break;
            }
            moves.push(next);
            endpoint = next;
        }
        if moves.is_empty() {
            return;
        }
        for point in moves {
            self.send(MirrorInputCommand::Touch {
                action: TouchAction::Move,
                x: point.x,
                y: point.y,
            });
        }
        self.wheel_release = Some(WheelRelease {
            endpoint,
            hold_ticks: 0,
        });
    }

    fn advance_wheel_release(&mut self) {
        let mut outgoing = Vec::new();
        let mut finished = false;
        if let Some(state) = self.wheel_release.as_mut() {
            state.hold_ticks += 1;
            if state.hold_ticks >= WHEEL_RELEASE_HOLD_TICKS {
                outgoing.push(MirrorInputCommand::Touch {
                    action: TouchAction::Up,
                    x: state.endpoint.x,
                    y: state.endpoint.y,
                });
                finished = true;
            } else if state.hold_ticks.is_multiple_of(WHEEL_RELEASE_STILL_TICKS) {
                outgoing.push(MirrorInputCommand::Touch {
                    action: TouchAction::Move,
                    x: state.endpoint.x,
                    y: state.endpoint.y,
                });
            }
        }
        for command in outgoing {
            self.send(command);
        }
        if finished {
            self.wheel_release = None;
        }
    }

    fn cancel_wheel_release(&mut self) {
        if let Some(state) = self.wheel_release.take() {
            self.send(MirrorInputCommand::Touch {
                action: TouchAction::Cancel,
                x: state.endpoint.x,
                y: state.endpoint.y,
            });
        }
    }

    fn send_nav_button(&self, command_type: CommandType) {
        self.send(MirrorInputCommand::Command {
            command_type,
            down: true,
        });
        self.send(MirrorInputCommand::Command {
            command_type,
            down: false,
        });
    }

    fn toggle_pin(&mut self, window: &Window, cx: &mut Context<Self>) {
        if crate::tray::pin_mirror_window(window, !self.pinned) {
            self.pinned = !self.pinned;
        } else {
            self.set_notice("未能更改置顶状态，请重试".to_owned());
        }
        cx.notify();
    }

    fn toggle_mute(&mut self, cx: &mut Context<Self>) {
        self.volume.toggle_mute();
        (self.link.set_volume)(self.volume.gain());
        if self.sound_until.is_some() {
            self.show_volume(cx);
        }
        cx.notify();
    }

    fn apply_volume(&mut self, volume: f32) {
        self.volume.set(volume);
        (self.link.set_volume)(self.volume.gain());
    }

    fn apply_display_scale(&mut self, scale: AppDisplayScale, cx: &mut Context<Self>) {
        self.config.display_scale = scale;
        if let Some(cb) = &self.config.on_scale_changed {
            cb(scale, cx);
        }
        if self.config.is_app_window {
            let canvas_sz = self.canvas.get().map_or(
                (
                    mc_core::mirror::APP_WINDOW_DEFAULT_LOGICAL_WIDTH,
                    mc_core::mirror::APP_WINDOW_DEFAULT_LOGICAL_HEIGHT,
                ),
                |b| {
                    (
                        f64::from(f32::from(b.size.width)),
                        f64::from(f32::from(b.size.height)),
                    )
                },
            );
            let viewport = app_viewport_for_logical_size(canvas_sz.0, canvas_sz.1, scale);
            self.send(MirrorInputCommand::ResizeApplication {
                width: viewport.width,
                height: viewport.height,
                density: viewport.density,
            });
            self.set_notice(format!(
                "显示密度：{}（{}×{}）",
                scale_label(scale),
                viewport.width,
                viewport.height
            ));
        }
        cx.notify();
    }

    fn maybe_send_debounced_app_resize(&mut self) -> bool {
        if !self.config.is_app_window {
            return false;
        }
        if let Some(deadline) = self.app_viewport_retry_at
            && Instant::now() >= deadline
        {
            let Some(bounds) = self.canvas.get() else {
                return false;
            };
            let w = f32::from(bounds.size.width).round().max(1.0) as u32;
            let h = f32::from(bounds.size.height).round().max(1.0) as u32;
            let vp = app_viewport_for_logical_size(
                f64::from(w),
                f64::from(h),
                self.config.display_scale,
            );
            let canonical = (vp.width, vp.height, vp.density);
            let nudge = (
                vp.width.saturating_sub(16).max(1),
                vp.height.saturating_sub(16).max(1),
                vp.density,
            );
            // Alternate a distinct-width nudge with the canonical viewport.
            // The change defeats HyperOS identical-Resize dedup just like a
            // manual window drag; the final message restores the exact size.
            let (width, height, density) = if self.app_viewport_retry_stage.is_multiple_of(2) {
                nudge
            } else {
                canonical
            };
            self.app_viewport_retry_stage += 1;
            self.app_viewport_retry_at = (self.app_viewport_retry_stage < 4)
                .then(|| Instant::now() + Duration::from_millis(500));
            if !cfg!(test) {
                crate::logger::write_line(
                    "INFO",
                    &format!(
                        "独立应用视口稳定重试 {}/4：{width}×{height} @ {density} DPI（标准 {}×{}）",
                        self.app_viewport_retry_stage, canonical.0, canonical.1
                    ),
                );
            }
            self.send(MirrorInputCommand::ResizeApplication {
                width,
                height,
                density,
            });
            return true;
        }
        let Some(deadline) = self.pending_app_resize_at else {
            return false;
        };
        if Instant::now() < deadline {
            return false;
        }
        self.pending_app_resize_at = None;
        let Some(bounds) = self.canvas.get() else {
            return false;
        };
        let w = f32::from(bounds.size.width).round().max(1.0) as u32;
        let h = f32::from(bounds.size.height).round().max(1.0) as u32;
        if self.last_app_resize.get() == size(w, h) {
            return false;
        }
        self.last_app_resize.set(size(w, h));
        let vp =
            app_viewport_for_logical_size(f64::from(w), f64::from(h), self.config.display_scale);
        self.send(MirrorInputCommand::ResizeApplication {
            width: vp.width,
            height: vp.height,
            density: vp.density,
        });
        true
    }

    /// HyperOS can ignore the requested size/density on the initial
    /// `RequestAppScreen(Open)` and create its default virtual display, which
    /// leaves parts of the app in phone layout. The macOS client immediately
    /// follows the first Streaming event with a same-orientation type-12
    /// Resize that re-applies the saved tablet density/viewport. Do the same
    /// once per standalone window, before its first decoded frame is shown.
    fn sync_initial_app_viewport(&mut self) -> bool {
        if !self.config.is_app_window || self.initial_app_viewport_synced {
            return false;
        }
        let Phase::Streaming {
            width: report_w,
            height: report_h,
            ..
        } = &self.phase
        else {
            return false;
        };
        if *report_w == 0 || *report_h == 0 {
            return false;
        }
        let Some(bounds) = self.canvas.get() else {
            return false;
        };
        let w = f32::from(bounds.size.width).round().max(1.0) as u32;
        let h = f32::from(bounds.size.height).round().max(1.0) as u32;
        // Port of macOS MirrorWindowController's Streaming branch:
        //  1. An initial portrait report means the virtual display has not
        //     rotated yet. Send the landscape-shaped viewport once, but do NOT
        //     mark the saved scale applied.
        //  2. When the phone reports landscape streaming, force-send the saved
        //     tablet viewport again (even if its key equals step 1). HyperOS
        //     ignores the Resize while it is still rotating; without this
        //     second send the app stays in its 20:9 compatibility window until
        //     the user manually resizes the Windows window.
        if *report_w < *report_h && !self.app_requested_landscape {
            self.app_requested_landscape = true;
            let (landscape_w, landscape_h) = if w >= h { (w, h) } else { (h, w) };
            let viewport = app_viewport_for_logical_size(
                f64::from(landscape_w),
                f64::from(landscape_h),
                self.config.display_scale,
            );
            self.last_app_resize.set(size(w, h));
            self.pending_app_resize_at = None;
            if !cfg!(test) {
                crate::logger::write_line(
                    "INFO",
                    &format!(
                        "独立应用初始为竖屏报告 {report_w}×{report_h}，先请求横屏画布 {landscape_w}×{landscape_h} → 视口 {}×{} @ {} DPI",
                        viewport.width, viewport.height, viewport.density
                    ),
                );
            }
            self.send(MirrorInputCommand::ResizeApplication {
                width: viewport.width,
                height: viewport.height,
                density: viewport.density,
            });
            return true;
        }
        if *report_w >= *report_h {
            let viewport = app_viewport_for_logical_size(
                f64::from(w),
                f64::from(h),
                self.config.display_scale,
            );
            self.last_app_resize.set(size(w, h));
            self.pending_app_resize_at = None;
            self.initial_app_viewport_synced = true;
            self.app_viewport_retry_stage = 0;
            self.app_viewport_retry_at = Some(Instant::now() + Duration::from_millis(500));
            if !cfg!(test) {
                crate::logger::write_line(
                    "INFO",
                    &format!(
                        "独立应用已横屏 {report_w}×{report_h}，初始画布 {w}×{h}（3:2），再次应用视口 {}×{} @ {} DPI",
                        viewport.width, viewport.height, viewport.density
                    ),
                );
            }
            self.send(MirrorInputCommand::ResizeApplication {
                width: viewport.width,
                height: viewport.height,
                density: viewport.density,
            });
            return true;
        }
        false
    }

    /// Runs an app or relay request from an existing primary mirror window.
    /// It is deferred until the phone is streaming and unlocked.
    pub(crate) fn request_subscreen(
        &mut self,
        package: String,
        label: String,
        cx: &mut Context<Self>,
    ) {
        self.launch_subscreen(package, label, cx);
    }

    /// Whether the primary is streaming and the phone keyguard is cleared, so
    /// requesting an app subscreen will open the app rather than the lock screen.
    fn app_launch_ready(&self) -> bool {
        matches!(self.phase, Phase::Streaming { .. })
            && !self.trust.locked
            && !self.trust.authenticating
    }

    /// Opens a subscreen that was requested while the phone was still
    /// connecting or locked; called from the repaint ticker after folding events.
    fn try_open_pending_subscreen(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.app_launch_ready() {
            return false;
        }
        let Some((package, label)) = self.pending_subscreen.take() else {
            return false;
        };
        self.open_subscreen_now(package, label, cx);
        true
    }

    fn launch_subscreen(&mut self, package: String, label: String, cx: &mut Context<Self>) {
        if !self.app_launch_ready() {
            let waiting_for_unlock = self.trust.locked || self.trust.authenticating;
            self.pending_subscreen = Some((package, label));
            self.set_notice(if waiting_for_unlock {
                "手机已锁屏，请先完成跨端解锁或解锁手机，解锁后会自动打开应用".to_owned()
            } else {
                "手机投屏还在连接，就绪后会自动打开应用".to_owned()
            });
            cx.notify();
            return;
        }
        self.open_subscreen_now(package, label, cx);
    }

    fn open_subscreen_now(&mut self, package: String, label: String, cx: &mut Context<Self>) {
        let Some(opener) = self.link.open_subscreen.clone() else {
            self.set_notice("请从主投屏窗口打开独立应用".to_owned());
            cx.notify();
            return;
        };
        let scale = self.config.display_scale;
        let viewport = mc_core::mirror::initial_app_viewport(scale);
        let title = if label.is_empty() {
            format!("应用接力 · {}", self.config.peer_name)
        } else {
            format!("{label} · {}", self.config.peer_name)
        };
        let win_w = APP_WINDOW_WIDTH;
        let win_h = APP_WINDOW_HEIGHT;
        let volume = self.volume.gain();
        let sub_config = MirrorWindowConfig {
            title: title.clone(),
            peer_name: self.config.peer_name.clone(),
            initial_volume: volume,
            wheel_pixels_per_line: Arc::clone(&self.config.wheel_pixels_per_line),
            default_volume: self.config.default_volume.clone(),
            inbox_dir: self.config.inbox_dir.clone(),
            is_app_window: true,
            display_scale: scale,
            windows_hello_enabled: Arc::clone(&self.config.windows_hello_enabled),
            hevc_available: self.config.hevc_available,
            on_scale_changed: self.config.on_scale_changed.clone(),
            on_show_main: self.config.on_show_main.clone(),
        };
        match opener(
            package,
            viewport,
            volume,
            // Intentional performance tradeoff: logical1080×720 selects
            // decoder factor2 (1536×1024 for a3072×2048 source).
            // MediaPipeline::fit persists this target from before spawn.
            size(APP_WINDOW_WIDTH as u32, APP_WINDOW_CANVAS_HEIGHT as u32),
        ) {
            Ok(subsession) => {
                let bounds =
                    gpui::Bounds::new(point(px(160.), px(120.)), size(px(win_w), px(win_h)));
                let opened = cx.open_window(
                    gpui::WindowOptions {
                        window_bounds: Some(gpui::WindowBounds::Windowed(bounds)),
                        window_min_size: Some(size(px(360.), px(360.))),
                        is_resizable: true,
                        show: true,
                        kind: gpui::WindowKind::Normal,
                        titlebar: Some(gpui::TitlebarOptions {
                            title: Some(title.into()),
                            ..Default::default()
                        }),
                        ..Default::default()
                    },
                    move |_window, cx| {
                        cx.new(|cx| MirrorView::with_subscreen(subsession, None, sub_config, cx))
                    },
                );
                cx.spawn(async move |this, cx| {
                    if let Err(error) = opened.await {
                        let _ = this.update(cx, |view, cx| {
                            view.set_notice(format!("无法创建独立应用窗口：{error}"));
                            cx.notify();
                        });
                    }
                })
                .detach();
            }
            Err(error) => {
                self.set_notice(format!("无法打开应用窗口：{error}"));
            }
        }
        cx.notify();
    }

    fn send_touch_frame(&self, action: u32, points: &[PhonePoint]) {
        self.send(MirrorInputCommand::TouchFrame(ProtoFinger {
            session_id: 0,
            screen_id: 0,
            action,
            coords: points
                .iter()
                .enumerate()
                .map(|(index, point)| FingerCoord {
                    x: point.x,
                    y: point.y,
                    pointer_id: i32::try_from(index).unwrap_or(0),
                })
                .collect(),
            x_precision: 1,
            y_precision: 1,
            pointer_count: i32::try_from(points.len()).unwrap_or(0),
        }));
    }

    fn cancel_trackpad_scroll(&mut self) {
        if let Some(state) = self.trackpad_scroll.take()
            && let Some(sent) = state.sent
        {
            self.send(MirrorInputCommand::Touch {
                action: TouchAction::Cancel,
                x: sent.x,
                y: sent.y,
            });
        }
    }

    fn cancel_trackpad_pinch(&mut self) {
        if let Some(state) = self.trackpad_pinch.take() {
            self.send_touch_frame(TouchAction::Cancel as u32, &state.points);
        }
    }

    /// Native precision-touchpad scrolling is already a stream of pixel deltas
    /// at the trackpad's refresh rate. Forward it as a live drag immediately
    /// (no wheel lines, no ticker animation) exactly like the macOS client's
    /// trackpad branch; Android performs the normal fling on release.
    fn handle_trackpad_scroll(
        &mut self,
        x: i32,
        y: i32,
        delta_x: f32,
        delta_y: f32,
        phase: gpui::TouchPhase,
        view_w: f32,
    ) {
        if self.pressed || self.trackpad_pinch.is_some() {
            return;
        }
        use gpui::TouchPhase;
        if self.trackpad_scroll_finished_early {
            if matches!(phase, TouchPhase::Ended | TouchPhase::Cancelled) {
                self.trackpad_scroll_finished_early = false;
            }
            return;
        }
        match phase {
            TouchPhase::Started => {
                self.cancel_wheel_release();
                self.cancel_trackpad_scroll();
                self.trackpad_scroll_finished_early = false;
                self.trackpad_scroll = Some(TrackpadScrollState {
                    x: 0.0,
                    y: 0.0,
                    sent: None,
                });
            }
            TouchPhase::Moved => {
                if self.trackpad_scroll.is_none() {
                    self.cancel_wheel_release();
                    self.trackpad_scroll = Some(TrackpadScrollState {
                        x: 0.0,
                        y: 0.0,
                        sent: None,
                    });
                }
            }
            TouchPhase::Ended | TouchPhase::Cancelled => {
                if let Some(state) = self.trackpad_scroll.take()
                    && let Some(sent) = state.sent
                {
                    let action = if phase == TouchPhase::Cancelled {
                        TouchAction::Cancel
                    } else {
                        TouchAction::Up
                    };
                    self.send(MirrorInputCommand::Touch {
                        action,
                        x: sent.x,
                        y: sent.y,
                    });
                }
                return;
            }
        }
        let (move_x, move_y) = touchpad_scroll_pixels(delta_x, delta_y, self.video.width, view_w);
        let threshold = if view_w > 0.0 {
            6.0 * (self.video.width as f32 / view_w)
        } else {
            0.0
        };
        let mut release_at_edge = false;
        let Some(state) = self.trackpad_scroll.as_mut() else {
            return;
        };
        let mut outgoing = Vec::new();
        if state.sent.is_none() {
            state.x += move_x;
            state.y += move_y;
            if state.x.abs().max(state.y.abs()) < threshold {
                return;
            }
            let cursor = PhonePoint { x, y };
            let anchor = trackpad_scroll_anchor(
                cursor,
                state.x,
                state.y,
                self.video.width,
                self.video.height,
            );
            outgoing.push(MirrorInputCommand::Touch {
                action: TouchAction::Down,
                x: anchor.x,
                y: anchor.y,
            });
            state.x += anchor.x as f32;
            state.y += anchor.y as f32;
            let next = PhonePoint {
                x: state.x.round() as i32,
                y: state.y.round() as i32,
            };
            state.sent = Some(next);
            outgoing.push(MirrorInputCommand::Touch {
                action: TouchAction::Move,
                x: next.x,
                y: next.y,
            });
        } else {
            let max_x = self.video.width.saturating_sub(1).min(i32::MAX as u32) as f32;
            let max_y = self.video.height.saturating_sub(1).min(i32::MAX as u32) as f32;
            let raw_x = state.x + move_x;
            let raw_y = state.y + move_y;
            release_at_edge = (raw_x < 0.0 && move_x < 0.0)
                || (raw_x > max_x && move_x > 0.0)
                || (raw_y < 0.0 && move_y < 0.0)
                || (raw_y > max_y && move_y > 0.0);
            state.x = raw_x.clamp(0.0, max_x);
            state.y = raw_y.clamp(0.0, max_y);
            let next = PhonePoint {
                x: state.x.round() as i32,
                y: state.y.round() as i32,
            };
            if state.sent != Some(next) {
                state.sent = Some(next);
                outgoing.push(MirrorInputCommand::Touch {
                    action: TouchAction::Move,
                    x: next.x,
                    y: next.y,
                });
            }
        }
        for command in outgoing {
            self.send(command);
        }
        if release_at_edge {
            // Fingers have reached the edge but Windows will keep emitting
            // DirectManipulation inertia before its Ended phase. macOS releases
            // at finger-up and lets Android fling; lift here now so a page
            // switch happens immediately rather than stalling at the edge.
            if let Some(state) = self.trackpad_scroll.take()
                && let Some(sent) = state.sent
            {
                self.send(MirrorInputCommand::Touch {
                    action: TouchAction::Up,
                    x: sent.x,
                    y: sent.y,
                });
            }
            self.trackpad_scroll_finished_early = true;
        }
    }

    /// Native Windows Precision Touchpad pinch. GPUI's DirectManipulation
    /// backend emits an incremental `PinchEvent::delta` per update; port the
    /// macOS two-finger transform so zoom-in spreads and zoom-out closes the
    /// fingers around the cursor while staying inside the phone screen.
    fn handle_trackpad_pinch(&mut self, event: &gpui::PinchEvent) {
        use gpui::TouchPhase;
        const ACTION_POINTER_DOWN: u32 = 5;
        const ACTION_POINTER_UP: u32 = 6;
        match event.phase {
            TouchPhase::Started => {
                if self.pressed || self.trackpad_pinch.is_some() {
                    return;
                }
                let Some((x, y)) = self.phone_point(event.position) else {
                    return;
                };
                self.cancel_trackpad_scroll();
                self.cancel_wheel_release();
                let transform = PinchTransform::new(x, y, self.video.width, self.video.height);
                let points = transform.points(1.0);
                self.send_touch_frame(TouchAction::Down as u32, &points[..1]);
                self.send_touch_frame(ACTION_POINTER_DOWN | (1 << 8), &points);
                self.trackpad_pinch = Some(TrackpadPinchState {
                    transform,
                    scale: 1.0,
                    points,
                });
            }
            TouchPhase::Moved => {
                let Some(state) = self.trackpad_pinch.as_mut() else {
                    return;
                };
                let scale = trackpad_pinch_scale(state.scale, event.delta);
                let points = state.transform.points(scale);
                state.scale = scale;
                if points != state.points {
                    state.points = points;
                    self.send_touch_frame(TouchAction::Move as u32, &points);
                }
            }
            TouchPhase::Ended | TouchPhase::Cancelled => {
                let Some(state) = self.trackpad_pinch.take() else {
                    return;
                };
                if event.phase == TouchPhase::Cancelled {
                    self.send_touch_frame(TouchAction::Cancel as u32, &state.points);
                } else {
                    self.send_touch_frame(ACTION_POINTER_UP | (1 << 8), &state.points);
                    self.send_touch_frame(TouchAction::Up as u32, &state.points[..1]);
                }
            }
        }
    }

    fn send_pinch_gesture(&self, cx: i32, cy: i32, zoom_in: bool) {
        const ACTION_POINTER_DOWN: u32 = 5;
        const ACTION_POINTER_UP: u32 = 6;
        let span_start = if zoom_in { 90 } else { 180 };
        let span_end = if zoom_in { 180 } else { 90 };
        let w = self.video.width.max(1) as i32;
        let clamp_x = |x: i32| x.clamp(0, w - 1);
        let frame = |action: u32, dx: i32| {
            MirrorInputCommand::TouchFrame(ProtoFinger {
                session_id: 0,
                screen_id: 0,
                action,
                coords: vec![
                    FingerCoord {
                        x: clamp_x(cx - dx),
                        y: cy,
                        pointer_id: 0,
                    },
                    FingerCoord {
                        x: clamp_x(cx + dx),
                        y: cy,
                        pointer_id: 1,
                    },
                ],
                x_precision: 1,
                y_precision: 1,
                pointer_count: 2,
            })
        };
        self.send(frame(TouchAction::Down as u32, span_start));
        self.send(frame(ACTION_POINTER_DOWN | (1 << 8), span_start));
        self.send(frame(TouchAction::Move as u32, (span_start + span_end) / 2));
        self.send(frame(TouchAction::Move as u32, span_end));
        self.send(frame(ACTION_POINTER_UP | (1 << 8), span_end));
        self.send(frame(TouchAction::Up as u32, span_end));
    }

    fn toggle_rail(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut viewport = window.viewport_size();
        let rail = px(chrome::RAIL);
        self.rail_hidden = !self.rail_hidden;
        self.sound_until = None;
        self.sound_drag = false;
        let already_fits =
            !self.rail_hidden && self.rail_resize_from.take() == Some(viewport.width);
        let can_grow = self.rail_hidden
            || window.display(cx).is_none_or(|display| {
                viewport.width + rail + px(16.) <= display.visible_bounds().size.width
            });
        if !already_fits && !window.is_maximized() && can_grow {
            self.rail_resize_from = Some(viewport.width);
            let delta = if self.rail_hidden { -rail } else { rail };
            if viewport.width + delta >= px(320.) {
                viewport.width += delta;
                if self.rail_hidden
                    || !crate::tray::fit_own_window_content(
                        window,
                        viewport.width.into(),
                        viewport.height.into(),
                        false,
                    )
                {
                    window.resize(viewport);
                }
                if let Some((width, _)) = &mut self.portrait_content_size {
                    *width += f32::from(delta);
                }
            }
        }
        cx.notify();
    }

    fn local_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let key = &event.keystroke.key;
        if event.is_held && self.local_keys.contains(key) {
            return true;
        }
        let m = event.keystroke.modifiers;
        if m.alt || m.platform || m.shift {
            return false;
        }
        match (key.as_str(), m.control) {
            ("escape", false) if self.sound_until.is_some() => {
                self.sound_until = None;
                self.sound_drag = false;
            }
            ("m", true) => self.toggle_mute(cx),
            ("t", true) => self.toggle_pin(window, cx),
            ("b", true) if !self.config.is_app_window => self.toggle_rail(window, cx),
            _ => return false,
        }
        if !self.local_keys.contains(key) {
            self.local_keys.push(key.clone());
        }
        cx.notify();
        true
    }

    fn handle_key_down(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        self.pending_text_echo = None;
        let key = event.keystroke.key.as_str();
        let ctrl = event.keystroke.modifiers.control || event.keystroke.modifiers.platform;
        let shift = event.keystroke.modifiers.shift;
        let alt = event.keystroke.modifiers.alt;

        // Standalone app display density shortcuts: Ctrl+- / Ctrl+= / Ctrl+0.
        if ctrl && self.config.is_app_window {
            match key {
                "-" | "_" => {
                    self.apply_display_scale(self.config.display_scale.smaller_ui(), cx);
                    return;
                }
                "=" | "+" => {
                    self.apply_display_scale(self.config.display_scale.larger_ui(), cx);
                    return;
                }
                "0" => {
                    self.apply_display_scale(AppDisplayScale::default(), cx);
                    return;
                }
                _ => {}
            }
        }

        // Navigation shortcuts (Windows equivalent of macOS multi-finger swipe).
        if alt {
            match key {
                "left" => {
                    self.send_nav_button(CommandType::Back);
                    return;
                }
                "up" => {
                    self.send_nav_button(CommandType::Menu);
                    return;
                }
                "down" => {
                    self.send_nav_button(CommandType::Home);
                    return;
                }
                _ => {}
            }
        }

        if key == "escape" {
            self.send_nav_button(escape_command());
            return;
        }

        // Ctrl+V pastes local clipboard UTF-8 text straight into the phone.
        if ctrl && key == "v" {
            let text = cx
                .read_from_clipboard()
                .and_then(|item| item.text())
                .or_else(|| SystemPasteboard::new().read_text().ok().flatten());
            if let Some(text) = text
                && !text.is_empty()
            {
                self.send(MirrorInputCommand::Key {
                    code: 0,
                    meta: 0,
                    down: true,
                    text,
                });
            }
            return;
        }

        // Match macOS `interpretKeyEvents`: printable text is committed as
        // text (keycode 0) so EditTexts accept letters, digits and IME output.
        // Hardware keycodes remain for navigation/editing keys and shortcuts.
        if let Some(ch) = printable_key_char(&event.keystroke, ctrl, alt) {
            self.send(MirrorInputCommand::Key {
                code: 0,
                meta: 0,
                down: true,
                text: ch.to_owned(),
            });
            self.pending_text_echo = Some(ch.to_owned());
        } else if let Some(ak) = android_key(key, shift, ctrl) {
            self.send(MirrorInputCommand::Key {
                code: ak.code,
                meta: ak.meta,
                down: true,
                text: String::new(),
            });
        }
    }

    fn handle_key_up(&mut self, event: &KeyUpEvent) {
        let key = event.keystroke.key.as_str();
        let ctrl = event.keystroke.modifiers.control || event.keystroke.modifiers.platform;
        let shift = event.keystroke.modifiers.shift;
        if printable_key_char(&event.keystroke, ctrl, event.keystroke.modifiers.alt).is_some() {
            // Printed text was committed on key-down and has no hardware key-up.
            return;
        }
        if let Some(ak) = android_key(key, shift, ctrl) {
            self.send(MirrorInputCommand::Key {
                code: ak.code,
                meta: ak.meta,
                down: false,
                text: String::new(),
            });
        }
    }

    fn handle_drag_move(
        &mut self,
        event: &gpui::DragMoveEvent<gpui::ExternalPaths>,
        cx: &mut Context<Self>,
    ) {
        let Some((x, y)) = self.phone_point(event.event.position) else {
            if let Some(drag) = self.active_drag.take() {
                self.send(MirrorInputCommand::Drag {
                    session_id: drag.session_id,
                    action: DragAction::Leave,
                    x: drag.last_x,
                    y: drag.last_y,
                    files: Vec::new(),
                    text: None,
                });
            }
            return;
        };
        if let Some(drag) = self.active_drag.as_mut() {
            drag.last_x = x;
            drag.last_y = y;
            let session_id = drag.session_id;
            self.send(MirrorInputCommand::Drag {
                session_id,
                action: DragAction::Move,
                x,
                y,
                files: Vec::new(),
                text: None,
            });
        } else {
            let expanded = mc_daemon::native_send::expand_send_paths(event.drag(cx).paths());
            let entries: Vec<DragFileEntry> = expanded
                .into_iter()
                .filter_map(|p| {
                    let size = std::fs::metadata(&p).ok()?.len();
                    let name = p.file_name()?.to_string_lossy().into_owned();
                    Some(DragFileEntry {
                        path: p.to_string_lossy().into_owned(),
                        name,
                        size,
                    })
                })
                .collect();
            if entries.is_empty() {
                return;
            }
            let session_id = NEXT_DRAG_SESSION_ID.fetch_add(1, Ordering::Relaxed);
            self.send(MirrorInputCommand::Drag {
                session_id,
                action: DragAction::Start,
                x,
                y,
                files: entries.clone(),
                text: None,
            });
            self.send(MirrorInputCommand::Drag {
                session_id,
                action: DragAction::Enter,
                x,
                y,
                files: entries.clone(),
                text: None,
            });
            self.active_drag = Some(ActiveDragIn {
                session_id,
                files: entries,
                last_x: x,
                last_y: y,
            });
        }
    }

    fn handle_drop(&mut self, paths: &gpui::ExternalPaths, cx: &mut Context<Self>) {
        let drag = self.active_drag.take();
        let (session_id, x, y, files) = if let Some(d) = drag {
            (d.session_id, d.last_x, d.last_y, d.files)
        } else {
            let expanded = mc_daemon::native_send::expand_send_paths(paths.paths());
            let entries: Vec<DragFileEntry> = expanded
                .into_iter()
                .filter_map(|p| {
                    let size = std::fs::metadata(&p).ok()?.len();
                    let name = p.file_name()?.to_string_lossy().into_owned();
                    Some(DragFileEntry {
                        path: p.to_string_lossy().into_owned(),
                        name,
                        size,
                    })
                })
                .collect();
            if entries.is_empty() {
                return;
            }
            let sid = NEXT_DRAG_SESSION_ID.fetch_add(1, Ordering::Relaxed);
            let cx_pt = (self.video.width / 2) as i32;
            let cy_pt = (self.video.height / 2) as i32;
            self.send(MirrorInputCommand::Drag {
                session_id: sid,
                action: DragAction::Start,
                x: cx_pt,
                y: cy_pt,
                files: entries.clone(),
                text: None,
            });
            (sid, cx_pt, cy_pt, entries)
        };
        self.send(MirrorInputCommand::Drag {
            session_id,
            action: DragAction::Drop,
            x,
            y,
            files,
            text: None,
        });
        cx.notify();
    }
}

impl EntityInputHandler for MirrorView {
    fn text_for_range(
        &mut self,
        _range: Range<usize>,
        actual_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        *actual_range = Some(0..0);
        Some(String::new())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: 0..0,
            reversed: false,
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        self.ime_marked
            .as_ref()
            .map(|s| 0..s.encode_utf16().count())
    }

    fn unmark_text(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {
        self.ime_marked = None;
    }

    fn replace_text_in_range(
        &mut self,
        _range: Option<Range<usize>>,
        new_text: &str,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        self.ime_marked = None;
        let clean: String = new_text.chars().filter(|ch| !ch.is_control()).collect();
        if clean.is_empty() {
            return;
        }
        // WM_CHAR repeats the character that WM_KEYDOWN's `key_char` already
        // committed. Consume only that exact echo; IME commits arrive here
        // directly and are forwarded as text.
        if self
            .pending_text_echo
            .take()
            .is_some_and(|echo| echo == clean)
        {
            return;
        }
        self.send(MirrorInputCommand::Key {
            code: 0,
            meta: 0,
            down: true,
            text: clean,
        });
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _range: Option<Range<usize>>,
        new_text: &str,
        _new_selected_range: Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) {
        self.pending_text_echo = None;
        self.ime_marked = (!new_text.is_empty()).then(|| new_text.to_owned());
    }

    fn bounds_for_range(
        &mut self,
        _range: Range<usize>,
        bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        Some(bounds)
    }

    fn character_index_for_point(
        &mut self,
        _point: gpui::Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        Some(0)
    }
}

/// Printable text carried by a GPUI keystroke, matching the macOS
/// `NSTextInputClient` path that commits text rather than a hardware keycode.
fn printable_key_char(keystroke: &gpui::Keystroke, ctrl: bool, alt: bool) -> Option<&str> {
    if ctrl || alt {
        return None;
    }
    let ch = keystroke.key_char.as_deref()?;
    (!ch.is_empty() && !ch.chars().all(char::is_control)).then_some(ch)
}

const fn scale_label(scale: AppDisplayScale) -> &'static str {
    match scale {
        AppDisplayScale::Native => "省电 2×",
        AppDisplayScale::Tablet => "均衡 3×",
        AppDisplayScale::Compact => "高清 3.6×",
        AppDisplayScale::HighRes => "超紧凑 4×",
    }
}

fn tool_btn(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    active: bool,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> gpui::AnyElement {
    let bg: u32 = if active { 0xFF0078D4 } else { 0xFF282828 };
    let hover: u32 = if active { 0xFF1A86D9 } else { 0xFF383838 };
    let id = id.into();
    let debug_id = id.clone();
    div()
        .id(id)
        .debug_selector(move || debug_id.into())
        .px(px(8.))
        .h(px(24.))
        .rounded(px(4.))
        .bg(rgba(bg.rotate_left(8)))
        .hover(move |s| s.bg(rgba(hover.rotate_left(8))))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .text_size(px(11.5))
        .text_color(rgba(0xFFFFFFFF))
        .on_click(on_click)
        .child(label.into())
        .into_any_element()
}

impl Render for MirrorView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl gpui::IntoElement {
        self.fold_events();
        let width = _window.viewport_size().width;
        if self.rail_resize_from != Some(width) {
            self.rail_resize_from = None;
        }
        let pending = self.rail_resize_from.is_some();
        let show_rail = !self.config.is_app_window && !self.rail_hidden && !pending;
        let limit_width = self.rail_hidden && (pending || _window.is_maximized());
        let fixed = _window.is_maximized() || width < px(320. + chrome::RAIL);
        if !_window.is_maximized() {
            self.maybe_fit_phone_orientation(_window, cx);
        }
        let status = match self.phase {
            Phase::Connecting => "正在连接",
            Phase::AwaitingPhone => "等待手机确认",
            Phase::Streaming { .. } if self.trust.locked => "手机已锁定",
            Phase::Streaming { .. } => "已连接",
            Phase::Stopped(_) => "已断开",
        };
        if self.shown_title != status {
            _window.set_window_title(&format!("{}  ·  {status}", self.config.title));
            self.shown_title = status.to_owned();
        }
        let frame = self
            .link
            .frame
            .lock()
            .ok()
            .and_then(|guard| guard.as_ref().cloned());
        let has_frame = frame.is_some();
        let stopped = matches!(self.phase, Phase::Stopped(_));
        let frame_external = !stopped && frame.as_ref().is_some_and(|frame| frame.image.is_none());
        let video = self.video;
        let fit_cell = Rc::clone(&self.fit);
        let paint_fit_cell = Rc::clone(&self.fit);
        let canvas_cell = Rc::clone(&self.canvas);
        let fitted_for = Rc::clone(&self.fitted_for);
        let decoder_fit = Rc::clone(&self.decoder_fit);
        let painted = Rc::clone(&self.painted);
        let painted_seq = Rc::clone(&self.painted_seq);
        let link = self.link.clone();
        let last_overlay_rect = Rc::clone(&self.last_overlay_rect);
        let last_overlay_visible = Rc::clone(&self.last_overlay_visible);
        let is_app_window = self.config.is_app_window;
        let prev_size = fitted_for.get();
        let resize_flag = Rc::new(Cell::new(false));
        let resize_flag_prepaint = Rc::clone(&resize_flag);

        let clear_hint = self.tooltip_bounds.clone();
        let clear_card = self.trust_bounds.clone();
        let card = self.trust_bounds.clone();
        let hint = self.tooltip_bounds.clone();
        let clip = self.overlay_clip.clone();
        let popup = self.last_overlay_rect.clone();
        let picture = canvas(
            move |bounds, window, _cx| {
                // The root prepaints before GPUI lays out the current frame's tooltip.
                clear_hint.set(None);
                clear_card.set(None);
                let view_w = f32::from(bounds.size.width);
                let view_h = f32::from(bounds.size.height);
                fit_cell.set(fit_rect(view_w, view_h, video.width, video.height));
                canvas_cell.set(Some(bounds));
                let logical_w = view_w.max(1.0) as u32;
                let logical_h = view_h.max(1.0) as u32;
                // Decode for the real device-pixel target, not logical DIPs.
                // At 175% scaling a 403-DIP canvas is ~705 physical pixels;
                // fitting 540px there forces visible upscaling and blur.
                let scale = window.scale_factor();
                let physical_w = (view_w * scale).round().max(1.0) as u32;
                let physical_h = (view_h * scale).round().max(1.0) as u32;
                // Standalone apps deliberately decode at logical (1× DIP)
                // resolution: 1080×720 selects the half-size1536×1024 path
                // for a3072×2048 source, sharply reducing NV12→BGRA cost while
                // the window only upscales slightly. The primary phone mirror
                // keeps physical-pixel decoding for maximum sharpness.
                let (decode_w, decode_h) = if is_app_window {
                    (logical_w, logical_h)
                } else {
                    (physical_w, physical_h)
                };
                if decoder_fit.get().width != decode_w || decoder_fit.get().height != decode_h {
                    decoder_fit.set(size(decode_w, decode_h));
                    (link.resize)(size(decode_w, decode_h));
                }
                if fitted_for.get().width != logical_w || fitted_for.get().height != logical_h {
                    fitted_for.set(size(logical_w, logical_h));
                    if is_app_window && prev_size.width > 0 {
                        resize_flag_prepaint.set(true);
                    }
                }
                // Keep the click-through D3D11 overlay (owned by this window)
                // over the video target rectangle. It is only visible while
                // the decoder is presenting frames directly to its swapchain;
                // CPU-atlas frames keep using paint_image below.
                let fit = fit_cell.get();
                let overlay_hwnd = link.overlay_hwnd.load(Ordering::Relaxed);
                if fit.w > 0.0 && fit.h > 0.0 {
                    let owner = HasWindowHandle::window_handle(window)
                        .ok()
                        .map(|handle| match handle.as_raw() {
                            RawWindowHandle::Win32(win32) => win32.hwnd.get(),
                            _ => 0,
                        })
                        .unwrap_or(0);
                    if owner != 0 {
                        let hwnd = if overlay_hwnd == 0 {
                            match super::overlay::create_overlay_window(owner) {
                                Some(hwnd) => {
                                    link.overlay_hwnd.store(hwnd, Ordering::Relaxed);
                                    hwnd
                                }
                                None => 0,
                            }
                        } else {
                            overlay_hwnd
                        };
                        if hwnd != 0 {
                            let scale = window.scale_factor();
                            if let Some((client_x, client_y)) =
                                super::overlay::client_origin_on_screen(owner)
                            {
                                let x = client_x
                                    + (f32::from(bounds.origin.x + px(fit.x)) * scale).round()
                                        as i32;
                                let y = client_y
                                    + (f32::from(bounds.origin.y + px(fit.y)) * scale).round()
                                        as i32;
                                let width = (fit.w * scale).round().max(1.0) as u32;
                                let height = (fit.h * scale).round().max(1.0) as u32;
                                let next_rect = (hwnd, x, y, width, height);
                                if last_overlay_rect.get() != Some(next_rect) {
                                    super::overlay::place_overlay_window(hwnd, x, y, width, height);
                                    last_overlay_rect.set(Some(next_rect));
                                }
                                let next_visible = (hwnd, frame_external);
                                if last_overlay_visible.get() != Some(next_visible) {
                                    super::overlay::set_overlay_visible(hwnd, frame_external);
                                    last_overlay_visible.set(Some(next_visible));
                                }
                            }
                        }
                    }
                } else if overlay_hwnd != 0 {
                    let next_visible = (overlay_hwnd, false);
                    if last_overlay_visible.get() != Some(next_visible) {
                        super::overlay::set_overlay_visible(overlay_hwnd, false);
                        last_overlay_visible.set(Some(next_visible));
                    }
                }
                video
            },
            move |bounds, video, window, _cx| {
                if video.width == 0 {
                    return;
                }
                let Some(frame) = frame else {
                    return;
                };
                let fit = paint_fit_cell.get();
                let target = Bounds {
                    origin: point(bounds.origin.x + px(fit.x), bounds.origin.y + px(fit.y)),
                    size: size(px(fit.w), px(fit.h)),
                };
                // Show GPUI controls through the separate D3D11 popup.
                if let Some((hwnd, ..)) = popup.get() {
                    let next = if frame_external {
                        super::overlay::OverlayClip::new(
                            target,
                            [card.get(), hint.get()],
                            window.scale_factor(),
                        )
                    } else {
                        None
                    };
                    if clip.get() != next && super::overlay::apply_clip(hwnd, next) {
                        clip.set(next);
                    }
                }
                painted_seq.set(frame.seq);
                super::diag::record_paint(frame.seq);
                if let Some(image) = frame.image {
                    let _ = window.paint_image(
                        target,
                        target,
                        Corners::default(),
                        Arc::clone(&image),
                        0,
                        false,
                    );
                    if let Some(previous) = painted.replace(Some(image)) {
                        let _ = window.drop_image(previous);
                    }
                } else if let Some(previous) = painted.take() {
                    let _ = window.drop_image(previous);
                }
            },
        );
        if is_app_window {
            let cur = self.fitted_for.get();
            if cur.width > 0
                && cur != self.last_app_resize.get()
                && self.pending_app_resize_at.is_none()
            {
                if self.last_app_resize.get().width == 0 {
                    self.last_app_resize.set(cur);
                } else {
                    self.pending_app_resize_at = Some(Instant::now() + Duration::from_millis(280));
                }
            }
        }

        let p = ui::palette(_window.appearance());
        let overlay: Option<gpui::AnyElement> = if self.shows_overlay(has_frame) {
            let phase = self.phase.clone();
            let title = match &phase {
                Phase::Streaming { .. } => "等待画面…".to_owned(),
                other => other.title().to_owned(),
            };
            let mut column = div().flex().flex_col().items_center().gap(px(6.)).child(
                div()
                    .text_size(px(18.))
                    .line_height(px(26.))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(rgba(0xFFFFFFFF))
                    .child(title),
            );
            if let Some(detail) = phase.detail() {
                column = column.child(
                    div()
                        .text_size(px(13.))
                        .line_height(px(20.))
                        .text_color(rgba(0xC8C8C8FF))
                        .text_center()
                        .max_w(px(360.))
                        .child(detail),
                );
            }
            if let Phase::Stopped(reason) = &phase
                && super::decoder::is_hevc_missing_error(reason)
            {
                column = column.child(div().pt(px(8.)).child(tool_btn(
                    "mirror-overlay-install-hevc",
                    "前往 Microsoft Store 安装 HEVC 扩展（OEM）",
                    true,
                    cx.listener(|_, _, _, _| {
                        super::decoder::open_hevc_extension_store();
                    }),
                )));
            }
            if stopped && self.reconnect.is_some() {
                column = column.child(div().pt(px(8.)).child(ui::button(
                    "mirror-reconnect",
                    "重新连接",
                    ui::ButtonVariant::Accent,
                    p,
                    cx.listener(|this, _, _, cx| this.reconnect(cx)),
                )));
            }
            Some(
                div()
                    .debug_selector(|| "mirror-overlay".into())
                    .when(stopped, |layer| layer.bg(rgba(0x101010FF)))
                    .absolute()
                    .top(px(0.))
                    .left(px(0.))
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(column)
                    .into_any_element(),
            )
        } else {
            None
        };

        let hevc_bar: Option<gpui::AnyElement> =
            (!self.config.hevc_available && !self.hevc_warning_dismissed).then(|| {
                div()
                    .debug_selector(|| "mirror-hevc-warning".into())
                    .w_full()
                    .px(px(10.))
                    .py(px(6.))
                    .bg(rgba(0x362814FF))
                    .border_b_1()
                    .border_color(rgba(0x664B20FF))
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
                            .text_color(rgba(0xFFE2A8FF))
                            .child(
                                "未检测到 Windows HEVC 视频扩展，手机输出 HEVC 画面时将无法解码",
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(px(4.))
                            .child(tool_btn(
                                "mirror-install-hevc",
                                "前往商店安装",
                                true,
                                cx.listener(|_, _, _, _| {
                                    super::decoder::open_hevc_extension_store();
                                }),
                            ))
                            .child(tool_btn(
                                "mirror-dismiss-hevc",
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

        let trust_bar = (self.trust.locked
            && !self.trust_dismissed
            && !matches!(self.phase, Phase::Stopped(_)))
        .then(|| self.unlock_card(p, cx));

        let drag_out_bar: Option<gpui::AnyElement> = self.drag_out_file.as_ref().map(|item| {
            let path = item.saved_path.clone();
            let fallback = self.config.inbox_dir.clone();
            let name = item.filename.clone();
            div()
                .w_full()
                .px(px(10.))
                .py(px(5.))
                .bg(rgba(0x1E2A1EFF))
                .flex()
                .flex_row()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(rgba(0xC6F6C6FF))
                        .text_ellipsis()
                        .child(format!("已接收拖出文件：{name}")),
                )
                .child(
                    div()
                        .flex()
                        .flex_row()
                        .gap(px(4.))
                        .child(tool_btn(
                            "drag-out-reveal",
                            "定位文件",
                            true,
                            cx.listener(move |_, _, _, _| {
                                crate::tray::reveal_in_explorer(&path, &fallback);
                            }),
                        ))
                        .child(tool_btn(
                            "drag-out-dismiss",
                            "关闭",
                            false,
                            cx.listener(|this, _, _, cx| {
                                this.drag_out_file = None;
                                cx.notify();
                            }),
                        )),
                )
                .into_any_element()
        });

        let notice_bar: Option<gpui::AnyElement> = self.notice.as_ref().map(|(msg, _)| {
            div()
                .w_full()
                .px(px(10.))
                .py(px(4.))
                .bg(rgba(0x1F2630FF))
                .text_size(px(11.5))
                .text_color(rgba(0xB8DCFFFF))
                .child(msg.clone())
                .into_any_element()
        });

        let screen_area = div()
            .id("mirror-screen")
            .relative()
            // Centre only the video in a fixed window. Keep the dock anchored.
            .when(limit_width && fixed, |screen| {
                screen.left(px(chrome::RAIL / 2.))
            })
            .flex_1()
            .min_h(px(0.))
            .w_full()
            .bg(rgba(0x101010FF))
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &gpui::MouseDownEvent, window, cx| {
                    if !window.is_window_active() {
                        window.activate_window();
                    }
                    window.focus(&this.focus_handle, cx);
                    this.cancel_trackpad_scroll();
                    this.cancel_trackpad_pinch();
                    this.cancel_wheel_release();
                    if let Some((x, y)) = this.phone_point(event.position) {
                        this.pressed = true;
                        this.send(MirrorInputCommand::Mouse {
                            action: MouseAction::LeftDown,
                            x,
                            y,
                            scroll_delta: 0,
                        });
                    }
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _event: &gpui::MouseDownEvent, _window, _cx| {
                    this.send_nav_button(CommandType::Back);
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, event: &gpui::MouseUpEvent, _window, _cx| {
                    if this.pressed {
                        this.pressed = false;
                        if let Some((x, y)) = this.phone_point(event.position) {
                            this.send(MirrorInputCommand::Mouse {
                                action: MouseAction::LeftUp,
                                x,
                                y,
                                scroll_delta: 0,
                            });
                        }
                    }
                }),
            )
            .on_mouse_move(
                cx.listener(|this, event: &gpui::MouseMoveEvent, _window, _cx| {
                    if this.pressed
                        && let Some((x, y)) = this.phone_point(event.position)
                    {
                        this.send(MirrorInputCommand::Mouse {
                            action: MouseAction::Move,
                            x,
                            y,
                            scroll_delta: 0,
                        });
                    }
                }),
            )
            .on_scroll(
                cx.listener(|this, event: &gpui::ScrollEvent, _window, _cx| {
                    let Some((x, y)) = this.phone_point(event.position) else {
                        return;
                    };
                    // Mouse wheel lines use the shared bounded swipe helper;
                    // precision-touchpad pixels are a continuous native stream
                    // and are forwarded immediately as live Move events, like
                    // the macOS trackpad branch.
                    match event.delta {
                        ScrollDelta::Lines(delta) => {
                            if event.modifiers.control && delta.y.abs() > 0.05 {
                                this.send_pinch_gesture(x, y, delta.y > 0.0);
                                return;
                            }
                            if !this.pressed {
                                this.queue_wheel_scroll(x, y, delta.x, delta.y);
                            }
                        }
                        ScrollDelta::Pixels(delta) => {
                            let dx = f32::from(delta.x);
                            let dy = f32::from(delta.y);
                            if event.modifiers.control && dy.abs() > 0.05 {
                                this.send_pinch_gesture(x, y, dy > 0.0);
                                return;
                            }
                            let Some(bounds) = this.canvas.get() else {
                                return;
                            };
                            this.handle_trackpad_scroll(
                                x,
                                y,
                                dx,
                                dy,
                                event.touch_phase,
                                f32::from(bounds.size.width),
                            );
                        }
                    }
                }),
            )
            .on_pinch(cx.listener(|this, event: &gpui::PinchEvent, _window, _cx| {
                this.handle_trackpad_pinch(event);
            }))
            .on_drag_move(cx.listener(
                |this, event: &gpui::DragMoveEvent<gpui::ExternalPaths>, _window, cx| {
                    this.handle_drag_move(event, cx);
                },
            ))
            .on_drop(
                cx.listener(|this, paths: &gpui::ExternalPaths, _window, cx| {
                    this.handle_drop(paths, cx);
                }),
            )
            .child(picture.w_full().h_full())
            .children(overlay);

        let ime_focus = self.focus_handle.clone();
        let ime_view = cx.entity();
        let ime_sink = canvas(
            |_, _, _| {},
            move |bounds, _, window, cx| {
                window.handle_input(
                    &ime_focus,
                    gpui::ElementInputHandler::new(bounds, ime_view.clone()),
                    cx,
                );
            },
        )
        .absolute()
        .top(px(0.))
        .left(px(0.))
        .size_full();

        div()
            .id("mirror-root")
            .track_focus(&self.focus_handle)
            .key_context("Mirror")
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgba(0x101010FF))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if this.local_key(event, window, cx) {
                    cx.stop_propagation();
                } else {
                    this.handle_key_down(event, cx);
                }
            }))
            .on_key_up(cx.listener(|this, event: &KeyUpEvent, _window, _cx| {
                if let Some(index) = this
                    .local_keys
                    .iter()
                    .position(|key| *key == event.keystroke.key)
                {
                    this.local_keys.swap_remove(index);
                } else {
                    this.handle_key_up(event);
                }
            }))
            .child(ime_sink)
            .children(hevc_bar)
            .children(notice_bar)
            .children(drag_out_bar)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_1()
                    .min_h(px(0.))
                    .w_full()
                    .child(
                        div()
                            .when(limit_width, |column| column.max_w(width - px(chrome::RAIL)))
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w(px(0.))
                            .h_full()
                            .relative()
                            .child(screen_area)
                            .child(self.dock(p, cx))
                            .children(trust_bar),
                    )
                    .children(show_rail.then(|| self.rail(p, cx))),
            )
    }
}

/// Headless tests: the real `MirrorView` on a recording link, driven through
/// gpui's test platform with no window shown and no phone involved.
#[cfg(all(test, feature = "headless-tests"))]
mod tests {
    use super::*;
    use crate::app::headless_serial;
    use gpui::{Entity, Modifiers, ScrollDelta, TestAppContext, TouchPhase, VisualTestContext};
    use image::{Frame as ImageFrame, Rgba, RgbaImage};
    use mc_daemon::native_mirror::{MirrorInputCommand, MirrorStateEvent};
    use mc_mirror::wire::{CommandType, MouseAction, TouchAction};
    use std::sync::Mutex;

    /// The drawn view with its recording link.
    struct Harness {
        view: Entity<MirrorView>,
        cx: &'static mut VisualTestContext,
        link: MirrorLink,
        sent: Arc<Mutex<Vec<MirrorInputCommand>>>,
        volumes: Arc<Mutex<Vec<f32>>>,
        opened: Arc<Mutex<Vec<String>>>,
        _serial: std::sync::MutexGuard<'static, ()>,
    }

    impl Harness {
        fn new() -> Self {
            Self::with_config(
                MirrorWindowConfig::default(),
                // Keep the 420 × 896 input reference canvas independent of window chrome.
                gpui::size(px(420. + chrome::RAIL), px(896. + MIRROR_CHROME_H)),
            )
        }

        fn new_standalone_app() -> Self {
            let config = MirrorWindowConfig {
                is_app_window: true,
                display_scale: AppDisplayScale::Compact,
                ..Default::default()
            };
            Self::with_config(
                config,
                gpui::size(px(APP_WINDOW_WIDTH), px(APP_WINDOW_HEIGHT)),
            )
        }

        fn with_config(config: MirrorWindowConfig, window_size: gpui::Size<gpui::Pixels>) -> Self {
            let serial = headless_serial();
            let sent: Arc<Mutex<Vec<MirrorInputCommand>>> = Arc::default();
            let mut link = MirrorLink::detached();
            let recorder = Arc::clone(&sent);
            link.send = Arc::new(move |command: MirrorInputCommand| {
                if let Ok(mut queue) = recorder.lock() {
                    queue.push(command);
                }
            });
            let volumes: Arc<Mutex<Vec<f32>>> = Arc::default();
            let volume_recorder = Arc::clone(&volumes);
            link.set_volume = Arc::new(move |volume: f32| {
                if let Ok(mut queue) = volume_recorder.lock() {
                    queue.push(volume);
                }
            });
            let opened: Arc<Mutex<Vec<String>>> = Arc::default();
            let opened_recorder = Arc::clone(&opened);
            link.open_subscreen = Some(Arc::new(move |package, _viewport, _volume, _fit| {
                if let Ok(mut queue) = opened_recorder.lock() {
                    queue.push(package);
                }
                Err("test opener".to_owned())
            }));
            let mut cx = TestAppContext::single();
            let mut config = config;
            config.default_volume = Some(cx.new(|_| config.initial_volume));
            let for_view = link.clone();
            let (view, _) =
                cx.add_window_view(|_window, cx| MirrorView::new_with_config(for_view, config, cx));
            let handle = cx.update(|app| app.windows().into_iter().next().expect("window"));
            let cx = VisualTestContext::from_window(handle, &cx).into_mut();
            cx.simulate_resize(window_size);
            cx.run_until_parked();
            let mut harness = Self {
                view,
                cx,
                link,
                sent,
                volumes,
                opened,
                _serial: serial,
            };
            harness.draw();
            harness
        }

        fn draw(&mut self) {
            let view = self.view.clone();
            // TestWindow::resize records the requested size without emitting the OS event.
            if let Some(requested) = self.cx.update(|w, app| {
                (view.read(app).rail_resize_from.is_some() && w.bounds().size != w.viewport_size())
                    .then(|| w.bounds().size)
            }) {
                self.cx.simulate_resize(requested);
            }
            self.cx.update(|window, cx| {
                view.update(cx, |_, cx| cx.notify());
                let _clear = window.draw(cx);
            });
            self.cx.run_until_parked();
        }

        fn click(&mut self, id: &'static str) {
            let bounds = self
                .cx
                .debug_bounds(id)
                .unwrap_or_else(|| panic!("missing {id}"));
            self.cx.simulate_click(bounds.center(), Modifiers::none());
            self.draw();
        }

        fn commands(&self) -> Vec<MirrorInputCommand> {
            self.sent.lock().map(|q| q.clone()).unwrap_or_default()
        }

        fn launch(&mut self, package: &str, label: &str) {
            let view = self.view.clone();
            let package = package.to_owned();
            let label = label.to_owned();
            self.cx.update(|_, app| {
                view.update(app, |view, cx| {
                    view.launch_subscreen(package, label, cx);
                });
            });
        }

        /// Advances the view's repaint ticker by one interval.
        fn tick(&mut self) {
            self.cx
                .executor()
                .advance_clock(Duration::from_millis(TICK_MS + 1));
            self.cx.run_until_parked();
            self.draw();
        }

        /// Pumps only the invisible stationary release tail until Up is sent.
        fn finish_wheel_release(&mut self) -> usize {
            let mut ticks = 0;
            while self
                .cx
                .read(|app| self.view.read(app).wheel_release.is_some())
                && ticks < 200
            {
                self.tick();
                ticks += 1;
            }
            assert!(
                self.cx
                    .read(|app| self.view.read(app).wheel_release.is_none()),
                "wheel release tail did not finish"
            );
            ticks
        }

        fn streaming(&mut self) {
            {
                let mut slot = self.link.video_size.lock().unwrap();
                *slot = gpui::size(1080, 2400);
            }
            self.link.events.lock().unwrap().extend([
                MirrorStateEvent::Configured {
                    session_id: 1,
                    screen_id: 1,
                    width: 1080,
                    height: 2400,
                    mirror_port: 7236,
                    is_landscape: false,
                },
                MirrorStateEvent::Streaming {
                    width: 1080,
                    height: 2400,
                    codec: "hevc".to_owned(),
                },
            ]);
            self.draw();
        }

        fn push_frame(&mut self, seq: u64) {
            let image = Arc::new(gpui::RenderImage::new(vec![ImageFrame::new(
                RgbaImage::from_pixel(4, 8, Rgba([10, 20, 30, 255])),
            )]));
            *self.link.frame.lock().unwrap() = Some(crate::mirror::Painted {
                seq,
                image: Some(image),
            });
        }
    }

    #[test]
    fn landscape_rotation_grows_the_window_and_restores_the_portrait_size() {
        // First portrait frame: trim a 420-wide default window to the phone's
        // aspect instead of leaving the 1080/2400 canvas letterboxed sideways.
        let (portrait_w, portrait_h) =
            fitted_mirror_content_size(1080, 2400, 0.0, 950.0, 1920.0, 1040.0, None);
        assert!(portrait_w < 420.0 && portrait_w > 390.0, "{portrait_w}");
        assert!((portrait_h - 950.0).abs() < 1.0, "{portrait_h}");
        assert!(
            (portrait_w / (portrait_h - MIRROR_CHROME_H) - 1080.0 / 2400.0).abs() < 0.002,
            "portrait canvas fills the window width: {portrait_w}x{portrait_h}"
        );

        let (w, h) = fitted_mirror_content_size(2400, 1080, 0.0, 950.0, 1920.0, 1040.0, None);
        assert!(w > h, "landscape window should be wider than tall: {w}x{h}");
        assert!(
            w <= 1920.0 * 0.86 + 1.0,
            "width stays inside the display cap: {w}"
        );
        assert!(h < 950.0, "landscape trades height for width: {h}");
        assert!(
            (w / (h - MIRROR_CHROME_H) - 2400.0 / 1080.0).abs() < 0.02,
            "canvas keeps the phone aspect: {w}x{h}"
        );

        // Rotating back returns to the exact pre-landscape content size.
        let restored = fitted_mirror_content_size(
            1080,
            2400,
            chrome::RAIL,
            813.0,
            1920.0,
            1040.0,
            Some((420.0, 950.0)),
        );
        assert_eq!(restored, (420.0, 950.0));
    }

    #[test]
    fn standalone_app_forces_tablet_viewport_after_first_stream() {
        let mut h = Harness::new_standalone_app();
        assert!(h.cx.debug_bounds("mirror-rail-toggle").is_none());
        let canvas =
            h.cx.read(|app| h.view.read(app).canvas_bounds())
                .expect("app canvas laid out");
        assert_eq!(
            (canvas.size.width.as_f32(), canvas.size.height.as_f32()),
            (1080.0, 720.0)
        );
        assert!(
            !h.commands()
                .iter()
                .any(|cmd| matches!(cmd, MirrorInputCommand::ResizeApplication { .. })),
            "no viewport is sent before the virtual display is streaming"
        );

        h.streaming();
        let resizes: Vec<_> = h
            .commands()
            .into_iter()
            .filter_map(|cmd| match cmd {
                MirrorInputCommand::ResizeApplication {
                    width,
                    height,
                    density,
                } => Some((width, height, density)),
                _ => None,
            })
            .collect();
        let expected = app_viewport_for_logical_size(1080.0, 720.0, AppDisplayScale::Compact);
        assert_eq!(
            resizes,
            vec![(expected.width, expected.height, expected.density)],
            "portrait status requests the landscape-shaped saved viewport once"
        );
        assert_eq!(
            (expected.width, expected.height, expected.density),
            (3840, 2560, 180)
        );
        assert!(
            !h.cx
                .read(|app| h.view.read(app).initial_app_viewport_synced)
        );

        // The initial Resize is sent while HyperOS is still rotating and is
        // ignored. The real landscape Streaming status must force the saved
        // viewport a second time, like macOS appliedInitialDisplayScale.
        h.sent.lock().unwrap().clear();
        h.link
            .events
            .lock()
            .unwrap()
            .push(MirrorStateEvent::Streaming {
                width: 3048,
                height: 2032,
                codec: "hevc".to_owned(),
            });
        h.draw();
        let retries: Vec<_> = h
            .commands()
            .into_iter()
            .filter_map(|cmd| match cmd {
                MirrorInputCommand::ResizeApplication {
                    width,
                    height,
                    density,
                } => Some((width, height, density)),
                _ => None,
            })
            .collect();
        assert_eq!(
            retries,
            vec![(expected.width, expected.height, expected.density)],
            "landscape report forces the saved viewport again after the ignored portrait-time Resize"
        );
        assert!(h.cx.read(|app| h.view.read(app).initial_app_viewport_synced));

        // Once landscape is confirmed, repaint/debounce do not spam it again.
        h.sent.lock().unwrap().clear();
        h.tick();
        assert!(
            !h.commands()
                .iter()
                .any(|cmd| matches!(cmd, MirrorInputCommand::ResizeApplication { .. })),
            "confirmed landscape viewport is not resent"
        );
    }

    #[test]
    fn mirror_status_overlay_covers_the_screen_area() {
        let mut h = Harness::new();
        h.draw();
        let overlay =
            h.cx.debug_bounds("mirror-overlay")
                .expect("connecting overlay");
        let canvas =
            h.cx.read(|app| h.view.read(app).canvas_bounds())
                .expect("mirror canvas");
        assert!(
            (f32::from(overlay.origin.y) - f32::from(canvas.origin.y)).abs() < 0.6,
            "overlay {overlay:?} must start at the canvas {canvas:?}"
        );
        assert!(
            (f32::from(overlay.size.width) - f32::from(canvas.size.width)).abs() < 0.6
                && (f32::from(overlay.size.height) - f32::from(canvas.size.height)).abs() < 0.6,
            "overlay {overlay:?} must cover the canvas {canvas:?}"
        );
    }

    #[test]
    fn unlock_card_respects_settings_and_dismissal_only_lasts_one_lock() {
        let mut h = Harness::new();
        h.streaming();
        h.push_frame(1);
        h.draw();
        let geometry = |h: &Harness| {
            h.cx.read(|app| {
                let v = h.view.read(app);
                (v.canvas_bounds(), v.decoder_fit.get())
            })
        };
        let initial = geometry(&h);
        let lock = |h: &mut Harness, locked, bound| {
            h.link
                .events
                .lock()
                .unwrap()
                .push(MirrorStateEvent::TrustStatus {
                    locked,
                    bound,
                    enable_status: 1,
                    authenticating: false,
                    message: String::new(),
                });
            h.draw();
            assert_eq!(geometry(h), initial);
            assert_eq!(
                h.cx.read(|app| h.view.read(app).trust_bounds.get()),
                h.cx.debug_bounds("mirror-trust-card")
            );
        };
        lock(&mut h, true, false);
        h.click("mirror-trust-action");
        assert!(matches!(
            h.commands().last(),
            Some(MirrorInputCommand::TrustBind { unlock_ui: true })
        ));
        assert!(h.cx.debug_bounds("mirror-trust-action").is_none());
        h.click("mirror-trust-dismiss");
        assert_eq!(geometry(&h), initial);
        lock(&mut h, true, true);
        assert!(h.cx.debug_bounds("mirror-trust-card").is_none());
        lock(&mut h, false, true);
        lock(&mut h, true, true);
        h.click("mirror-trust-action");
        assert!(matches!(
            h.commands().last(),
            Some(MirrorInputCommand::TrustUnlock { unlock_ui: true })
        ));
        h.cx.update(|_, app| {
            h.view.update(app, |view, _| {
                view.config
                    .windows_hello_enabled
                    .store(false, Ordering::Relaxed)
            });
        });
        lock(&mut h, true, false);
        assert!(h.cx.debug_bounds("mirror-trust-card").is_some());
        assert!(h.cx.debug_bounds("mirror-trust-action").is_none());
    }

    #[test]
    fn desktop_shortcuts_do_not_reach_the_phone() {
        let mut h = Harness::new();
        h.streaming();
        let focus = h.cx.read(|cx| h.view.read(cx).focus_handle.clone());
        h.cx.update(|window, app| window.focus(&focus, app));
        h.cx.simulate_keystrokes("ctrl-b");
        h.draw();
        assert!(h.cx.debug_bounds("mirror-rail").is_none());
        h.cx.simulate_keystrokes("ctrl-b ctrl-m");
        h.draw();
        assert!(h.cx.debug_bounds("mirror-rail").is_some());
        assert_eq!(h.volumes.lock().unwrap().last(), Some(&0.));
        h.click("mirror-vol-toggle");
        assert!(h.cx.debug_bounds("mirror-volume").is_some());
        h.cx.simulate_keystrokes("escape");
        h.draw();
        assert!(h.cx.debug_bounds("mirror-volume").is_none());
        assert!(h.commands().is_empty());
    }

    #[test]
    fn hovering_a_rail_button_reports_a_tooltip_and_clears_it_on_leave() {
        let mut h = Harness::new();
        h.streaming();
        h.push_frame(1);
        h.draw();
        let btn = h.cx.debug_bounds("mirror-pin").unwrap();
        h.cx.simulate_mouse_move(btn.center(), None, Modifiers::none());
        h.cx.run_until_parked();
        h.cx.executor().advance_clock(Duration::from_millis(900));
        h.draw();
        let tip =
            h.cx.debug_bounds("mirror-tooltip")
                .expect("tooltip painted");
        let rect =
            h.cx.read(|app| h.view.read(app).tooltip_bounds.get())
                .expect("overlay exclusion measured");
        assert!(rect.contains(&tip.center()));
        let canvas = h.cx.read(|app| h.view.read(app).canvas_bounds()).unwrap();
        assert!(rect.left() < canvas.right());
        h.cx.simulate_mouse_move(canvas.center(), None, Modifiers::none());
        h.cx.executor().advance_clock(Duration::from_millis(600));
        h.draw();
        assert!(
            h.cx.read(|app| h.view.read(app).tooltip_bounds.get())
                .is_none()
        );
    }

    #[test]
    fn controls_are_separate_from_phone_input_and_rail_can_be_restored() {
        let mut h = Harness::new();
        h.streaming();
        for width in [320., 420., 720.] {
            h.cx.simulate_resize(size(px(width), px(540.)));
            h.draw();
            let dock = h.cx.debug_bounds("mirror-dock").unwrap();
            let rail = h.cx.debug_bounds("mirror-rail").unwrap();
            let canvas = h.cx.read(|app| h.view.read(app).canvas_bounds()).unwrap();
            assert_eq!(canvas.right(), rail.left());
            assert_eq!(canvas.bottom(), dock.top());
            assert_eq!(dock.size.height, px(MIRROR_CHROME_H));
            for id in ["mirror-nav-back", "mirror-nav-home", "mirror-nav-menu"] {
                let rect = h.cx.debug_bounds(id).unwrap();
                assert!(dock.contains(&rect.center()));
            }
            let toggle = h.cx.debug_bounds("mirror-rail-toggle").unwrap();
            assert!(dock.contains(&toggle.center()));
            assert!(toggle.left() > h.cx.debug_bounds("mirror-nav-menu").unwrap().right());
            for id in ["mirror-pin", "mirror-vol-toggle"] {
                let rect = h.cx.debug_bounds(id).unwrap();
                assert!(rail.contains(&rect.center()));
            }
        }
        for id in [
            "mirror-keys",
            "mirror-apps",
            "mirror-settings",
            "mirror-fullscreen",
            "mirror-compact",
        ] {
            assert!(h.cx.debug_bounds(id).is_none());
        }
        let geometry = |h: &mut Harness| {
            h.cx.read(|app| {
                let view = h.view.read(app);
                let bounds = view.canvas_bounds().unwrap();
                (
                    bounds,
                    view.decoder_fit.get(),
                    view.phone_point(bounds.center()),
                )
            })
        };
        let original = geometry(&mut h);
        let toggle = h.cx.debug_bounds("mirror-rail-toggle").unwrap();
        for visible in [false, true] {
            h.click("mirror-rail-toggle");
            assert_eq!(h.cx.debug_bounds("mirror-rail").is_some(), visible);
            assert_eq!(geometry(&mut h), original);
            let width = h.cx.update(|w, _| w.viewport_size().width);
            assert_eq!(
                width,
                original.0.size.width + px(if visible { chrome::RAIL } else { 0. })
            );
            assert_eq!(h.cx.debug_bounds("mirror-rail-toggle"), Some(toggle));
        }
        assert!(h.commands().is_empty());
        h.cx.simulate_resize(size(px(320.), px(540.)));
        h.draw();
        let narrow = geometry(&mut h);
        let toggle = h.cx.debug_bounds("mirror-rail-toggle").unwrap();
        h.click("mirror-vol-toggle");
        assert_eq!(h.cx.debug_bounds("mirror-rail-toggle"), Some(toggle));
        h.click("mirror-rail-toggle");
        assert_eq!(geometry(&mut h).0.size, narrow.0.size);
        assert_eq!(h.cx.debug_bounds("mirror-rail-toggle"), Some(toggle));
        h.click("mirror-rail-toggle");
        assert_eq!(geometry(&mut h), narrow);
        h.click("mirror-nav-home");
        assert!(matches!(
            h.commands().last(),
            Some(MirrorInputCommand::Command {
                command_type: CommandType::Home,
                down: false
            })
        ));
    }

    #[test]
    fn size_changed_events_toggle_auto_landscape_and_keep_the_portrait_size() {
        let mut h = Harness::new();
        h.streaming();
        let view = h.view.clone();
        let orientation = |h: &mut Harness| {
            h.cx.read(|app| {
                let view = view.read(app);
                (view.last_auto_landscape, view.portrait_content_size)
            })
        };
        assert_eq!(orientation(&mut h).0, Some(false));

        *h.link.video_size.lock().unwrap() = size(2400, 1080);
        h.link.events.lock().unwrap().extend([
            MirrorStateEvent::Configured {
                session_id: 1,
                screen_id: 1,
                width: 2400,
                height: 1080,
                mirror_port: 7236,
                is_landscape: true,
            },
            MirrorStateEvent::Streaming {
                width: 2400,
                height: 1080,
                codec: "hevc".to_owned(),
            },
        ]);
        h.draw();
        let (landscape, portrait) = orientation(&mut h);
        assert_eq!(landscape, Some(true));
        assert!(portrait.is_some(), "portrait size is saved before growing");

        *h.link.video_size.lock().unwrap() = size(1080, 2400);
        h.link.events.lock().unwrap().extend([
            MirrorStateEvent::Configured {
                session_id: 1,
                screen_id: 1,
                width: 1080,
                height: 2400,
                mirror_port: 7236,
                is_landscape: false,
            },
            MirrorStateEvent::Streaming {
                width: 1080,
                height: 2400,
                codec: "hevc".to_owned(),
            },
        ]);
        h.draw();
        let (portrait_again, restore) = orientation(&mut h);
        assert_eq!(portrait_again, Some(false));
        assert!(restore.is_none(), "the saved portrait size was consumed");
    }

    #[test]
    fn overlay_follows_the_session_state() {
        let mut h = Harness::new();
        let phase = |h: &Harness| h.cx.read(|app| h.view.read(app).phase().clone());
        assert_eq!(phase(&h), Phase::Connecting);
        assert!(h.cx.read(|app| h.view.read(app).shows_overlay(false)));

        h.link
            .events
            .lock()
            .unwrap()
            .push(MirrorStateEvent::AwaitingPhoneConfirmation);
        h.draw();
        assert_eq!(phase(&h), Phase::AwaitingPhone);

        h.streaming();
        assert_eq!(
            phase(&h),
            Phase::Streaming {
                width: 1080,
                height: 2400,
                codec: "hevc".to_owned()
            }
        );
        h.push_frame(1);
        h.draw();
        assert!(!h.cx.read(|app| h.view.read(app).shows_overlay(true)));

        h.link
            .events
            .lock()
            .unwrap()
            .push(MirrorStateEvent::Stopped {
                reason: "phone denied mirror permission".to_owned(),
            });
        h.draw();
        assert_eq!(
            phase(&h),
            Phase::Stopped("phone denied mirror permission".to_owned())
        );
    }

    #[test]
    fn reconnect_replaces_the_stopped_link_once_and_keeps_the_canvas() {
        let mut h = Harness::new();
        h.streaming();
        h.push_frame(1);
        let fresh = MirrorLink::detached();
        let replacement = fresh.clone();
        let attempts = Rc::new(Cell::new(0));
        let calls = attempts.clone();
        let hello =
            h.cx.read(|app| h.view.read(app).config.windows_hello_enabled.clone());
        h.cx.update(|_, app| {
            h.view.update(app, |view, _| {
                view.apply_volume(0.4);
                let fit = view.decoder_fit.get();
                view.reconnect = Some(Box::new(move |_, target, gain| {
                    assert_eq!(target, fit);
                    assert!((gain - 0.4).abs() < 0.001);
                    calls.set(calls.get() + 1);
                    (calls.get() > 1).then(|| (replacement.clone(), SessionOwner::Detached))
                }));
            });
        });
        h.draw();
        let canvas = h.cx.debug_bounds("mirror-dock");
        assert!(h.cx.debug_bounds("mirror-reconnect").is_none());
        let stop = || MirrorStateEvent::Stopped {
            reason: "stopped".into(),
        };
        h.link.events.lock().unwrap().push(stop());
        h.draw();
        h.click("mirror-reconnect");
        assert!(h.cx.debug_bounds("mirror-reconnect").is_some());
        hello.store(false, Ordering::Relaxed);
        h.click("mirror-reconnect");
        assert!(h.cx.debug_bounds("mirror-reconnect").is_none());
        assert_eq!(attempts.get(), 2);
        assert!(
            h.cx.read(|app| Arc::ptr_eq(&h.view.read(app).config.windows_hello_enabled, &hello))
        );
        assert!(h.commands().is_empty());
        h.link.events.lock().unwrap().push(stop());
        fresh
            .events
            .lock()
            .unwrap()
            .push(MirrorStateEvent::AwaitingPhoneConfirmation);
        h.draw();
        assert_eq!(
            h.cx.read(|app| h.view.read(app).phase().clone()),
            Phase::AwaitingPhone
        );
        h.link = fresh;
        h.streaming();
        h.push_frame(1);
        h.draw();
        assert!(h.cx.debug_bounds("mirror-overlay").is_none());
        assert_eq!(canvas, h.cx.debug_bounds("mirror-dock"));
    }

    #[test]
    fn pointer_keyboard_and_navigation_forward_to_phone() {
        let mut h = Harness::new();
        h.streaming();
        let canvas =
            h.cx.read(|app| h.view.read(app).canvas_bounds())
                .expect("canvas laid out");
        assert_eq!(
            (canvas.size.width, canvas.size.height),
            (px(420.), px(896.))
        );
        let centre = canvas.center();
        h.cx.simulate_mouse_move(centre, None, Modifiers::none());
        h.cx.simulate_mouse_down(centre, MouseButton::Left, Modifiers::none());
        assert_eq!(
            h.commands(),
            vec![MirrorInputCommand::Mouse {
                action: MouseAction::LeftDown,
                x: 540,
                y: 1200,
                scroll_delta: 0,
            }]
        );
        h.cx.simulate_mouse_up(centre, MouseButton::Left, Modifiers::none());
        assert_eq!(
            h.commands(),
            vec![
                MirrorInputCommand::Mouse {
                    action: MouseAction::LeftDown,
                    x: 540,
                    y: 1200,
                    scroll_delta: 0,
                },
                MirrorInputCommand::Mouse {
                    action: MouseAction::LeftUp,
                    x: 540,
                    y: 1200,
                    scroll_delta: 0,
                }
            ],
            "desktop clicks must use the protocol's mouse path, not touch injection"
        );

        // Keyboard input: Enter and Escape -> Back.
        h.sent.lock().unwrap().clear();
        h.cx.simulate_event(KeyDownEvent {
            keystroke: gpui::Keystroke {
                modifiers: Modifiers::none(),
                key: "enter".to_owned(),
                key_char: None,
            },
            is_held: false,
            prefer_character_input: false,
        });
        h.cx.simulate_event(KeyDownEvent {
            keystroke: gpui::Keystroke {
                modifiers: Modifiers::none(),
                key: "escape".to_owned(),
                key_char: None,
            },
            is_held: false,
            prefer_character_input: false,
        });
        let cmds = h.commands();
        assert!(matches!(
            cmds[0],
            MirrorInputCommand::Key {
                code: 66,
                down: true,
                ..
            }
        ));
        assert_eq!(
            cmds[1],
            MirrorInputCommand::Command {
                command_type: CommandType::Back,
                down: true
            }
        );
        assert_eq!(
            cmds[2],
            MirrorInputCommand::Command {
                command_type: CommandType::Back,
                down: false
            }
        );

        // Mouse wheel is mapped to a WebView-compatible drag whose every Move
        // is sent synchronously: immediately after the event the last command
        // is already at the destination. Only the finger lift waits for zero
        // velocity, so no ticker animation moves the page afterwards.
        let assert_drag = |commands: &[MirrorInputCommand], from_y: i32, to_y: i32| {
            let touches: Vec<_> = commands
                .iter()
                .map(|command| {
                    let MirrorInputCommand::Touch { action, x, y } = command else {
                        panic!("wheel drag must use touch: {command:?}");
                    };
                    (*action, *x, *y)
                })
                .collect();
            assert_eq!(touches.first().map(|t| t.0), Some(TouchAction::Down));
            assert_eq!(touches.last().map(|t| t.0), Some(TouchAction::Up));
            assert!(
                touches[1..touches.len() - 1]
                    .iter()
                    .all(|t| t.0 == TouchAction::Move)
            );
            assert!(touches.iter().all(|touch| touch.1 == 540));
            assert_eq!(touches.first().map(|t| t.2), Some(from_y));
            assert_eq!(touches.last().map(|t| t.2), Some(to_y));
            assert!(touches.windows(2).all(|pair| pair[0].2 <= pair[1].2));
        };
        h.sent.lock().unwrap().clear();
        h.cx.simulate_event(gpui::ScrollEvent {
            position: centre,
            delta: ScrollDelta::Lines(gpui::point(0.0, 2.0)),
            modifiers: Modifiers::none(),
            touch_phase: TouchPhase::Moved,
            source: gpui::ScrollSource::Pointer,
        });
        let moving = h.commands();
        assert!(matches!(
            moving[0],
            MirrorInputCommand::Touch {
                action: TouchAction::Down,
                ..
            }
        ));
        assert!(moving.len() > 2, "all movement samples are emitted now");
        assert!(matches!(
            moving.last(),
            Some(MirrorInputCommand::Touch {
                action: TouchAction::Move,
                y: 1296,
                ..
            })
        ));
        assert!(!moving.iter().any(|c| matches!(
            c,
            MirrorInputCommand::Touch {
                action: TouchAction::Up | TouchAction::Cancel,
                ..
            }
        )));
        let ticks = h.finish_wheel_release();
        assert!(ticks >= 25, "only the stationary lift tail waits: {ticks}");
        assert_drag(&h.commands(), 1104, 1296);

        // Three lines are one standard Windows detent: 3 × 96 = 288 pixels.
        h.sent.lock().unwrap().clear();
        h.cx.simulate_event(gpui::ScrollEvent {
            position: centre,
            delta: ScrollDelta::Lines(gpui::point(0.0, 3.0)),
            modifiers: Modifiers::none(),
            touch_phase: TouchPhase::Moved,
            source: gpui::ScrollSource::Pointer,
        });
        assert!(matches!(
            h.commands().last(),
            Some(MirrorInputCommand::Touch {
                action: TouchAction::Move,
                y: 1344,
                ..
            })
        ));
        h.finish_wheel_release();
        assert_drag(&h.commands(), 1056, 1344);

        // Opposite raw lines move the finger the other way.
        h.sent.lock().unwrap().clear();
        h.cx.simulate_event(gpui::ScrollEvent {
            position: centre,
            delta: ScrollDelta::Lines(gpui::point(0.0, -1.0)),
            modifiers: Modifiers::none(),
            touch_phase: TouchPhase::Moved,
            source: gpui::ScrollSource::Pointer,
        });
        assert!(matches!(
            h.commands().last(),
            Some(MirrorInputCommand::Touch {
                action: TouchAction::Move,
                y: 1152,
                ..
            })
        ));
        h.finish_wheel_release();
        let touches: Vec<_> = h
            .commands()
            .into_iter()
            .filter_map(|c| match c {
                MirrorInputCommand::Touch { action, y, .. } => Some((action, y)),
                _ => None,
            })
            .collect();
        assert_eq!(touches.first(), Some(&(TouchAction::Down, 1248)));
        assert_eq!(touches.last(), Some(&(TouchAction::Up, 1152)));
        assert!(touches.windows(2).all(|pair| pair[0].1 >= pair[1].1));

        // Precision touchpad pixel deltas are a continuous native stream and
        // bypass both wheel lines and ticker animation. Each GPUI phase maps
        // immediately to Down/Move/Up with 1080/420 view-to-phone scaling.
        h.sent.lock().unwrap().clear();
        h.cx.simulate_event(gpui::ScrollEvent {
            position: centre,
            delta: ScrollDelta::Pixels(gpui::point(px(0.0), px(12.0))),
            modifiers: Modifiers::none(),
            touch_phase: TouchPhase::Started,
            source: gpui::ScrollSource::Pointer,
        });
        assert_eq!(
            h.commands(),
            vec![
                MirrorInputCommand::Touch {
                    action: TouchAction::Down,
                    x: 540,
                    y: 1200
                },
                MirrorInputCommand::Touch {
                    action: TouchAction::Move,
                    x: 540,
                    y: 1231
                }
            ],
            "trackpad starts dragging and moves on the same event, without waiting for the ticker"
        );
        h.cx.simulate_event(gpui::ScrollEvent {
            position: centre,
            delta: ScrollDelta::Pixels(gpui::point(px(0.0), px(8.0))),
            modifiers: Modifiers::none(),
            touch_phase: TouchPhase::Moved,
            source: gpui::ScrollSource::Pointer,
        });
        h.cx.simulate_event(gpui::ScrollEvent {
            position: centre,
            delta: ScrollDelta::Pixels(gpui::point(px(0.0), px(0.0))),
            modifiers: Modifiers::none(),
            touch_phase: TouchPhase::Ended,
            source: gpui::ScrollSource::Pointer,
        });
        assert_eq!(
            h.commands(),
            vec![
                MirrorInputCommand::Touch {
                    action: TouchAction::Down,
                    x: 540,
                    y: 1200
                },
                MirrorInputCommand::Touch {
                    action: TouchAction::Move,
                    x: 540,
                    y: 1231
                },
                MirrorInputCommand::Touch {
                    action: TouchAction::Move,
                    x: 540,
                    y: 1251
                },
                MirrorInputCommand::Touch {
                    action: TouchAction::Up,
                    x: 540,
                    y: 1251
                }
            ]
        );
        assert!(h.cx.read(|app| h.view.read(app).trackpad_scroll.is_none()));
    }

    #[test]
    fn printable_keys_and_ime_commits_reach_phone_once() {
        let mut h = Harness::new();
        h.streaming();
        let view = h.view.clone();
        let focus = h.cx.read(|app| h.view.read(app).focus_handle.clone());
        h.cx.update(|window, app| window.focus(&focus, app));

        // Printable letters are committed as text (Android keycode 0), like
        // macOS NSTextInputClient.insertText, not as an empty hardware key.
        h.cx.simulate_event(KeyDownEvent {
            keystroke: gpui::Keystroke {
                modifiers: Modifiers::none(),
                key: "a".to_owned(),
                key_char: Some("a".to_owned()),
            },
            is_held: false,
            prefer_character_input: false,
        });
        assert_eq!(
            h.commands(),
            vec![MirrorInputCommand::Key {
                code: 0,
                meta: 0,
                down: true,
                text: "a".to_owned()
            }]
        );
        // The Windows WM_CHAR echo duplicates the key-down character unless
        // consumed here.
        h.cx.update(|window, app| {
            view.update(app, |view, cx| {
                view.replace_text_in_range(None, "a", window, cx);
            });
        });
        assert_eq!(h.commands().len(), 1, "the character is committed once");

        // A pure WM_CHAR (e.g. Chinese IME commit) does not go through
        // key_char and must still be forwarded as text.
        h.cx.update(|window, app| {
            view.update(app, |view, cx| {
                view.replace_text_in_range(None, "你", window, cx);
            });
        });
        assert_eq!(
            h.commands().last(),
            Some(&MirrorInputCommand::Key {
                code: 0,
                meta: 0,
                down: true,
                text: "你".to_owned()
            })
        );
        // A hardware key-up for printed text must not emit an unmatched key-up.
        h.sent.lock().unwrap().clear();
        h.cx.simulate_event(KeyUpEvent {
            keystroke: gpui::Keystroke {
                modifiers: Modifiers::none(),
                key: "a".to_owned(),
                key_char: Some("a".to_owned()),
            },
        });
        assert!(h.commands().is_empty());
    }

    #[test]
    fn touchpad_horizontal_scroll_uses_macos_edge_anchor_for_full_travel() {
        let mut h = Harness::new();
        h.streaming();
        let centre =
            h.cx.read(|app| h.view.read(app).canvas_bounds())
                .expect("canvas laid out")
                .center();
        h.sent.lock().unwrap().clear();
        h.cx.simulate_event(gpui::ScrollEvent {
            position: centre,
            delta: ScrollDelta::Pixels(gpui::point(px(8.0), px(0.0))),
            modifiers: Modifiers::none(),
            touch_phase: TouchPhase::Started,
            source: gpui::ScrollSource::Pointer,
        });
        assert_eq!(
            h.commands(),
            vec![
                MirrorInputCommand::Touch {
                    action: TouchAction::Down,
                    x: 238,
                    y: 1200
                },
                MirrorInputCommand::Touch {
                    action: TouchAction::Move,
                    x: 259,
                    y: 1200
                }
            ],
            "rightward horizontal gesture starts at 22% of the phone, like macOS"
        );
        h.cx.simulate_event(gpui::ScrollEvent {
            position: centre,
            delta: ScrollDelta::Pixels(gpui::point(px(283.0), px(0.0))),
            modifiers: Modifiers::none(),
            touch_phase: TouchPhase::Moved,
            source: gpui::ScrollSource::Pointer,
        });
        // Keep pushing right past the edge: release immediately with fling
        // velocity instead of waiting for Windows' inertia stream to end.
        h.cx.simulate_event(gpui::ScrollEvent {
            position: centre,
            delta: ScrollDelta::Pixels(gpui::point(px(100.0), px(0.0))),
            modifiers: Modifiers::none(),
            touch_phase: TouchPhase::Moved,
            source: gpui::ScrollSource::Pointer,
        });
        assert!(
            h.commands().iter().any(|command| matches!(
                command,
                MirrorInputCommand::Touch {
                    action: TouchAction::Up,
                    x: 1079,
                    ..
                }
            )),
            "hitting the edge releases immediately for the launcher's fling"
        );
        h.cx.simulate_event(gpui::ScrollEvent {
            position: centre,
            delta: ScrollDelta::Pixels(gpui::point(px(0.0), px(0.0))),
            modifiers: Modifiers::none(),
            touch_phase: TouchPhase::Ended,
            source: gpui::ScrollSource::Pointer,
        });
        assert_eq!(
            h.commands(),
            vec![
                MirrorInputCommand::Touch {
                    action: TouchAction::Down,
                    x: 238,
                    y: 1200
                },
                MirrorInputCommand::Touch {
                    action: TouchAction::Move,
                    x: 259,
                    y: 1200
                },
                MirrorInputCommand::Touch {
                    action: TouchAction::Move,
                    x: 986,
                    y: 1200
                },
                MirrorInputCommand::Touch {
                    action: TouchAction::Move,
                    x: 1079,
                    y: 1200
                },
                MirrorInputCommand::Touch {
                    action: TouchAction::Up,
                    x: 1079,
                    y: 1200
                }
            ],
            "horizontal travel exceeds the 540px available from a centre anchor without stopping halfway"
        );
    }

    #[test]
    fn rapid_mouse_wheel_events_move_immediately_then_release_without_fling() {
        let mut h = Harness::new();
        h.streaming();
        let centre =
            h.cx.read(|app| h.view.read(app).canvas_bounds())
                .expect("canvas laid out")
                .center();
        h.sent.lock().unwrap().clear();
        for _ in 0..3 {
            h.cx.simulate_event(gpui::ScrollEvent {
                position: centre,
                delta: ScrollDelta::Lines(gpui::point(0.0, 2.0)),
                modifiers: Modifiers::none(),
                touch_phase: TouchPhase::Moved,
                source: gpui::ScrollSource::Pointer,
            });
        }
        let moving = h.commands();
        assert!(moving.len() > 10, "all three notches moved synchronously");
        assert!(matches!(
            moving.first(),
            Some(MirrorInputCommand::Touch {
                action: TouchAction::Down,
                y: 1104,
                ..
            })
        ));
        assert!(matches!(
            moving.last(),
            Some(MirrorInputCommand::Touch {
                action: TouchAction::Move,
                y: 1680,
                ..
            })
        ));
        assert!(!moving.iter().any(|c| matches!(
            c,
            MirrorInputCommand::Touch {
                action: TouchAction::Up | TouchAction::Cancel,
                ..
            }
        )));
        let ticks = h.finish_wheel_release();
        assert!(
            ticks >= 25,
            "stationary release tail lasts over 100ms: {ticks}"
        );
        let touches: Vec<_> = h
            .commands()
            .into_iter()
            .map(|command| match command {
                MirrorInputCommand::Touch { action, x, y } => (action, x, y),
                other => panic!("unexpected scroll command: {other:?}"),
            })
            .collect();
        assert_eq!(
            touches.iter().filter(|t| t.0 == TouchAction::Down).count(),
            1,
            "rapid notches extend one already-down finger"
        );
        assert_eq!(touches.iter().filter(|t| t.0 == TouchAction::Up).count(), 1);
        assert!(
            touches[1..touches.len() - 1]
                .iter()
                .all(|t| t.0 == TouchAction::Move)
        );
        assert!(touches.iter().all(|touch| touch.1 == 540));
        assert_eq!(
            touches.first().map(|t| (t.0, t.2)),
            Some((TouchAction::Down, 1104))
        );
        assert_eq!(
            touches.last().map(|t| (t.0, t.2)),
            Some((TouchAction::Up, 1680))
        );
        assert!(touches.windows(2).all(|pair| pair[0].2 <= pair[1].2));
    }

    #[test]
    fn native_trackpad_pinch_sends_continuous_two_finger_transform() {
        let mut h = Harness::new();
        h.streaming();
        let centre =
            h.cx.read(|app| h.view.read(app).canvas_bounds())
                .expect("canvas laid out")
                .center();
        let frames = |h: &Harness| -> Vec<ProtoFinger> {
            h.commands()
                .into_iter()
                .filter_map(|command| match command {
                    MirrorInputCommand::TouchFrame(frame) => Some(frame),
                    _ => None,
                })
                .collect()
        };
        let span = |frame: &ProtoFinger| -> i64 {
            let first = frame.coords[0];
            let second = frame.coords[1];
            i64::from((first.x - second.x).abs()) + i64::from((first.y - second.y).abs())
        };
        h.sent.lock().unwrap().clear();
        h.cx.simulate_event(gpui::PinchEvent {
            position: centre,
            delta: 0.0,
            modifiers: Modifiers::none(),
            phase: TouchPhase::Started,
        });
        let started = frames(&h);
        assert_eq!(started.len(), 2);
        assert_eq!(started[0].action, TouchAction::Down as u32);
        assert_eq!(started[0].coords.len(), 1);
        assert_eq!(started[0].pointer_count, 1);
        assert_eq!(started[1].action, 5 | (1 << 8));
        assert_eq!(started[1].coords.len(), 2);
        assert_eq!(started[1].pointer_count, 2);
        let rest_span = span(&started[1]);
        assert!(rest_span > 400, "macOS-style wide initial pinch span");

        h.sent.lock().unwrap().clear();
        h.cx.simulate_event(gpui::PinchEvent {
            position: centre,
            delta: 0.1,
            modifiers: Modifiers::none(),
            phase: TouchPhase::Moved,
        });
        let zoom_in = frames(&h);
        assert_eq!(zoom_in.len(), 1);
        assert_eq!(zoom_in[0].action, TouchAction::Move as u32);
        assert_eq!(zoom_in[0].coords.len(), 2);
        assert!(
            span(&zoom_in[0]) > rest_span,
            "positive delta spreads fingers"
        );

        h.sent.lock().unwrap().clear();
        h.cx.simulate_event(gpui::PinchEvent {
            position: centre,
            delta: 0.0,
            modifiers: Modifiers::none(),
            phase: TouchPhase::Ended,
        });
        let ended = frames(&h);
        assert_eq!(ended.len(), 2);
        assert_eq!(ended[0].action, 6 | (1 << 8));
        assert_eq!(ended[0].coords.len(), 2);
        assert_eq!(ended[1].action, TouchAction::Up as u32);
        assert_eq!(ended[1].coords.len(), 1);
        assert!(h.cx.read(|app| h.view.read(app).trackpad_pinch.is_none()));

        // A separate gesture can pinch inward: the span shrinks below rest.
        h.sent.lock().unwrap().clear();
        h.cx.simulate_event(gpui::PinchEvent {
            position: centre,
            delta: 0.0,
            modifiers: Modifiers::none(),
            phase: TouchPhase::Started,
        });
        h.sent.lock().unwrap().clear();
        h.cx.simulate_event(gpui::PinchEvent {
            position: centre,
            delta: -0.2,
            modifiers: Modifiers::none(),
            phase: TouchPhase::Moved,
        });
        let zoom_out = frames(&h);
        assert_eq!(zoom_out.len(), 1);
        assert!(
            span(&zoom_out[0]) < rest_span,
            "negative delta closes fingers"
        );
    }

    #[test]
    fn slider_and_wheel_change_only_local_gain_and_keep_canvas_stable() {
        let mut h = Harness::new();
        h.streaming();
        let bounds = |h: &mut Harness| h.cx.read(|app| h.view.read(app).canvas_bounds());
        let initial = bounds(&mut h);
        h.click("mirror-vol-toggle");
        let track = h.cx.debug_bounds("mirror-slider").unwrap();
        h.cx.simulate_click(track.center(), Modifiers::none());
        h.draw();
        let gain = |h: &mut Harness| h.cx.read(|app| h.view.read(app).volume.gain());
        assert!((gain(&mut h) - 0.5).abs() < 0.011);
        h.cx.simulate_event(gpui::ScrollEvent {
            position: track.center(),
            delta: ScrollDelta::Lines(point(0., -2.)),
            modifiers: Modifiers::none(),
            touch_phase: TouchPhase::Moved,
            source: gpui::ScrollSource::Pointer,
        });
        h.draw();
        let adjusted = gain(&mut h);
        assert!((adjusted - 0.46).abs() < 0.011);
        h.click("mirror-mute-btn");
        assert_eq!(gain(&mut h), 0.);
        h.click("mirror-mute-btn");
        assert_eq!(gain(&mut h), adjusted);
        h.click("mirror-volume-close");
        assert_eq!(initial, bounds(&mut h));
        assert!(h.commands().is_empty());
    }

    #[test]
    fn volume_timeout_waits_for_release_and_restores_navigation() {
        let mut h = Harness::new();
        h.streaming();
        h.click("mirror-vol-toggle");
        let slider = h.cx.debug_bounds("mirror-slider").unwrap();
        h.cx.simulate_mouse_down(slider.center(), MouseButton::Left, Modifiers::none());
        h.cx.executor().advance_clock(Duration::from_secs(3));
        h.tick();
        assert!(h.cx.debug_bounds("mirror-slider").is_some());
        h.cx.simulate_mouse_up(slider.center(), MouseButton::Left, Modifiers::none());
        h.cx.executor().advance_clock(Duration::from_millis(1500));
        h.tick();
        h.click("mirror-mute-btn");
        h.cx.executor().advance_clock(Duration::from_secs(1));
        h.tick();
        assert!(h.cx.debug_bounds("mirror-slider").is_some());
        h.cx.executor().advance_clock(Duration::from_secs(1));
        h.tick();
        assert!(h.cx.debug_bounds("mirror-slider").is_none());
        assert!(h.cx.debug_bounds("mirror-nav-home").is_some());
        assert!(h.commands().is_empty());
    }

    #[test]
    fn mirror_audio_defaults_audible_and_settings_volume_applies_live() {
        let mut h = Harness::new();
        let view = h.view.clone();
        let volume = |h: &mut Harness| h.cx.read(|app| view.read(app).volume.gain());
        let applied = |h: &Harness| h.volumes.lock().map(|q| q.clone()).unwrap_or_default();

        // A fresh window starts at full local volume instead of the old mute.
        assert_eq!(volume(&mut h).to_bits(), 1.0_f32.to_bits());
        assert!(applied(&h).is_empty());

        // Typing a Settings percentage updates the already-open window's
        // audio worker; no reopen is needed to hear the change.
        let setting =
            h.cx.read(|app| view.read(app).config.default_volume.clone().unwrap());
        h.cx.update(|_, app| {
            view.update(app, |view, _| view.apply_volume(0.3));
            setting.write(app, 1.0);
        });
        h.cx.run_until_parked();
        assert_eq!(volume(&mut h).to_bits(), 1.0_f32.to_bits());
        h.cx.update(|_, app| setting.write(app, 0.55));
        h.cx.run_until_parked();
        h.draw();
        assert_eq!(volume(&mut h).to_bits(), 0.55_f32.to_bits());
        let volumes = applied(&h);
        assert!(
            volumes
                .last()
                .is_some_and(|value| value.to_bits() == 0.55_f32.to_bits()),
            "audio worker volumes: {volumes:?}"
        );

        // An explicit 0% choice through Settings really mutes the live worker.
        h.cx.update(|_, app| setting.write(app, 0.));
        h.cx.run_until_parked();
        h.draw();
        assert!(volume(&mut h) <= 0.000_1);
        assert!(applied(&h).last().is_some_and(|value| *value <= 0.000_1));
    }

    #[test]
    fn resize_is_forwarded_to_the_decoder_once_per_size() {
        let mut h = Harness::new();
        let sizes: Arc<Mutex<Vec<gpui::Size<u32>>>> = Arc::default();
        let recorded = Arc::clone(&sizes);
        let view = h.view.clone();
        h.cx.update(|_, app| {
            view.update(app, |view, _cx| {
                view.link.resize = Arc::new(move |size: gpui::Size<u32>| {
                    recorded.lock().unwrap().push(size);
                });
            });
        });
        h.cx.simulate_resize(gpui::size(
            px(300. + chrome::RAIL),
            px(616. + MIRROR_CHROME_H),
        ));
        h.draw();
        h.draw();
        // The headless window is at 2x scale: the decoder receives the real
        // 600×1232 device-pixel canvas, not the 300×616 logical box.
        assert_eq!(*sizes.lock().unwrap(), vec![gpui::size(600, 1232)]);
    }

    #[test]
    fn app_and_relay_launch_wait_for_streaming_and_unlock() {
        let mut h = Harness::new();

        // The user picked QQ while the primary was still connecting. Opening
        // it now would request an app display before the main display exists.
        h.launch("com.tencent.mobileqq", "QQ");
        h.tick();
        assert!(
            h.opened.lock().unwrap().is_empty(),
            "must not request a subscreen before the primary is streaming"
        );

        h.streaming();
        h.tick();
        assert_eq!(
            *h.opened.lock().unwrap(),
            vec!["com.tencent.mobileqq".to_owned()],
            "the queued QQ launch runs once the primary is streaming and unlocked"
        );

        // App relay is the empty-package action. A locked phone must receive
        // the unlock flow first; switching tasks on the keyguard would move
        // the lock screen to the new window.
        h.link
            .events
            .lock()
            .unwrap()
            .push(MirrorStateEvent::TrustStatus {
                locked: true,
                bound: true,
                enable_status: 1,
                authenticating: false,
                message: "手机已锁屏".to_owned(),
            });
        h.draw();
        h.launch("", "");
        h.tick();
        assert_eq!(
            h.opened.lock().unwrap().len(),
            1,
            "relay must stay queued while the phone is locked"
        );

        h.link
            .events
            .lock()
            .unwrap()
            .push(MirrorStateEvent::TrustStatus {
                locked: false,
                bound: true,
                enable_status: 1,
                authenticating: false,
                message: String::new(),
            });
        h.draw();
        h.tick();
        assert_eq!(
            *h.opened.lock().unwrap(),
            vec!["com.tencent.mobileqq".to_owned(), String::new()],
            "relay opens after the phone unlocks"
        );
    }
}
