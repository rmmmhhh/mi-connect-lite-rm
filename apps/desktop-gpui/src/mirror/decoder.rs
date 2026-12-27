//! H.264 / HEVC → BGRA frames through Media Foundation, on a worker thread.
//!
//! The phone sends Annex-B H.264 or HEVC access units (see
//! `mc_mirror::ts_demux::VideoAccessUnit`). Windows ships a software H.264
//! decoder (`CLSID_CMSH264DecoderMFT`) and supports HEVC via installed
//! Media Foundation decoders (`MFTEnumEx` for `MFVideoFormat_HEVC`, e.g.
//! Microsoft's HEVC Video Extensions or GPU vendor MFTs). This module keeps
//! the Media Foundation plumbing in one place and the pixel math in pure,
//! tested functions:
//!
//! 1. [`pixels::convert_picture`] — the phone's NV12 output to the BGRA byte
//!    order gpui's sprite atlas expects (BT.709 limited range), fused with
//!    the integer box downscale so no full-resolution BGRA intermediate is
//!    allocated;
//! 2. [`pixels::transform_bgra`] — optional clockwise rotation, center-crop,
//!    and horizontal mirror flip (used by the phone camera preview);
//! 3. [`pixels::box_downscale_bgra`] — the reference integer box filter.
//!
//! On the normal mirror path the decoded NV12 texture never leaves the GPU:
//! a `ID3D11VideoProcessor` converts and scales it straight into the
//! click-through overlay window's DXGI swapchain (see `super::overlay`), so
//! there is no CPU readback, no BGRA conversion and no GPUI atlas upload. The
//! pixel functions above remain as the automatic fallback (and for the phone
//! camera preview, which still goes through a `RenderImage`).
//!
//! Everything Media Foundation runs on one thread with its own COM
//! apartment; the UI only ever sees the finished [`Frame`].

#![allow(unsafe_code)]

use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use gpui::{Size, size};
use mc_core::camera::CameraCropRect;
use mc_mirror::ts_demux::{VideoAccessUnit, VideoCodec};
use windows::Win32::Foundation::{HMODULE, HWND, RECT};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0};
use windows::Win32::Graphics::Direct3D10::ID3D10Multithread;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
    D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEX2D_VPIV,
    D3D11_TEX2D_VPOV, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
    D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE, D3D11_VIDEO_PROCESSOR_COLOR_SPACE,
    D3D11_VIDEO_PROCESSOR_CONTENT_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_STREAM,
    D3D11_VIDEO_USAGE_PLAYBACK_NORMAL, D3D11_VPIV_DIMENSION_TEXTURE2D,
    D3D11_VPOV_DIMENSION_TEXTURE2D, D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext,
    ID3D11Resource, ID3D11Texture2D, ID3D11VideoContext, ID3D11VideoDevice, ID3D11VideoProcessor,
    ID3D11VideoProcessorEnumerator, ID3D11VideoProcessorInputView, ID3D11VideoProcessorOutputView,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_IGNORE, DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12,
    DXGI_RATIONAL, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    DXGI_PRESENT, DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG,
    DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL, DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIAdapter, IDXGIDevice,
    IDXGIFactory2, IDXGISwapChain1,
};
use windows::Win32::Media::MediaFoundation::{
    CMSH264DecoderMFT, IMFActivate, IMFDXGIBuffer, IMFDXGIDeviceManager, IMFMediaType, IMFSample,
    IMFTransform, MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE, MF_MT_COMPRESSED,
    MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE,
    MF_SA_D3D11_AWARE, MF_TRANSFORM_ASYNC, MF_TRANSFORM_ASYNC_UNLOCK, MF_VERSION,
    MFCreateDXGIDeviceManager, MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample,
    MFMediaType_Video, MFSTARTUP_FULL, MFShutdown, MFStartup, MFT_CATEGORY_VIDEO_DECODER,
    MFT_ENUM_FLAG_ASYNCMFT, MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_LOCALMFT,
    MFT_ENUM_FLAG_SORTANDFILTER, MFT_ENUM_FLAG_SYNCMFT, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
    MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_DATA_BUFFER,
    MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFT_REGISTER_TYPE_INFO, MFTEnumEx, MFVideoFormat_H264,
    MFVideoFormat_HEVC, MFVideoFormat_NV12, MFVideoInterlace_Progressive,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    CoUninitialize,
};
use windows::core::{HRESULT, Interface, Result};

/// `MF_E_NOT_ACCEPTING`: the decoder wants its output drained first.
const MF_E_NOT_ACCEPTING: HRESULT = HRESULT(0xC00D36B5_u32 as i32);
/// `MF_E_INVALIDREQUEST`: a malformed access unit; the next keyframe recovers.
const MF_E_INVALIDREQUEST: HRESULT = HRESULT(0xC00D36B4_u32 as i32);

/// A decoded NV12 picture: a full-resolution Y plane over an interleaved
/// half-resolution UV plane, each with its own row stride.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Nv12Frame {
    /// Coded width in pixels.
    pub width: u32,
    /// Coded height in pixels.
    pub height: u32,
    /// Y plane bytes, `stride_y * height`.
    pub y: Vec<u8>,
    /// Interleaved UV plane bytes, `stride_uv * (height / 2)`.
    pub uv: Vec<u8>,
    /// Bytes per Y row.
    pub stride_y: usize,
    /// Bytes per UV row.
    pub stride_uv: usize,
}

impl Nv12Frame {
    /// Restricts the picture to its visible rectangle, dropping coded alignment
    /// padding on the right and bottom while preserving the original row
    /// strides. D3D11 video-processor output textures are often padded to
    /// macroblock boundaries (for example 1088×2432 for a 1080×2400 stream);
    /// painting those rows as picture content shows a stretched strip at the
    /// bottom. Returns whether the frame was cropped.
    fn crop_visible(&mut self, visible_w: u32, visible_h: u32) -> bool {
        if visible_w == 0
            || visible_h == 0
            || visible_w > self.width
            || visible_h > self.height
            || !visible_w.is_multiple_of(2)
            || !visible_h.is_multiple_of(2)
            || self.stride_y < self.width as usize
            || self.stride_uv < self.width as usize
        {
            return false;
        }
        if visible_w == self.width && visible_h == self.height {
            return false;
        }
        self.y.truncate(self.stride_y * visible_h as usize);
        self.uv.truncate(self.stride_uv * (visible_h as usize / 2));
        self.width = visible_w;
        self.height = visible_h;
        true
    }
}

/// A frame ready for the sprite atlas: BGRA bytes, top-down.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    /// Monotonic sequence number.
    pub seq: u64,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Coded source width before fit-downscaling; tracks phone rotation even
    /// when the control-channel size notification is late.
    pub source_width: u32,
    /// Coded source height before fit-downscaling.
    pub source_height: u32,
    /// `width * height * 4` bytes in B, G, R, A order.
    pub bgra: Vec<u8>,
    /// True when the decoder presented this frame directly to the D3D11
    /// overlay window's swapchain; `bgra` is empty and GPUI must not paint it.
    pub external: bool,
}

/// A decoded picture whose NV12 texture is still on the GPU (zero-copy
/// presentation candidate).
struct GpuPicture {
    texture: ID3D11Texture2D,
    subresource: u32,
    visible_w: u32,
    visible_h: u32,
}

/// One picture produced by the decoder: either read back to CPU NV12 or still
/// resident in a D3D11 texture.
enum DecodedPicture {
    Cpu(Nv12Frame),
    Gpu(GpuPicture),
}

/// Optional post-decode pixel transform (rotation, crop, horizontal mirror).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FrameTransform {
    /// Clockwise rotation in degrees (`0`, `90`, `180`, `270`).
    pub rotation_degrees: u16,
    /// Optional crop rectangle applied after rotation.
    pub crop: Option<CameraCropRect>,
    /// Whether to mirror horizontally (selfie camera preview).
    pub mirror_horizontal: bool,
}

/// YCbCr colour matrix signalled by the stream (SPS VUI `matrix_coeffs`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ColorMatrix {
    /// BT.709 / sRGB primaries (VUI code 1).
    #[default]
    Bt709,
    /// BT.601 / BT.470BG (VUI codes 5 and 6) — what the Xiaomi 16 mirror
    /// stream's SPS actually advertises.
    Bt601,
    /// BT.2020 non-constant luminance (VUI codes 9 and 10).
    Bt2020,
}

/// Colour description parsed from the stream's SPS VUI.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ColorInfo {
    /// YCbCr→RGB matrix.
    pub matrix: ColorMatrix,
    /// Whether luma/chroma use the full 0–255 range instead of 16–235/240.
    pub full_range: bool,
}

/// What the worker thread is asked to do.
pub enum Command {
    /// Decode one access unit.
    Feed(VideoAccessUnit),
    /// Decode one access unit that was received at the given instant (used to
    /// measure how long it waited in the decoder queue).
    FeedAt(VideoAccessUnit, Instant),
    /// Keep decoded frames within this box (recomputes the downscale factor).
    FitWithin(u32, u32),
    /// Update post-decode rotation / crop / mirror transform.
    SetTransform(FrameTransform),
    /// End of stream: drain and leave.
    Stop,
}

/// Maximum queued commands waiting for the Media Foundation decoder worker.
///
/// Bounding the channel prevents unbounded RAM growth if decode stalls; non-keyframe
/// pictures are dropped cleanly when full while keyframes and control commands wait.
const DECODER_QUEUE_CAPACITY: usize = 32;

/// A running decoder thread.
pub struct Decoder {
    tx: std::sync::mpsc::SyncSender<Command>,
    join: Option<JoinHandle<()>>,
    /// Number of Feed/FeedAt commands enqueued. The worker drops the expensive
    /// pixel conversion for an older picture when a newer access unit is
    /// already waiting, keeping latency bounded under full-resolution load.
    latest_feed: Arc<AtomicU64>,
    /// Fast shutdown flag checked before decoding queued frames.
    stop: Arc<AtomicBool>,
}

impl Decoder {
    /// Starts the worker thread for a `width × height` H.264 stream.
    ///
    /// `on_frame` receives every decoded picture scaled to fit
    /// `fit.0 × fit.1`; `on_error` receives a fatal description once, after
    /// which the thread ends. Creating the Media Foundation decoder happens on
    /// the worker, so a missing codec is reported, not panicked.
    pub fn spawn(
        width: u32,
        height: u32,
        fit: (u32, u32),
        on_frame: Arc<dyn Fn(Frame) + Send + Sync>,
        on_error: Arc<dyn Fn(String) + Send + Sync>,
    ) -> Self {
        Self::spawn_with_overlay(
            width,
            height,
            fit,
            on_frame,
            on_error,
            None,
            Arc::new(Mutex::new(size(0, 0))),
        )
    }

    /// Like [`Self::spawn`], but additionally enables direct GPU presentation
    /// into the video overlay window whose HWND is stored in `overlay_hwnd`
    /// (0 until the view has created it). When the D3D11 VideoProcessor path
    /// is available the worker presents NV12 → BGRA straight to that window's
    /// DXGI swapchain; [`Frame::external`] is then set and `bgra` stays empty.
    /// Any failure falls back to the ordinary CPU frame path.
    pub fn spawn_external(
        width: u32,
        height: u32,
        fit: (u32, u32),
        on_frame: Arc<dyn Fn(Frame) + Send + Sync>,
        on_error: Arc<dyn Fn(String) + Send + Sync>,
        overlay_hwnd: Arc<AtomicIsize>,
        video_size: Arc<Mutex<Size<u32>>>,
    ) -> Self {
        Self::spawn_with_overlay(
            width,
            height,
            fit,
            on_frame,
            on_error,
            Some(overlay_hwnd),
            video_size,
        )
    }

    fn spawn_with_overlay(
        width: u32,
        height: u32,
        fit: (u32, u32),
        on_frame: Arc<dyn Fn(Frame) + Send + Sync>,
        on_error: Arc<dyn Fn(String) + Send + Sync>,
        overlay_hwnd: Option<Arc<AtomicIsize>>,
        video_size: Arc<Mutex<Size<u32>>>,
    ) -> Self {
        let (tx, rx) = std::sync::mpsc::sync_channel(DECODER_QUEUE_CAPACITY);
        let latest_feed = Arc::new(AtomicU64::new(0));
        let worker_latest = Arc::clone(&latest_feed);
        let stop = Arc::new(AtomicBool::new(false));
        let worker_stop = Arc::clone(&stop);
        let join = std::thread::Builder::new()
            .name("mcl-mirror-decoder".to_owned())
            .spawn(move || {
                run(RunContext {
                    width,
                    height,
                    fit,
                    rx,
                    latest_feed: worker_latest,
                    stop: worker_stop,
                    on_frame,
                    on_error,
                    overlay_hwnd,
                    video_size,
                })
            })
            .expect("spawn the mirror decoder thread");
        Self {
            tx,
            join: Some(join),
            latest_feed,
            stop,
        }
    }

    /// Queues a command; `false` once the decoder has ended.
    pub fn send(&self, command: Command) -> bool {
        let is_feed = matches!(&command, Command::Feed(_) | Command::FeedAt(..));
        let droppable_non_keyframe = match &command {
            Command::Feed(au) | Command::FeedAt(au, _) => !au.is_keyframe,
            _ => false,
        };
        if droppable_non_keyframe {
            match self.tx.try_send(command) {
                Ok(()) => {
                    self.latest_feed.fetch_add(1, Ordering::Relaxed);
                    true
                }
                Err(std::sync::mpsc::TrySendError::Full(_)) => true,
                Err(std::sync::mpsc::TrySendError::Disconnected(_)) => false,
            }
        } else {
            let sent = self.tx.send(command).is_ok();
            if sent && is_feed {
                self.latest_feed.fetch_add(1, Ordering::Relaxed);
            }
            sent
        }
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let _ = self.tx.try_send(Command::Stop);
        if let Some(handle) = self.join.take() {
            let _ = handle.join();
        }
    }
}

#[path = "software_hevc.rs"]
mod software_hevc;
use software_hevc::Software;

/// Microsoft Store URI for the OEM HEVC Video Extensions package.
pub const HEVC_EXTENSION_STORE_URL: &str = "ms-windows-store://pdp/?ProductId=9n4wgh0z6vhq";

/// Opens Microsoft Store directly on the OEM HEVC Video Extensions page.
pub fn open_hevc_extension_store() {
    let _ = std::process::Command::new("explorer")
        .arg(HEVC_EXTENSION_STORE_URL)
        .spawn();
}

