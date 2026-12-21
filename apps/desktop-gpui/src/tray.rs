//! Win32 notification-area icon for the GPUI shell.
//!
//! The tray owns a hidden message window on its own thread. Left click
//! raises the GPUI panel window, right click opens a small menu with an
//! exit entry that posts WM_CLOSE so the receiver winds down gracefully.

use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};

use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIM_ADD, NIM_DELETE, NIM_MODIFY,
    NOTIFY_ICON_DATA_FLAGS, NOTIFY_ICON_INFOTIP_FLAGS, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, BringWindowToTop, CW_USEDEFAULT, CallNextHookEx, CreatePopupMenu, CreateWindowExW,
    DefWindowProcW, DestroyMenu, DispatchMessageW, EnumWindows, FindWindowW, GA_PARENT,
    GetAncestor, GetClassNameW, GetClientRect, GetCursorPos, GetForegroundWindow, GetMessageW,
    GetWindowRect, GetWindowThreadProcessId, HICON, HWND_NOTOPMOST, HWND_TOPMOST, IMAGE_ICON,
    IsWindowVisible, LR_LOADFROMFILE, LoadImageW, MENU_ITEM_FLAGS, MSLLHOOKSTRUCT, PostMessageW,
    PostThreadMessageW, RegisterClassW, SPI_GETCLIENTAREAANIMATION, SPI_GETWORKAREA, SW_HIDE,
    SW_SHOW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW,
    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SetForegroundWindow, SetWindowPos, SetWindowsHookExW,
    ShowWindow, SystemParametersInfoW, TPM_BOTTOMALIGN, TPM_RETURNCMD, TPM_RIGHTALIGN,
    TRACK_POPUP_MENU_FLAGS, TrackPopupMenuEx, TranslateMessage, UnhookWindowsHookEx, WH_MOUSE_LL,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_CLOSE, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE,
    WM_QUIT, WM_RBUTTONUP, WNDCLASSW, WindowFromPoint,
};
use windows::core::{BOOL, PCWSTR, w};

/// Set when the tray menu asks the app to exit; the close interceptor then
/// lets the window go instead of hiding it.
pub static QUIT_REQUESTED: AtomicBool = AtomicBool::new(false);

/// Process id of the shell, captured at startup so the tray callback can
/// restrict its window search to this process.
static MAIN_PID: OnceLock<u32> = OnceLock::new();

/// Window handle of the panel, stored as an isize because HWND is !Send.
static PANEL_HWND: AtomicIsize = AtomicIsize::new(0);

/// Window title of the GPUI panel window.
const PANEL_TITLE: &str = "MiConnectLite";
/// Base message id for tray callback events.
const WM_TRAY_CALLBACK: u32 = WM_APP + 1;
/// Internal watcher hook used to exercise the shelf in diagnostics.
const WM_SHELF_SHOW: u32 = WM_APP + 2;
/// Ends a shelf preview the same way releasing a drag does.
const WM_SHELF_HIDE: u32 = WM_APP + 3;
/// Win32 power broadcast sent to top-level windows when the system suspends or wakes.
const WM_POWERBROADCAST: u32 = 0x0218;
/// System resumed from sleep/hibernation following user activity.
const PBT_APMRESUMESUSPEND: usize = 0x0007;
/// System resumed automatically from a low-power state.
const PBT_APMRESUMEAUTOMATIC: usize = 0x0012;
/// Menu command: show the panel.
const CMD_SHOW: usize = 1;
/// Menu command: open the floating quick-send drop shelf.
const CMD_SHELF: usize = 3;
/// Menu command: quit the app.
const CMD_QUIT: usize = 2;

/// Window title of the compact drag-and-drop send shelf.
pub const SHELF_TITLE: &str = "MiConnectLite 快传";

/// Whether the global file-drag hook may pop the floating quick-send shelf.
static DROP_SHELF_ENABLED: AtomicBool = AtomicBool::new(true);
/// A file drag is in progress: the poll loop should show the send shelf.
static SHELF_SHOW_REQUESTED: AtomicBool = AtomicBool::new(false);
/// The user released a drag that had shown the shelf.
static SHELF_RELEASE_REQUESTED: AtomicBool = AtomicBool::new(false);

/// Enables or disables the automatic drag-to-send floating shelf.
pub fn set_drop_shelf_enabled(enabled: bool) {
    DROP_SHELF_ENABLED.store(enabled, Ordering::SeqCst);
}

/// State of the left-button gesture followed by the global mouse hook.
#[derive(Default)]
struct DragTracker {
    /// The gesture began on a window that can start a file drag.
    armed: bool,
    /// The drag passed the threshold and already requested the shelf.
    triggered: bool,
    start_x: i32,
    start_y: i32,
}

impl DragTracker {
    fn button_down(&mut self, eligible: bool, x: i32, y: i32) {
        self.armed = eligible;
        self.triggered = false;
        self.start_x = x;
        self.start_y = y;
    }

    /// Returns true exactly once per gesture, when the pointer has moved far
    /// enough to be a drag instead of a click.
    fn mouse_move(&mut self, x: i32, y: i32) -> bool {
        if !self.armed || self.triggered {
            return false;
        }
        let dx = i64::from(x - self.start_x);
        let dy = i64::from(y - self.start_y);
        if dx * dx + dy * dy < 6 * 6 {
            return false;
        }
        self.triggered = true;
        true
    }

    /// Ends the gesture, returning whether it had shown the shelf.
    fn button_up(&mut self) -> bool {
        let released = self.armed && self.triggered;
        self.armed = false;
        self.triggered = false;
        released
    }
}

static DRAG_TRACKER: OnceLock<std::sync::Mutex<DragTracker>> = OnceLock::new();

fn drag_tracker() -> &'static std::sync::Mutex<DragTracker> {
    DRAG_TRACKER.get_or_init(|| std::sync::Mutex::new(DragTracker::default()))
}

