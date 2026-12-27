//! A click-through, non-activating popup window that sits over the video
//! rectangle of a GPUI mirror window.
//!
//! The decoder's own D3D11 device presents NV12 → BGRA (VideoProcessor) to an
//! IDXGISwapChain created for this HWND; GPUI never sees the video pixels and
//! the CPU does no readback or `UpdateSubresource` upload. The popup is owned
//! by the GPUI window (so it follows show/minimize/destroy) and is created on
//! the GPUI UI thread so `WM_NCHITTEST → HTTRANSPARENT` passes all mouse input
//! straight through to the GPUI window below.

use std::sync::Once;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, GetClientRect, HTTRANSPARENT, MA_NOACTIVATE, RegisterClassW,
    SW_HIDE, SW_SHOWNA, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos, ShowWindow, WM_ERASEBKGND,
    WM_MOUSEACTIVATE, WM_NCHITTEST, WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::{PCWSTR, w};

const CLASS_NAME: PCWSTR = w!("MclMirrorOverlay");

unsafe extern "system" fn overlay_wnd_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        // Let the GPUI window underneath receive every mouse event.
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_ERASEBKGND => LRESULT(1),
        _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
    }
}

fn ensure_class() {
    static REGISTER: Once = Once::new();
    REGISTER.call_once(|| unsafe {
        let instance = GetModuleHandleW(None).unwrap_or_default();
        let class = WNDCLASSW {
            lpfnWndProc: Some(overlay_wnd_proc),
            hInstance: instance.into(),
            lpszClassName: CLASS_NAME,
            ..Default::default()
        };
        RegisterClassW(&class);
    });
}

/// Creates a hidden click-through popup owned by `owner_hwnd`. Must be called
/// on the same thread as the owner window (the GPUI UI thread).
pub fn create_overlay_window(owner_hwnd: isize) -> Option<isize> {
    if owner_hwnd == 0 {
        return None;
    }
    ensure_class();
    unsafe {
        let owner = HWND(owner_hwnd as *mut core::ffi::c_void);
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT,
            CLASS_NAME,
            w!(""),
            WS_POPUP,
            0,
            0,
            16,
            16,
            Some(owner),
            None,
            None,
            None,
        )
        .ok()?;
        Some(hwnd.0 as isize)
    }
}

/// Moves/resizes the overlay (screen coordinates) without activating it.
pub fn place_overlay_window(hwnd: isize, x: i32, y: i32, width: u32, height: u32) {
    if hwnd == 0 || width == 0 || height == 0 {
        return;
    }
    unsafe {
        let _ = SetWindowPos(
            HWND(hwnd as *mut core::ffi::c_void),
            None,
            x,
            y,
            width as i32,
            height as i32,
            SWP_NOACTIVATE | SWP_NOZORDER,
        );
    }
}

/// Shows/hides the overlay without activating it.
pub fn set_overlay_visible(hwnd: isize, visible: bool) {
    if hwnd == 0 {
        return;
    }
    unsafe {
        let _ = ShowWindow(
            HWND(hwnd as *mut core::ffi::c_void),
            if visible { SW_SHOWNA } else { SW_HIDE },
        );
    }
}

/// Offset of a window's client area from the screen origin.
pub fn client_origin_on_screen(hwnd: isize) -> Option<(i32, i32)> {
    if hwnd == 0 {
        return None;
    }
    use windows::Win32::Foundation::POINT;
    use windows::Win32::Graphics::Gdi::ClientToScreen;
    unsafe {
        let mut point = POINT { x: 0, y: 0 };
        if ClientToScreen(HWND(hwnd as *mut core::ffi::c_void), &mut point).as_bool() {
            Some((point.x, point.y))
        } else {
            None
        }
    }
}

/// Current client-area size of a window (the overlay swapchain must match it).
pub fn client_size(hwnd: isize) -> Option<(u32, u32)> {
    if hwnd == 0 {
        return None;
    }
    unsafe {
        let mut rect = RECT::default();
        if GetClientRect(HWND(hwnd as *mut core::ffi::c_void), &mut rect).is_ok() {
            let width = (rect.right - rect.left).max(1) as u32;
            let height = (rect.bottom - rect.top).max(1) as u32;
            Some((width, height))
        } else {
            None
        }
    }
}

/// Portions of the GPU popup covered by the lock card and tooltip.
/// Coordinates are relative to the popup, in physical pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct OverlayClip {
    width: i32,
    height: i32,
    cuts: [Option<[i32; 4]>; 2],
}

