//! MiConnectLite - Windows desktop shell built on GPUI.
//!
//! The shell drives the pure-Rust Lyra protocol stack in-process: the receiver
//! runs on a worker thread, the QR login runs on another, and every control is
//! rendered by GPUI. Firewall settings use a separate elevated dialog. A Win32
//! tray icon keeps the shell resident; closing the panel hides it.

// Release builds run windowed (no console window pops up next to the panel);
// debug keeps the console so eprintln! diagnostics stay visible.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod autostart;
mod ble;
mod camera;
mod custom_notify;
mod drop_shelf;
mod explorer;
mod firewall;
mod input;
mod logger;
mod login;
mod mirror;
mod screenshot;
mod service;
mod settings;
mod tray;
mod trust;
mod ui;
mod update;

use std::sync::atomic::{AtomicBool, Ordering};

use app::RootView;
use gpui::{
    App, AppContext, Bounds, SharedString, TitlebarOptions, WindowBackgroundAppearance,
    WindowBounds, WindowKind, WindowOptions, point, px, size,
};

/// The shell's embedded icon assets, served to gpui's SVG element.
///
/// Assets are baked into the binary with `include_bytes!` so the shell stays a
/// single exe with no resource directory to install alongside it.
struct Icons;

impl gpui::AssetSource for Icons {
    fn load(&self, path: &str) -> gpui::Result<Option<std::borrow::Cow<'static, [u8]>>> {
        // Paths come from `ui::Icon::path`, so the match is exhaustive.
        let bytes: &'static [u8] = match path {
            "icons/mirror-lock.svg" => include_bytes!("../assets/icons/mirror-lock.svg"),
            "icons/mirror-panel.svg" => include_bytes!("../assets/icons/mirror-panel.svg"),
            "icons/mirror-muted.svg" => include_bytes!("../assets/icons/mirror-muted.svg"),
            "icons/mirror-speaker.svg" => include_bytes!("../assets/icons/mirror-speaker.svg"),
            "icons/mirror-pin.svg" => include_bytes!("../assets/icons/mirror-pin.svg"),
            "icons/mirror-recents.svg" => include_bytes!("../assets/icons/mirror-recents.svg"),
            "icons/mirror-home.svg" => include_bytes!("../assets/icons/mirror-home.svg"),
            "icons/mirror-back.svg" => include_bytes!("../assets/icons/mirror-back.svg"),
            ui::BRAND_LOGO_PATH => include_bytes!("../assets/logo.png"),
            "icons/checkmark-regular.svg" => {
                include_bytes!("../assets/icons/checkmark-regular.svg")
            }
            "icons/checkmark-filled.svg" => include_bytes!("../assets/icons/checkmark-filled.svg"),
            "icons/power-regular.svg" => include_bytes!("../assets/icons/power-regular.svg"),
            "icons/power-filled.svg" => include_bytes!("../assets/icons/power-filled.svg"),
            "icons/document-text-regular.svg" => {
                include_bytes!("../assets/icons/document-text-regular.svg")
            }
            "icons/document-text-filled.svg" => {
                include_bytes!("../assets/icons/document-text-filled.svg")
            }
            "icons/arrow-sync-regular.svg" => {
                include_bytes!("../assets/icons/arrow-sync-regular.svg")
            }
            "icons/arrow-sync-filled.svg" => {
                include_bytes!("../assets/icons/arrow-sync-filled.svg")
            }
            "icons/arrow-clockwise-regular.svg" => {
                include_bytes!("../assets/icons/arrow-clockwise-regular.svg")
            }
            "icons/add-regular.svg" => include_bytes!("../assets/icons/add-regular.svg"),
            "icons/add-filled.svg" => include_bytes!("../assets/icons/add-filled.svg"),
            "icons/dismiss-regular.svg" => include_bytes!("../assets/icons/dismiss-regular.svg"),
            "icons/dismiss-filled.svg" => include_bytes!("../assets/icons/dismiss-filled.svg"),
            "icons/phone-regular.svg" => include_bytes!("../assets/icons/phone-regular.svg"),
            "icons/phone-filled.svg" => include_bytes!("../assets/icons/phone-filled.svg"),

