//! The mirror session: `mc_daemon::native_mirror` wired to the H.264/HEVC
//! decoder, the Windows audio player, standalone app subscreens, and
//! [`view::MirrorView`].

pub mod audio;
pub mod decoder;
pub(crate) mod diag;
pub mod launch_prompt;
pub(crate) mod overlay;
pub mod picker;
pub mod view;

use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use gpui::{RenderImage, Size, size};
use image::{Frame as ImageFrame, RgbaImage};
use mc_core::mirror::AppViewport;
use mc_daemon::native_mirror::{
    MirrorController, MirrorInputCommand, MirrorOptions, MirrorStateEvent,
};
use mc_mirror::audio::AudioAccessUnit;
use mc_mirror::ts_demux::VideoAccessUnit;

/// A decoded picture ready for the sprite atlas, with its sequence number
/// so the view can tell a new frame from the one it painted.
#[derive(Clone)]
pub struct Painted {
    /// Sequence number assigned by the decoder.
    pub seq: u64,
    /// The picture. `None` means the frame is presented by the D3D11 video
    /// overlay window directly and GPUI must not draw an image for it.
    pub image: Option<Arc<RenderImage>>,
}

/// The latest decoded picture as the sprite atlas wants it.
pub type FrameSlot = Arc<Mutex<Option<Painted>>>;

/// Control request handled by the session's owner thread (input or opening a subscreen).
enum SessionControl {
    Input(MirrorInputCommand),
    OpenSubscreen {
        package: String,
        viewport: AppViewport,
        initial_volume: f32,
        fit: Size<u32>,
        reply: mpsc::Sender<Result<SubscreenSession, String>>,
    },
}

/// Factory closure that opens a standalone app or relay subscreen on a primary mirror session.
pub type SubscreenOpener = Arc<
    dyn Fn(String, AppViewport, f32, Size<u32>) -> Result<SubscreenSession, String> + Send + Sync,
>;

/// State of a private primary session used to open a standalone app window
/// directly (from a phone-notification click or the「接力」button).
#[derive(Debug, Clone, Default)]
pub struct AppHostStatus {
    /// Primary video is streaming, so the phone has finished configuring mirror.
    pub streaming: bool,
    /// Phone keyguard is still showing.
    pub locked: bool,
    /// Whether this PC already has a bound cross-device unlock key on the phone.
    pub bound: bool,
    /// Windows Hello / phone unlock is in progress.
    pub authenticating: bool,
    /// Latest human-readable lock/trust message from the phone.
    pub message: String,
    /// Set once the primary mirror session stops.
    pub stopped: Option<String>,
}

impl AppHostStatus {
    /// Whether it is safe to ask the phone to open an app subscreen now.
    ///
    /// A subscreen request issued while the phone is still locked (or before
    /// the primary display is ready) is answered with the keyguard instead of
    /// the requested app. Wait for both conditions first.
    #[must_use]
    pub fn ready(&self) -> bool {
        self.streaming && !self.locked && !self.authenticating && self.stopped.is_none()
    }
}

/// Folds private-host events into `status`, returning Windows Hello requests
/// that the driver must answer.
fn fold_app_host_events(
    status: &mut AppHostStatus,
    events: impl IntoIterator<Item = MirrorStateEvent>,
) -> Vec<(u64, String, String)> {
    let mut auth_requests = Vec::new();
    for event in events {
        match event {
            MirrorStateEvent::Streaming { .. } => status.streaming = true,
            MirrorStateEvent::TrustStatus {
                locked,
                bound,
                authenticating,
                message,
                ..
            } => {
                status.locked = locked;
                status.bound = bound;
                status.authenticating = authenticating;
                status.message = message;
            }
            MirrorStateEvent::TrustAuthRequest {
                request_id,
                operation,
                payload_hex,
                ..
            } => auth_requests.push((request_id, operation, payload_hex)),
            MirrorStateEvent::Stopped { reason } => status.stopped = Some(reason),
            _ => {}
        }
    }
    auth_requests
}