/// Whether the window under a press belongs to Explorer or the desktop, the
/// sources a Windows file drag normally starts from.
///
/// Windows has no global "drag started" notification (macOS has the drag
/// pasteboard), so a low-level mouse hook watches gestures; this filter keeps
/// ordinary text/scrollbar drags in other apps from popping the shelf.
unsafe fn is_file_drag_source(hwnd: HWND) -> bool {
    let mut current = hwnd;
    for _ in 0..8 {
        if current.0.is_null() {
            break;
        }
        let mut class = [0_u16; 64];
        let len = unsafe { GetClassNameW(current, &mut class) };
        if len > 0 {
            let class = String::from_utf16_lossy(&class[..len as usize]);
            if matches!(
                class.as_str(),
                "CabinetWClass" | "ExploreWClass" | "Progman" | "WorkerW" | "SHELLDLL_DefView"
            ) {
                return true;
            }
        }
        let parent = unsafe { GetAncestor(current, GA_PARENT) };
        if parent == current || parent.0.is_null() {
            break;
        }
        current = parent;
    }
    false
}

/// Global low-level mouse hook: detects the start and release of a left-button
/// drag that began in Explorer or on the desktop. It never blocks input.
unsafe extern "system" fn mouse_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 && DROP_SHELF_ENABLED.load(Ordering::Relaxed) {
        let message = wparam.0 as u32;
        if matches!(message, WM_LBUTTONDOWN | WM_MOUSEMOVE | WM_LBUTTONUP) {
            let info = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
            match message {
                WM_LBUTTONDOWN => {
                    let start = unsafe { WindowFromPoint(info.pt) };
                    let eligible = !start.0.is_null() && unsafe { is_file_drag_source(start) };
                    let mut tracker = drag_tracker()
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    tracker.button_down(eligible, info.pt.x, info.pt.y);
                }
                WM_MOUSEMOVE => {
                    let triggered = {
                        let mut tracker = drag_tracker()
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        tracker.mouse_move(info.pt.x, info.pt.y)
                    };
                    if triggered {
                        SHELF_SHOW_REQUESTED.store(true, Ordering::SeqCst);
                    }
                }
                WM_LBUTTONUP => {
                    let released = {
                        let mut tracker = drag_tracker()
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        tracker.button_up()
                    };
                    if released {
                        SHELF_RELEASE_REQUESTED.store(true, Ordering::SeqCst);
                    }
                }
                _ => {}
            }
        }
    }
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

/// Consumes the show request produced by a detected file drag.
pub fn take_shelf_show_request() -> bool {
    SHELF_SHOW_REQUESTED.swap(false, Ordering::SeqCst)
}

/// Consumes the mouse-release request that ends a file drag.
pub fn take_shelf_release_request() -> bool {
    SHELF_RELEASE_REQUESTED.swap(false, Ordering::SeqCst)
}

/// Whether the tray menu asked for an exit.
#[must_use]
pub fn quit_requested() -> bool {
    QUIT_REQUESTED.load(Ordering::SeqCst)
}

/// Starts the tray icon thread.
pub fn start() -> Result<(), String> {
    bind_process_id();
    let icon_path = write_icon_file()?;
    std::thread::Builder::new()
        .name("mcl-tray".to_owned())
        .spawn(move || tray_thread(icon_path))
        .map_err(|error| format!("无法启动托盘线程：{error}"))?;
    Ok(())
}

/// Records this process id so `find_panel_hwnd` only matches our own window.
///
/// Called by `start`, and by the screenshot mode, which runs without a tray.
pub fn bind_process_id() {
    let _ = MAIN_PID.set(std::process::id());
}

/// The shelf window belonging to this process, if it has been created yet.
fn own_shelf_hwnd() -> Option<HWND> {
    let title = to_wide(SHELF_TITLE);
    let hwnd = unsafe { FindWindowW(PCWSTR::null(), PCWSTR(title.as_ptr())) }.ok()?;
    let mut pid = 0_u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    (pid == std::process::id() && !hwnd.0.is_null()).then_some(hwnd)
}

/// Whether the drag-and-drop shelf is currently on screen.
#[must_use]
pub fn is_shelf_window_visible() -> bool {
    own_shelf_hwnd().is_some_and(|hwnd| unsafe { IsWindowVisible(hwnd).as_bool() })
}

/// Whether the main panel is currently on screen.
#[must_use]
pub fn is_panel_window_visible() -> bool {
    find_panel_hwnd().is_some_and(|hwnd| unsafe { IsWindowVisible(hwnd).as_bool() })
}

/// Shows the send shelf above the tray icon without taking focus away from
/// the window the file is being dragged from.
pub fn show_shelf_window() {
    let Some(hwnd) = own_shelf_hwnd() else {
        return;
    };
    unsafe {
        // Position and size explicitly in physical pixels. `SetWindowPos`
        // takes the outer window rect, while GPUI lays the view out for the
        // client area; add the invisible DWM frame so the 360x158 DIP content
        // fits without clipping.
        let mut area = RECT::default();
        let _ = SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some((&mut area as *mut RECT).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        );
        let dpi = windows::Win32::UI::HiDpi::GetDpiForWindow(hwnd) as f32;
        let scale = if dpi > 0.0 { dpi / 96.0 } else { 1.0 };
        let width = (crate::drop_shelf::SHELF_W * scale).round() as i32;
        let height = (crate::drop_shelf::SHELF_H * scale).round() as i32;
        let mut outer = RECT::default();
        let mut client = RECT::default();
        let _ = GetWindowRect(hwnd, &mut outer);
        let _ = GetClientRect(hwnd, &mut client);
        let frame_w = ((outer.right - outer.left) - (client.right - client.left)).max(0);
        let frame_h = ((outer.bottom - outer.top) - (client.bottom - client.top)).max(0);
        let outer_width = width + frame_w;
        let outer_height = height + frame_h;
        // Anchor above the tray icon (the last tray click), bottom-right by
        // default. This is the same placement rule as the main panel.
        let margin = (8.0 * scale).round() as i32;
        let popup_gap = (12.0 * scale).round() as i32;
        let anchor_x = TRAY_ANCHOR_X.load(Ordering::SeqCst);
        let anchor_y = TRAY_ANCHOR_Y.load(Ordering::SeqCst);
        let (anchor_x, anchor_y) = if anchor_x == 0 && anchor_y == 0 {
            (
                area.right - outer_width / 2 - popup_gap,
                area.bottom - popup_gap,
            )
        } else {
            (anchor_x, anchor_y)
        };
        let mut x = anchor_x - outer_width / 2;
        let mut y = anchor_y - outer_height - popup_gap;
        if x < area.left + margin {
            x = area.left + margin;
        }
        if x + outer_width > area.right - margin {
            x = area.right - outer_width - margin;
        }
        if y < area.top + margin {
            y = area.top + margin;
        }
        if y + outer_height > area.bottom - margin {
            y = area.bottom - outer_height - margin;
        }
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            x,
            y,
            outer_width,
            outer_height,
            SWP_NOACTIVATE | SWP_SHOWWINDOW,
        );
    }
}