/// Checks whether Windows has a registered Media Foundation HEVC decoder MFT
/// (for example Microsoft's OEM HEVC Video Extensions or a GPU vendor MFT).
///
/// Runs on a short-lived helper thread with its own COM MTA apartment so it
/// never collides with the UI thread's STA apartment.
#[must_use]
pub fn is_hevc_decoder_available() -> bool {
    Software::available()
        || std::thread::Builder::new()
            .name("mcl-hevc-probe".to_owned())
            .spawn(|| unsafe { probe_hevc_mft_available() })
            .ok()
            .and_then(|handle| handle.join().ok())
            .unwrap_or(false)
}

/// Returns `true` when an error/stop message indicates a missing HEVC decoder.
#[must_use]
pub fn is_hevc_missing_error(message: &str) -> bool {
    message.contains("HEVC")
}

unsafe fn probe_hevc_mft_available() -> bool {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        if MFStartup(MF_VERSION, MFSTARTUP_FULL).is_err() {
            CoUninitialize();
            return false;
        }
        let input = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: MFVideoFormat_HEVC,
        };
        let flags = MFT_ENUM_FLAG_SYNCMFT
            | MFT_ENUM_FLAG_ASYNCMFT
            | MFT_ENUM_FLAG_LOCALMFT
            | MFT_ENUM_FLAG_HARDWARE
            | MFT_ENUM_FLAG_SORTANDFILTER;
        let mut activates: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut count = 0_u32;
        let available = MFTEnumEx(
            MFT_CATEGORY_VIDEO_DECODER,
            flags,
            Some(&input),
            None,
            &mut activates,
            &mut count,
        )
        .is_ok()
            && count > 0;
        if !activates.is_null() && count > 0 {
            let slice = std::slice::from_raw_parts_mut(activates, count as usize);
            for slot in slice {
                drop(slot.take());
            }
            CoTaskMemFree(Some(activates.cast()));
        }
        let _ = MFShutdown();
        CoUninitialize();
        available
    }
}

/// Inputs owned by the decoder worker thread.
struct RunContext {
    width: u32,
    height: u32,
    fit: (u32, u32),
    rx: Receiver<Command>,
    latest_feed: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
    on_frame: Arc<dyn Fn(Frame) + Send + Sync>,
    on_error: Arc<dyn Fn(String) + Send + Sync>,
    overlay_hwnd: Option<Arc<AtomicIsize>>,
    video_size: Arc<Mutex<Size<u32>>>,
}

/// Thread body: owns the COM apartment and the Media Foundation lifetime.
fn run(context: RunContext) {
    let RunContext {
        width,
        height,
        mut fit,
        rx,
        latest_feed,
        stop,
        on_frame,
        on_error,
        overlay_hwnd,
        video_size,
    } = context;
    unsafe {
        // Every Media Foundation call needs an apartment on this thread.
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let started = MFStartup(MF_VERSION, MFSTARTUP_FULL).is_ok();
        if !started {
            on_error("无法初始化 Media Foundation".to_owned());
            CoUninitialize();
            return;
        }
        let mut transform = FrameTransform::default();
        let mut decoder: Option<(VideoCodec, MfVideoDecoder)> = None;
        let mut software: Option<Software> = None;
        let mut software_errors = 0;
        let mut color_info: Option<ColorInfo> = None;
        let mut seq = 0_u64;
        let mut feed_index = 0_u64;
        let mut last_emitted: Option<Instant> = None;
        let mut failure: Option<String> = None;
        while let Ok(command) = rx.recv() {
            if stop.load(Ordering::Acquire) {
                break;
            }
            let (au, enqueued) = match command {
                Command::FitWithin(w, h) => {
                    fit = (w, h);
                    continue;
                }
                Command::SetTransform(next) => {
                    transform = next;
                    continue;
                }
                Command::Stop => break,
                Command::Feed(au) => (au, None),
                Command::FeedAt(au, at) => (au, Some(at)),
            };
            feed_index += 1;
            if let Some(at) = enqueued {
                super::diag::record_queue_wait(at.elapsed());
            }
            if failure.is_some() {
                continue;
            }
            let need_new = !(software.is_some() && au.codec == VideoCodec::Hevc)
                && decoder.as_ref().is_none_or(|(codec, _)| *codec != au.codec);
            if need_new {
                decoder = None;
                software = None;
                software_errors = 0;
                color_info = None;
                match MfVideoDecoder::new(au.codec, width, height, overlay_hwnd.is_some()) {
                    Ok(created) => {
                        decoder = Some((au.codec, created));
                    }
                    Err(error) if au.codec == VideoCodec::Hevc => match Software::new() {
                        Ok(sw) => {
                            eprintln!("HEVC: using bundled software decoder");
                            software = Some(sw);
                        }
                        Err(sw) => {
                            failure = Some(format!(
                                "无法创建 HEVC 解码器，系统解码失败 {}，软件解码失败 {sw}",
                                describe(&error)
                            ));
                            break;
                        }
                    },
                    Err(error) => {
                        failure = Some(format!("无法创建 H.264 解码器：{}", describe(&error)));
                        break;
                    }
                }
            }
            // The SPS repeats in band; wait until one carrying the VUI has
            // been seen after a codec (re)start. Defaults keep the old
            // BT.709 limited conversion if nothing was signalled.
            if color_info.is_none() {
                color_info = ColorInfo::from_annex_b(&au.annex_b);
            }
            let color = color_info.unwrap_or_default();
            let mut pictures = Vec::new();
            let decode_started = Instant::now();
            if let Some(sw) = software.as_mut() {
                if let Err(error) = sw.decode(&au.annex_b, &mut pictures) {
                    software_errors += 1;
                    if software_errors >= 8 {
                        failure = Some(format!("软件视频解码失败，{error}"));
                        break;
                    }
                    continue;
                }
                software_errors = 0;
            } else if let Some((_, active)) = decoder.as_mut()
                && let Err(error) = active.decode(&au, &mut pictures)
            {
                if error.code() != MF_E_INVALIDREQUEST {
                    eprintln!("<- mirror decode error: {}", describe(&error));
                }
                continue;
            }
            super::diag::record_decode(decode_started.elapsed());
            // Access units must all be decoded (P-frames depend on them), but
            // converting every stale picture makes the queue grow faster than
            // real time at full3072×2048 resolution. If newer input is already
            // queued, throw away this picture's output and catch up to latest.
            // Dropping stale pictures is fine only while another picture is
            // still being produced at a useful rate. If the decoder is ever
            // slower than the input (for example an H.264 software path), the
            // queue never empties and this check would discard every frame
            // forever ("解出 0 帧"). Guarantee at least one emitted picture
            // every ~16 ms even while input is still queued.
            let superseded = feed_index < latest_feed.load(Ordering::Relaxed)
                && last_emitted.is_some_and(|at| at.elapsed() < Duration::from_millis(16));
            for picture in pictures {
                if superseded {
                    continue;
                }
                match picture {
                    DecodedPicture::Cpu(picture) => {
                        // Hot path: decode → (fused) scale → BGRA happens here,
                        // synchronously, before the next access unit is read.
                        let convert_started = Instant::now();
                        let (scaled, w, h) =
                            convert_picture_with_color(&picture, fit, transform, color);
                        super::diag::record_convert(convert_started.elapsed());
                        super::diag::record_decoded();
                        last_emitted = Some(Instant::now());
                        seq += 1;
                        on_frame(Frame {
                            seq,
                            width: w,
                            height: h,
                            source_width: picture.width,
                            source_height: picture.height,
                            bgra: scaled,
                            external: false,
                        });
                    }
                    DecodedPicture::Gpu(picture) => {
                        let Some((_, active)) = decoder.as_mut() else {
                            continue;
                        };
                        let started = Instant::now();
                        let hwnd = overlay_hwnd
                            .as_ref()
                            .map_or(0, |hwnd| hwnd.load(Ordering::Relaxed));
                        // The view's fit box follows the phone's reported visible
                        // extent (video_size). Crop the coded frame to that same
                        // rectangle so the overlay aspect matches the CPU path's
                        // scaled_visible_extent crop.
                        let (crop_w, crop_h) = video_size
                            .lock()
                            .ok()
                            .map(|visible| (visible.width, visible.height))
                            .filter(|(w, h)| {
                                *w > 0
                                    && *h > 0
                                    && *w <= picture.visible_w
                                    && *h <= picture.visible_h
                            })
                            .unwrap_or((picture.visible_w, picture.visible_h));
                        // Zero-copy: NV12 → BGRA (VideoProcessor) → swapchain.
                        // No readback, no CPU conversion, no GPUI atlas upload.
                        if pixels::is_identity(transform)
                            && active.present_overlay(
                                &picture.texture,
                                picture.subresource,
                                crop_w,
                                crop_h,
                                hwnd,
                                color,
                            )
                        {
                            super::diag::record_convert(started.elapsed());
                            super::diag::record_decoded();
                            last_emitted = Some(Instant::now());
                            seq += 1;
                            on_frame(Frame {
                                seq,
                                width: crop_w,
                                height: crop_h,
                                source_width: crop_w,
                                source_height: crop_h,
                                bgra: Vec::new(),
                                external: true,
                            });
                            continue;
                        }
                        // Fallback: the old readback + fused CPU conversion.
                        let Some(gpu) = active.gpu.as_mut() else {
                            continue;
                        };
                        let mut desc = D3D11_TEXTURE2D_DESC::default();
                        picture.texture.GetDesc(&mut desc);
                        let Ok(mut nv12) = gpu.read_texture_cpu(
                            &picture.texture,
                            picture.subresource,
                            desc.Width,
                            desc.Height,
                        ) else {
                            continue;
                        };
                        nv12.crop_visible(picture.visible_w, picture.visible_h);
                        let convert_started = Instant::now();
                        let (scaled, w, h) =
                            convert_picture_with_color(&nv12, fit, transform, color);
                        super::diag::record_convert(convert_started.elapsed());
                        super::diag::record_decoded();
                        last_emitted = Some(Instant::now());
                        seq += 1;
                        on_frame(Frame {
                            seq,
                            width: w,
                            height: h,
                            source_width: nv12.width,
                            source_height: nv12.height,
                            bgra: scaled,
                            external: false,
                        });
                    }
                }
            }
        }
        drop(decoder);
        MFShutdown().ok();
        CoUninitialize();
        if let Some(message) = failure {
            on_error(message);
        }
    }
}

/// Human-readable Media Foundation failure.
fn describe(error: &windows::core::Error) -> String {
    format!("{} (0x{:08X})", error.message(), error.code().0 as u32)
}

impl ColorInfo {
    /// Parses the HEVC SPS VUI (`matrix_coeffs` and `video_full_range_flag`)
    /// from an Annex-B access unit. `None` when this access unit carries no
    /// SPS or that SPS has no video signal description.
    fn from_annex_b(annex_b: &[u8]) -> Option<Self> {
        for nal in split_annex_b_nals(annex_b) {
            if nal.len() > 2 && ((nal[0] >> 1) & 0x3F) == 33 {
                return hevc_sps_color_info(&nal[2..]);
            }
        }
        None
    }
}

/// Splits Annex-B data into NAL units (start code removed, trailing zeros trimmed).
fn split_annex_b_nals(data: &[u8]) -> Vec<&[u8]> {
    let mut nals = Vec::new();
    let mut i = 0_usize;
    while i + 3 <= data.len() {
        let body_start = if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            i + 3
        } else if i + 4 <= data.len()
            && data[i] == 0
            && data[i + 1] == 0
            && data[i + 2] == 0
            && data[i + 3] == 1
        {
            i + 4
        } else {
            i += 1;
            continue;
        };
        let mut j = body_start;
        let mut end = data.len();
        while j + 3 <= data.len() {
            if data[j] == 0 && data[j + 1] == 0 && data[j + 2] == 1 {
                end = j;
                break;
            }
            if j + 4 <= data.len()
                && data[j] == 0
                && data[j + 1] == 0
                && data[j + 2] == 0
                && data[j + 3] == 1
            {
                end = j;
                break;
            }
            j += 1;
        }
        let mut e = end;
        while e > body_start && data[e - 1] == 0 {
            e -= 1;
        }
        if e > body_start {
            nals.push(&data[body_start..e]);
        }
        if end == data.len() {
            break;
        }
        i = end;
    }
    nals
}

/// Removes emulation-prevention bytes (`00 00 03`) from a NAL payload.
fn rbsp_from_ebsp(ebsp: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(ebsp.len());
    let mut zeros = 0_u8;
    for &byte in ebsp {
        if zeros >= 2 && byte == 3 {
            zeros = 0;
            continue;
        }
        out.push(byte);
        zeros = if byte == 0 { zeros + 1 } else { 0 };
    }
    out
}

struct BitReader<'a> {
    data: &'a [u8],
    bit: usize,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, bit: 0 }
    }

    fn u(&mut self, bits: u32) -> Option<u32> {
        if self.bit + bits as usize > self.data.len() * 8 {
            return None;
        }
        let mut value = 0_u32;
        for _ in 0..bits {
            let byte = self.data[self.bit >> 3];
            value = (value << 1) | u32::from((byte >> (7 - (self.bit & 7))) & 1);
            self.bit += 1;
        }
        Some(value)
    }

    fn flag(&mut self) -> Option<bool> {
        Some(self.u(1)? == 1)
    }

    fn ue(&mut self) -> Option<u32> {
        let mut zeros = 0_u32;
        while self.u(1)? == 0 {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        let rest = if zeros == 0 { 0 } else { self.u(zeros)? };
        (1_u32 << zeros).checked_sub(1)?.checked_add(rest)
    }
}

/// Skips the profile part of an HEVC `profile_tier_level` structure.
fn skip_hevc_profile(br: &mut BitReader<'_>) -> Option<()> {
    br.u(2)?; // general_profile_space
    br.u(1)?; // general_tier_flag
    br.u(5)?; // general_profile_idc
    br.u(32)?; // compatibility flags
    br.u(4)?; // progressive / interlaced / non-packed / frame-only
    br.u(44)?; // constraint flags (incl. the inbld/reserved bit)
    Some(())
}

fn skip_hevc_profile_tier_level(
    br: &mut BitReader<'_>,
    profile_present: bool,
    max_sub_layers_minus1: u32,
) -> Option<()> {
    if profile_present {
        skip_hevc_profile(br)?;
        br.u(8)?; // general_level_idc
    }
    let mut profile_flags = 0_u32;
    let mut level_flags = 0_u32;
    for i in 0..max_sub_layers_minus1 {
        if br.flag()? {
            profile_flags |= 1 << i;
        }
        if br.flag()? {
            level_flags |= 1 << i;
        }
    }
    if max_sub_layers_minus1 > 0 {
        for _ in max_sub_layers_minus1..8 {
            br.u(2)?;
        }
    }
    for i in 0..max_sub_layers_minus1 {
        if profile_flags & (1 << i) != 0 {
            skip_hevc_profile(br)?;
        }
        if level_flags & (1 << i) != 0 {
            br.u(8)?;
        }
    }
    Some(())
}