            "icons/arrow-upload-regular.svg" => {
                include_bytes!("../assets/icons/arrow-upload-regular.svg")
            }
            "icons/arrow-upload-filled.svg" => {
                include_bytes!("../assets/icons/arrow-upload-filled.svg")
            }
            "icons/arrow-download-regular.svg" => {
                include_bytes!("../assets/icons/arrow-download-regular.svg")
            }
            "icons/folder-open-regular.svg" => {
                include_bytes!("../assets/icons/folder-open-regular.svg")
            }
            "icons/history-regular.svg" => include_bytes!("../assets/icons/history-regular.svg"),
            "icons/warning-regular.svg" => include_bytes!("../assets/icons/warning-regular.svg"),
            "icons/nav-notifications.svg" => {
                include_bytes!("../assets/icons/nav-notifications.svg")
            }
            "icons/nav-transfer.svg" => include_bytes!("../assets/icons/nav-transfer.svg"),
            "icons/nav-clipboard.svg" => include_bytes!("../assets/icons/nav-clipboard.svg"),
            "icons/nav-account.svg" => include_bytes!("../assets/icons/nav-account.svg"),
            "icons/nav-settings.svg" => include_bytes!("../assets/icons/nav-settings.svg"),
            "icons/computer.svg" => include_bytes!("../assets/icons/computer.svg"),
            "icons/tablet.svg" => include_bytes!("../assets/icons/tablet.svg"),
            "icons/cast-regular.svg" => include_bytes!("../assets/icons/cast-regular.svg"),
            _ => return Ok(None),
        };
        Ok(Some(std::borrow::Cow::Borrowed(bytes)))
    }

    fn list(&self, _path: &str) -> gpui::Result<Vec<gpui::SharedString>> {
        Ok(Vec::new())
    }
}

/// `AppUserModelID` the shell registers with Windows.
///
/// Windows 11 drops WinRT toasts from processes that have no AUMID, so it is
/// set once at startup and reused when creating the toast notifier.
pub const APP_USER_MODEL_ID: &str = "CakeAL.MiConnectLite";

/// Set while a graceful quit is in progress.
pub(crate) static QUITTING: AtomicBool = AtomicBool::new(false);

/// Asks GPUI's main message loop to terminate after a user-requested quit.
///
/// `tray::QUIT_REQUESTED` only allows the next window-close message through
/// the close interceptor; setting it does not generate that message. The
/// status bar's power button calls this so clicking it really ends the
/// resident process instead of silently leaving it running in the tray.
pub(crate) fn request_quit(app: &App) {
    QUITTING.store(true, Ordering::SeqCst);
    tray::QUIT_REQUESTED.store(true, Ordering::SeqCst);
    app.quit();
}

/// Named mutex guard: a second launch activates the existing panel instead.
struct SingleInstance(#[allow(dead_code)] windows::Win32::Foundation::HANDLE);

impl SingleInstance {
    /// Creates the mutex; returns None when another instance already holds it.
    fn acquire() -> Option<Self> {
        use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError, SetLastError};
        use windows::Win32::System::Threading::CreateMutexW;
        use windows::core::w;
        // GetLastError is only meaningful right after the call, and a stale
        // ERROR_ALREADY_ERRORS from earlier APIs would misread as "already
        // running" — reset it before creating.
        unsafe { SetLastError(windows::Win32::Foundation::WIN32_ERROR(0)) };
        let handle = unsafe { CreateMutexW(None, false, w!("MiConnectLiteSingleInstance")).ok()? };
        if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
            return None;
        }
        Some(Self(handle))
    }
}

/// Handle to the panel window, shared with the tray thread via the poller.
static PANEL_HANDLE: std::sync::OnceLock<gpui::WindowHandle<app::RootView>> =
    std::sync::OnceLock::new();