/// Resizes one of this process's GPUI windows to `content_width × content_height`
/// logical pixels while keeping it centred on its old position and clamped to
/// the monitor's work area. Used when a mirrored phone rotates between portrait
/// and landscape: the window must grow sideways, not become a small landscape
/// letterbox inside a tall portrait frame.
pub fn fit_own_window_content(
    window: &mut gpui::Window,
    content_width: f32,
    content_height: f32,
) -> bool {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
    };

    let hwnd = {
        let Ok(handle) = window.window_handle() else {
            return false;
        };
        let RawWindowHandle::Win32(raw) = handle.as_raw() else {
            return false;
        };
        HWND(raw.hwnd.get() as *mut core::ffi::c_void)
    };
    unsafe {
        let dpi = windows::Win32::UI::HiDpi::GetDpiForWindow(hwnd);
        let scale = if dpi > 0 {
            f64::from(dpi) / 96.0
        } else {
            f64::from(window.scale_factor())
        };
        let mut outer = RECT::default();
        let mut client = RECT::default();
        if GetWindowRect(hwnd, &mut outer).is_err() || GetClientRect(hwnd, &mut client).is_err() {
            return false;
        }
        let frame_w = ((outer.right - outer.left) - (client.right - client.left)).max(0);
        let frame_h = ((outer.bottom - outer.top) - (client.bottom - client.top)).max(0);
        let target_w =
            ((f64::from(content_width.max(1.0)) * scale).round() as i32).saturating_add(frame_w);
        let target_h =
            ((f64::from(content_height.max(1.0)) * scale).round() as i32).saturating_add(frame_h);

        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: u32::try_from(std::mem::size_of::<MONITORINFO>()).unwrap_or(0),
            ..Default::default()
        };
        let mut work = RECT::default();
        if !GetMonitorInfoW(monitor, &mut info).as_bool() {
            let _ = SystemParametersInfoW(
                SPI_GETWORKAREA,
                0,
                Some((&mut work as *mut RECT).cast()),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            );
        } else {
            work = info.rcWork;
        }

        let old_cx = (outer.left + outer.right) / 2;
        let old_cy = (outer.top + outer.bottom) / 2;
        let max_x = (work.right - target_w).max(work.left);
        let max_y = (work.bottom - target_h).max(work.top);
        let x = (old_cx - target_w / 2).clamp(work.left, max_x);
        let y = (old_cy - target_h / 2).clamp(work.top, max_y);
        // Move only here; let GPUI's own `Window::resize` change the size. A
        // synchronous SetWindowPos resize re-enters GPUI's renderer resize
        // from inside the effect cycle and left the swap chain/UI at a stale
        // size (white area after shrinking back from landscape). GPUI's resize
        // queues the native size change on its foreground executor, so the
        // renderer, input hitboxes and window bounds always agree.
        let moved = SetWindowPos(
            hwnd,
            None,
            x,
            y,
            0,
            0,
            SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOSIZE,
        )
        .is_ok();
        if !moved {
            return false;
        }
    }
    window.resize(gpui::size(
        gpui::px(content_width.max(1.0)),
        gpui::px(content_height.max(1.0)),
    ));
    true
}

/// Hides the send shelf; the window and its view stay alive for the next drag.
pub fn hide_shelf_window() {
    if let Some(hwnd) = own_shelf_hwnd() {
        unsafe {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
    }
}

/// Tray thread body: register the class, add the icon, pump messages.
fn tray_thread(icon_path: PathBuf) {
    eprintln!("[tray] 线程已启动");
    unsafe {
        let class_name = w!("MclTrayHost");
        let hinstance = HINSTANCE(GetModuleHandleW(None).expect("GetModuleHandleW failed").0);
        let wc = WNDCLASSW {
            lpfnWndProc: Some(tray_wndproc),
            lpszClassName: class_name,
            hInstance: hinstance,
            ..Default::default()
        };
        RegisterClassW(&wc);
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class_name,
            w!("MclTrayHost"),
            WINDOW_STYLE(0),
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            0,
            0,
            None,
            None,
            Some(hinstance),
            None,
        )
        .expect("CreateWindowExW for tray host");

        let hicon = LoadImageW(
            None,
            PCWSTR(to_wide(&icon_path.to_string_lossy()).as_ptr()),
            IMAGE_ICON,
            32,
            32,
            LR_LOADFROMFILE,
        )
        .unwrap_or_default();

        let mut tips = [0_u16; 128];
        for (slot, unit) in tips.iter_mut().zip("MiConnectLite".encode_utf16()) {
            *slot = unit;
        }
        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 1,
            uFlags: NOTIFY_ICON_DATA_FLAGS(NIF_MESSAGE.0 | NIF_ICON.0 | NIF_TIP.0),
            uCallbackMessage: WM_TRAY_CALLBACK,
            hIcon: HICON(hicon.0),
            szTip: tips,
            ..Default::default()
        };
        let added = Shell_NotifyIconW(NIM_ADD, &nid);
        eprintln!("[tray] Shell_NotifyIconW = {:?}", added);
        if !added.as_bool() {
            eprintln!("<- 托盘图标注册失败");
            return;
        }
        eprintln!("[tray] 图标已注册");
        mc_clipboard::pasteboard::WindowsPasteboard::set_replay_owner_filter(|raw| {
            crate::explorer::window_process(HWND(raw as _)).is_some_and(|(_, path)| {
                path.file_name()
                    .is_some_and(|name| name.eq_ignore_ascii_case("oink.exe"))
            })
        });
        mc_clipboard::pasteboard::WindowsPasteboard::set_owner_window(hwnd.0 as isize);
        TRAY_HWND.store(hwnd.0 as isize, std::sync::atomic::Ordering::SeqCst);

        // The tray thread owns a message loop, which a low-level mouse hook
        // needs. The hook only records drag state and never swallows input.
        let mouse_hook = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook), Some(hinstance), 0).ok();
        if mouse_hook.is_none() {
            eprintln!("<- 全局拖拽监测不可用");
        }

        let mut msg = Default::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        mc_clipboard::pasteboard::WindowsPasteboard::set_owner_window(0);
        if let Some(hook) = mouse_hook {
            let _ = UnhookWindowsHookEx(hook);
        }
        nid.uFlags = NOTIFY_ICON_DATA_FLAGS(NIF_MESSAGE.0);
        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
    }
}