/// Parses an HEVC SPS (after its 2-byte NAL header) far enough to read the VUI
/// colour description. Returns `None` when the SPS uses features this small
/// parser does not skip (scaling-list data) or ends before reaching the VUI.
fn hevc_sps_color_info(nal_payload: &[u8]) -> Option<ColorInfo> {
    let rbsp = rbsp_from_ebsp(nal_payload);
    let mut br = BitReader::new(&rbsp);
    br.u(4)?; // sps_video_parameter_set_id
    let max_sub_layers_minus1 = br.u(3)?;
    br.u(1)?; // sps_temporal_id_nesting_flag
    skip_hevc_profile_tier_level(&mut br, true, max_sub_layers_minus1)?;
    br.ue()?; // sps_seq_parameter_set_id
    let chroma_format_idc = br.ue()?;
    if chroma_format_idc == 3 {
        br.u(1)?;
    }
    br.ue()?; // pic_width_in_luma_samples
    br.ue()?; // pic_height_in_luma_samples
    if br.flag()? {
        for _ in 0..4 {
            br.ue()?;
        }
    }
    br.ue()?; // bit_depth_luma_minus8
    br.ue()?; // bit_depth_chroma_minus8
    let log2_max_poc = br.ue()? + 4;
    let ordering_present = br.flag()?;
    let first_layer = if ordering_present {
        0
    } else {
        max_sub_layers_minus1
    };
    for _ in first_layer..=max_sub_layers_minus1 {
        br.ue()?;
        br.ue()?;
        br.ue()?;
    }
    for _ in 0..6 {
        br.ue()?; // coding-block / transform-block sizes and hierarchy depths
    }
    if br.flag()? && br.flag()? {
        // scaling_list_enabled_flag && sps_scaling_list_data_present_flag
        return None;
    }
    br.u(1)?; // amp_enabled_flag
    br.u(1)?; // sample_adaptive_offset_enabled_flag
    if br.flag()? {
        br.u(4)?;
        br.u(4)?;
        br.ue()?;
        br.ue()?;
        br.u(1)?;
    }
    let num_st_rps = br.ue()?;
    let mut delta_pocs: Vec<u32> = Vec::new();
    for idx in 0..num_st_rps {
        let inter_pred = idx != 0 && br.flag()?;
        if inter_pred {
            br.u(1)?; // delta_rps_sign
            br.ue()?; // abs_delta_rps_minus1
            let ref_count = delta_pocs.last().copied().unwrap_or(0);
            let mut count = 0_u32;
            for _ in 0..=ref_count {
                let used = br.flag()?;
                if !used {
                    br.u(1)?;
                }
                count += 1;
            }
            delta_pocs.push(count);
        } else {
            let negative = br.ue()?;
            let positive = br.ue()?;
            for _ in 0..negative {
                br.ue()?;
                br.u(1)?;
            }
            for _ in 0..positive {
                br.ue()?;
                br.u(1)?;
            }
            delta_pocs.push(negative + positive);
        }
    }
    if br.flag()? {
        let count = br.ue()?;
        for _ in 0..count {
            br.u(log2_max_poc)?;
            br.u(1)?;
        }
    }
    br.u(1)?; // sps_temporal_mvp_enabled_flag
    br.u(1)?; // strong_intra_smoothing_enabled_flag
    if !br.flag()? {
        return None; // vui_parameters_present_flag
    }
    parse_hevc_vui_color(&mut br)
}

/// Parses the VUI colour description at `br`'s current position.
fn parse_hevc_vui_color(br: &mut BitReader<'_>) -> Option<ColorInfo> {
    if br.flag()? {
        let aspect_ratio_idc = br.u(8)?;
        if aspect_ratio_idc == 255 {
            br.u(16)?;
            br.u(16)?;
        }
    }
    if br.flag()? {
        br.u(1)?; // overscan_appropriate_flag
    }
    if !br.flag()? {
        return None; // video_signal_type_present_flag
    }
    br.u(3)?; // video_format
    let full_range = br.flag()?;
    let matrix = if br.flag()? {
        br.u(8)?; // colour_primaries
        br.u(8)?; // transfer_characteristics
        match br.u(8)? {
            1 => ColorMatrix::Bt709,
            5 | 6 => ColorMatrix::Bt601,
            9 | 10 => ColorMatrix::Bt2020,
            _ => ColorMatrix::default(),
        }
    } else {
        ColorMatrix::default()
    };
    Some(ColorInfo { matrix, full_range })
}

/// The pure pixel half of the pipeline, exposed for tests.
pub mod pixels {
    use super::Nv12Frame;

    /// Largest power-of-two integer factor whose result still covers the full
    /// requested `max_w × max_h` box; `1` when the source is already smaller.
    ///
    /// The renderer may downscale the decoded texture, but never upsample it:
    /// allowing a half-size frame to cover only 75% of a high-DPI canvas made
    /// Chinese text visibly blurry. Callers pass the physical-pixel canvas
    /// size, so 1080×2400 stays at full resolution on 150%/175% displays and
    /// only halves on 100%/125% where the result is still ≥ the target.
    #[must_use]
    pub fn downscale_factor(width: u32, height: u32, max_w: u32, max_h: u32) -> u32 {
        let mut factor = 1_u32;
        let target_w = max_w.max(1);
        let target_h = max_h.max(1);
        while width / (factor * 2) >= target_w && height / (factor * 2) >= target_h {
            factor *= 2;
        }
        factor
    }

    /// BT.709 limited-range NV12 → BGRA (top-down), `4 * width * height` bytes.
    ///
    /// This default is for callers without stream metadata; the decoder
    /// worker uses [`Self::nv12_to_bgra_with`] with the colour description
    /// parsed from the SPS VUI.
    #[cfg_attr(not(test), allow(dead_code))]
    #[must_use]
    pub fn nv12_to_bgra(frame: &Nv12Frame) -> Vec<u8> {
        nv12_to_bgra_with(frame, super::ColorInfo::default())
    }

    /// NV12 → BGRA using the stream's colour matrix and range.
    #[must_use]
    fn nv12_to_bgra_with(frame: &Nv12Frame, color: super::ColorInfo) -> Vec<u8> {
        let m = yuv_matrix(color);
        let w = frame.width as usize;
        let h = frame.height as usize;
        let mut out = vec![0_u8; w * h * 4];
        for row in 0..h {
            let y_row = &frame.y[row * frame.stride_y..row * frame.stride_y + w];
            let uv_row = &frame.uv[(row / 2) * frame.stride_uv..(row / 2) * frame.stride_uv + w];
            let out_row = &mut out[row * w * 4..(row + 1) * w * 4];
            let mut col = 0_usize;
            // Two neighbouring luma pixels share one (U, V) pair: compute its
            // three colour contributions once instead of per pixel.
            while col + 1 < w {
                let u = i32::from(uv_row[col]) - 128;
                let v = i32::from(uv_row[col + 1]) - 128;
                let cr = m.r_v * v + 512;
                let cg = m.g_u * u + m.g_v * v + 512;
                let cb = m.b_u * u + 512;
                for dx in 0..2 {
                    let yy = (i32::from(y_row[col + dx]) - m.y_offset) * m.y_scale;
                    let o = (col + dx) * 4;
                    out_row[o] = clamp_u8((yy + cb) >> 10);
                    out_row[o + 1] = clamp_u8((yy + cg) >> 10);
                    out_row[o + 2] = clamp_u8((yy + cr) >> 10);
                    out_row[o + 3] = 255;
                }
                col += 2;
            }
            if col < w {
                // Degenerate odd-width frame: reuse the last complete UV pair.
                let base = (col & !1).min(w - 2);
                let u = i32::from(uv_row[base]) - 128;
                let v = i32::from(uv_row[base + 1]) - 128;
                let yy = (i32::from(y_row[col]) - m.y_offset) * m.y_scale;
                let o = col * 4;
                out_row[o] = clamp_u8((yy + m.b_u * u + 512) >> 10);
                out_row[o + 1] = clamp_u8((yy + m.g_u * u + m.g_v * v + 512) >> 10);
                out_row[o + 2] = clamp_u8((yy + m.r_v * v + 512) >> 10);
                out_row[o + 3] = 255;
            }
        }
        out
    }

    /// Fixed-point coefficients for a limited/full-range YCbCr→RGB matrix.
    #[derive(Clone, Copy)]
    struct YuvMatrix {
        y_offset: i32,
        y_scale: i32,
        r_v: i32,
        g_u: i32,
        g_v: i32,
        b_u: i32,
    }

    /// `scale × 1024` coefficients with RGB in 0..255. Limited range uses
    /// `Y' = (Y−16)/219` and `C = (C−128)/224`; full range uses `/255`.
    fn yuv_matrix(color: super::ColorInfo) -> YuvMatrix {
        use super::ColorMatrix::{Bt601, Bt709, Bt2020};
        match (color.matrix, color.full_range) {
            (Bt709, false) => YuvMatrix {
                y_offset: 16,
                y_scale: 1192,
                r_v: 1836,
                g_u: -218,
                g_v: -546,
                b_u: 2163,
            },
            (Bt709, true) => YuvMatrix {
                y_offset: 0,
                y_scale: 1024,
                r_v: 1613,
                g_u: -192,
                g_v: -479,
                b_u: 1900,
            },
            (Bt601, false) => YuvMatrix {
                y_offset: 16,
                y_scale: 1192,
                r_v: 1634,
                g_u: -401,
                g_v: -832,
                b_u: 2066,
            },
            (Bt601, true) => YuvMatrix {
                y_offset: 0,
                y_scale: 1024,
                r_v: 1436,
                g_u: -352,
                g_v: -731,
                b_u: 1815,
            },
            (Bt2020, false) => YuvMatrix {
                y_offset: 16,
                y_scale: 1192,
                r_v: 1719,
                g_u: -192,
                g_v: -666,
                b_u: 2193,
            },
            (Bt2020, true) => YuvMatrix {
                y_offset: 0,
                y_scale: 1024,
                r_v: 1510,
                g_u: -168,
                g_v: -585,
                b_u: 1927,
            },
        }
    }

    /// YCbCr (U/V already biased by −128) → BGRA for one pixel.
    #[inline]
    fn yuv_to_bgra(y: i32, u: i32, v: i32, m: YuvMatrix) -> [u8; 4] {
        let yy = (y - m.y_offset) * m.y_scale;
        let r = (yy + m.r_v * v + 512) >> 10;
        let g = (yy + m.g_u * u + m.g_v * v + 512) >> 10;
        let b = (yy + m.b_u * u + 512) >> 10;
        [clamp_u8(b), clamp_u8(g), clamp_u8(r), 255]
    }

    fn clamp_u8(value: i32) -> u8 {
        value.clamp(0, 255) as u8
    }

    /// NV12 → box-downscaled BGRA in one pass.
    ///
    /// The old pipeline converted every full-resolution NV12 pixel to BGRA,
    /// copied the whole frame again, and only then averaged `factor × factor`
    /// blocks. For a 1200×2668 phone mirror at 2× that is three touches of a
    /// 12.8 MB buffer per frame. Here the Y plane is averaged per block and
    /// the matching UV samples are averaged per block, then the (much fewer)
    /// output pixels alone go through the colour matrix. No full-size BGRA
    /// intermediate is allocated.
    ///
    /// `factor` is a power of two ≥ 1 (what [`downscale_factor`] produces);
    /// anything else takes the faithful two-step fallback.
    #[cfg_attr(not(test), allow(dead_code))]
    #[must_use]
    pub fn nv12_to_bgra_scaled(frame: &Nv12Frame, factor: u32) -> (Vec<u8>, u32, u32) {
        nv12_to_bgra_scaled_with(frame, factor, super::ColorInfo::default())
    }

    /// [`Self::nv12_to_bgra_scaled`] using the stream's colour description.
    #[must_use]
    pub(super) fn nv12_to_bgra_scaled_with(
        frame: &Nv12Frame,
        factor: u32,
        color: super::ColorInfo,
    ) -> (Vec<u8>, u32, u32) {
        // The app-window ("tablet") stream is 3072×2048 and lands on factor 2,
        // where the scalar fused loop alone costs 11–17 ms/frame. The SSE2 path
        // averages 2×2 luma blocks and does the colour matrix eight output
        // pixels at a time with 6-bit fixed point.
        #[cfg(target_arch = "x86_64")]
        if factor >= 2
            && factor.is_power_of_two()
            && frame.width >= 2
            && frame.height >= 2
            && frame.stride_y >= frame.width as usize
            && frame.stride_uv >= frame.width as usize
            && frame.y.len() >= frame.stride_y * frame.height as usize
            && frame.uv.len() >= frame.stride_uv * (frame.height as usize / 2)
            && std::arch::is_x86_feature_detected!("ssse3")
        {
            let out = unsafe { nv12_to_bgra_half_sse2(frame, color) };
            let (half_w, half_h) = (frame.width / 2, frame.height / 2);
            if factor == 2 {
                return (out, half_w, half_h);
            }
            // Larger factors (smaller windows) would otherwise become slower
            // than the factor-2 SIMD path: halve once with SIMD, then box
            // filter the already BGRA image by the remaining factor.
            return box_downscale_bgra(&out, half_w, half_h, factor / 2);
        }
        nv12_to_bgra_scaled_scalar(frame, factor, color)
    }