/// Answers a phone `MiTrustService` bind/auth request through Windows Hello.
///
/// Shared by visible mirror windows and the private host session behind a
/// direct app-window launch.
pub(crate) fn spawn_trust_auth_response(
    request_id: u64,
    operation: &str,
    payload_hex: &str,
    windows_hello_enabled: Arc<AtomicBool>,
    send: Arc<dyn Fn(MirrorInputCommand) + Send + Sync>,
) {
    let operation = operation.to_owned();
    let payload_hex = payload_hex.to_owned();
    let _ = std::thread::Builder::new()
        .name("mcl-windows-hello".to_owned())
        .spawn(move || {
            let path = crate::trust::default_key_path();
            let outcome = crate::trust::handle_request(
                &path,
                &operation,
                &payload_hex,
                windows_hello_enabled.load(Ordering::Relaxed),
            );
            send(MirrorInputCommand::SubmitTrustResponse {
                request_id,
                ok: outcome.ok,
                data_hex: outcome.data_hex,
                error_code: outcome.error_code,
            });
        });
}

/// What the view needs from a session: input forwarding, audio volume, subscreen
/// creation (for main mirror sessions), and state/frame slots.
#[derive(Clone)]
pub struct MirrorLink {
    /// Queues an input command for the phone.
    pub send: Arc<dyn Fn(MirrorInputCommand) + Send + Sync>,
    /// State transitions not yet folded into the view.
    pub events: Arc<Mutex<Vec<MirrorStateEvent>>>,
    /// The newest decoded frame, if any.
    pub frame: FrameSlot,
    /// The phone's video size once known (`0 × 0` before).
    pub video_size: Arc<Mutex<Size<u32>>>,
    /// Asks the decoder to keep frames within a box (on window resize).
    pub resize: Arc<dyn Fn(Size<u32>) + Send + Sync>,
    /// Updates local audio playback volume (`0.0` muted .. `1.0`).
    pub set_volume: Arc<dyn Fn(f32) + Send + Sync>,
    /// Opens a standalone app window or app-relay subscreen on this primary mirror session.
    pub open_subscreen: Option<SubscreenOpener>,
    /// HWND of the click-through video overlay window (0 until the view has
    /// created it). The decoder creates its DXGI swapchain for this window and
    /// presents decoded frames there directly, bypassing GPUI's image atlas.
    pub overlay_hwnd: Arc<AtomicIsize>,
}

impl MirrorLink {
    /// A link to nothing: input is discarded, no events, no frames.
    #[cfg(all(test, feature = "headless-tests"))]
    #[must_use]
    pub fn detached() -> Self {
        Self {
            send: Arc::new(|_command: MirrorInputCommand| {}),
            events: Arc::default(),
            frame: Arc::default(),
            video_size: Arc::new(Mutex::new(size(0, 0))),
            resize: Arc::new(|_size: Size<u32>| {}),
            set_volume: Arc::new(|_vol: f32| {}),
            open_subscreen: None,
            overlay_hwnd: Arc::new(AtomicIsize::new(0)),
        }
    }
}

/// Shared decoder + audio + state pipeline used by both primary mirror and subscreens.
struct MediaPipeline {
    events: Arc<Mutex<Vec<MirrorStateEvent>>>,
    frame: FrameSlot,
    video_size: Arc<Mutex<Size<u32>>>,
    decoder: Arc<Mutex<Option<decoder::Decoder>>>,
    /// Latest requested decode target. Persisted before the decoder exists so
    /// the first canvas paint's physical-pixel resize is not dropped.
    fit: Arc<Mutex<Size<u32>>>,
    audio: Arc<audio::AudioPlayer>,
    overlay_hwnd: Arc<AtomicIsize>,
}

impl MediaPipeline {
    fn new(initial_volume: f32, fit: Size<u32>) -> Self {
        Self {
            events: Arc::default(),
            frame: Arc::default(),
            video_size: Arc::new(Mutex::new(size(0, 0))),
            decoder: Arc::default(),
            fit: Arc::new(Mutex::new(fit)),
            audio: Arc::new(audio::AudioPlayer::spawn(initial_volume)),
            overlay_hwnd: Arc::new(AtomicIsize::new(0)),
        }
    }