/// The tray host window procedure.
unsafe extern "system" fn tray_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == windows::Win32::UI::WindowsAndMessaging::WM_COPYDATA {
        // SAFETY: called synchronously inside the tray window procedure.
        return LRESULT(unsafe { crate::explorer::receive(lparam) });
    }
    if msg == WM_SHELF_SHOW {
        SHELF_SHOW_REQUESTED.store(true, Ordering::SeqCst);
        return LRESULT(0);
    }
    if msg == WM_SHELF_HIDE {
        SHELF_RELEASE_REQUESTED.store(true, Ordering::SeqCst);
        return LRESULT(0);
    }
    if msg == WM_POWERBROADCAST && matches!(wparam.0, PBT_APMRESUMESUSPEND | PBT_APMRESUMEAUTOMATIC)
    {
        WAKE_REQUESTED.store(true, Ordering::SeqCst);
        return LRESULT(1);
    }
    if msg == WM_TRAY_CALLBACK {
        match (lparam.0 & 0xFFFF) as u32 {
            WM_LBUTTONUP => {
                eprintln!("[tray] 左键消息到达");
                toggle_panel();
            }
            WM_RBUTTONUP => unsafe { show_menu(hwnd) },
            _ => {}
        }
        return LRESULT(0);
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// Requests the gpui main loop to reveal the panel.
///
/// The poll loop positions the window first and only then shows it, so the
/// panel never paints a frame at its creation position before moving, and
/// the view plays its open animation on that first visible frame.
pub(crate) fn show_panel() {
    SHOW_REQUESTED.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// Consumes a pending show request (polled from the gpui main loop).
pub fn take_show_request() -> bool {
    SHOW_REQUESTED.swap(false, std::sync::atomic::Ordering::SeqCst)
}

static SHOW_REQUESTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Requests the gpui main loop to dismiss the panel with its close
/// animation. The tray thread cannot hide the window directly: the fade has
/// to be rendered first, and only then is the Win32 window hidden.
pub(crate) fn request_hide() {
    HIDE_REQUESTED.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// Consumes a pending hide request (polled from the gpui main loop).
pub fn take_hide_request() -> bool {
    HIDE_REQUESTED.swap(false, std::sync::atomic::Ordering::SeqCst)
}

static HIDE_REQUESTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Consumes a pending system-wake notification delivered via `WM_POWERBROADCAST`.
pub fn take_wake_request() -> bool {
    WAKE_REQUESTED.swap(false, Ordering::SeqCst)
}

static WAKE_REQUESTED: AtomicBool = AtomicBool::new(false);

/// Whether Windows has visual animations enabled (Settings → Accessibility →
/// Visual effects). Off means the user asked for no motion, so the panel
/// shows and hides instantly instead.
#[must_use]
pub fn animations_enabled() -> bool {
    let mut enabled = BOOL(0);
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some((&mut enabled as *mut BOOL).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    ok.is_ok() && enabled.as_bool()
}

/// Screen coordinates of the last tray click (the tray icon position).
static CLICK_X: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);
static CLICK_Y: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);
/// Last tray click position kept as the anchor for the send shelf.
static TRAY_ANCHOR_X: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);
static TRAY_ANCHOR_Y: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

/// Consumes the last tray-click position (physical pixels).
#[must_use]
pub fn take_click_point() -> Option<(i32, i32)> {
    let x = CLICK_X.swap(0, Ordering::SeqCst);
    let y = CLICK_Y.swap(0, Ordering::SeqCst);
    if x == 0 && y == 0 { None } else { Some((x, y)) }
}

/// Tray host window, stored once the icon is registered so other threads can
/// raise balloon notifications through it.
static TRAY_HWND: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

/// Action requested when the user clicks a synced phone notification toast.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToastActivation {
    /// Target phone short DID when known.
    pub peer_did: String,
    /// Target phone socket address (`ip:port`) when known.
    pub peer_addr: String,
    /// Source Android package name (e.g. `com.tencent.mm`).
    pub package_name: String,
    /// Human-readable app name (e.g. `微信`).
    pub app_name: String,
}

static TOAST_ACTIVATIONS: OnceLock<std::sync::Mutex<Vec<ToastActivation>>> = OnceLock::new();

fn toast_activations() -> &'static std::sync::Mutex<Vec<ToastActivation>> {
    TOAST_ACTIVATIONS.get_or_init(|| std::sync::Mutex::new(Vec::new()))
}

/// Drains any pending phone-notification toast clicks.
#[must_use]
pub fn take_toast_activations() -> Vec<ToastActivation> {
    toast_activations()
        .lock()
        .map(|mut q| std::mem::take(&mut *q))
        .unwrap_or_default()
}