    /// Scalar reference for [`Self::nv12_to_bgra_scaled_with`].
    pub(super) fn nv12_to_bgra_scaled_scalar(
        frame: &Nv12Frame,
        factor: u32,
        color: super::ColorInfo,
    ) -> (Vec<u8>, u32, u32) {
        let m = yuv_matrix(color);
        if factor <= 1 {
            return (nv12_to_bgra_with(frame, color), frame.width, frame.height);
        }
        let f = factor as usize;
        let w = frame.width as usize;
        let h = frame.height as usize;
        if !f.is_power_of_two()
            || w < f
            || h < f
            || frame.stride_y < w
            || frame.stride_uv < w
            || frame.y.len() < frame.stride_y * h
            || frame.uv.len() < frame.stride_uv * (h / 2)
        {
            let bgra = nv12_to_bgra_with(frame, color);
            return box_downscale_bgra(&bgra, frame.width, frame.height, factor);
        }
        let out_w = w / f;
        let out_h = h / f;
        let mut out = vec![0u8; out_w * out_h * 4];
        let cf = f / 2;
        // f is a power of two, so both block counts are powers of four. Shifts
        // replace the divisions that dominated the scalar loop before.
        let y_shift = 2 * f.trailing_zeros();
        let c_shift = y_shift.saturating_sub(2);
        let y_round = 1_u32 << (y_shift - 1);
        let c_round = if c_shift == 0 {
            0
        } else {
            1_u32 << (c_shift - 1)
        };
        for oy in 0..out_h {
            let y0 = oy * f;
            let o_row = oy * out_w * 4;
            let c0y = oy * cf;
            for ox in 0..out_w {
                let x0 = ox * f;
                let mut sum_y = 0_u32;
                for dy in 0..f {
                    let row = (y0 + dy) * frame.stride_y + x0;
                    for &value in &frame.y[row..row + f] {
                        sum_y += u32::from(value);
                    }
                }
                let y = ((sum_y + y_round) >> y_shift) as i32;
                let c0x = ox * cf;
                let mut sum_u = 0_u32;
                let mut sum_v = 0_u32;
                for dy in 0..cf {
                    let row = (c0y + dy) * frame.stride_uv + c0x * 2;
                    for pair in frame.uv[row..row + cf * 2].as_chunks::<2>().0 {
                        sum_u += u32::from(pair[0]);
                        sum_v += u32::from(pair[1]);
                    }
                }
                let u = ((sum_u + c_round) >> c_shift) as i32 - 128;
                let v = ((sum_v + c_round) >> c_shift) as i32 - 128;
                let o = o_row + ox * 4;
                out[o..o + 4].copy_from_slice(&yuv_to_bgra(y, u, v, m));
            }
        }
        (out, out_w as u32, out_h as u32)
    }

    /// SSE2/SSSE3 fused 2× box downscale + colour conversion.
    ///
    /// Coefficients are Q6 (`×64`) fixed point; the tiny rounding difference
    /// from the scalar i32 matrix is at most ~1–2 levels per channel.
    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "sse2,ssse3")]
    unsafe fn nv12_to_bgra_half_sse2(frame: &Nv12Frame, color: super::ColorInfo) -> Vec<u8> {
        use super::ColorMatrix::{Bt601, Bt709, Bt2020};
        use std::arch::x86_64::*;
        unsafe {
            let (y_offset, y_coef, r_v, g_u, g_v, b_u): (i16, i16, i16, i16, i16, i16) =
                match (color.matrix, color.full_range) {
                    (Bt709, false) => (16, 75, 115, 14, 34, 135),
                    (Bt709, true) => (0, 64, 101, 12, 30, 119),
                    (Bt601, false) => (16, 75, 102, 25, 52, 129),
                    (Bt601, true) => (0, 64, 90, 22, 46, 113),
                    (Bt2020, false) => (16, 75, 107, 12, 42, 137),
                    (Bt2020, true) => (0, 64, 94, 11, 37, 120),
                };
            let w = frame.width as usize;
            let h = frame.height as usize;
            let out_w = w / 2;
            let out_h = h / 2;
            let mut out = vec![0_u8; out_w * out_h * 4];
            if out_w == 0 || out_h == 0 {
                return out;
            }
            let zero = _mm_setzero_si128();
            let ones = _mm_set1_epi8(1);
            let c128 = _mm_set1_epi16(128);
            let y_off = _mm_set1_epi16(y_offset);
            let y_co = _mm_set1_epi16(y_coef);
            let rv = _mm_set1_epi16(r_v);
            let gu = _mm_set1_epi16(g_u);
            let gv = _mm_set1_epi16(g_v);
            let bu = _mm_set1_epi16(b_u);
            let half32 = _mm_set1_epi16(32);
            let round2 = _mm_set1_epi16(2);
            let alpha = _mm_set1_epi8(-1);
            let matrix = yuv_matrix(color);

            for oy in 0..out_h {
                let top = frame.y.as_ptr().add((oy * 2) * frame.stride_y);
                let bot = top.add(frame.stride_y);
                let uv_row = frame.uv.as_ptr().add(oy * frame.stride_uv);
                let dst = out.as_mut_ptr().add(oy * out_w * 4);
                let mut ox = 0_usize;
                while ox + 8 <= out_w {
                    let x = ox * 2;
                    let t = _mm_loadu_si128(top.add(x).cast::<__m128i>());
                    let b = _mm_loadu_si128(bot.add(x).cast::<__m128i>());
                    let uvv = _mm_loadu_si128(uv_row.add(x).cast::<__m128i>());
                    // Pairwise sums of two adjacent luma bytes per row, add the
                    // two rows, then average: (a+b+c+d+2)>>2.
                    let st = _mm_maddubs_epi16(t, ones);
                    let sb = _mm_maddubs_epi16(b, ones);
                    let avg = _mm_srli_epi16(_mm_add_epi16(_mm_add_epi16(st, sb), round2), 2);
                    // Separate interleaved U/V into two i16 vectors (8 pixels each).
                    let uv_lo = _mm_sub_epi16(_mm_unpacklo_epi8(uvv, zero), c128);
                    let uv_hi = _mm_sub_epi16(_mm_unpackhi_epi8(uvv, zero), c128);
                    let u_lo = _mm_srai_epi32(_mm_slli_epi32(uv_lo, 16), 16);
                    let v_lo = _mm_srai_epi32(uv_lo, 16);
                    let u_hi = _mm_srai_epi32(_mm_slli_epi32(uv_hi, 16), 16);
                    let v_hi = _mm_srai_epi32(uv_hi, 16);
                    let u16 = _mm_packs_epi32(u_lo, u_hi);
                    let v16 = _mm_packs_epi32(v_lo, v_hi);
                    // Q6 colour matrix, saturating adds so extreme chroma clamps to
                    // 255 instead of wrapping.
                    let yy = _mm_mullo_epi16(_mm_sub_epi16(avg, y_off), y_co);
                    let rr = _mm_adds_epi16(yy, _mm_mullo_epi16(v16, rv));
                    let gg = _mm_subs_epi16(
                        _mm_subs_epi16(yy, _mm_mullo_epi16(u16, gu)),
                        _mm_mullo_epi16(v16, gv),
                    );
                    let bb = _mm_adds_epi16(yy, _mm_mullo_epi16(u16, bu));
                    let r = _mm_packus_epi16(_mm_srai_epi16(_mm_adds_epi16(rr, half32), 6), zero);
                    let g = _mm_packus_epi16(_mm_srai_epi16(_mm_adds_epi16(gg, half32), 6), zero);
                    let b = _mm_packus_epi16(_mm_srai_epi16(_mm_adds_epi16(bb, half32), 6), zero);
                    // Interleave into BGRA: [b0 g0 r0 255] × 4 per store.
                    let bg = _mm_unpacklo_epi8(b, g);
                    let ra = _mm_unpacklo_epi8(r, alpha);
                    let lo = _mm_unpacklo_epi16(bg, ra);
                    let hi = _mm_unpackhi_epi16(bg, ra);
                    _mm_storeu_si128(dst.add(ox * 4).cast::<__m128i>(), lo);
                    _mm_storeu_si128(dst.add(ox * 4 + 16).cast::<__m128i>(), hi);
                    ox += 8;
                }
                // Tail (out_w % 8) in scalar code.
                while ox < out_w {
                    let x = ox * 2;
                    let y = (u32::from(frame.y[(oy * 2) * frame.stride_y + x])
                        + u32::from(frame.y[(oy * 2) * frame.stride_y + x + 1])
                        + u32::from(frame.y[(oy * 2 + 1) * frame.stride_y + x])
                        + u32::from(frame.y[(oy * 2 + 1) * frame.stride_y + x + 1])
                        + 2)
                        / 4;
                    let u = i32::from(frame.uv[oy * frame.stride_uv + x]) - 128;
                    let v = i32::from(frame.uv[oy * frame.stride_uv + x + 1]) - 128;
                    let px = yuv_to_bgra(y as i32, u, v, matrix);
                    out[oy * out_w * 4 + ox * 4..oy * out_w * 4 + ox * 4 + 4].copy_from_slice(&px);
                    ox += 1;
                }
            }
            out
        }
    }

    /// Whether a transform is the identity (the common mirror path).
    pub(super) fn is_identity(transform: super::FrameTransform) -> bool {
        transform.rotation_degrees.is_multiple_of(360)
            && transform.crop.is_none()
            && !transform.mirror_horizontal
    }

    /// Output dimensions of [`transform_bgra`] (without touching pixels).
    fn transformed_dimensions(
        width: u32,
        height: u32,
        transform: super::FrameTransform,
    ) -> (u32, u32) {
        let rot = transform.rotation_degrees % 360;
        let (rw, rh) = match rot {
            90 | 270 => (height, width),
            _ => (width, height),
        };
        if let Some(crop) = transform.crop {
            let cw = crop.width.min(rw.saturating_sub(crop.x)).max(1);
            let ch = crop.height.min(rh.saturating_sub(crop.y)).max(1);
            return (cw, ch);
        }
        (rw, rh)
    }

    /// Converts one decoded NV12 picture into the frame the UI expects:
    /// optional rotation/crop/mirror, box-downscaled to fit `fit`.
    ///
    /// The identity transform takes the fused single-pass path (no
    /// full-resolution BGRA intermediate). Camera transforms downscale first
    /// and apply the same rotation/crop/mirror to the smaller image; when no
    /// downscale is needed they use the straightforward full-size path.
    #[cfg_attr(not(test), allow(dead_code))]
    #[must_use]
    pub fn convert_picture(
        frame: &Nv12Frame,
        fit: (u32, u32),
        transform: super::FrameTransform,
    ) -> (Vec<u8>, u32, u32) {
        convert_picture_with_color(frame, fit, transform, super::ColorInfo::default())
    }

    /// [`Self::convert_picture`] using the stream's colour description.
    #[must_use]
    pub fn convert_picture_with_color(
        frame: &Nv12Frame,
        fit: (u32, u32),
        transform: super::FrameTransform,
        color: super::ColorInfo,
    ) -> (Vec<u8>, u32, u32) {
        if is_identity(transform) {
            let factor = display_downscale_factor(frame.width, frame.height, fit.0, fit.1);
            return nv12_to_bgra_scaled_with(frame, factor, color);
        }
        let (tw, th) = transformed_dimensions(frame.width, frame.height, transform);
        let factor = display_downscale_factor(tw, th, fit.0, fit.1);
        if factor > 1 {
            let (small, sw, sh) = nv12_to_bgra_scaled_with(frame, factor, color);
            let scaled = super::FrameTransform {
                rotation_degrees: transform.rotation_degrees,
                crop: transform.crop.map(|crop| super::CameraCropRect {
                    x: crop.x / factor,
                    y: crop.y / factor,
                    width: (crop.width / factor).max(1),
                    height: (crop.height / factor).max(1),
                }),
                mirror_horizontal: transform.mirror_horizontal,
            };
            return transform_bgra(&small, sw, sh, scaled);
        }
        let bgra = nv12_to_bgra_with(frame, color);
        let (transformed, tw, th) = transform_bgra(&bgra, frame.width, frame.height, transform);
        let factor = downscale_factor(tw, th, fit.0, fit.1);
        box_downscale_bgra(&transformed, tw, th, factor)
    }

    /// Like [`downscale_factor`], but prefers the SIMD-accelerated factor-2
    /// path over more aggressive scalar box filters (factor 4/8). Shrinking a
    /// window used to pick factor 4 while the large-window factor-2 path ran
    /// 5× faster with SSE2; keeping the half-size frame and letting the GPU
    /// renderer downscale it is both smoother and sharper.
    fn display_downscale_factor(width: u32, height: u32, max_w: u32, max_h: u32) -> u32 {
        let factor = downscale_factor(width, height, max_w, max_h);
        #[cfg(target_arch = "x86_64")]
        if std::arch::is_x86_feature_detected!("ssse3") {
            return factor.min(2);
        }
        factor
    }

    /// Averages each `factor × factor` block into one pixel.
    #[must_use]
    pub fn box_downscale_bgra(
        src: &[u8],
        width: u32,
        height: u32,
        factor: u32,
    ) -> (Vec<u8>, u32, u32) {
        if factor <= 1 {
            return (src.to_vec(), width, height);
        }
        let f = factor as usize;
        let out_w = (width as usize / f).max(1);
        let out_h = (height as usize / f).max(1);
        let mut out = vec![0_u8; out_w * out_h * 4];
        let n = (f * f) as u32;
        for oy in 0..out_h {
            for ox in 0..out_w {
                let mut sum = [0_u32; 4];
                for dy in 0..f {
                    let row = (oy * f + dy) * width as usize;
                    for dx in 0..f {
                        let p = (row + ox * f + dx) * 4;
                        for c in 0..4 {
                            sum[c] += u32::from(src[p + c]);
                        }
                    }
                }
                let o = (oy * out_w + ox) * 4;
                for c in 0..4 {
                    out[o + c] = ((sum[c] + n / 2) / n) as u8;
                }
            }
        }
        (out, out_w as u32, out_h as u32)
    }

    /// Applies clockwise rotation (`0/90/180/270`), optional crop rectangle, and
    /// horizontal mirror flip to a top-down BGRA image.
    #[must_use]
    pub fn transform_bgra(
        src: &[u8],
        width: u32,
        height: u32,
        transform: super::FrameTransform,
    ) -> (Vec<u8>, u32, u32) {
        if transform.rotation_degrees.is_multiple_of(360)
            && transform.crop.is_none()
            && !transform.mirror_horizontal
        {
            return (src.to_vec(), width, height);
        }
        let rot = transform.rotation_degrees % 360;
        let (rw, rh, rotated) = match rot {
            90 => {
                let (w, h) = (width as usize, height as usize);
                let mut out = vec![0_u8; w * h * 4];
                for y in 0..h {
                    for x in 0..w {
                        let nx = h - 1 - y;
                        let ny = x;
                        let s = (y * w + x) * 4;
                        let d = (ny * h + nx) * 4;
                        out[d..d + 4].copy_from_slice(&src[s..s + 4]);
                    }
                }
                (height, width, out)
            }
            180 => {
                let (w, h) = (width as usize, height as usize);
                let mut out = vec![0_u8; w * h * 4];
                for y in 0..h {
                    for x in 0..w {
                        let s = (y * w + x) * 4;
                        let d = ((h - 1 - y) * w + (w - 1 - x)) * 4;
                        out[d..d + 4].copy_from_slice(&src[s..s + 4]);
                    }
                }
                (width, height, out)
            }
            270 => {
                let (w, h) = (width as usize, height as usize);
                let mut out = vec![0_u8; w * h * 4];
                for y in 0..h {
                    for x in 0..w {
                        let nx = y;
                        let ny = w - 1 - x;
                        let s = (y * w + x) * 4;
                        let d = (ny * h + nx) * 4;
                        out[d..d + 4].copy_from_slice(&src[s..s + 4]);
                    }
                }
                (height, width, out)
            }
            _ => (width, height, src.to_vec()),
        };

        let (cw, ch, cropped) = if let Some(crop) = transform.crop {
            let cx = crop.x.min(rw.saturating_sub(1)) as usize;
            let cy = crop.y.min(rh.saturating_sub(1)) as usize;
            let cw = crop.width.min(rw.saturating_sub(crop.x)).max(1) as usize;
            let ch = crop.height.min(rh.saturating_sub(crop.y)).max(1) as usize;
            let mut out = vec![0_u8; cw * ch * 4];
            for row in 0..ch {
                let src_start = ((cy + row) * rw as usize + cx) * 4;
                let dst_start = row * cw * 4;
                out[dst_start..dst_start + cw * 4]
                    .copy_from_slice(&rotated[src_start..src_start + cw * 4]);
            }
            (cw as u32, ch as u32, out)
        } else {
            (rw, rh, rotated)
        };

        if !transform.mirror_horizontal {
            return (cropped, cw, ch);
        }
        let (w, h) = (cw as usize, ch as usize);
        let mut flipped = vec![0_u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let s = (y * w + x) * 4;
                let d = (y * w + (w - 1 - x)) * 4;
                flipped[d..d + 4].copy_from_slice(&cropped[s..s + 4]);
            }
        }
        (flipped, cw, ch)
    }
}