    fn make_callbacks(
        &self,
    ) -> (
        impl Fn(VideoAccessUnit) + Send + Sync + 'static,
        impl Fn(AudioAccessUnit) + Send + Sync + 'static,
        impl Fn(MirrorStateEvent) + Send + Sync + 'static,
    ) {
        let on_video = {
            let decoder = Arc::clone(&self.decoder);
            move |au: VideoAccessUnit| {
                diag::record_au(au.annex_b.len());
                if let Ok(guard) = decoder.lock()
                    && let Some(decoder) = guard.as_ref()
                {
                    decoder.send(decoder::Command::FeedAt(au, std::time::Instant::now()));
                }
            }
        };
        let on_audio = {
            let audio = Arc::clone(&self.audio);
            move |au: AudioAccessUnit| {
                audio.feed(au);
            }
        };
        let on_state = {
            let events = Arc::clone(&self.events);
            let video_size = Arc::clone(&self.video_size);
            let decoder = Arc::clone(&self.decoder);
            let frame = Arc::clone(&self.frame);
            let fit_box = Arc::clone(&self.fit);
            let overlay_hwnd = Arc::clone(&self.overlay_hwnd);
            move |event: MirrorStateEvent| {
                if let MirrorStateEvent::Configured { width, height, .. } = &event
                    && let Ok(mut slot) = decoder.lock()
                    && slot.is_none()
                {
                    let fit = fit_box
                        .lock()
                        .map(|value| *value)
                        .unwrap_or(size(4096, 4096));
                    let err_events = Arc::clone(&events);
                    *slot = Some(decoder::Decoder::spawn_external(
                        *width,
                        *height,
                        (fit.width, fit.height),
                        make_frame_sink(Arc::clone(&frame), Arc::clone(&video_size)),
                        Arc::new(move |message: String| {
                            eprintln!("<- mirror decoder: {message}");
                            if let Ok(mut queue) = err_events.lock() {
                                queue.push(MirrorStateEvent::Stopped { reason: message });
                            }
                        }),
                        Arc::clone(&overlay_hwnd),
                        Arc::clone(&video_size),
                    ));
                }
                if let Ok(mut slot) = video_size.lock() {
                    match &event {
                        MirrorStateEvent::Configured { width, height, .. }
                        | MirrorStateEvent::Streaming { width, height, .. } => {
                            // Decoded frames own orientation changes. A late or
                            // stale control-channel SIZE_CHANGED must not flip
                            // the window back while the new-orientation frames
                            // are already on screen; apply state dimensions only
                            // in the current shape (or before anything is known).
                            let next = size(*width, *height);
                            if next.width > 0
                                && next.height > 0
                                && (slot.width == 0
                                    || (slot.width > slot.height) == (next.width > next.height))
                            {
                                *slot = next;
                            }
                        }
                        _ => {}
                    }
                }
                if let Ok(mut queue) = events.lock() {
                    queue.push(event);
                }
            }
        };
        (on_video, on_audio, on_state)
    }

    fn resize_fn(&self) -> Arc<dyn Fn(Size<u32>) + Send + Sync> {
        let decoder = Arc::clone(&self.decoder);
        let fit_box = Arc::clone(&self.fit);
        Arc::new(move |size: Size<u32>| {
            if let Ok(mut fit) = fit_box.lock() {
                *fit = size;
            }
            if let Ok(guard) = decoder.lock()
                && let Some(decoder) = guard.as_ref()
            {
                decoder.send(decoder::Command::FitWithin(size.width, size.height));
            }
        })
    }

    fn volume_fn(&self) -> Arc<dyn Fn(f32) + Send + Sync> {
        let audio = Arc::clone(&self.audio);
        Arc::new(move |vol: f32| audio.set_volume(vol))
    }

    fn stop_decoder_async(&self) {
        if let Some(decoder) = self.decoder.lock().ok().and_then(|mut g| g.take()) {
            std::thread::Builder::new()
                .name("mcl-mirror-decoder-stop".to_owned())
                .spawn(move || drop(decoder))
                .ok();
        }
    }
}

/// A standalone application or app-relay subscreen session hosted on a primary mirror link.
pub struct SubscreenSession {
    link: MirrorLink,
    input_thread: Option<JoinHandle<()>>,
    stop: Arc<std::sync::atomic::AtomicBool>,
    pipeline: MediaPipeline,
}