/// Windows toast notification permission state reported by `ToastNotifier::Setting`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotificationPermission {
    /// Notifications are enabled and allowed to show banners.
    Enabled,
    /// Disabled specifically for MiConnectLite in Windows Settings.
    DisabledForApp,
    /// Disabled globally by the user (or Focus Assist / Do Not Disturb).
    DisabledForUser,
    /// Blocked by enterprise Group Policy.
    DisabledByPolicy,
    /// Could not query WinRT toast notifier (e.g. headless test or missing AUMID).
    Unknown,
}

impl NotificationPermission {
    /// Human-readable warning text when notifications cannot pop banners, or `None` when OK.
    #[must_use]
    pub const fn warning(self) -> Option<&'static str> {
        match self {
            Self::Enabled | Self::Unknown => None,
            Self::DisabledForApp => Some("Windows 设置中已关闭 MiConnectLite 的通知横幅权限"),
            Self::DisabledForUser => Some("系统全局通知已关闭，无法弹出通知横幅"),
            Self::DisabledByPolicy => Some("系统组策略已禁用应用通知横幅"),
        }
    }
}

/// Queries Windows' `ToastNotifier.Setting` to detect disabled toast permissions.
#[must_use]
pub fn check_notification_permission() -> NotificationPermission {
    use windows::UI::Notifications::{NotificationSetting, ToastNotificationManager};
    use windows::core::HSTRING;

    let Ok(notifier) = ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(
        crate::APP_USER_MODEL_ID,
    )) else {
        return NotificationPermission::Unknown;
    };
    match notifier.Setting() {
        Ok(NotificationSetting::Enabled) => NotificationPermission::Enabled,
        Ok(NotificationSetting::DisabledForApplication) => NotificationPermission::DisabledForApp,
        Ok(NotificationSetting::DisabledForUser) => NotificationPermission::DisabledForUser,
        Ok(NotificationSetting::DisabledByGroupPolicy) => NotificationPermission::DisabledByPolicy,
        _ => NotificationPermission::Unknown,
    }
}

/// Registers this unpackaged app's AUMID under the current user.
///
/// Windows silently drops WinRT toasts from an unpackaged desktop app that has
/// only called `SetCurrentProcessExplicitAppUserModelID` but never registered
/// the AUMID (`HKCU\Software\Classes\AppUserModelId\<id>`); the toast call can
/// even return success. The registration also gives the app its name/icon
/// under Settings → Notifications.
pub fn register_app_identity() {
    use windows::Win32::Foundation::WIN32_ERROR;
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ, RegCloseKey,
        RegCreateKeyExW, RegSetValueExW,
    };
    use windows::core::{HSTRING, PCWSTR, w};

    unsafe {
        let subkey = HSTRING::from(format!(
            "Software\\Classes\\AppUserModelId\\{}",
            crate::APP_USER_MODEL_ID
        ));
        let mut key = HKEY::default();
        let status = RegCreateKeyExW(
            HKEY_CURRENT_USER,
            &subkey,
            None,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut key,
            None,
        );
        if status != WIN32_ERROR(0) {
            return;
        }
        let write = |name: PCWSTR, value: &str| {
            let mut data: Vec<u8> = value.encode_utf16().flat_map(u16::to_le_bytes).collect();
            data.extend_from_slice(&[0, 0]);
            let _ = RegSetValueExW(key, name, None, REG_SZ, Some(&data));
        };
        write(w!("DisplayName"), "MiConnectLite");
        if let Ok(exe) = std::env::current_exe() {
            write(w!("IconUri"), &exe.to_string_lossy());
        }
        write(w!("IconBackgroundColor"), "FF0078D4");
        let _ = RegCloseKey(key);
    }
}

/// Shows a Windows 11 toast notification for an arriving file.
///
/// Uses the WinRT toast API rather than the legacy `NIF_INFO` balloon: the
/// balloon is silently swallowed into the notification centre on Windows 11,
/// while a WinRT toast pops immediately. Requires an `AppUserModelID` on the
/// process (set in `main`), otherwise Windows drops the toast.
pub fn notify(title: &str, body: &str) {
    notify_with_activation(title, body, None);
}

/// Shows a Windows 11 toast notification that opens a phone app window when clicked.
pub fn notify_phone_app(title: &str, body: &str, activation: Option<ToastActivation>) {
    notify_with_activation(title, body, activation);
}

fn notify_with_activation(title: &str, body: &str, activation: Option<ToastActivation>) {
    use windows::Data::Xml::Dom::XmlDocument;
    use windows::Foundation::TypedEventHandler;
    use windows::UI::Notifications::{ToastNotification, ToastNotificationManager};
    use windows::core::{HSTRING, IInspectable};

    let xml = format!(
        "<toast><visual><binding template=\"ToastGeneric\">\
         <text>{}</text><text>{}</text></binding></visual></toast>",
        escape_xml(title),
        escape_xml(body)
    );
    let xml = xml.replace("\\\n", "").replace("  ", "");

    let result = (|| -> windows::core::Result<()> {
        let doc = XmlDocument::new()?;
        doc.LoadXml(&HSTRING::from(xml.as_str()))?;
        let toast = ToastNotification::CreateToastNotification(&doc)?;
        if let Some(target) = activation {
            let handler =
                TypedEventHandler::<ToastNotification, IInspectable>::new(move |_sender, _args| {
                    if let Ok(mut queue) = toast_activations().lock() {
                        queue.push(target.clone());
                    }
                    Ok(())
                });
            let _ = toast.Activated(&handler);
        }
        let notifier = ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(
            crate::APP_USER_MODEL_ID,
        ))?;
        notifier.Show(&toast)?;
        Ok(())
    })();
    if result.is_err() {
        // Fall back to the tray balloon so the user still gets *something*.
        notify_balloon(title, body);
    }
}