pub use pixels::convert_picture_with_color;

/// D3D11 device, device manager and CPU-readable staging surface for the
/// decoder MFT's DXVA path.
///
/// Both the phone's OEM HEVC extension (`HEVCVideoExtension`) and the inbox
/// H.264 decoder report `MF_SA_D3D11_AWARE`. Without
/// `MFT_MESSAGE_SET_D3D_MANAGER` they silently decode into system memory on the
/// CPU (which is why Task Manager shows an idle GPU). Once the manager is
/// attached the MFT decodes into `IMFDXGIBuffer`-backed D3D11 textures. The
/// zero-copy path hands those textures to the VideoProcessor overlay presenter;
/// the staging texture below is only used for the CPU fallback (and camera
/// preview), where the NV12 surface is copied back for the fused RGBA
/// conversion.
struct GpuDecode {
    device: ID3D11Device,
    /// Held in `Option` so [`Drop`] can release it before asking DXGI to trim.
    context: Option<ID3D11DeviceContext>,
    manager: Option<IMFDXGIDeviceManager>,
    staging: Option<StagingSurface>,
    /// Direct3D11 video interfaces for NV12 → BGRA scaling/conversion on the GPU.
    video_device: Option<ID3D11VideoDevice>,
    video_context: Option<ID3D11VideoContext>,
    /// Swapchain-backed overlay presentation (zero-copy path).
    overlay: Option<OverlayPresenter>,
}

impl Drop for GpuDecode {
    fn drop(&mut self) {
        // The NVIDIA driver keeps freed D3D11 video textures and VideoProcessor
        // surfaces in a process-wide cache: without this trim, every mirror
        // session leaves several MiB committed (and the cache grows per
        // session) even after the last COM reference is gone. Release every
        // child first, then ask DXGI to drop that cache while the device is
        // still alive; the final device release happens right after this.
        self.overlay = None;
        self.staging = None;
        self.video_context = None;
        self.video_device = None;
        self.manager = None;
        self.context = None;
        unsafe {
            if let Ok(dxgi) = self
                .device
                .cast::<windows::Win32::Graphics::Dxgi::IDXGIDevice3>()
            {
                dxgi.Trim();
            }
        }
    }
}

/// A CPU-readable copy of the decoder's GPU NV12 output.
struct StagingSurface {
    texture: ID3D11Texture2D,
    width: u32,
    height: u32,
    format: DXGI_FORMAT,
}

impl GpuDecode {
    /// Creates a hardware D3D11 device with video support and wraps it in the
    /// device manager the Media Foundation MFT expects.
    unsafe fn new() -> Result<Self> {
        unsafe {
            let mut device: Option<ID3D11Device> = None;
            let mut context: Option<ID3D11DeviceContext> = None;
            D3D11CreateDevice(
                None::<&IDXGIAdapter>,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&[D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )?;
            let device = device
                .ok_or_else(|| windows::core::Error::from(HRESULT(0x8000_4005_u32 as i32)))?;
            let context = context
                .ok_or_else(|| windows::core::Error::from(HRESULT(0x8000_4005_u32 as i32)))?;
            if let Ok(multithread) = device.cast::<ID3D10Multithread>() {
                let _ = multithread.SetMultithreadProtected(true);
            }
            let mut token = 0_u32;
            let mut manager: Option<IMFDXGIDeviceManager> = None;
            MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
            let manager = manager
                .ok_or_else(|| windows::core::Error::from(HRESULT(0x8000_4005_u32 as i32)))?;
            manager.ResetDevice(&device, token)?;
            let video_device = device.cast::<ID3D11VideoDevice>().ok();
            let video_context = context.cast::<ID3D11VideoContext>().ok();
            Ok(Self {
                device,
                context: Some(context),
                manager: Some(manager),
                staging: None,
                video_device,
                video_context,
                overlay: None,
            })
        }
    }

    /// Makes sure a staging texture matching the decoder output exists.
    unsafe fn ensure_staging(
        &mut self,
        width: u32,
        height: u32,
        format: DXGI_FORMAT,
    ) -> Result<()> {
        unsafe {
            if self.staging.as_ref().is_some_and(|surface| {
                surface.width == width && surface.height == height && surface.format == format
            }) {
                return Ok(());
            }
            // Release the old surface before allocating a differently sized one.
            self.staging = None;
            let desc = D3D11_TEXTURE2D_DESC {
                Width: width,
                Height: height,
                MipLevels: 1,
                ArraySize: 1,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
            };
            let mut texture: Option<ID3D11Texture2D> = None;
            self.device
                .CreateTexture2D(&desc, None, Some(&mut texture))?;
            let texture = texture
                .ok_or_else(|| windows::core::Error::from(HRESULT(0x8000_4005_u32 as i32)))?;
            self.staging = Some(StagingSurface {
                texture,
                width,
                height,
                format,
            });
            Ok(())
        }
    }

    /// Copies one `IMFDXGIBuffer`-backed picture into an [`Nv12Frame`].
    ///
    /// Returns `Ok(None)` when the sample is not DXGI-backed; the caller then
    /// tries the ordinary system-memory path.
    unsafe fn read_sample(&mut self, sample: &IMFSample) -> Result<Option<Nv12Frame>> {
        unsafe {
            let Ok(buffer) = sample.GetBufferByIndex(0) else {
                return Ok(None);
            };
            let Ok(dxgi) = buffer.cast::<IMFDXGIBuffer>() else {
                return Ok(None);
            };
            let mut raw: *mut core::ffi::c_void = std::ptr::null_mut();
            dxgi.GetResource(&ID3D11Texture2D::IID, &mut raw)?;
            if raw.is_null() {
                return Ok(None);
            }
            let texture = ID3D11Texture2D::from_raw(raw);
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            texture.GetDesc(&mut desc);
            if desc.Format != DXGI_FORMAT_NV12
                || desc.Width < 2
                || desc.Height < 2
                || desc.Width % 2 != 0
                || desc.Height % 2 != 0
            {
                // This pipeline has always spoken NV12 only (also true of the
                // system-memory path); report loudly rather than draw garbage.
                return Err(windows::core::Error::from(HRESULT(0xC00D36B8_u32 as i32)));
            }
            let width = desc.Width;
            let height = desc.Height;
            let subresource = dxgi.GetSubresourceIndex().unwrap_or(0);
            self.read_texture_cpu(&texture, subresource, width, height)
                .map(Some)
        }
    }

    /// Copies a decoded NV12 GPU texture to a staging texture and reads it
    /// back into system memory.
    unsafe fn read_texture_cpu(
        &mut self,
        texture: &ID3D11Texture2D,
        subresource: u32,
        width: u32,
        height: u32,
    ) -> Result<Nv12Frame> {
        unsafe {
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            texture.GetDesc(&mut desc);
            self.ensure_staging(width, height, desc.Format)?;
            let staging = &self.staging.as_ref().expect("staging just created").texture;
            let context = self.context.as_ref().expect("device context alive");
            context.CopySubresourceRegion(staging, 0, 0, 0, 0, texture, subresource, None);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            context.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
            let row_pitch = mapped.RowPitch as usize;
            let source = mapped.pData as *const u8;
            let w = width as usize;
            let h = height as usize;
            let mut y = vec![0_u8; w * h];
            let mut uv = vec![0_u8; w * (h / 2)];
            if !source.is_null() && row_pitch >= w {
                for row in 0..h {
                    std::ptr::copy_nonoverlapping(
                        source.add(row * row_pitch),
                        y.as_mut_ptr().add(row * w),
                        w,
                    );
                }
                // D3D11 places the interleaved UV plane right after the Y
                // plane at `RowPitch * height`.
                let uv_base = source.add(row_pitch * h);
                for row in 0..h / 2 {
                    std::ptr::copy_nonoverlapping(
                        uv_base.add(row * row_pitch),
                        uv.as_mut_ptr().add(row * w),
                        w,
                    );
                }
            }
            context.Unmap(staging, 0);
            Ok(Nv12Frame {
                width,
                height,
                y,
                uv,
                stride_y: w,
                stride_uv: w,
            })
        }
    }

    /// Returns the decoded texture without any CPU readback (zero-copy path).
    unsafe fn gpu_picture(
        &self,
        sample: &IMFSample,
        visible: Option<(u32, u32)>,
    ) -> Result<Option<GpuPicture>> {
        unsafe {
            let Ok(buffer) = sample.GetBufferByIndex(0) else {
                return Ok(None);
            };
            let Ok(dxgi) = buffer.cast::<IMFDXGIBuffer>() else {
                return Ok(None);
            };
            let mut raw: *mut core::ffi::c_void = std::ptr::null_mut();
            dxgi.GetResource(&ID3D11Texture2D::IID, &mut raw)?;
            if raw.is_null() {
                return Ok(None);
            }
            let texture = ID3D11Texture2D::from_raw(raw);
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            texture.GetDesc(&mut desc);
            if desc.Format != DXGI_FORMAT_NV12
                || desc.Width < 2
                || desc.Height < 2
                || desc.Width % 2 != 0
                || desc.Height % 2 != 0
            {
                return Err(windows::core::Error::from(HRESULT(0xC00D36B8_u32 as i32)));
            }
            let (visible_w, visible_h) = visible
                .filter(|(w, h)| *w > 0 && *h > 0 && *w <= desc.Width && *h <= desc.Height)
                .unwrap_or((desc.Width, desc.Height));
            Ok(Some(GpuPicture {
                texture,
                subresource: dxgi.GetSubresourceIndex().unwrap_or(0),
                visible_w,
                visible_h,
            }))
        }
    }

    /// Converts one decoded NV12 texture to BGRA with the D3D11 VideoProcessor
    /// and presents it straight into the overlay window's swapchain. Returns
    /// `false` when the caller should fall back to the CPU frame path (no
    /// overlay window yet, unsupported colour matrix, or any D3D failure).
    unsafe fn present_overlay(
        &mut self,
        texture: &ID3D11Texture2D,
        subresource: u32,
        visible_w: u32,
        visible_h: u32,
        hwnd: isize,
        color: ColorInfo,
    ) -> bool {
        unsafe {
            if hwnd == 0 || !matches!(color.matrix, ColorMatrix::Bt601 | ColorMatrix::Bt709) {
                return false;
            }
            let Some(video_device) = self.video_device.clone() else {
                return false;
            };
            let Some(video_context) = self.video_context.clone() else {
                return false;
            };
            if self
                .overlay
                .as_ref()
                .is_some_and(|presenter| presenter.hwnd != hwnd)
            {
                self.overlay = None;
            }
            if self.overlay.is_none() {
                match OverlayPresenter::new(&self.device, &video_device, &video_context, hwnd) {
                    Ok(presenter) => self.overlay = Some(presenter),
                    Err(error) => {
                        eprintln!("<- overlay presenter: {}", describe(&error));
                        return false;
                    }
                }
            }
            let Some(presenter) = self.overlay.as_mut() else {
                return false;
            };
            match presenter.present(texture, subresource, visible_w, visible_h, color) {
                Ok(()) => true,
                Err(error) => {
                    eprintln!("<- overlay present: {}", describe(&error));
                    self.overlay = None;
                    false
                }
            }
        }
    }
}

/// VideoProcessor state for one input/output size + colour matrix.
struct ProcessorState {
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    input_w: u32,
    input_h: u32,
    visible_w: u32,
    visible_h: u32,
    output_w: u32,
    output_h: u32,
    matrix: ColorMatrix,
    full_range: bool,
}

/// One input/output geometry and colour description for the VideoProcessor.
#[derive(Clone, Copy)]
struct ProcessorGeometry {
    input_w: u32,
    input_h: u32,
    visible_w: u32,
    visible_h: u32,
    output_w: u32,
    output_h: u32,
    color: ColorInfo,
}

/// GPU presentation path: NV12 → BGRA (scale + colour matrix) straight into
/// the overlay window's DXGI swapchain, on the decoder's D3D11 device.
struct OverlayPresenter {
    hwnd: isize,
    swapchain: IDXGISwapChain1,
    width: u32,
    height: u32,
    video_device: ID3D11VideoDevice,
    video_context: ID3D11VideoContext,
    state: Option<ProcessorState>,
}

impl OverlayPresenter {
    unsafe fn new(
        device: &ID3D11Device,
        video_device: &ID3D11VideoDevice,
        video_context: &ID3D11VideoContext,
        hwnd: isize,
    ) -> Result<Self> {
        unsafe {
            let Some((width, height)) = super::overlay::client_size(hwnd) else {
                return Err(windows::core::Error::from(HRESULT(0x8007_0057_u32 as i32)));
            };
            let dxgi_device: IDXGIDevice = device.cast()?;
            let adapter = dxgi_device.GetAdapter()?;
            let factory: IDXGIFactory2 = adapter.GetParent()?;
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: width,
                Height: height,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                Stereo: false.into(),
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                AlphaMode: DXGI_ALPHA_MODE_IGNORE,
                Flags: 0,
            };
            let swapchain = factory.CreateSwapChainForHwnd(
                device,
                HWND(hwnd as *mut core::ffi::c_void),
                &desc,
                None,
                None::<&windows::Win32::Graphics::Dxgi::IDXGIOutput>,
            )?;
            Ok(Self {
                hwnd,
                swapchain,
                width,
                height,
                video_device: video_device.clone(),
                video_context: video_context.clone(),
                state: None,
            })
        }
    }