impl SubscreenSession {
    fn from_controller(controller: MirrorController, pipeline: MediaPipeline) -> Self {
        let (input_tx, input_rx) = mpsc::channel::<MirrorInputCommand>();
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        let input_thread = std::thread::Builder::new()
            .name("mcl-subscreen-input".to_owned())
            .spawn(move || {
                loop {
                    if thread_stop.load(std::sync::atomic::Ordering::SeqCst) {
                        break;
                    }
                    match input_rx.recv_timeout(std::time::Duration::from_millis(50)) {
                        Ok(command) => {
                            let _ = controller.send_input(command);
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                }
                std::thread::Builder::new()
                    .name("mcl-subscreen-stop".to_owned())
                    .spawn(move || drop(controller))
                    .ok();
            })
            .ok();

        let send: Arc<dyn Fn(MirrorInputCommand) + Send + Sync> = {
            let tx = Mutex::new(input_tx);
            Arc::new(move |command: MirrorInputCommand| {
                if let Ok(guard) = tx.lock() {
                    let _ = guard.send(command);
                }
            })
        };
        let link = MirrorLink {
            send,
            events: Arc::clone(&pipeline.events),
            frame: Arc::clone(&pipeline.frame),
            video_size: Arc::clone(&pipeline.video_size),
            resize: pipeline.resize_fn(),
            set_volume: pipeline.volume_fn(),
            open_subscreen: None,
            overlay_hwnd: Arc::clone(&pipeline.overlay_hwnd),
        };
        Self {
            link,
            input_thread,
            stop,
            pipeline,
        }
    }

    /// Returns the view link for this subscreen.
    #[must_use]
    pub fn link(&self) -> MirrorLink {
        self.link.clone()
    }
}

impl Drop for SubscreenSession {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        if let Some(handle) = self.input_thread.take() {
            let _ = handle.join();
        }
        self.pipeline.stop_decoder_async();
    }
}

/// A running primary mirror session plus its video decoder and audio player.
pub struct MirrorSession {
    link: MirrorLink,
    /// Owns the `MirrorController`; dropping it ends the session.
    input_thread: Option<JoinHandle<()>>,
    /// Tells the input thread to let go of the controller.
    stop: Arc<std::sync::atomic::AtomicBool>,
    pipeline: MediaPipeline,
}

impl MirrorSession {
    /// Starts the session with H.264/HEVC decoding and local audio playback.
    pub fn start(options: MirrorOptions, fit: Size<u32>, initial_volume: f32) -> Self {
        let pipeline = MediaPipeline::new(initial_volume, fit);
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (on_video, on_audio, on_state) = pipeline.make_callbacks();

        let (ctrl_tx, ctrl_rx) = mpsc::channel::<SessionControl>();
        let thread_stop = Arc::clone(&stop);
        let input_thread = std::thread::Builder::new()
            .name("mcl-mirror-input".to_owned())
            .spawn(move || {
                let controller =
                    MirrorController::start_with_audio(options, on_video, on_audio, on_state);
                loop {
                    if thread_stop.load(std::sync::atomic::Ordering::SeqCst) {
                        break;
                    }
                    match ctrl_rx.recv_timeout(std::time::Duration::from_millis(50)) {
                        Ok(SessionControl::Input(command)) => {
                            let _ = controller.send_input(command);
                        }
                        Ok(SessionControl::OpenSubscreen {
                            package,
                            viewport,
                            initial_volume,
                            fit,
                            reply,
                        }) => {
                            let sub_pipeline = MediaPipeline::new(initial_volume, fit);
                            let (sv, sa, ss) = sub_pipeline.make_callbacks();
                            let res = controller
                                .open_window_with_viewport(package, viewport, sv, sa, ss)
                                .map(|sub_ctrl| {
                                    SubscreenSession::from_controller(sub_ctrl, sub_pipeline)
                                });
                            let _ = reply.send(res);
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                }
                std::thread::Builder::new()
                    .name("mcl-mirror-stop".to_owned())
                    .spawn(move || drop(controller))
                    .ok();
            })
            .expect("spawn the mirror input thread");

        let ctrl_tx_shared = Arc::new(Mutex::new(ctrl_tx));
        let send: Arc<dyn Fn(MirrorInputCommand) + Send + Sync> = {
            let tx = Arc::clone(&ctrl_tx_shared);
            Arc::new(move |command: MirrorInputCommand| {
                if let Ok(guard) = tx.lock() {
                    let _ = guard.send(SessionControl::Input(command));
                }
            })
        };
        let open_subscreen: SubscreenOpener = {
            let tx = Arc::clone(&ctrl_tx_shared);
            Arc::new(move |package, viewport, vol, fit| {
                let (reply_tx, reply_rx) = mpsc::channel();
                {
                    let guard = tx.lock().map_err(|_| "主投屏控制通道锁定失败".to_owned())?;
                    guard
                        .send(SessionControl::OpenSubscreen {
                            package,
                            viewport,
                            initial_volume: vol,
                            fit,
                            reply: reply_tx,
                        })
                        .map_err(|_| "主投屏已断开".to_owned())?;
                }
                reply_rx
                    .recv_timeout(std::time::Duration::from_secs(5))
                    .map_err(|_| "等待独立应用会话响应超时".to_owned())?
            })
        };

        let link = MirrorLink {
            send,
            events: Arc::clone(&pipeline.events),
            frame: Arc::clone(&pipeline.frame),
            video_size: Arc::clone(&pipeline.video_size),
            resize: pipeline.resize_fn(),
            set_volume: pipeline.volume_fn(),
            open_subscreen: Some(open_subscreen),
            overlay_hwnd: Arc::clone(&pipeline.overlay_hwnd),
        };
        Self {
            link,
            input_thread: Some(input_thread),
            stop,
            pipeline,
        }
    }

    /// The view's handle on the session.
    #[must_use]
    pub fn link(&self) -> MirrorLink {
        self.link.clone()
    }

    /// Services a private primary session that has no visible primary window.
    ///
    /// Direct app-window launches still need a primary mirror channel, and the
    /// phone may ask it for a Windows Hello response before releasing the
    /// keyguard. This loop handles those requests and publishes when the
    /// primary display is streaming and unlocked.
    #[must_use]
    pub fn start_app_host(
        &self,
        windows_hello_enabled: Arc<AtomicBool>,
    ) -> Arc<Mutex<AppHostStatus>> {
        let link = self.link.clone();
        let status = Arc::new(Mutex::new(AppHostStatus::default()));
        let thread_status = Arc::clone(&status);
        let _ = std::thread::Builder::new()
            .name("mcl-app-host".to_owned())
            .spawn(move || {
                loop {
                    let events = link
                        .events
                        .lock()
                        .map(|mut queue| std::mem::take(&mut *queue))
                        .unwrap_or_default();
                    let Ok(mut state) = thread_status.lock() else {
                        break;
                    };
                    let auth_requests = fold_app_host_events(&mut state, events);
                    let stopped = state.stopped.is_some();
                    drop(state);
                    for (request_id, operation, payload_hex) in auth_requests {
                        spawn_trust_auth_response(
                            request_id,
                            &operation,
                            &payload_hex,
                            Arc::clone(&windows_hello_enabled),
                            Arc::clone(&link.send),
                        );
                    }
                    if stopped {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
            });
        status
    }
}

impl Drop for MirrorSession {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        if let Some(handle) = self.input_thread.take() {
            let _ = handle.join();
        }
        self.pipeline.stop_decoder_async();
    }
}

/// Wraps decoded frames as atlas images into a frame slot.
fn make_frame_sink(
    slot: FrameSlot,
    video_size: Arc<Mutex<Size<u32>>>,
) -> Arc<dyn Fn(decoder::Frame) + Send + Sync> {
    Arc::new(move |frame: decoder::Frame| {
        // The decoded picture is the earliest reliable signal that the phone
        // rotated. Flip the configured phone dimensions here instead of waiting
        // for a control-channel SIZE_CHANGED that can arrive seconds later; the
        // mirror window then grows to landscape on the very next 4ms tick. Keep
        // the configured magnitude because Media Foundation may report macroblock
        // aligned coded edges (e.g. 1088 instead of 2400/1080).
        let mut visible = None;
        if frame.source_width > 0
            && frame.source_height > 0
            && let Ok(mut current) = video_size.lock()
        {
            let source_landscape = frame.source_width > frame.source_height;
            let current_landscape = current.width > current.height;
            if current.width == 0 || current.height == 0 {
                *current = size(frame.source_width, frame.source_height);
            } else if source_landscape != current_landscape {
                *current = size(current.height, current.width);
            }
            visible = Some(*current);
        }
        if frame.seq == 1
            && let Some(visible) = visible
        {
            crate::logger::write_line(
                "INFO",
                &format!(
                    "投屏首帧：解码输出 {}×{}，源 {}×{}，可见目标 {}×{}",
                    frame.width,
                    frame.height,
                    frame.source_width,
                    frame.source_height,
                    visible.width,
                    visible.height
                ),
            );
        }
        // Zero-copy GPU presentation: the decoder already painted this frame
        // into the D3D11 overlay swapchain; there are no CPU pixels to put in
        // the sprite atlas. The view skips paint_image and shows the overlay.
        if frame.external {
            diag::record_frame_ready(frame.seq);
            if let Ok(mut current) = slot.lock() {
                current.replace(Painted {
                    seq: frame.seq,
                    image: None,
                });
            }
            return;
        }
        // Some vendor MFTs report the macroblock-aligned frame size as the
        // visible output type (and their GPU textures have no MFT aperture
        // metadata usable above). The control-channel size is the authoritative
        // phone display size, so derive the scaled visible extent from it and
        // drop the right/bottom alignment gutter before the image reaches GPUI.
        // Otherwise those gutter rows become the stretched strip under the
        // video.
        let mut width = frame.width;
        let mut height = frame.height;
        let mut bgra = frame.bgra;
        if let Some(visible) = visible {
            let visible_w = scaled_visible_extent(visible.width, width, frame.source_width);
            let visible_h = scaled_visible_extent(visible.height, height, frame.source_height);
            if let (Some(visible_w), Some(visible_h)) = (visible_w, visible_h)
                && crop_bgra_top_left(&mut bgra, width, height, visible_w, visible_h)
            {
                width = visible_w;
                height = visible_h;
            }
        }
        let Some(buffer) = RgbaImage::from_raw(width, height, bgra) else {
            return;
        };
        let painted = Painted {
            seq: frame.seq,
            image: Some(Arc::new(RenderImage::new(vec![ImageFrame::new(buffer)]))),
        };
        diag::record_frame_ready(frame.seq);
        if let Ok(mut current) = slot.lock() {
            current.replace(painted);
        }
    })
}

/// Maps a phone's visible display extent into a decoded frame that may still
/// be padded by the same downscale factor on both edges.
fn scaled_visible_extent(visible: u32, frame_edge: u32, source_edge: u32) -> Option<u32> {
    if visible == 0 || frame_edge == 0 || source_edge < visible {
        return None;
    }
    let scaled = (u64::from(visible) * u64::from(frame_edge) + u64::from(source_edge) / 2)
        / u64::from(source_edge);
    let scaled = u32::try_from(scaled).ok()?;
    (scaled > 0 && scaled <= frame_edge).then_some(scaled)
}

/// Crops a top-down BGRA buffer to its top-left visible rectangle in place.
fn crop_bgra_top_left(
    bgra: &mut Vec<u8>,
    width: u32,
    height: u32,
    out_width: u32,
    out_height: u32,
) -> bool {
    if out_width == 0
        || out_height == 0
        || out_width > width
        || out_height > height
        || width == 0
        || height == 0
    {
        return false;
    }
    let Some(src_stride) = usize::try_from(width).ok().and_then(|w| w.checked_mul(4)) else {
        return false;
    };
    let Some(dst_stride) = usize::try_from(out_width)
        .ok()
        .and_then(|w| w.checked_mul(4))
    else {
        return false;
    };
    let Some(expected) = usize::try_from(height)
        .ok()
        .and_then(|h| src_stride.checked_mul(h))
    else {
        return false;
    };
    if bgra.len() != expected || dst_stride > src_stride {
        return false;
    }
    if out_width == width && out_height == height {
        return false;
    }
    let Some(rows) = usize::try_from(out_height).ok() else {
        return false;
    };
    for row in 1..rows {
        let Some(src) = row.checked_mul(src_stride) else {
            return false;
        };
        let Some(dst) = row.checked_mul(dst_stride) else {
            return false;
        };
        let Some(end) = src.checked_add(dst_stride) else {
            return false;
        };
        bgra.copy_within(src..end, dst);
    }
    let Some(visible_bytes) = rows.checked_mul(dst_stride) else {
        return false;
    };
    bgra.truncate(visible_bytes);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn physical_resize_before_decoder_spawn_persists_for_full_resolution_frames() {
        // Opening an app window first paints at 1080×720 logical DIPs, then
        // its physical-pixel prepaint target is ~1890×1262 at 175%. That resize
        // used to be dropped if the decoder had not spawned yet, leaving the
        // decoder permanently on the half-size 1536×1024 path.
        let pipeline = MediaPipeline::new(1.0, size(u32::MAX, u32::MAX));
        (pipeline.resize_fn())(size(1890, 1262));
        assert_eq!(*pipeline.fit.lock().unwrap(), size(1890, 1262));
        assert_eq!(
            decoder::pixels::downscale_factor(3072, 2048, pipeline.fit.lock().unwrap().width, 1262),
            1,
            "fully covers the physical target instead of upscaling a half-size frame"
        );
        assert_eq!(
            decoder::pixels::downscale_factor(3072, 2048, 1080, 720),
            2,
            "standalone apps intentionally use the logical target for half-size decode"
        );
        let app_pipeline = MediaPipeline::new(1.0, size(1080, 720));
        assert_eq!(*app_pipeline.fit.lock().unwrap(), size(1080, 720));
        assert_eq!(
            decoder::pixels::downscale_factor(3072, 2048, 1080, 720),
            2,
            "app target resolves to half-size1536×1024 for smoother conversion"
        );
    }

    #[test]
    fn padded_gpu_gutter_rows_are_removed_before_painting() {
        assert_eq!(scaled_visible_extent(1080, 1088, 1088), Some(1080));
        assert_eq!(scaled_visible_extent(2400, 2432, 2432), Some(2400));
        assert_eq!(scaled_visible_extent(1080, 544, 1088), Some(540));
        assert_eq!(scaled_visible_extent(2400, 1216, 2432), Some(1200));
        assert_eq!(scaled_visible_extent(1080, 544, 1000), None);

        // 4×3 padded BGRA, visible top-left 2×2. Each pixel stores (x, y).
        let mut source = Vec::new();
        for y in 0_u8..3 {
            for x in 0_u8..4 {
                source.extend_from_slice(&[x, y, 0xAA, 0xFF]);
            }
        }
        assert!(crop_bgra_top_left(&mut source, 4, 3, 2, 2));
        assert_eq!(source.len(), 2 * 2 * 4);
        assert_eq!(
            source,
            vec![
                0, 0, 0xAA, 0xFF, 1, 0, 0xAA, 0xFF, 0, 1, 0xAA, 0xFF, 1, 1, 0xAA, 0xFF
            ]
        );
        // Invalid geometry is rejected instead of producing a garbage image.
        let mut untouched = vec![7; 4 * 3 * 4];
        assert!(!crop_bgra_top_left(&mut untouched, 4, 3, 5, 2));
        assert!(!crop_bgra_top_left(&mut untouched, 4, 3, 2, 4));
        assert!(!crop_bgra_top_left(&mut untouched, 4, 3, 4, 3));
    }

    #[test]
    fn app_host_waits_for_streaming_and_unlock_and_surfaces_hello_requests() {
        let mut status = AppHostStatus::default();
        assert!(!status.ready());

        let auth = fold_app_host_events(
            &mut status,
            [MirrorStateEvent::Streaming {
                width: 1080,
                height: 2400,
                codec: "hevc".to_owned(),
            }],
        );
        assert!(auth.is_empty());
        assert!(status.ready(), "an unlocked phone can open the app now");

        let auth = fold_app_host_events(
            &mut status,
            [
                MirrorStateEvent::TrustStatus {
                    locked: true,
                    bound: true,
                    enable_status: 1,
                    authenticating: true,
                    message: "等待 Windows Hello".to_owned(),
                },
                MirrorStateEvent::TrustAuthRequest {
                    request_id: 7,
                    operation: "auth".to_owned(),
                    peer_did: "28DD5FF0".to_owned(),
                    payload_hex: "aabb".to_owned(),
                },
            ],
        );
        assert!(
            !status.ready(),
            "a locked phone must not be asked for an app"
        );
        assert_eq!(
            auth,
            vec![(7, "auth".to_owned(), "aabb".to_owned())],
            "the private host must answer the Hello challenge"
        );

        fold_app_host_events(
            &mut status,
            [MirrorStateEvent::TrustStatus {
                locked: false,
                bound: true,
                enable_status: 1,
                authenticating: false,
                message: String::new(),
            }],
        );
        assert!(status.ready(), "unlocking releases the pending app launch");

        fold_app_host_events(
            &mut status,
            [MirrorStateEvent::Stopped {
                reason: "phone denied mirror permission".to_owned(),
            }],
        );
        assert!(!status.ready());
        assert_eq!(
            status.stopped.as_deref(),
            Some("phone denied mirror permission")
        );
    }
}