/// Escapes the five XML entities so a filename cannot break the toast payload.
fn escape_xml(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// Legacy `NIF_INFO` balloon, used only if the WinRT toast path fails.
fn notify_balloon(title: &str, body: &str) {
    let raw = TRAY_HWND.load(std::sync::atomic::Ordering::SeqCst);
    if raw == 0 {
        return;
    }
    let hwnd = HWND(raw as *mut core::ffi::c_void);
    let mut nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        uFlags: NOTIFY_ICON_DATA_FLAGS(NIF_INFO.0),
        ..Default::default()
    };
    for (slot, unit) in nid.szInfo.iter_mut().zip(body.encode_utf16()) {
        *slot = unit;
    }
    for (slot, unit) in nid.szInfoTitle.iter_mut().zip(title.encode_utf16()) {
        *slot = unit;
    }
    nid.dwInfoFlags = NOTIFY_ICON_INFOTIP_FLAGS(NIIF_INFO.0);
    unsafe {
        let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
}

/// Left click toggles: visible panels hide, hidden ones show.
///
/// The click point is captured because the panel is anchored to the tray
/// icon: the window centres horizontally on it and sits just above.
fn toggle_panel() {
    let mut point = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut point);
    }
    CLICK_X.store(point.x, Ordering::SeqCst);
    CLICK_Y.store(point.y, Ordering::SeqCst);
    TRAY_ANCHOR_X.store(point.x, Ordering::SeqCst);
    TRAY_ANCHOR_Y.store(point.y, Ordering::SeqCst);
    let Some(hwnd) = find_panel_hwnd() else {
        eprintln!("[tray] toggle: find_panel_hwnd = None");
        return;
    };
    unsafe {
        if IsWindowVisible(hwnd).as_bool() {
            // Not hidden here: the view fades out first, then hides itself.
            request_hide();
            eprintln!("[tray] toggle: hide requested");
        } else {
            eprintln!("[tray] toggle: requesting show");
            show_panel();
        }
    }
}

/// Hides the panel window (used by the close interceptor).
pub fn hide_panel() {
    if let Some(hwnd) = find_panel_hwnd() {
        unsafe {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
    }
}

/// Restores foreground focus to the still-visible main panel after a file
/// drag that started while it was open ends.
pub fn activate_panel_window() {
    if let Some(hwnd) = find_panel_hwnd() {
        unsafe {
            let _ = BringWindowToTop(hwnd);
            let _ = SetForegroundWindow(hwnd);
            if GetForegroundWindow() == hwnd {
                return;
            }
            // SetForegroundWindow alone can be denied after a cross-process
            // OLE drag: the foreground window belongs to Explorer. Fall back to
            // attaching to its input queue briefly so focus can return.
            let foreground = GetForegroundWindow();
            let mut foreground_pid = 0_u32;
            let foreground_thread = GetWindowThreadProcessId(foreground, Some(&mut foreground_pid));
            let current_thread = GetCurrentThreadId();
            let attached = foreground_thread != 0
                && foreground_thread != current_thread
                && AttachThreadInput(current_thread, foreground_thread, true).as_bool();
            let _ = BringWindowToTop(hwnd);
            let _ = SetForegroundWindow(hwnd);
            if attached {
                let _ = AttachThreadInput(current_thread, foreground_thread, false);
            }
        }
    }
}

/// Windows can inherit SW_HIDE from a background launcher for the first
/// top-level window. Show only the picker, without moving its centred bounds.
pub fn reveal_recipient(window: &gpui::Window) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    if let Ok(handle) = HasWindowHandle::window_handle(window)
        && let RawWindowHandle::Win32(raw) = handle.as_raw()
    {
        let hwnd = HWND(raw.hwnd.get() as *mut core::ffi::c_void);
        // SAFETY: the window and its borrowed native handle are live for this call.
        unsafe {
            if !IsWindowVisible(hwnd).as_bool() {
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_SHOWWINDOW,
                );
            }
            let _ = SetForegroundWindow(hwnd);
        }
    }
    window.activate_window();
}

/// GPUI's Windows display ID is the HMONITOR of the corresponding screen.
pub fn pointer_display() -> Option<gpui::DisplayId> {
    use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromPoint};
    let mut point = POINT::default();
    // SAFETY: GetCursorPos writes to a local POINT, MonitorFromPoint borrows no memory.
    unsafe {
        GetCursorPos(&mut point).ok()?;
        let monitor = MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST);
        (!monitor.0.is_null()).then(|| gpui::DisplayId::new(monitor.0 as u64))
    }
}

/// Resting position of the panel in DIPs: bottom-right of the primary work
/// area, leaving a small margin so it sits just above the tray.
///
/// Uses the work area rather than the full display bounds so the panel never
/// hides behind the taskbar, and the system DPI so the result is in the same
/// logical coordinate space the window is created in.
#[must_use]
pub fn panel_geometry_dips() -> Option<(f32, f32, f32)> {
    unsafe {
        let mut area = RECT::default();
        let ok = SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some((&mut area as *mut RECT).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        );
        if !ok.is_ok() {
            return None;
        }
        let dpi = windows::Win32::UI::HiDpi::GetDpiForSystem() as f32;
        let scale = if dpi > 0.0 { dpi / 96.0 } else { 1.0 };
        let width = crate::ui::PANEL_W * scale;
        let panel_h = crate::ui::panel_height((area.bottom - area.top) as f32 / scale);
        let height = panel_h * scale;
        let x = (area.right as f32 - width - 12.0) / scale;
        let y = (area.bottom as f32 - height - 12.0) / scale;
        Some((x, y, panel_h))
    }
}

/// Resting position of the send shelf: centred near the top of the primary
/// work area, in DIPs (the same coordinate space as `WindowOptions` bounds).
#[must_use]
pub fn shelf_origin_dips() -> Option<(f32, f32)> {
    unsafe {
        let mut area = RECT::default();
        let ok = SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some((&mut area as *mut RECT).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        );
        if !ok.is_ok() {
            return None;
        }
        let dpi = windows::Win32::UI::HiDpi::GetDpiForSystem() as f32;
        let scale = if dpi > 0.0 { dpi / 96.0 } else { 1.0 };
        let width = crate::drop_shelf::SHELF_W * scale;
        let x = (area.left + area.right) as f32 / 2.0 - width / 2.0;
        let y = area.top as f32 + 10.0 * scale;
        Some((x / scale, y / scale))
    }
}