    #[allow(clippy::field_reassign_with_default)]
    unsafe fn ensure_state(&mut self, geometry: ProcessorGeometry) -> Result<()> {
        let ProcessorGeometry {
            input_w,
            input_h,
            visible_w,
            visible_h,
            output_w,
            output_h,
            color,
        } = geometry;
        unsafe {
            if self.state.as_ref().is_some_and(|state| {
                state.input_w == input_w
                    && state.input_h == input_h
                    && state.visible_w == visible_w
                    && state.visible_h == visible_h
                    && state.output_w == output_w
                    && state.output_h == output_h
                    && state.matrix == color.matrix
                    && state.full_range == color.full_range
            }) {
                return Ok(());
            }
            self.state = None;
            let content = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                InputFrameRate: DXGI_RATIONAL {
                    Numerator: 60,
                    Denominator: 1,
                },
                InputWidth: input_w,
                InputHeight: input_h,
                OutputFrameRate: DXGI_RATIONAL {
                    Numerator: 60,
                    Denominator: 1,
                },
                OutputWidth: output_w,
                OutputHeight: output_h,
                Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
            };
            let enumerator = self.video_device.CreateVideoProcessorEnumerator(&content)?;
            let processor = self.video_device.CreateVideoProcessor(&enumerator, 0)?;
            self.video_context.VideoProcessorSetStreamFrameFormat(
                &processor,
                0,
                D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            );
            let source = RECT {
                left: 0,
                top: 0,
                right: visible_w as i32,
                bottom: visible_h as i32,
            };
            self.video_context.VideoProcessorSetStreamSourceRect(
                &processor,
                0,
                true,
                Some(&source),
            );
            let dest = RECT {
                left: 0,
                top: 0,
                right: output_w as i32,
                bottom: output_h as i32,
            };
            self.video_context
                .VideoProcessorSetStreamDestRect(&processor, 0, true, Some(&dest));
            let mut input_space = D3D11_VIDEO_PROCESSOR_COLOR_SPACE::default();
            // bits: Usage(1) | RGB_Range(1) | YCbCr_Matrix(1) | xvYCC(1) | Nominal_Range(2)
            input_space._bitfield = (u32::from(color.matrix == ColorMatrix::Bt709) << 2)
                | ((if color.full_range { 2 } else { 1 }) << 4);
            self.video_context
                .VideoProcessorSetStreamColorSpace(&processor, 0, &input_space);
            let mut output_space = D3D11_VIDEO_PROCESSOR_COLOR_SPACE::default();
            output_space._bitfield = 2 << 4; // RGB, full range 0-255
            self.video_context
                .VideoProcessorSetOutputColorSpace(&processor, &output_space);
            self.state = Some(ProcessorState {
                enumerator,
                processor,
                input_w,
                input_h,
                visible_w,
                visible_h,
                output_w,
                output_h,
                matrix: color.matrix,
                full_range: color.full_range,
            });
            Ok(())
        }
    }

    #[allow(clippy::field_reassign_with_default)]
    unsafe fn present(
        &mut self,
        texture: &ID3D11Texture2D,
        subresource: u32,
        visible_w: u32,
        visible_h: u32,
        color: ColorInfo,
    ) -> Result<()> {
        unsafe {
            let Some((width, height)) = super::overlay::client_size(self.hwnd) else {
                return Err(windows::core::Error::from(HRESULT(0x8007_0057_u32 as i32)));
            };
            if width != self.width || height != self.height {
                self.state = None;
                self.swapchain.ResizeBuffers(
                    0,
                    width,
                    height,
                    DXGI_FORMAT_B8G8R8A8_UNORM,
                    DXGI_SWAP_CHAIN_FLAG(0),
                )?;
                self.width = width;
                self.height = height;
            }
            let mut texture_desc = D3D11_TEXTURE2D_DESC::default();
            texture.GetDesc(&mut texture_desc);
            self.ensure_state(ProcessorGeometry {
                input_w: texture_desc.Width,
                input_h: texture_desc.Height,
                visible_w,
                visible_h,
                output_w: width,
                output_h: height,
                color,
            })?;
            let Some(state) = self.state.as_ref() else {
                return Ok(());
            };
            let mut input_desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC::default();
            input_desc.ViewDimension = D3D11_VPIV_DIMENSION_TEXTURE2D;
            input_desc.Anonymous.Texture2D = D3D11_TEX2D_VPIV {
                MipSlice: 0,
                ArraySlice: subresource,
            };
            let resource: ID3D11Resource = texture.cast()?;
            let mut input_view: Option<ID3D11VideoProcessorInputView> = None;
            self.video_device.CreateVideoProcessorInputView(
                &resource,
                &state.enumerator,
                &input_desc,
                Some(&mut input_view),
            )?;
            let Some(input_view) = input_view else {
                return Ok(());
            };
            let backbuffer: ID3D11Texture2D = self.swapchain.GetBuffer(0)?;
            let mut output_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC::default();
            output_desc.ViewDimension = D3D11_VPOV_DIMENSION_TEXTURE2D;
            output_desc.Anonymous.Texture2D = D3D11_TEX2D_VPOV { MipSlice: 0 };
            let mut output_view: Option<ID3D11VideoProcessorOutputView> = None;
            self.video_device.CreateVideoProcessorOutputView(
                &backbuffer,
                &state.enumerator,
                &output_desc,
                Some(&mut output_view),
            )?;
            let Some(output_view) = output_view else {
                return Ok(());
            };
            let mut stream = D3D11_VIDEO_PROCESSOR_STREAM::default();
            stream.Enable = true.into();
            stream.OutputIndex = 0;
            stream.InputFrameOrField = 0;
            stream.pInputSurface = std::mem::ManuallyDrop::new(Some(input_view));
            let blt = self.video_context.VideoProcessorBlt(
                &state.processor,
                &output_view,
                0,
                std::slice::from_ref(&stream),
            );
            let _ = std::mem::ManuallyDrop::take(&mut stream.pInputSurface);
            blt?;
            let _ = self.swapchain.Present(0, DXGI_PRESENT(0));
            Ok(())
        }
    }
}

/// The Media Foundation H.264 / HEVC video decoder MFT.
struct MfVideoDecoder {
    transform: IMFTransform,
    /// Whether the MFT allocates its own output samples.
    provides_samples: bool,
    /// D3D11 device manager + staging surface when the DXVA path is active.
    gpu: Option<GpuDecode>,
    /// When set, decoded GPU pictures are handed to the overlay presenter
    /// instead of being read back to CPU memory.
    zero_copy: bool,
}

impl MfVideoDecoder {
    unsafe fn new(codec: VideoCodec, width: u32, height: u32, zero_copy: bool) -> Result<Self> {
        unsafe { Self::create(codec, width, height, zero_copy) }
    }

    /// Instantiates an H.264 or HEVC decoder MFT.
    unsafe fn instantiate_mft(codec: VideoCodec) -> Result<IMFTransform> {
        unsafe {
            match codec {
                VideoCodec::H264 => {
                    CoCreateInstance(&CMSH264DecoderMFT, None, CLSCTX_INPROC_SERVER)
                }
                VideoCodec::Hevc => Self::instantiate_hevc_mft(),
            }
        }
    }

    /// Enumerates installed Media Foundation HEVC video decoders via `MFTEnumEx`.
    unsafe fn instantiate_hevc_mft() -> Result<IMFTransform> {
        unsafe {
            let input = MFT_REGISTER_TYPE_INFO {
                guidMajorType: MFMediaType_Video,
                guidSubtype: MFVideoFormat_HEVC,
            };
            let flags = MFT_ENUM_FLAG_SYNCMFT
                | MFT_ENUM_FLAG_ASYNCMFT
                | MFT_ENUM_FLAG_LOCALMFT
                | MFT_ENUM_FLAG_HARDWARE
                | MFT_ENUM_FLAG_SORTANDFILTER;
            let mut activates: *mut Option<IMFActivate> = std::ptr::null_mut();
            let mut count = 0_u32;
            MFTEnumEx(
                MFT_CATEGORY_VIDEO_DECODER,
                flags,
                Some(&input),
                None,
                &mut activates,
                &mut count,
            )?;
            let mut last_err = windows::core::Error::from(HRESULT(0xC00D36B8_u32 as i32));
            let mut created: Option<IMFTransform> = None;
            if !activates.is_null() && count > 0 {
                let slice = std::slice::from_raw_parts_mut(activates, count as usize);
                for slot in slice {
                    if let Some(activate) = slot.take()
                        && created.is_none()
                    {
                        match activate.ActivateObject::<IMFTransform>() {
                            Ok(mft) => created = Some(mft),
                            Err(err) => last_err = err,
                        }
                    }
                }
                CoTaskMemFree(Some(activates.cast()));
            }
            created.ok_or(last_err)
        }
    }

    /// The body of [`Self::new`]: try the D3D11/DXVA decode path first (both
    /// the OEM HEVC extension and the inbox H.264 MFT advertise
    /// `MF_SA_D3D11_AWARE`), then fall back to the system-memory decoder.
    unsafe fn create(codec: VideoCodec, width: u32, height: u32, zero_copy: bool) -> Result<Self> {
        unsafe {
            match GpuDecode::new() {
                Ok(gpu) => match Self::create_inner(codec, width, height, Some(&gpu), zero_copy) {
                    Ok((mut decoder, true)) => {
                        decoder.gpu = Some(gpu);
                        return Ok(decoder);
                    }
                    Ok((decoder, false)) => return Ok(decoder),
                    Err(error) => eprintln!(
                        "<- mirror decoder: D3D11 DXVA path failed ({}); using software MFT",
                        describe(&error)
                    ),
                },
                Err(error) => eprintln!(
                    "<- mirror decoder: D3D11 device unavailable ({}); using software MFT",
                    describe(&error)
                ),
            }
            let (decoder, _) = Self::create_inner(codec, width, height, None, zero_copy)?;
            Ok(decoder)
        }
    }

    /// Creates and configures one decoder MFT. `gpu` is attached via
    /// `MFT_MESSAGE_SET_D3D_MANAGER` before any media type is set; the bool
    /// tells whether the MFT accepted it.
    unsafe fn create_inner(
        codec: VideoCodec,
        width: u32,
        height: u32,
        gpu: Option<&GpuDecode>,
        zero_copy: bool,
    ) -> Result<(Self, bool)> {
        unsafe {
            let transform = Self::instantiate_mft(codec)?;
            // Microsoft and vendor decoders may advertise the asynchronous model.
            // Unlocking it is mandatory before any synchronous ProcessInput/ProcessOutput.
            if let Ok(attributes) = transform.GetAttributes()
                && attributes
                    .GetUINT32(&MF_TRANSFORM_ASYNC)
                    .is_ok_and(|value| value != 0)
            {
                attributes.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
            }
            let mut gpu_attached = false;
            if let Some(gpu) = gpu {
                let d3d11_aware = transform
                    .GetAttributes()
                    .ok()
                    .and_then(|attributes| attributes.GetUINT32(&MF_SA_D3D11_AWARE).ok())
                    .is_some_and(|value| value != 0);
                if d3d11_aware {
                    transform.ProcessMessage(
                        MFT_MESSAGE_SET_D3D_MANAGER,
                        gpu.manager.as_ref().expect("device manager alive").as_raw() as usize,
                    )?;
                    gpu_attached = true;
                }
            }
            let subtype = match codec {
                VideoCodec::H264 => MFVideoFormat_H264,
                VideoCodec::Hevc => MFVideoFormat_HEVC,
            };
            let input = MFCreateMediaType()?;
            input.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            input.SetGUID(&MF_MT_SUBTYPE, &subtype)?;
            input.SetUINT64(
                &MF_MT_FRAME_SIZE,
                (u64::from(width) << 32) | u64::from(height),
            )?;
            input.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            input.SetUINT32(&MF_MT_COMPRESSED, 1)?;
            transform.SetInputType(0, &input, 0)?;
            Self::negotiate_output(&transform)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            let info = transform.GetOutputStreamInfo(0)?;
            let provides_samples = info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 != 0;
            Ok((
                Self {
                    transform,
                    provides_samples,
                    gpu: None,
                    zero_copy,
                },
                gpu_attached,
            ))
        }
    }

    /// Picks the decoder's NV12 output type (the first one offered).
    unsafe fn negotiate_output(transform: &IMFTransform) -> Result<IMFMediaType> {
        unsafe {
            let mut index = 0_u32;
            loop {
                let candidate = transform.GetOutputAvailableType(0, index)?;
                if candidate.GetGUID(&MF_MT_SUBTYPE)? == MFVideoFormat_NV12 {
                    transform.SetOutputType(0, &candidate, 0)?;
                    return Ok(candidate);
                }
                index += 1;
            }
        }
    }

    /// Zero-copy hand-off: present the decoded GPU texture to the overlay
    /// window via the D3D11 VideoProcessor. Returns false to use the CPU path.
    unsafe fn present_overlay(
        &mut self,
        texture: &ID3D11Texture2D,
        subresource: u32,
        visible_w: u32,
        visible_h: u32,
        hwnd: isize,
        color: ColorInfo,
    ) -> bool {
        unsafe {
            let Some(gpu) = self.gpu.as_mut() else {
                return false;
            };
            gpu.present_overlay(texture, subresource, visible_w, visible_h, hwnd, color)
        }
    }

    /// Decodes one access unit; appends every completed picture to `out`.
    unsafe fn decode(&mut self, au: &VideoAccessUnit, out: &mut Vec<DecodedPicture>) -> Result<()> {
        unsafe {
            let sample = MFCreateSample()?;
            let buffer = MFCreateMemoryBuffer(au.annex_b.len().max(1) as u32)?;
            {
                let mut target: *mut u8 = std::ptr::null_mut();
                buffer.Lock(&mut target, None, None)?;
                if !target.is_null() {
                    std::ptr::copy_nonoverlapping(au.annex_b.as_ptr(), target, au.annex_b.len());
                }
                buffer.Unlock()?;
            }
            buffer.SetCurrentLength(au.annex_b.len() as u32)?;
            sample.AddBuffer(&buffer)?;
            if let Some(pts) = au.pts_90khz {
                // 90 kHz → 100 ns ticks for the sample time.
                sample.SetSampleTime((pts / 9) as i64 * 100)?;
            }
            match self.transform.ProcessInput(0, &sample, 0) {
                Ok(()) => {}
                Err(error) if error.code() == MF_E_NOT_ACCEPTING => {
                    self.drain(out)?;
                    self.transform.ProcessInput(0, &sample, 0)?;
                }
                Err(error) => return Err(error),
            }
            self.drain(out)
        }
    }