fn main() {
    if std::env::args_os()
        .skip(1)
        .eq([std::ffi::OsString::from("--configure-lan")])
    {
        if crate::firewall::configure().is_err() {
            crate::firewall::warn();
            std::process::exit(1);
        }
        return;
    }
    // Documentation screenshots: park the panel off-screen, stage it, capture,
    // quit. Skips the single-instance check (the resident instance may be
    // running), the tray and the receiver, and never activates the window.
    let incoming = explorer::arguments(std::env::args_os());
    let screenshot_dir = if incoming.is_none() {
        screenshot::parse_args(std::env::args())
    } else {
        None
    };
    if screenshot_dir.is_some() {
        app::disable_service_for_screenshots();
    } else if SingleInstance::acquire().is_none() {
        // Second instance: tell the resident one to open its panel and leave.
        if let Some(paths) = incoming {
            if !explorer::forward(&paths) {
                explorer::unavailable();
            }
        } else {
            tray::show_resident_panel();
        }
        return;
    } else if let Err(error) = mc_identity::storage::migrate_legacy_storage() {
        // An old build stored credentials next to the executable (or another
        // working directory) as `.config\mcl`. Move them under %APPDATA%
        // before anything reads the account. Failure is non-fatal: the app can
        // still sign in again, but keep a trace for diagnosis.
        logger::write_line(
            "WARN",
            &format!("旧版账号凭据迁移失败：{error}；需要在登录页重新扫码登录"),
        );
    }

    if let Some(paths) = incoming
        && !explorer::enqueue(paths)
    {
        explorer::unavailable();
    }

    // Windows 11 requires an explicit AUMID before any toast can be shown.
    #[cfg(windows)]
    unsafe {
        use windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID;
        let _ = SetCurrentProcessExplicitAppUserModelID(&windows::core::HSTRING::from(
            APP_USER_MODEL_ID,
        ));
    }
    // An unpackaged Win32 app must also publish its AUMID in the registry or
    // Windows silently discards WinRT toasts (Settings → Notifications shows
    // no entry either). Creating the per-user key needs no elevation.
    if screenshot_dir.is_none() {
        tray::register_app_identity();
    }

    gpui_platform::application()
        .with_assets(Icons)
        .run(|cx: &mut App| {
            cx.set_reduce_motion(!tray::animations_enabled());
            // Create the panel already at its resting place (bottom-right of the
            // work area) so the very first show does not jump across the screen.
            let (panel_x, panel_y, panel_h) =
                tray::panel_geometry_dips().unwrap_or((200.0, 200.0, ui::PANEL_H));
            let bounds = Bounds::new(
                point(px(panel_x), px(panel_y)),
                size(px(ui::PANEL_W), px(panel_h)),
            );
            let panel = cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    window_min_size: Some(size(px(ui::PANEL_W), px(ui::PANEL_MIN_H))),
                    is_resizable: false,
                    show: false,
                    kind: WindowKind::PopUp,
                    // DWM owns the corners. Keep the client surface opaque during reveal.
                    window_background: WindowBackgroundAppearance::Opaque,
                    titlebar: Some(TitlebarOptions {
                        title: Some(SharedString::from("MiConnectLite")),
                        appears_transparent: true,
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                |window, cx| {
                    tray::bind_panel(window);
                    window.on_window_should_close(cx, |_window, cx| {
                        if tray::quit_requested() || QUITTING.load(Ordering::SeqCst) {
                            return true;
                        }
                        // ✕ plays the close animation and hides when it ends.
                        // This callback runs with the window itself on the
                        // update stack, so re-entering it through
                        // `WindowHandle::update` fails ("window not found") and
                        // the panel would stay open — the close button read as
                        // dead. Defer to the end of the effect cycle, once the
                        // window is back in the app.
                        if let Some(panel) = PANEL_HANDLE.get() {
                            cx.defer(move |cx| {
                                let started = panel
                                    .update(cx, |view, _window, cx| view.request_close(cx))
                                    .is_ok();
                                if !started {
                                    // Nothing else would hide the window then.
                                    tray::hide_panel();
                                }
                            });
                        } else {
                            tray::hide_panel();
                        }
                        false
                    });
                    cx.new(|cx| RootView::new(window, cx))
                },
            );
            // Window creation is asynchronous since GPUI 0.3. Keep the startup
            // sequence (tray/screenshot) behind the first panel so the handle is
            // always installed before tray callbacks can look it up.
            cx.spawn(async move |cx| {
                let panel = panel.await.expect("open the MiConnectLite panel");
                let _ = PANEL_HANDLE.set(panel);

                if let Some(dir) = screenshot_dir {
                    screenshot::spawn(dir);
                    return;
                }
                if let Ok(root) = panel.entity(cx) {
                    let (shelf_x, shelf_y) = tray::shelf_origin_dips().unwrap_or((200.0, 12.0));
                    let bounds = Bounds::new(
                        point(px(shelf_x), px(shelf_y)),
                        size(px(drop_shelf::SHELF_W), px(drop_shelf::SHELF_H)),
                    );
                    let shelf = cx
                        .open_window(
                            WindowOptions {
                                window_bounds: Some(WindowBounds::Windowed(bounds)),
                                is_resizable: false,
                                is_minimizable: false,
                                focus: false,
                                show: false,
                                kind: WindowKind::PopUp,
                                window_background: WindowBackgroundAppearance::Opaque,
                                titlebar: Some(TitlebarOptions {
                                    title: Some(SharedString::from(tray::SHELF_TITLE)),
                                    appears_transparent: true,
                                    ..Default::default()
                                }),
                                ..Default::default()
                            },
                            move |window, cx| {
                                cx.new(|cx| drop_shelf::DropShelfView::new(root, window, cx))
                            },
                        )
                        .await;
                    match shelf {
                        Ok(handle) => {
                            let _ = panel.update(cx, |root, _window, _cx| {
                                root.attach_shelf(handle);
                            });
                        }
                        Err(error) => eprintln!("<- 无法创建快速发送小窗：{error}"),
                    }
                }
                if let Err(error) = tray::start() {
                    eprintln!("<- 托盘图标不可用：{error}");
                }
                // The panel and drop shelf start hidden. Once startup has
                // settled, page out their working set like the panel-close
                // and end-of-media paths do.
                app::schedule_idle_working_set_trim();
                // 面板初始隐藏；托盘左键呼出时才定位到托盘上方（隐藏状态下
                // SetWindowPos 的尺寸变更不会触发 gpui 渲染管线跟随）
            })
            .detach();
        });
}

#[cfg(test)]
mod asset_tests {
    use gpui::AssetSource;

    use super::Icons;
    use crate::ui::{BRAND_LOGO_PATH, Icon};

    #[test]
    fn embedded_logo_and_every_icon_load() {
        let logo = Icons
            .load(BRAND_LOGO_PATH)
            .expect("load brand logo")
            .expect("brand logo must be embedded");
        assert!(
            logo.starts_with(b"\x89PNG\r\n\x1a\n"),
            "brand logo must be a valid PNG"
        );
        for glyph in [
            Icon::Notifications,
            Icon::Transfer,
            Icon::Settings,
            Icon::Clipboard,
            Icon::Account,
            Icon::Back,
            Icon::Home,
            Icon::Recents,
            Icon::Pin,
            Icon::Speaker,
            Icon::Muted,
            Icon::Panel,
            Icon::Lock,
            Icon::Checkmark,
            Icon::Power,
            Icon::DocumentText,
            Icon::ArrowClockwise,
            Icon::Dismiss,
            Icon::Phone,
            Icon::Computer,
            Icon::Tablet,
            Icon::ArrowUpload,
            Icon::ArrowDownload,
            Icon::FolderOpen,
            Icon::History,
            Icon::Warning,
        ] {
            for filled in [false, true] {
                let path = glyph.path(filled);
                let bytes = Icons
                    .load(path)
                    .expect("load icon")
                    .unwrap_or_else(|| panic!("missing embedded icon: {path}"));
                let text = std::str::from_utf8(&bytes).expect("icon SVG must be UTF-8");
                assert!(
                    text.trim_start().starts_with("<svg") && text.trim_end().ends_with("</svg>"),
                    "malformed SVG asset: {path}"
                );
            }
        }
    }
}