/// Positions the panel just above the tray click point, centred on it
/// horizontally, and resets it to the available design size at the
/// window DPI — undoing any Aero Snap maximize or manual resize that
/// happened while dragging the titlebar.
///
/// When `cursor` is `None` (no click recorded, e.g. first show), the panel
/// falls back to the bottom-right corner of the primary work area.
pub fn position_panel_near(cursor: Option<(i32, i32)>) {
    let Some(hwnd) = find_panel_hwnd() else {
        return;
    };
    unsafe {
        let mut area = RECT::default();
        let ok = SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some((&mut area as *mut RECT).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        );
        if !ok.is_ok() {
            eprintln!("[pos] SystemParametersInfoW failed");
            return;
        }
        let dpi = windows::Win32::UI::HiDpi::GetDpiForWindow(hwnd) as f32;
        let scale = if dpi > 0.0 { dpi / 96.0 } else { 1.0 };
        let width = (crate::ui::PANEL_W * scale) as i32;
        let height = (crate::ui::panel_height((area.bottom - area.top) as f32 / scale) * scale)
            .round() as i32;

        // Anchor: above the click point, centred on it; fall back to the
        // bottom-right corner when there is no click to anchor to.
        let (anchor_x, anchor_y) =
            cursor.unwrap_or((area.right - width / 2 - 12, area.bottom - 12));
        let mut x = anchor_x - width / 2;
        let mut y = anchor_y - height - 12;

        // Clamp inside the work area so the panel never hangs off-screen.
        if x < area.left + 8 {
            x = area.left + 8;
        }
        if x + width > area.right - 8 {
            x = area.right - width - 8;
        }
        if y < area.top + 8 {
            y = area.top + 8;
        }
        if y + height > area.bottom - 8 {
            y = area.bottom - height - 8;
        }
        eprintln!(
            "[pos] near ({}, {}) -> {},{} {}x{}",
            anchor_x, anchor_y, x, y, width, height
        );
        let moved = SetWindowPos(
            hwnd,
            Some(windows::Win32::UI::WindowsAndMessaging::HWND_TOP),
            x,
            y,
            width,
            height,
            windows::Win32::UI::WindowsAndMessaging::SWP_NOZORDER,
        );
        eprintln!("[pos] SetWindowPos = {}", moved.is_ok());
    }
}

/// Opens the native folder picker and returns the chosen directory.
///
/// Backed by `rfd` (native IFileDialog on Windows). The dialog is modal, so
/// call this off the gpui main thread; rfd brings up its own STA apartment on
/// the calling thread — do NOT pre-initialise COM as MTA here, or its
/// `CoInitializeEx(APARTMENTTHREADED)` fails with RPC_E_CHANGED_MODE and the
/// picker silently returns None.
#[must_use]
pub fn pick_folder(title: &str) -> Option<std::path::PathBuf> {
    rfd::FileDialog::new().set_title(title).pick_folder()
}

/// Opens the native multi-file picker and returns the chosen files.
///
/// Empty when the user cancels. Same threading rule as [`pick_folder`]:
/// call it off the gpui main thread.
#[must_use]
pub fn pick_files(title: &str) -> Option<Vec<std::path::PathBuf>> {
    rfd::FileDialog::new().set_title(title).pick_files()
}

/// Opens the native multi-folder picker and returns the chosen directories.
#[must_use]
pub fn pick_folders(title: &str) -> Option<Vec<std::path::PathBuf>> {
    rfd::FileDialog::new().set_title(title).pick_folders()
}

/// Opens Windows Explorer with `path` selected, falling back to opening `fallback_dir`
/// if the exact file no longer exists on disk.
pub fn reveal_in_explorer(path: &std::path::Path, fallback_dir: &std::path::Path) {
    if path.exists() {
        let arg = format!("/select,{}", path.display());
        let _ = std::process::Command::new("explorer").arg(arg).spawn();
    } else {
        let _ = std::fs::create_dir_all(fallback_dir);
        let _ = std::process::Command::new("explorer")
            .arg(fallback_dir)
            .spawn();
    }
}

/// Toggles always-on-top (`HWND_TOPMOST` / `HWND_NOTOPMOST`) on one of this
/// process's top-level windows matched by exact title.
pub fn set_window_topmost_by_title(title: &str, topmost: bool) -> bool {
    let wide = to_wide(title);
    let Ok(hwnd) = (unsafe { FindWindowW(PCWSTR::null(), PCWSTR(wide.as_ptr())) }) else {
        return false;
    };
    if hwnd.0.is_null() {
        return false;
    }
    let mut pid = 0_u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    if pid != std::process::id() {
        return false;
    }
    let insert_after = if topmost {
        HWND_TOPMOST
    } else {
        HWND_NOTOPMOST
    };
    unsafe {
        SetWindowPos(
            hwnd,
            Some(insert_after),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        )
        .is_ok()
    }
}