    /// Collects finished pictures until the decoder wants more input.
    unsafe fn drain(&mut self, out: &mut Vec<DecodedPicture>) -> Result<()> {
        unsafe {
            loop {
                let sample = if self.provides_samples {
                    None
                } else {
                    let info = self.transform.GetOutputStreamInfo(0)?;
                    let buffer = MFCreateMemoryBuffer(info.cbSize.max(1))?;
                    let sample = MFCreateSample()?;
                    sample.AddBuffer(&buffer)?;
                    Some(sample)
                };
                let mut buffers = [MFT_OUTPUT_DATA_BUFFER {
                    dwStreamID: 0,
                    pSample: std::mem::ManuallyDrop::new(sample),
                    dwStatus: 0,
                    pEvents: std::mem::ManuallyDrop::new(None),
                }];
                let mut status = 0_u32;
                let result = self.transform.ProcessOutput(0, &mut buffers, &mut status);
                let sample = std::mem::ManuallyDrop::take(&mut buffers[0].pSample);
                std::mem::drop(std::mem::ManuallyDrop::take(&mut buffers[0].pEvents));
                match result {
                    Ok(()) => {
                        if let Some(sample) = sample
                            && let Some(frame) = self.read_picture(&sample)?
                        {
                            out.push(frame);
                        }
                    }
                    Err(error) if error.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(()),
                    Err(error) if error.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                        Self::negotiate_output(&self.transform)?;
                    }
                    Err(error) => return Err(error),
                }
            }
        }
    }

    /// Reads one output sample, preferring the GPU-backed DXGI surface when
    /// the D3D11 manager is attached, and falling back to system memory.
    unsafe fn read_picture(&mut self, sample: &IMFSample) -> Result<Option<DecodedPicture>> {
        unsafe {
            // DXGI textures can include alignment padding beyond the visible
            // stream rectangle. The MFT's negotiated output frame size is the
            // authoritative visible size; crop the padded GPU readback before
            // it reaches scaling and the renderer.
            let visible = self
                .transform
                .GetOutputCurrentType(0)
                .ok()
                .and_then(|output| output.GetUINT64(&MF_MT_FRAME_SIZE).ok())
                .map(|packed| ((packed >> 32) as u32, (packed & 0xFFFF_FFFF) as u32));
            if let Some(gpu) = self.gpu.as_mut() {
                if self.zero_copy
                    && let Some(picture) = gpu.gpu_picture(sample, visible)?
                {
                    return Ok(Some(DecodedPicture::Gpu(picture)));
                }
                if let Some(mut frame) = gpu.read_sample(sample)? {
                    if let Some((visible_w, visible_h)) = visible {
                        frame.crop_visible(visible_w, visible_h);
                    }
                    return Ok(Some(DecodedPicture::Cpu(frame)));
                }
            }
            self.picture(sample)
                .map(|frame| frame.map(DecodedPicture::Cpu))
        }
    }

    /// Copies one output sample into an [`Nv12Frame`].
    unsafe fn picture(&self, sample: &IMFSample) -> Result<Option<Nv12Frame>> {
        unsafe {
            let Ok(buffer) = sample.ConvertToContiguousBuffer() else {
                return Ok(None);
            };
            let output = self.transform.GetOutputCurrentType(0)?;
            let size = output.GetUINT64(&MF_MT_FRAME_SIZE)?;
            let width = (size >> 32) as u32;
            let height = (size & 0xFFFF_FFFF) as u32;
            let stride = output
                .GetUINT32(&MF_MT_DEFAULT_STRIDE)
                .map_or(width as i32, |value| value as i32);
            let stride_y = stride.unsigned_abs() as usize;
            let stride_uv = stride_y;
            let mut source: *mut u8 = std::ptr::null_mut();
            let mut length = 0_u32;
            buffer.Lock(&mut source, None, Some(&mut length))?;
            let needed = stride_y * height as usize + stride_uv * (height as usize / 2);
            let mut frame = Nv12Frame {
                width,
                height,
                y: vec![0_u8; width as usize * height as usize],
                uv: vec![0_u8; width as usize * (height as usize / 2)],
                stride_y: width as usize,
                stride_uv: width as usize,
            };
            if !source.is_null() && length as usize >= needed {
                let bytes = std::slice::from_raw_parts(source, length as usize);
                let bottom_up = stride < 0;
                for row in 0..height as usize {
                    let source_row = if bottom_up {
                        height as usize - 1 - row
                    } else {
                        row
                    };
                    let y_src = source_row * stride_y;
                    frame.y[row * width as usize..(row + 1) * width as usize]
                        .copy_from_slice(&bytes[y_src..y_src + width as usize]);
                    if row % 2 == 0 {
                        let uv_src = stride_y * height as usize + (source_row / 2) * stride_uv;
                        let uv_dst = (row / 2) * width as usize;
                        frame.uv[uv_dst..uv_dst + width as usize]
                            .copy_from_slice(&bytes[uv_src..uv_src + width as usize]);
                    }
                }
            }
            buffer.Unlock()?;
            Ok(Some(frame))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::pixels::{
        box_downscale_bgra, convert_picture, downscale_factor, nv12_to_bgra, nv12_to_bgra_scaled,
        transform_bgra,
    };
    use super::*;

    fn nv12(width: u32, height: u32, y: u8, u: u8, v: u8) -> Nv12Frame {
        Nv12Frame {
            width,
            height,
            y: vec![y; width as usize * height as usize],
            uv: [u, v]
                .iter()
                .cycle()
                .copied()
                .take(width as usize * (height as usize / 2))
                .collect(),
            stride_y: width as usize,
            stride_uv: width as usize,
        }
    }

    #[test]
    fn nv12_converts_primary_colours_to_bgra() {
        // White: Y=235, neutral chroma.
        let white = nv12_to_bgra(&nv12(4, 2, 235, 128, 128));
        assert_eq!(&white[..4], &[255, 255, 255, 255]);
        // Black: Y=16.
        let black = nv12_to_bgra(&nv12(4, 2, 16, 128, 128));
        assert!(black[..3].iter().all(|c| *c < 12), "{:?}", &black[..4]);
        // Red: Y=81, U=90, V=240 (BT.709).
        let red = nv12_to_bgra(&nv12(4, 2, 81, 90, 240));
        assert!(
            red[2] > 200 && red[0] < 80 && red[1] < 100,
            "{:?}",
            &red[..4]
        );
    }

    #[test]
    fn bt709_uses_the_correct_chroma_coefficient_for_green() {
        // Pure red, BT.709 limited (Y=81, U=90, V=240) must have almost no
        // green. The old swapped G coefficients produced G≈73 here.
        let red = nv12(4, 2, 81, 90, 240);
        let out = nv12_to_bgra(&red);
        assert!(out[2] > 200, "red {out:?}");
        assert!(out[1] < 40, "green should be near zero, got {}", out[1]);
        // The same triplet interpreted as BT.601 is a brighter, purer red;
        // the two matrices must not silently share coefficients.
        let (bt601, _, _) = convert_picture_with_color(
            &red,
            (4000, 4000),
            FrameTransform::default(),
            ColorInfo {
                matrix: ColorMatrix::Bt601,
                full_range: false,
            },
        );
        assert!(bt601[2] > 240 && bt601[1] < 20, "bt601 red {bt601:?}");
        assert_ne!(out, bt601);
    }

    #[test]
    #[ignore = "manual SPS VUI probe; needs MCL_HEVC_CAPTURE"]
    fn parses_hevc_vui_colour_from_capture() {
        let Ok(path) = std::env::var("MCL_HEVC_CAPTURE") else {
            eprintln!("MCL_HEVC_CAPTURE not set; skipped");
            return;
        };
        let data = std::fs::read(&path).expect("read captured HEVC");
        let aus = annex_b_access_units(&data);
        let info = ColorInfo::from_annex_b(&aus[0]).expect("SPS VUI colour description");
        println!("captured stream colour: {info:?}");
        assert_eq!(
            info,
            ColorInfo {
                matrix: ColorMatrix::Bt601,
                full_range: false,
            }
        );
    }

    #[test]
    fn sse2_half_scale_matches_the_scalar_colour_conversion() {
        #[cfg(target_arch = "x86_64")]
        {
            if !std::arch::is_x86_feature_detected!("ssse3") {
                return;
            }
            // out_w = 20: exercises the 8-pixel vector loop twice plus the tail.
            let (w, h) = (40_u32, 24_u32);
            let y: Vec<u8> = (0..(w * h) as usize)
                .map(|i| ((i * 53 + i / 97 * 11) % 235 + 16) as u8)
                .collect();
            let uv: Vec<u8> = (0..(w * (h / 2)) as usize)
                .map(|i| ((i * 29 + 7) % 224 + 16) as u8)
                .collect();
            let frame = Nv12Frame {
                width: w,
                height: h,
                y,
                uv,
                stride_y: w as usize,
                stride_uv: w as usize,
            };
            for color in [
                ColorInfo::default(),
                ColorInfo {
                    matrix: ColorMatrix::Bt601,
                    full_range: false,
                },
                ColorInfo {
                    matrix: ColorMatrix::Bt601,
                    full_range: true,
                },
                ColorInfo {
                    matrix: ColorMatrix::Bt709,
                    full_range: true,
                },
                ColorInfo {
                    matrix: ColorMatrix::Bt2020,
                    full_range: false,
                },
                ColorInfo {
                    matrix: ColorMatrix::Bt2020,
                    full_range: true,
                },
            ] {
                let (simd, sw, sh) = super::pixels::nv12_to_bgra_scaled_with(&frame, 2, color);
                let (scalar, cw, ch) = super::pixels::nv12_to_bgra_scaled_scalar(&frame, 2, color);
                assert_eq!((sw, sh), (cw, ch));
                assert_eq!((sw, sh), (w / 2, h / 2));
                assert_eq!(simd.len(), scalar.len());
                assert!(simd.as_chunks::<4>().0.iter().all(|px| px[3] == 255));
                let mut max_diff = 0_i32;
                for (a, b) in simd.iter().zip(scalar.iter()) {
                    max_diff = max_diff.max((i32::from(*a) - i32::from(*b)).abs());
                }
                assert!(
                    max_diff <= 4,
                    "color {color:?}: SIMD differs from scalar by {max_diff} levels"
                );
            }
        }
    }

    #[test]
    fn downscale_picks_an_integral_factor_that_fits() {
        assert_eq!(downscale_factor(1080, 2400, 540, 1200), 2);
        assert_eq!(downscale_factor(1080, 2400, 270, 600), 4);
        assert_eq!(downscale_factor(1080, 2400, 504, 1120), 2);
        // A high-DPI canvas must not receive a half-size texture that the GPU
        // then has to upscale (the source of blurry text in mirror windows).
        assert_eq!(downscale_factor(1080, 2400, 705, 1568), 1);
        assert_eq!(downscale_factor(1080, 2400, 605, 1344), 1);
        assert_eq!(downscale_factor(1080, 2400, 4000, 4000), 1);
        // A viewport wider than the frame: halving would under-cover the
        // height, so the frame stays at full size and the view scales it.
        assert_eq!(downscale_factor(1080, 2400, 2000, 1200), 1);
        assert_eq!(downscale_factor(1080, 2400, 2000, 1300), 1);
    }

    #[test]
    fn padded_gpu_picture_is_cropped_to_the_visible_stream_size() {
        // Simulates a 10×10 D3D11 decoder texture for an 8×8 visible stream.
        // The last two rows and columns contain alignment garbage; they must
        // never be painted as a stretched strip at the bottom of the video.
        let mut frame = Nv12Frame {
            width: 10,
            height: 10,
            y: (0..100)
                .map(|index| if index / 10 < 8 { 16 } else { 235 })
                .collect(),
            uv: (0..50)
                .map(|index| if index / 10 < 4 { 128 } else { 240 })
                .collect(),
            stride_y: 10,
            stride_uv: 10,
        };
        assert!(frame.crop_visible(8, 8));
        assert_eq!((frame.width, frame.height), (8, 8));
        assert_eq!((frame.stride_y, frame.stride_uv), (10, 10));
        assert_eq!(frame.y.len(), 80, "bottom padding rows are dropped");
        assert_eq!(frame.uv.len(), 40, "UV bottom padding rows are dropped");
        assert!(frame.y.iter().all(|&y| y == 16), "visible rows are kept");

        // Already exact-size and odd/invalid requests are left untouched.
        let mut exact = Nv12Frame {
            width: 8,
            height: 8,
            y: vec![16; 64],
            uv: vec![128; 32],
            stride_y: 8,
            stride_uv: 8,
        };
        assert!(!exact.crop_visible(8, 8));
        assert!(!exact.crop_visible(7, 8));
        assert!(!exact.crop_visible(10, 10));
        assert_eq!((exact.width, exact.height), (8, 8));
    }

    #[test]
    fn box_downscale_averages_blocks() {
        // 2x2 of (0, 0, 0, 255) and (255, ...) in a checkerboard → 128.
        let mut src = Vec::new();
        for y in 0..2 {
            for x in 0..2 {
                let v = if (x + y) % 2 == 0 { 0 } else { 255 };
                src.extend_from_slice(&[v, v, v, 255]);
            }
        }
        let (out, w, h) = box_downscale_bgra(&src, 2, 2, 2);
        assert_eq!((w, h), (1, 1));
        assert_eq!(&out[..4], &[128, 128, 128, 255]);
        let (same, w, h) = box_downscale_bgra(&src, 2, 2, 1);
        assert_eq!((w, h), (2, 2));
        assert_eq!(same, src);
    }

    #[test]
    fn fused_nv12_downscale_matches_the_two_step_pipeline() {
        // Mostly flat with one brighter 2×2 block, so the affine BT.709
        // conversion does not clip anywhere.
        let mut frame = nv12(8, 4, 100, 128, 128);
        for row in [0usize, 1] {
            for col in [0usize, 1] {
                frame.y[row * 8 + col] = 180;
            }
        }
        let (fused, w, h) = nv12_to_bgra_scaled(&frame, 2);
        assert_eq!((w, h), (4, 2));
        assert_eq!(fused.len(), 4 * 2 * 4);
        let reference = nv12_to_bgra(&frame);
        let (expected, ew, eh) = box_downscale_bgra(&reference, 8, 4, 2);
        assert_eq!((ew, eh), (w, h));
        // Averaging Y first and converting once can differ by at most one
        // level of rounding from converting first and averaging afterwards.
        for (a, b) in fused.iter().zip(expected.iter()) {
            assert!((i32::from(*a) - i32::from(*b)).abs() <= 1, "{a} vs {b}");
        }
        // A flat picture is bit-exact through both routes.
        let flat = nv12(8, 4, 81, 90, 240);
        assert_eq!(
            nv12_to_bgra_scaled(&flat, 2).0,
            box_downscale_bgra(&nv12_to_bgra(&flat), 8, 4, 2).0
        );
    }

    #[test]
    fn fused_scale_handles_other_factors() {
        let frame = nv12(10, 6, 120, 128, 128);
        let (fused, w, h) = nv12_to_bgra_scaled(&frame, 4);
        assert_eq!((w, h), (2, 1));
        assert_eq!(fused.len(), 2 * 4);
        // A non power-of-two factor takes the faithful two-step fallback.
        let (fallback, w, h) = nv12_to_bgra_scaled(&frame, 3);
        assert_eq!((w, h), (3, 2));
        assert_eq!(
            fallback,
            box_downscale_bgra(&nv12_to_bgra(&frame), 10, 6, 3).0
        );
    }

    #[test]
    fn convert_picture_fuses_identity_and_scales_before_camera_transforms() {
        let mut frame = nv12(8, 4, 120, 128, 128);
        for row in 0..4 {
            for col in 0..8 {
                frame.y[row * 8 + col] = 60 + (col * 10) as u8;
            }
        }
        let (out, w, h) = convert_picture(&frame, (4, 2), FrameTransform::default());
        assert_eq!((w, h), (4, 2));
        assert_eq!(out, nv12_to_bgra_scaled(&frame, 2).0);

        let mirrored = FrameTransform {
            rotation_degrees: 0,
            crop: None,
            mirror_horizontal: true,
        };
        let (flipped, mw, mh) = convert_picture(&frame, (4, 2), mirrored);
        assert_eq!((mw, mh), (4, 2));
        for row in 0..mh as usize {
            for col in 0..mw as usize {
                let a = (row * mw as usize + col) * 4;
                let b = (row * mw as usize + (mw as usize - 1 - col)) * 4;
                assert_eq!(&flipped[a..a + 4], &out[b..b + 4]);
            }
        }

        let rotated = FrameTransform {
            rotation_degrees: 90,
            crop: None,
            mirror_horizontal: false,
        };
        let (turned, rw, rh) = convert_picture(&frame, (2, 4), rotated);
        assert_eq!((rw, rh), (2, 4));
        assert_eq!(turned.len(), 2 * 4 * 4);
    }

    #[test]
    fn transform_bgra_rotates_crops_and_mirrors_correctly() {
        // 2x3 image with unique pixels P0..P5.
        let src: Vec<u8> = (0_u8..6).flat_map(|i| [i, i + 10, i + 20, 255]).collect();
        let (rot90, w, h) = transform_bgra(
            &src,
            2,
            3,
            FrameTransform {
                rotation_degrees: 90,
                crop: None,
                mirror_horizontal: false,
            },
        );
        assert_eq!((w, h), (3, 2));
        // Top-left after 90° CW was bottom-left (row 2, col 0 => P4).
        assert_eq!(&rot90[0..4], &[4, 14, 24, 255]);

        let (mirrored, mw, mh) = transform_bgra(
            &src,
            2,
            3,
            FrameTransform {
                rotation_degrees: 0,
                crop: Some(CameraCropRect {
                    x: 0,
                    y: 1,
                    width: 2,
                    height: 2,
                }),
                mirror_horizontal: true,
            },
        );
        assert_eq!((mw, mh), (2, 2));
        // Row 1 originally [P2, P3]; horizontally mirrored -> [P3, P2].
        assert_eq!(&mirrored[0..4], &[3, 13, 23, 255]);
        assert_eq!(&mirrored[4..8], &[2, 12, 22, 255]);
    }

    #[test]
    fn hevc_store_uri_and_probe_are_well_formed() {
        assert_eq!(
            HEVC_EXTENSION_STORE_URL,
            "ms-windows-store://pdp/?ProductId=9n4wgh0z6vhq"
        );
        assert!(is_hevc_missing_error("本机未安装 HEVC 扩展"));
        assert!(!is_hevc_missing_error("stopped"));
        // Probing Media Foundation must cleanly return a boolean without panicking.
        let _ = is_hevc_decoder_available();
    }

    /// Manual performance probe for the fused mirror conversion.
    /// Run with `cargo test --locked mirror::decoder::tests::bench -- --ignored --nocapture`.
    #[test]
    #[ignore = "manual performance probe"]
    fn bench_convert_picture_at_phone_mirror_resolution() {
        let (w, h) = (1200_u32, 2668_u32);
        let y: Vec<u8> = (0..w as usize * h as usize)
            .map(|i| ((i * 37) % 219 + 16) as u8)
            .collect();
        let uv: Vec<u8> = (0..w as usize * (h as usize / 2))
            .map(|i| ((i * 13) % 200 + 28) as u8)
            .collect();
        let frame = Nv12Frame {
            width: w,
            height: h,
            y,
            uv,
            stride_y: w as usize,
            stride_uv: w as usize,
        };
        let iterations = 30_u32;
        for fit in [(500_u32, 900_u32), (600, 1334), (1200, 2668)] {
            let start = std::time::Instant::now();
            let mut last = (0_u32, 0_u32);
            for _ in 0..iterations {
                let (out, ow, oh) = convert_picture(&frame, fit, FrameTransform::default());
                assert_eq!(out.len(), (ow * oh * 4) as usize);
                last = (ow, oh);
            }
            let ms = start.elapsed().as_secs_f64() * 1000.0 / f64::from(iterations);
            println!(
                "convert_picture {w}x{h} fit={fit:?} -> {}x{}: {ms:.2} ms/frame ({:.1} fps ceiling)",
                last.0,
                last.1,
                1000.0 / ms
            );
        }
        // Standalone app-window ("tablet") stream: 3072×2048 at 60–90 fps.
        let (w, h) = (3072_u32, 2048_u32);
        let y: Vec<u8> = (0..w as usize * h as usize)
            .map(|i| ((i * 37) % 219 + 16) as u8)
            .collect();
        let uv: Vec<u8> = (0..w as usize * (h as usize / 2))
            .map(|i| ((i * 13) % 200 + 28) as u8)
            .collect();
        let frame = Nv12Frame {
            width: w,
            height: h,
            y,
            uv,
            stride_y: w as usize,
            stride_uv: w as usize,
        };
        for fit in [
            (1920_u32, 1280_u32),
            (1600, 1067),
            (1080, 721),
            (900, 600),
            (700, 467),
            (500, 333),
            (400, 267),
        ] {
            let start = std::time::Instant::now();
            let mut last = (0_u32, 0_u32);
            for _ in 0..iterations {
                let (out, ow, oh) = convert_picture(&frame, fit, FrameTransform::default());
                assert_eq!(out.len(), (ow * oh * 4) as usize);
                last = (ow, oh);
            }
            let ms = start.elapsed().as_secs_f64() * 1000.0 / f64::from(iterations);
            println!(
                "convert_picture {w}x{h} fit={fit:?} -> {}x{}: {ms:.2} ms/frame ({:.1} fps ceiling)",
                last.0,
                last.1,
                1000.0 / ms
            );
        }
    }

    fn annex_b_access_units(data: &[u8]) -> Vec<Vec<u8>> {
        // Split Annex-B into NAL units first, then group them into access units.
        let mut starts = Vec::new();
        let mut i = 0usize;
        while i + 3 <= data.len() {
            if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
                starts.push(i + 3);
                i += 3;
            } else if i + 4 <= data.len()
                && data[i] == 0
                && data[i + 1] == 0
                && data[i + 2] == 0
                && data[i + 3] == 1
            {
                starts.push(i + 4);
                i += 4;
            } else {
                i += 1;
            }
        }
        let mut nals: Vec<&[u8]> = Vec::new();
        for (k, &start) in starts.iter().enumerate() {
            let mut end = if k + 1 < starts.len() {
                starts[k + 1]
            } else {
                data.len()
            };
            while end > start && data[end - 1] == 0 {
                end -= 1;
            }
            if end > start {
                nals.push(&data[start..end]);
            }
        }
        let mut aus = Vec::new();
        let mut current: Vec<u8> = Vec::new();
        let mut has_vcl = false;
        for nal in nals {
            let nal_type = (nal[0] >> 1) & 0x3F;
            let is_vcl = nal_type < 32;
            let is_aud = nal_type == 35;
            let is_param = matches!(nal_type, 32..=34);
            let first_slice = is_vcl && nal.len() > 2 && (nal[2] & 0x80) != 0;
            if !current.is_empty()
                && (is_aud || (is_param && has_vcl) || (is_vcl && first_slice && has_vcl))
            {
                aus.push(std::mem::take(&mut current));
                has_vcl = false;
            }
            current.extend_from_slice(&[0, 0, 0, 1]);
            current.extend_from_slice(nal);
            if is_vcl {
                has_vcl = true;
            }
        }
        if !current.is_empty() {
            aus.push(current);
        }
        aus
    }

    /// Manual end-to-end probe: feed an Annex-B HEVC capture through the real
    /// `Decoder` worker (Media Foundation decode + fused conversion).
    /// Set `MCL_HEVC_CAPTURE` to a captured file; otherwise the test skips.
    /// Run with `cargo test --locked bench_decoder_pipeline -- --ignored --nocapture`.
    #[test]
    #[ignore = "manual end-to-end probe; needs MCL_HEVC_CAPTURE"]
    fn bench_decoder_pipeline_on_captured_phone_stream() {
        let Ok(path) = std::env::var("MCL_HEVC_CAPTURE") else {
            eprintln!("MCL_HEVC_CAPTURE not set; skipped");
            return;
        };
        let data = std::fs::read(&path).expect("read captured HEVC");
        let aus = annex_b_access_units(&data);
        assert!(aus.len() > 10, "capture has only {} AUs", aus.len());
        let count = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let last = Arc::new(std::sync::Mutex::new((0_u32, 0_u32)));
        let errors = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let count_cb = Arc::clone(&count);
        let last_cb = Arc::clone(&last);
        let errors_cb = Arc::clone(&errors);
        let decoder = Decoder::spawn(
            1200,
            2668,
            (500, 900),
            Arc::new(move |frame: Frame| {
                count_cb.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                *last_cb.lock().unwrap() = (frame.width, frame.height);
            }),
            Arc::new(move |message: String| errors_cb.lock().unwrap().push(message)),
        );
        let start = std::time::Instant::now();
        for au in &aus {
            assert!(decoder.send(Command::Feed(VideoAccessUnit {
                codec: VideoCodec::Hevc,
                pts_90khz: None,
                is_keyframe: true,
                annex_b: au.clone(),
            })));
        }
        drop(decoder);
        let elapsed = start.elapsed().as_secs_f64() * 1000.0;
        let decoded = count.load(std::sync::atomic::Ordering::Relaxed);
        let dims = *last.lock().unwrap();
        let errors = errors.lock().unwrap();
        println!(
            "decoder pipeline: {decoded} frames from {} AUs in {elapsed:.1} ms = {:.2} ms/frame (dims {dims:?}, errors {:?})",
            aus.len(),
            elapsed / decoded.max(1) as f64,
            *errors
        );
        assert!(errors.is_empty(), "decoder errors: {errors:?}");
        assert!(decoded > 0, "no frames decoded");
    }

    /// Exercise the Windows decoder even on machines where the optional
    /// encoder cannot be initialized. These synthetic Annex B keyframes are
    /// black above y=64 and white below it. Generated with ffmpeg:
    /// -f lavfi -i color=black:s=64x128:r=30,drawbox=0:64:64:64:white:fill
    /// -frames:v 2 -c:v libx264 -preset ultrafast -tune zerolatency
    /// -x264-params keyint=1:threads=1 -bsf:v filter_units=remove_types=6 -f h264
    #[test]
    fn decodes_h264_and_preserves_dark_and_light_regions() {
        // Alternate idr_pic_id so adjacent pictures have distinct boundaries.
        const KEYFRAMES: [&[u8]; 2] = [
            &[
                0, 0, 0, 1, 103, 66, 192, 10, 220, 65, 27, 1, 16, 0, 0, 3, 0, 16, 0, 0, 3, 3, 200,
                241, 34, 120, 0, 0, 0, 1, 104, 206, 15, 200, 0, 0, 1, 101, 136, 132, 58, 38, 40, 0,
                9, 2, 201, 201, 201, 215, 93, 117, 215, 93, 117, 215, 93, 117, 214, 40, 0, 10, 10,
                95, 125, 245, 215, 93, 117, 215, 93, 117, 215, 93, 120,
            ],
            &[
                0, 0, 0, 1, 103, 66, 192, 10, 220, 65, 27, 1, 16, 0, 0, 3, 0, 16, 0, 0, 3, 3, 200,
                241, 34, 120, 0, 0, 0, 1, 104, 206, 15, 200, 0, 0, 1, 101, 136, 130, 2, 168, 152,
                160, 0, 41, 239, 39, 39, 39, 93, 117, 215, 93, 117, 215, 93, 117, 215, 88, 160, 0,
                51, 165, 125, 247, 215, 93, 117, 215, 93, 117, 215, 93, 117, 224,
            ],
        ];
        let (tx, rx) = std::sync::mpsc::channel();
        let errors = tx.clone();
        let decoder = Decoder::spawn(
            64,
            128,
            (540, 1200),
            Arc::new(move |frame| tx.send(Ok(frame)).unwrap()),
            Arc::new(move |error| errors.send(Err(error)).unwrap()),
        );
        // Allow for MFT buffering. The worker may discard superseded frames.
        for index in 0..30 {
            if !decoder.send(Command::Feed(VideoAccessUnit {
                codec: VideoCodec::H264,
                pts_90khz: Some(index * 3000),
                is_keyframe: true,
                annex_b: KEYFRAMES[(index % 2) as usize].to_vec(),
            })) {
                break;
            }
        }
        // Drop now cancels queued work. Wait for real output before requesting shutdown.
        let first = rx
            .recv_timeout(Duration::from_secs(8))
            .expect("H.264 decoder did not produce output");
        drop(decoder);
        let mut frames = 0;
        for result in std::iter::once(first).chain(rx) {
            let frame = result.expect("H.264 decoder failed");
            assert_eq!((frame.width, frame.height), (64, 128));
            assert_eq!(frame.bgra.len(), 64 * 128 * 4);
            let rgb_at = |y: usize| {
                let offset = (64 * y + 32) * 4;
                &frame.bgra[offset..offset + 3]
            };
            assert!(
                rgb_at(32).iter().all(|&b| b < 16),
                "expected black upper half"
            );
            assert!(
                rgb_at(96).iter().all(|&b| b > 239),
                "expected white lower half"
            );
            frames += 1;
        }
        assert!(frames > 0, "Media Foundation returned no H.264 frames");
    }
}
