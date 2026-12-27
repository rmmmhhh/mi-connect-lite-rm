//! Off-screen screenshot mode: `MiConnectLite --screenshot <dir>`.
//!
//! Renders the real panel for the README without ever putting a window on
//! screen or taking focus: the panel is created hidden, parked outside the
//! virtual screen, shown with `SW_SHOWNA` (no activation), staged with a demo
//! scene tab by tab and captured with `PrintWindow(PW_RENDERFULLCONTENT)`.
//! Safe to run while a game is in the foreground and while the resident
//! instance is running: the single-instance check and the tray are skipped
//! and the receiver stays disabled.
//!
//! Scheduling goes through the poller (60ms tick) like the tray requests do:
//! the capture thread only flips atomics, the view stages itself on the main
//! thread, and the thread captures once the flyout motion has settled.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::time::Duration;

use crate::tray;
use crate::ui::PANEL_W;

/// Tab to stage next (`u8::MAX` = none).
static NEXT_TAB: AtomicU8 = AtomicU8::new(u8::MAX);
/// Set once every tab has been captured; the poller hides and quits then.
static FINISHED: AtomicBool = AtomicBool::new(false);

/// Output file stem per tab, in tab order.
const NAMES: [&str; 9] = [
    "share",
    "clipboard",
    "account",
    "settings",
    "notification-apps",
    "account-dark",
    "notifications",
    "notification-settings",
    "send-to",
];

/// The tab the capture thread wants staged next, if any.
pub fn take_tab_request() -> Option<u8> {
    let tab = NEXT_TAB.swap(u8::MAX, Ordering::SeqCst);
    (tab != u8::MAX).then_some(tab)
}

/// Whether the capture thread is done and the panel should hide and quit.
#[must_use]
pub fn finished() -> bool {
    FINISHED.load(Ordering::SeqCst)
}

/// Whether `args` select screenshot mode; returns the output directory.
#[must_use]
pub fn parse_args(args: impl IntoIterator<Item = String>) -> Option<PathBuf> {
    let mut args = args.into_iter().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--screenshot" {
            return args.next().map(PathBuf::from);
        }
    }
    None
}

/// Runs the capture sequence on a new thread and returns immediately.
pub fn spawn(dir: PathBuf) {
    std::thread::Builder::new()
        .name("mcl-screenshot".to_owned())
        .spawn(move || capture_all(dir))
        .expect("spawn the screenshot thread");
}

fn capture_all(dir: PathBuf) {
    let _ = std::fs::create_dir_all(&dir);
    // The window exists before the app callback returns, but allow gpui a
    // moment to finish creating it.
    let mut hwnd = None;
    for _ in 0..100 {
        if let Some(found) = tray::find_panel_hwnd() {
            hwnd = Some(found);
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let Some(hwnd) = hwnd else {
        eprintln!("<- screenshot: panel window not found");
        std::process::exit(2);
    };
    unsafe {
        park_off_screen(hwnd);
        let _ = show(hwnd, true);
    }
    for (index, name) in NAMES.iter().enumerate() {
        NEXT_TAB.store(index as u8, Ordering::SeqCst);
        // Flyout motion (200ms) plus the page fade (180ms), with margin.
        std::thread::sleep(Duration::from_millis(900));
        let path = dir.join(format!("windows-{name}.png"));
        match capture(hwnd, &path) {
            Ok(size) => eprintln!("<= screenshot {} ({size:?})", path.display()),
            Err(error) => eprintln!("<- screenshot {} failed: {error}", path.display()),
        }
    }
    FINISHED.store(true, Ordering::SeqCst);
}

/// Moves the window left of every monitor, without activating it.
unsafe fn park_off_screen(hwnd: windows::Win32::Foundation::HWND) {
    use windows::Win32::UI::HiDpi::GetDpiForSystem;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, SM_XVIRTUALSCREEN, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SetWindowPos,
    };
    let scale = unsafe { GetDpiForSystem() } as f32 / 96.0;
    let left = unsafe { GetSystemMetrics(SM_XVIRTUALSCREEN) };
    let width = (PANEL_W.max(840.) * scale) as i32;
    // 64 physical px of margin so no shadow touches the first monitor.
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            None,
            left - width - 64,
            0,
            0,
            0,
            SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOZORDER,
        );
    }
}

/// Shows (`SW_SHOWNA`, never activating) or hides the window.
unsafe fn show(hwnd: windows::Win32::Foundation::HWND, visible: bool) -> Result<(), String> {
    use windows::Win32::UI::WindowsAndMessaging::{SW_HIDE, SW_SHOWNA, ShowWindow};
    unsafe { ShowWindow(hwnd, if visible { SW_SHOWNA } else { SW_HIDE }) }
        .ok()
        .map_err(|error| error.to_string())
}

/// Captures the window into a PNG; returns the pixel size written.
fn capture(hwnd: windows::Win32::Foundation::HWND, path: &Path) -> Result<(u32, u32), String> {
    use image::{ImageBuffer, Rgba};
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS,
        DeleteDC, GetDC, HGDIOBJ, ReleaseDC, SelectObject,
    };
    use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
    use windows::Win32::UI::WindowsAndMessaging::{GetClientRect, PW_RENDERFULLCONTENT};

    unsafe {
        let mut rect = RECT::default();
        GetClientRect(hwnd, &mut rect).map_err(|error| error.to_string())?;
        let width = rect.right - rect.left;
        let height = rect.bottom - rect.top;
        if width <= 0 || height <= 0 {
            return Err("empty client rect".to_owned());
        }
        let hdc_window = GetDC(Some(hwnd));
        let hdc_mem = CreateCompatibleDC(Some(hdc_window));
        // Top-down 32-bit DIB so row 0 is the top of the window.
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
        let bitmap = CreateDIBSection(Some(hdc_mem), &info, DIB_RGB_COLORS, &mut bits, None, 0)
            .map_err(|error| format!("CreateDIBSection: {error}"))?;
        let previous = SelectObject(hdc_mem, HGDIOBJ(bitmap.0));
        let printed =
            PrintWindow(hwnd, hdc_mem, PRINT_WINDOW_FLAGS(PW_RENDERFULLCONTENT)).as_bool();
        let len = width as usize * height as usize * 4;
        let bgra: &[u8] = if printed && !bits.is_null() {
            std::slice::from_raw_parts(bits.cast::<u8>(), len)
        } else {
            &[]
        };
        let mut rgba = Vec::with_capacity(len);
        for px in bgra.as_chunks::<4>().0 {
            rgba.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
        }
        SelectObject(hdc_mem, previous);
        let _ = DeleteDC(hdc_mem);
        ReleaseDC(Some(hwnd), hdc_window);
        if bgra.is_empty() {
            return Err("PrintWindow returned no pixels".to_owned());
        }
        let image = ImageBuffer::<Rgba<u8>, Vec<u8>>::from_raw(width as u32, height as u32, rgba)
            .ok_or("image buffer size mismatch")?;
        image
            .save(path)
            .map_err(|error| format!("write {}: {error}", path.display()))?;
        Ok((width as u32, height as u32))
    }
}