/// Right-click menu at the cursor.
unsafe fn show_menu(tray_hwnd: HWND) {
    unsafe {
        let menu = CreatePopupMenu().unwrap_or_default();
        if menu.is_invalid() {
            return;
        }
        let _ = AppendMenuW(menu, MENU_ITEM_FLAGS(0), CMD_SHOW, w!("显示面板"));
        let _ = AppendMenuW(menu, MENU_ITEM_FLAGS(0), CMD_SHELF, w!("打开快传小窗"));
        let _ = AppendMenuW(menu, MENU_ITEM_FLAGS(0), CMD_QUIT, w!("退出"));

        let mut point = POINT::default();
        let _ = GetCursorPos(&mut point);
        let _ = SetForegroundWindow(tray_hwnd);
        let flags = TRACK_POPUP_MENU_FLAGS(TPM_RETURNCMD.0 | TPM_BOTTOMALIGN.0 | TPM_RIGHTALIGN.0);
        let chosen = TrackPopupMenuEx(menu, flags.0, point.x, point.y, tray_hwnd, None);
        let _ = DestroyMenu(menu);

        match if chosen.as_bool() { chosen.0 } else { 0 } as usize {
            CMD_SHOW => show_panel(),
            CMD_SHELF => {
                SHELF_SHOW_REQUESTED.store(true, Ordering::SeqCst);
            }
            CMD_QUIT => {
                crate::QUITTING.store(true, Ordering::SeqCst);
                QUIT_REQUESTED.store(true, Ordering::SeqCst);
                if let Some(hwnd) = find_panel_hwnd() {
                    let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
                let tid = find_panel_thread();
                if let Some(tid) = tid {
                    let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
                }
            }
            _ => {}
        }
    }
}

/// The GPUI panel window handle, if it exists right now.
///
/// Re-enumerates on every call so a recreated window is always found.
#[must_use]
pub fn find_panel_hwnd() -> Option<HWND> {
    PANEL_HWND.store(0, Ordering::SeqCst);
    unsafe {
        let _ = EnumWindows(Some(enumerate_panel), LPARAM(0));
    }
    let ptr = PANEL_HWND.load(Ordering::SeqCst);
    if ptr == 0 {
        None
    } else {
        Some(HWND(ptr as *mut core::ffi::c_void))
    }
}

/// The thread id that owns the panel window (the GPUI main thread).
fn find_panel_thread() -> Option<u32> {
    find_panel_hwnd().map(|hwnd| unsafe { GetWindowThreadProcessId(hwnd, None) })
}

/// Second-instance path: ask the *resident* instance to open its panel.
///
/// The show request is a static in this process, so a second launch must not
/// flip it here — nothing would ever see it. The resident tray host window is
/// found across processes and handed the same message a left click produces,
/// so the panel is positioned for the click and plays its open animation.
pub fn show_resident_panel() {
    unsafe {
        let _ = EnumWindows(Some(enumerate_tray_host), LPARAM(0));
    }
}

/// EnumWindows callback: the tray host of another process.
unsafe extern "system" fn enumerate_tray_host(hwnd: HWND, _lparam: LPARAM) -> BOOL {
    let mut pid = 0_u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    if pid == std::process::id() {
        return BOOL(1);
    }
    let mut class = [0_u16; 64];
    let class_len =
        unsafe { windows::Win32::UI::WindowsAndMessaging::GetClassNameW(hwnd, &mut class) };
    if String::from_utf16_lossy(&class[..class_len.max(0) as usize]) != "MclTrayHost" {
        return BOOL(1);
    }
    // WM_TRAY_CALLBACK carrying WM_LBUTTONUP: exactly what a left click does.
    unsafe {
        let _ = PostMessageW(Some(hwnd), WM_TRAY_CALLBACK, WPARAM(0), LPARAM(0x0202));
    }
    BOOL(0)
}

/// Second-instance path: search all processes for the panel and raise it.
pub fn show_panel_via_existing() {
    SHOW_ANY.store(true, Ordering::SeqCst);
    unsafe {
        let _ = EnumWindows(Some(enumerate_panel), LPARAM(0));
    }
    SHOW_ANY.store(false, Ordering::SeqCst);
}

static SHOW_ANY: AtomicBool = AtomicBool::new(false);

/// EnumWindows callback: match panel class + title (+ this process unless
/// scanning for a second-instance raise).
unsafe extern "system" fn enumerate_panel(hwnd: HWND, _lparam: LPARAM) -> BOOL {
    let mut pid = 0_u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    if !SHOW_ANY.load(Ordering::SeqCst) {
        let Some(target) = MAIN_PID.get() else {
            return BOOL(1);
        };
        if pid != *target {
            return BOOL(1);
        }
    }
    // Do not match the Win32 window class: that internal name belongs to the
    // UI framework and can change between versions. The title is ours and the
    // PID check above keeps the match unique to this app.
    let mut title = [0_u16; 128];
    let title_len =
        unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowTextW(hwnd, &mut title) };
    let title = String::from_utf16_lossy(&title[..title_len.max(0) as usize]);
    if title != PANEL_TITLE {
        return BOOL(1);
    }
    let mut rect = RECT::default();
    unsafe {
        let _ = GetWindowRect(hwnd, &mut rect);
    }
    if (rect.right - rect.left) < 100 {
        return BOOL(1);
    }
    if SHOW_ANY.load(Ordering::SeqCst) {
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
        }
    } else {
        PANEL_HWND.store(hwnd.0 as isize, Ordering::SeqCst);
    }
    BOOL(0)
}

/// Writes the embedded icon to the settings directory for LoadImage.
fn write_icon_file() -> Result<PathBuf, String> {
    const ICON: &[u8] = include_bytes!("../assets/icon.ico");
    let base = std::env::var_os("APPDATA").map_or_else(|| PathBuf::from("."), PathBuf::from);
    let dir = base.join("MiConnectLite");
    std::fs::create_dir_all(&dir).map_err(|error| format!("无法创建数据目录：{error}"))?;
    let path = dir.join("icon.ico");
    std::fs::write(&path, ICON).map_err(|error| format!("无法写入图标：{error}"))?;
    Ok(path)
}

/// UTF-16 helper for Win32 string parameters.
fn to_wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::DragTracker;

    #[test]
    fn drag_requires_threshold_and_fires_once() {
        let mut tracker = DragTracker::default();
        tracker.button_down(true, 100, 100);
        assert!(
            !tracker.mouse_move(103, 103),
            "a tiny jitter is still a click"
        );
        assert!(tracker.mouse_move(106, 100));
        assert!(
            !tracker.mouse_move(140, 140),
            "the shelf is shown only once"
        );
        assert!(
            tracker.button_up(),
            "the release ends a drag that showed the shelf"
        );
    }

    #[test]
    fn clicks_and_other_sources_never_trigger_the_shelf() {
        let mut tracker = DragTracker::default();
        tracker.button_down(true, 100, 100);
        assert!(!tracker.mouse_move(102, 101));
        assert!(!tracker.button_up());

        tracker.button_down(false, 100, 100);
        assert!(!tracker.mouse_move(200, 200));
        assert!(!tracker.button_up());
    }
}