impl OverlayClip {
    pub(super) fn new(
        target: gpui::Bounds<gpui::Pixels>,
        covers: [Option<gpui::Bounds<gpui::Pixels>>; 2],
        scale: f32,
    ) -> Option<Self> {
        if covers == [None, None] {
            return None;
        }
        // Match the separate origin/extent rounding in place_overlay_window.
        let x = (f32::from(target.left()) * scale).round();
        let y = (f32::from(target.top()) * scale).round();
        let width = (f32::from(target.size.width) * scale).round() as i32;
        let height = (f32::from(target.size.height) * scale).round() as i32;
        let cuts = covers.map(|cover| {
            let rect = cover?;
            let left = ((f32::from(rect.left()) * scale).floor() - x) as i32;
            let top = ((f32::from(rect.top()) * scale).floor() - y) as i32;
            let right = ((f32::from(rect.right()) * scale).ceil() - x) as i32;
            let bottom = ((f32::from(rect.bottom()) * scale).ceil() - y) as i32;
            (left.max(0) < right.min(width) && top.max(0) < bottom.min(height))
                .then_some([left, top, right, bottom])
        });
        (cuts != [None, None]).then_some(Self {
            width,
            height,
            cuts,
        })
    }

    fn region(self) -> Option<windows::Win32::Graphics::Gdi::HRGN> {
        use windows::Win32::Graphics::Gdi::{
            CombineRgn, CreateRectRgn, DeleteObject, RGN_DIFF, RGN_ERROR,
        };
        // SAFETY: GDI receives owned regions. Only the output may escape,
        // and the caller must release it if Windows does not take ownership.
        unsafe {
            let video = CreateRectRgn(0, 0, self.width, self.height);
            if video.is_invalid() {
                return None;
            }
            for [left, top, right, bottom] in self.cuts.into_iter().flatten() {
                let cut = CreateRectRgn(left, top, right, bottom);
                if cut.is_invalid() {
                    let _ = DeleteObject(video.into());
                    return None;
                }
                let result = CombineRgn(Some(video), Some(video), Some(cut), RGN_DIFF);
                let _ = DeleteObject(cut.into());
                if result == RGN_ERROR {
                    let _ = DeleteObject(video.into());
                    return None;
                }
            }
            Some(video)
        }
    }
}

/// Apply a temporary hole without moving the swapchain or changing hit testing.
pub(super) fn apply_clip(hwnd: isize, clip: Option<OverlayClip>) -> bool {
    use windows::Win32::Graphics::Gdi::{DeleteObject, SetWindowRgn};
    if hwnd == 0 {
        return false;
    }
    let region = if let Some(clip) = clip {
        let Some(region) = clip.region() else {
            return false;
        };
        Some(region)
    } else {
        None
    };
    // SAFETY: only called on the UI thread for the live overlay. A successful
    // SetWindowRgn transfers the HRGN to Windows; NULL restores the full popup.
    unsafe {
        if SetWindowRgn(HWND(hwnd as *mut core::ffi::c_void), region, true) != 0 {
            return true;
        }
        if let Some(region) = region {
            let _ = DeleteObject(region.into());
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Bounds, point, px, size};
    use windows::Win32::Graphics::Gdi::{DeleteObject, PtInRegion};

    #[test]
    fn lock_card_and_tooltip_exclude_only_intersecting_physical_pixels() {
        let target = Bounds::new(point(px(12.), px(20.)), size(px(300.), px(600.)));
        let card = Bounds::new(point(px(0.), px(0.)), size(px(340.), px(80.)));
        let tip = Bounds::new(point(px(270.), px(100.)), size(px(120.), px(30.)));
        for scale in [1.0, 1.25, 1.5, 1.75, 2.0] {
            let clip = OverlayClip::new(target, [Some(card), Some(tip)], scale).unwrap();
            let region = clip.region().unwrap();
            // Exercise real Windows GDI without opening a desktop window.
            let under_card = unsafe { PtInRegion(region, 12, (59. * scale) as i32) }.as_bool();
            let below_card = unsafe { PtInRegion(region, 12, (60. * scale) as i32) }.as_bool();
            let inside = unsafe { PtInRegion(region, (270. * scale) as i32, (90. * scale) as i32) }
                .as_bool();
            let beside = unsafe { PtInRegion(region, (250. * scale) as i32, (90. * scale) as i32) }
                .as_bool();
            let below = unsafe { PtInRegion(region, (270. * scale) as i32, (120. * scale) as i32) }
                .as_bool();
            let _ = unsafe { DeleteObject(region.into()) };
            assert!(!under_card && below_card && !inside && beside && below);
        }
        let outside = Bounds::new(point(px(312.), px(100.)), tip.size);
        assert!(OverlayClip::new(target, [None, Some(outside)], 1.5).is_none());
    }
}
