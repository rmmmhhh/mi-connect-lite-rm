//! Root panel view: service switches, live log and the in-app QR login.
//!
//! UI pieces come from `crate::ui`; this module holds the state, the
//! in-process service handle and the login flow wiring.

use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gpui::{
    Animation, AnimationExt, AppContext, Context, Entity, FontWeight, InteractiveElement,
    IntoElement, ParentElement, Render, SharedString, StatefulInteractiveElement, Styled, Window,
    div, px,
};

use mc_clipboard::pasteboard::{Pasteboard, SystemPasteboard};
use mc_core::clipboard::{
    AccountPrerequisites, AutoConnectConditions, ClipboardRetryEvent, ClipboardRetryState,
    ConnectionAttempt, ConnectionDemand, ServiceLinkState, should_auto_connect,
};
use mc_core::file_notification::{FileReceiveNotificationState, ReceivedFileItem};
use mc_core::mirror::{AppDisplayScale, AppViewport, initial_app_viewport};
use mc_core::notification_center::{
    ApprovalState, DEFAULT_NOTIFICATION_DURATION_SECS, MAX_NOTIFICATION_DURATION_SECS,
    MIN_NOTIFICATION_DURATION_SECS, NotificationAction, NotificationCategory, NotificationFilter,
    NotificationHistory, NotificationRecord, NotificationSound,
};

use crate::input::{TextInput, TextInputEvent};
use crate::login::{self, LoginEvent, QrMatrix};
use crate::service::{Service, ServiceEvent};
use crate::settings::{MAX_MIRROR_VOLUME, Settings, mirror_volume_percent};
use crate::ui::{self, argb, opaque};
use mc_core::notification::NotificationSources;
mod notification_apps;
mod recipient;
use notification_apps::AppEditor;

/// GitHub repository shown in the About card.
const REPO_URL: &str = "https://github.com/rmmmhhh/mi-connect-lite-rm";

/// How often the view folds worker and tray events.
const POLL_INTERVAL: Duration = Duration::from_millis(60);

/// Top edge of the status bar, i.e. the bottom edge of the page.
#[cfg(all(test, feature = "headless-tests"))]
const STATUS_TOP: f32 = ui::PANEL_H - ui::STATUS_BAR_H;
/// The log tooltip's inset from the panel's left and right edges.
const LOG_MARGIN: f32 = 12.0;
/// Gap between the log tooltip and the status bar.
const LOG_GAP: f32 = 8.0;
/// Maximum height of the log tooltip.
const LOG_MAX_H: f32 = 220.0;
/// How many recent log entries the tooltip shows.
const LOG_ROWS: usize = 8;
/// Hide the native window once the last fraction of the slide is subpixel.
const CLOSE_ANIMATION: Duration = Duration::from_millis(175);
const PANEL_SLIDE: f32 = 8.0;
/// Which tab of the main window is showing.
///
/// Mirrors the macOS app's four sections so the two shells present the same
/// information architecture; only the visual language differs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    /// Discovery, sending and the transfer history.
    Share,
    /// Cross-device clipboard.
    Clipboard,
    /// Clickable notification history & pending transfer approvals.
    Notifications,
    /// Xiaomi account management.
    Account,
    /// Advertised name, inbox directory and behaviour switches.
    Settings,
}

impl Tab {
    /// The tab at a strip index (out of range wraps to Share).
    const fn from_index(index: u8) -> Self {
        match index {
            1 => Self::Clipboard,
            2 => Self::Notifications,
            3 => Self::Account,
            4 => Self::Settings,
            _ => Self::Share,
        }
    }

    /// Index into the tab strip.
    const fn index(self) -> u8 {
        match self {
            Self::Share => 0,
            Self::Clipboard => 1,
            Self::Notifications => 2,
            Self::Account => 3,
            Self::Settings => 4,
        }
    }
}

/// Direction of a completed transfer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Direction {
    /// The phone sent this to us.
    Inbound,
    /// We sent this to the phone.
    Outbound,
}

/// One row of the transfer history.
#[derive(Debug, Clone)]
struct Transfer {
    direction: Direction,
    name: String,
    size: String,
    /// Peer the files went to, for outbound rows.
    peer: Option<String>,
    /// Full path on disk for inbound files, used to select the exact file in Explorer.
    path: Option<std::path::PathBuf>,
}

/// Direction of one row in the clipboard sync log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClipboardDirection {
    /// A phone sent this text to us.
    Incoming,
    /// We pushed this text to a connected phone.
    Outgoing,
}

/// One row of the clipboard sync log: what moved and its text preview.
#[derive(Debug, Clone)]
struct ClipboardLog {
    direction: ClipboardDirection,
    summary: String,
    detail: String,
    /// Never copy the truncated preview. Only ordinary incoming text is retryable.
    copy_text: Option<Arc<str>>,
}

/// How many clipboard sync rows are kept, newest first (same as macOS).
const CLIPBOARD_LOG_LIMIT: usize = 50;

/// A nearby phone the user can send to.
type Peer = crate::service::Discovered;

/// Receiver state as the panel shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Status {
    /// Not running.
    Stopped,
    /// Running and listening on the given port.
    Running(u16),
}

/// Login screen state.
#[derive(Debug, Clone)]
enum LoginView {
    /// No login in flight.
    Idle,
    /// QR code is on screen waiting for the phone.
    Waiting {
        /// Rasterised code.
        matrix: QrMatrix,
        /// Prompt from Passport.
        tips: String,
    },
    /// Signed in.
    Done,
    /// Could not sign in.
    Failed,
}

/// A Win11 InfoBar message, replaced by the next one and dismissed by the
/// user (or on its own for routine success, which only needs a moment).
#[derive(Debug, Clone)]
struct Banner {
    severity: ui::Severity,
    title: Option<String>,
    message: String,
    /// Optional inline action button `(label, target_uri_or_url)`.
    action: Option<(String, String)>,
    /// When set, the bar clears itself once this instant has passed.
    expires: Option<Instant>,
}

impl Banner {
    /// A success bar that clears itself after a short while.
    fn transient(title: &str, message: impl Into<String>) -> Self {
        Self {
            severity: ui::Severity::Success,
            title: Some(title.to_owned()),
            message: message.into(),
            action: None,
            expires: Some(Instant::now() + Duration::from_secs(8)),
        }
    }

    /// An error bar that stays until dismissed.
    fn error(message: impl Into<String>) -> Self {
        Self {
            severity: ui::Severity::Error,
            title: None,
            message: message.into(),
            action: None,
            expires: None,
        }
    }

    /// A warning bar with an external URI action (e.g. Microsoft Store HEVC extension).
    fn warning_with_action(
        title: &str,
        message: impl Into<String>,
        action_label: &str,
        action_target: &str,
    ) -> Self {
        Self {
            severity: ui::Severity::Warning,
            title: Some(title.to_owned()),
            message: message.into(),
            action: Some((action_label.to_owned(), action_target.to_owned())),
            expires: None,
        }
    }

    /// Whether the bar has outlived its own deadline.
    fn expired(&self) -> bool {
        self.expires
            .is_some_and(|deadline| Instant::now() >= deadline)
    }
}

/// A scrollbar thumb being dragged.
#[derive(Debug, Clone, Copy)]
struct ScrollDrag {
    /// Page whose scrollbar is dragged.
    key: &'static str,
    /// Pointer y when the drag started.
    pointer_y: f32,
    /// Scroll offset y (negative) when the drag started.
    offset_y: f32,
}

/// Per-page scrollbar interaction state (Win11 auto-hide).
#[derive(Default)]
struct ScrollbarRuntime {
    /// The pointer is over the 12px scrollbar column.
    hovered: bool,
    /// Bumped on hover changes; the expand / collapse timers check it.
    hover_gen: u64,
    /// Bumped on scroll activity and hover changes; the fade-out timer checks it.
    activity_gen: u64,
}

/// Lock-screen notification subscription state, mirrored from the receiver.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct NotificationSync {
    state: String,
    subscribed_count: usize,
    message: String,
}

impl NotificationSync {
    /// One-line status for the settings page.
    fn summary(&self) -> String {
        match self.state.as_str() {
            "active" => format!("已订阅手机上 {} 个应用的通知", self.subscribed_count),
            "awaiting_phone_permission" => {
                let _ = &self.message;
                "请在手机上点击「允许」以开启通知同步".to_owned()
            }
            "switch_off" => "手机端的跨设备通知开关未开启".to_owned(),
            "waiting_mesh" => "正在等待同账号手机上线…".to_owned(),
            "subscribing" => "正在向手机申请通知同步…".to_owned(),
            "error" => format!("同步失败：{}", self.message),
            _ => "开启后，同账号手机锁屏时收到的通知会显示为 Windows 通知".to_owned(),
        }
    }
}

/// A direct standalone-app launch waiting for its private primary mirror
/// session to stream and for the phone keyguard to clear.
struct PendingAppWindow {
    launch_id: u64,
    peer: Peer,
    package: String,
    app_label: String,
    primary: crate::mirror::MirrorSession,
    opener: crate::mirror::SubscreenOpener,
    send: Arc<dyn Fn(mc_daemon::native_mirror::MirrorInputCommand) + Send + Sync>,
    host: Arc<Mutex<crate::mirror::AppHostStatus>>,
    viewport: AppViewport,
    scale: AppDisplayScale,
    volume: f32,
    fit: gpui::Size<u32>,
    hevc_available: bool,
    started_at: Instant,
    last_status_notice: Option<String>,
    cancelled: Arc<AtomicBool>,
    prompt_state: Arc<Mutex<crate::mirror::launch_prompt::LaunchPromptState>>,
    prompt_window: Option<gpui::WindowHandle<crate::mirror::launch_prompt::AppLaunchPromptView>>,
    prompt_opening: bool,
}

impl PendingAppWindow {
    /// Human-readable target for banners and logs.
    fn label(&self) -> String {
        if self.app_label.is_empty() {
            "应用接力".to_owned()
        } else {
            self.app_label.clone()
        }
    }
}

/// Formats a byte count for display (e.g. `1.4 MB`).
fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    let value = bytes as f64;
    if value < KIB {
        format!("{bytes} B")
    } else if value < KIB * KIB {
        format!("{:.1} KB", value / KIB)
    } else if value < KIB * KIB * KIB {
        format!("{:.1} MB", value / (KIB * KIB))
    } else {
        format!("{:.2} GB", value / (KIB * KIB * KIB))
    }
}

/// One line in the activity log.
#[derive(Debug, Clone)]
struct LogEntry {
    level: ui::LogLevel,
    message: String,
}

impl LogEntry {
    fn info(message: impl Into<String>) -> Self {
        Self {
            level: ui::LogLevel::Info,
            message: message.into(),
        }
    }
    fn success(message: impl Into<String>) -> Self {
        Self {
            level: ui::LogLevel::Success,
            message: message.into(),
        }
    }
    fn warn(message: impl Into<String>) -> Self {
        Self {
            level: ui::LogLevel::Warn,
            message: message.into(),
        }
    }
    fn error(message: impl Into<String>) -> Self {
        Self {
            level: ui::LogLevel::Error,
            message: message.into(),
        }
    }
}

struct NotificationPost<'a> {
    id: String,
    category: NotificationCategory,
    title: String,
    subtitle: Option<String>,
    body: String,
    icon: ui::Icon,
    success: bool,
    silent: bool,
    action: Option<NotificationAction>,
    toast_tag: Option<&'a str>,
    toast_group: Option<&'a str>,
}

/// Interval between automatic GitHub release checks (7 days, matching macOS).
const AUTO_UPDATE_INTERVAL_SECS: u64 = 7 * 24 * 60 * 60;

/// Result of the background folder picker, consumed by the poll loop.
static PICK_RESULT: Mutex<Option<Option<String>>> = Mutex::new(None);
/// Whether a fresh picker result is waiting for the main loop.
static PICK_DONE: AtomicBool = AtomicBool::new(false);
/// Result of the background file/folder picker (empty when cancelled).
static FILES_RESULT: Mutex<Option<Vec<std::path::PathBuf>>> = Mutex::new(None);
/// Whether a fresh file-picker result is waiting for the main loop.
static FILES_DONE: AtomicBool = AtomicBool::new(false);
/// Result of the background custom notification sound picker.
static SOUND_PICK_RESULT: Mutex<Option<Option<String>>> = Mutex::new(None);
/// Whether a fresh sound-picker result is waiting for the main loop.
static SOUND_PICK_DONE: AtomicBool = AtomicBool::new(false);
/// Result of the background update check, consumed by the poll loop.
static UPDATE_RESULT: Mutex<Option<Result<crate::update::ReleaseInfo, String>>> = Mutex::new(None);
/// Whether a fresh update-check result is waiting for the main loop.
static UPDATE_DONE: AtomicBool = AtomicBool::new(false);

/// State of the GitHub release update check shown in the About card.
#[derive(Debug, Clone)]
enum UpdateState {
    /// No check has been requested in this session.
    Idle,
    /// A background HTTP request is in flight.
    Checking,
    /// The latest release is not newer than this build.
    UpToDate(String),
    /// A newer release tag and its release page are available.
    Available { version: String, url: String },
    /// The check failed (network, HTTP or malformed response).
    Failed(String),
}

/// Whether the view may really start the receiver. Headless layout tests
/// clear it so that exercising the start/stop button never binds a socket.
static SERVICE_ENABLED: AtomicBool = AtomicBool::new(true);
/// Set while a native file/folder picker owned by the panel is open.
///
/// Opening a dialog deactivates the panel window; the focus-loss auto-hide
/// must not dismiss the panel underneath its own modal dialog.
static NATIVE_DIALOG_ACTIVE: AtomicBool = AtomicBool::new(false);
/// Mirror/camera activity seen by the latest poll, including pending launches.
/// The delayed idle trim backs out when this becomes non-zero again.
static MEDIA_ACTIVE: AtomicUsize = AtomicUsize::new(0);

/// Drops the idle working set while the tray app is not showing any window.
///
/// The decoder frees the driver-owned buffers through `IDXGIDevice3::Trim`;
/// this additionally lets Windows page out the UI/runtime pages that were
/// touched while streaming or while the panel was open. The short delay leaves
/// room for the asynchronous decoder teardown, and the trim is skipped if a
/// media session, panel or drop shelf became active meanwhile.
pub(crate) fn schedule_idle_working_set_trim() {
    let _ = std::thread::Builder::new()
        .name("mcl-idle-trim".to_owned())
        .spawn(|| {
            std::thread::sleep(Duration::from_millis(600));
            if MEDIA_ACTIVE.load(Ordering::Acquire) != 0
                || crate::tray::is_panel_window_visible()
                || crate::tray::is_shelf_window_visible()
            {
                return;
            }
            unsafe {
                let _ = windows::Win32::System::Threading::SetProcessWorkingSetSize(
                    windows::Win32::System::Threading::GetCurrentProcess(),
                    usize::MAX,
                    usize::MAX,
                );
            }
        });
}

/// Keeps the receiver from binding a port: the screenshot mode runs next to
/// the resident instance and must not touch the network or the user's files.
pub fn disable_service_for_screenshots() {
    SERVICE_ENABLED.store(false, Ordering::SeqCst);
}

/// Panel view model.
pub struct RootView {
    appearance: gpui::WindowAppearance,
    settings: Settings,
    service: Service,
    status: Status,
    log: Vec<LogEntry>,
    login: LoginView,
    login_events: Arc<Mutex<Vec<(usize, LoginEvent)>>>,
    login_generation: usize,
    login_in_flight: bool,
    /// Masked account display name once signed in; `None` when signed out.
    account_name: Option<String>,
    /// Which tab is showing.
    tab: Tab,
    /// Transfers completed since the panel opened, newest first.
    transfers: Vec<Transfer>,
    /// Clipboard updates sent or received in this session, newest first.
    clipboard_logs: Vec<ClipboardLog>,
    /// Peers seen since the receiver started.
    peers: Vec<Peer>,
    device_list_open: bool,
    model_input: Entity<TextInput>,
    editing_model: Option<String>,
    advertised_names: std::collections::HashMap<String, String>,
    /// DID the receiver is advertising, when running.
    did: String,
    /// Account hash the receiver advertises with, when signed in.
    account_hash: String,
    /// Files picked for the next send, empty until the user chooses some.
    picked: Vec<std::path::PathBuf>,
    explorer_batch: Option<recipient::Batch>,
    explorer_window: Option<gpui::WindowHandle<recipient::Picker>>,
    explorer_opening: bool,
    /// Human-readable label of the outgoing files, for the history row.
    pending_send_name: String,
    /// While an mDNS discovery round is running.
    discovering: bool,
    /// The in-flight manual discovery round must drop peers not seen in it.
    strict_peer_refresh: bool,
    /// Next periodic peer refresh while clipboard/notification sync is enabled.
    next_mesh_discovery_at: Option<Instant>,
    /// Hover flags for Fluent fade transitions, keyed by element name.
    hovered: std::cell::RefCell<std::collections::HashMap<String, ui::HoverFlag>>,

    /// Bumped on every tab switch so the page transition replays.
    tab_epoch: usize,
    /// Whether the log drawer at the bottom is expanded.
    log_open: bool,
    /// Set while the pointer is over the close button (drives the white glyph).
    close_hovered: bool,
    /// Whether the panel has been revealed since it was last hidden.
    revealed: bool,
    /// Whether the panel window was active since it was last shown. Focus-loss
    /// auto-hide ignores deactivation until the panel has actually been active
    /// once, so showing it without foreground rights does not dismiss it.
    panel_was_active: bool,
    /// Deadline for the delayed focus-loss close. The delay leaves time for a
    /// file drag to start from Explorer: a drag keeps the open panel instead.
    auto_close_at: Option<Instant>,
    /// A file drag started while the panel was open; re-focus it when the drag ends.
    kept_panel_for_drag: bool,
    /// When to bring the kept-open panel back to the foreground after a drag.
    reactivate_panel_at: Option<Instant>,
    /// While the close animation is playing; the window is hidden when it ends.
    closing: bool,
    /// Bumped every time a close starts, so the close animation restarts.
    close_epoch: usize,
    /// The InfoBar under the tabs, when there is something to say.
    banner: Option<Banner>,
    /// Notification subscription state reported by the receiver.
    notification_sync: NotificationSync,
    notification_picker: bool,
    notification_editor: Option<AppEditor>,
    app_search: Entity<TextInput>,
    notification_states: std::collections::BTreeMap<String, NotificationSync>,
    /// One scroll handle per page, kept so the overlay scrollbar can read the
    /// offset and total range back and drive them on drag or track press.
    scroll_handles: std::cell::RefCell<std::collections::HashMap<&'static str, gpui::ScrollHandle>>,
    /// Bumped whenever the log tooltip opens, so its flyout motion replays.
    log_epoch: u32,
    /// Set by the screenshot mode: a staged demo scene is on screen and the
    /// panel reports itself online regardless of the (disabled) receiver.
    demo: bool,
    /// Open mirror windows by peer DID, so a second 投屏 raises the window.
    mirror_windows: Vec<(String, gpui::WindowHandle<crate::mirror::view::MirrorView>)>,
    /// Compact recent-apps picker windows opened by device-card「独立应用」.
    app_picker_windows: Vec<(
        String,
        gpui::WindowHandle<crate::mirror::picker::AppPickerView>,
    )>,
    /// Direct app-window launches waiting for the phone to stream and unlock.
    pending_app_windows: Vec<PendingAppWindow>,
    /// App/mirror/camera windows whose async `open_window` call has not
    /// resolved yet. While any is nonzero the Mesh must stay paused so the
    /// poll between `pause_mesh_for_media` and window registration cannot
    /// auto-reconnect and race the media primary's computer-type registration.
    app_windows_opening: usize,
    /// Local mirror-volume preference shared with all open mirror windows.
    mirror_default_volume: Entity<f32>,
    windows_hello_enabled: Arc<AtomicBool>,
    /// Mouse-wheel travel in phone pixels per host line, shared live.
    mirror_wheel_pixels_per_line: Arc<AtomicU32>,
    /// Open phone camera windows by peer DID.
    camera_windows: Vec<(String, gpui::WindowHandle<crate::camera::view::CameraView>)>,
    /// Whether any mirror or camera window was open on the previous poll tick.
    had_media_window: bool,
    /// Whether the media session temporarily disconnected the same-account
    /// Mesh to avoid the notification Mesh's TYPE_PAD colliding with the
    /// mirror/camera TYPE_COMPUTER registration.
    media_mesh_paused: bool,
    /// Whether notification sync was temporarily disabled for media; restored
    /// after the last mirror/camera window closes.
    media_notifications_suspended: bool,
    /// Shared clipboard retry / backoff state machine (`mc-core::clipboard`).
    clipboard_retry: ClipboardRetryState,
    /// Shared inbound file-receive notification coalescer (`mc-core::file_notification`).
    file_notifications: FileReceiveNotificationState,
    /// Shared queue for the custom bottom-right Fluent notification overlay.
    custom_notify_store: Arc<Mutex<crate::custom_notify::CustomNotifyStore>>,
    /// Active custom notification overlay window handle, when open.
    custom_notify_window: Option<gpui::WindowHandle<crate::custom_notify::CustomNotifyView>>,
    /// Guard preventing duplicate notification popups while `open_window` awaits.
    custom_notify_opening: bool,
    /// Last card count used to size the native window.
    custom_notify_count: usize,
    /// Clickable notification history displayed in the Notifications tab.
    notification_history: NotificationHistory,
    /// Active category filter in the Notifications tab.
    notification_filter: NotificationFilter,
    /// Whether the Notifications tab is currently showing Notification Settings
    /// (`false` = history list, `true` = notification customization settings).
    notifications_settings_open: bool,
    /// Whether the inline Windows system sound list is expanded in Notification Settings.
    sound_picker_open: bool,
    /// Short-window deduplication state for peer connect/disconnect notices: `(did, connected, at)`.
    last_conn_notice: Option<(String, bool, Instant)>,
    /// Monotonic clock epoch used by [`clipboard_retry`] and [`file_notifications`].
    clock_origin: Instant,
    /// Whether a clipboard mesh connect attempt is currently in flight.
    clipboard_connecting: bool,
    /// When the in-flight mesh handshake began; cleared on every terminal event.
    clipboard_connect_started: Option<Instant>,
    /// Whether the user manually disconnected the clipboard mesh.
    clipboard_user_disconnected: bool,
    meshes: mc_core::clipboard::MeshGroup,
    mesh_reply: Option<std::sync::mpsc::Receiver<Vec<String>>>,
    next_mesh_check: Instant,
    /// Last checked Windows toast notification permission state.
    notif_permission: crate::tray::NotificationPermission,
    /// Editable device name input in Settings.
    device_name_input: Entity<TextInput>,
    /// Numeric local mirror volume input in Settings (percent, 0–100).
    mirror_volume_input: Entity<TextInput>,
    /// Mouse-wheel pixels-per-line input in Settings.
    mirror_wheel_input: Entity<TextInput>,
    /// Manual `IP:port` input shared by the Share & Clipboard pages.
    manual_addr_input: Entity<TextInput>,
    /// Whether a manual address probe should also connect the clipboard mesh on success.
    manual_probe_connect_mesh: bool,
    /// An in-flight scrollbar thumb drag: which page, where the pointer went
    /// down and the offset at that moment.
    scroll_drag: Option<ScrollDrag>,
    /// Per-page scrollbar hover / auto-hide state.
    scrollbars: std::cell::RefCell<std::collections::HashMap<&'static str, ScrollbarRuntime>>,
    /// Last seen scroll offset per page, to notice wheel / drag / page scrolling.
    scroll_last_offset: std::cell::RefCell<std::collections::HashMap<&'static str, f32>>,
    /// Hidden compact send shelf created at startup; shown by a global file drag.
    shelf_window: Option<gpui::WindowHandle<crate::drop_shelf::DropShelfView>>,
    /// Whether the shelf window is currently on screen.
    shelf_visible: bool,
    /// When to auto-hide the shelf (after drag release or a started send).
    shelf_hide_at: Option<Instant>,
    /// Update-check result shown in Settings → About.
    update_state: UpdateState,
}

impl RootView {
    /// Builds the panel, starts the receiver if configured, and polls events.
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let appearance = cx.window_appearance();
        let settings = Settings::load();
        // The Run key is the truth for "start with Windows"; the JSON copy
        // only remembers what the toggle last showed.
        let launch_at_login = crate::autostart::is_enabled();
        let autostart = settings.autostart_service;
        let mut view = Self::build(
            appearance,
            Settings {
                launch_at_login,
                ..settings
            },
            window,
            cx,
        );
        if autostart {
            view.start_service();
        }
        crate::tray::set_drop_shelf_enabled(view.settings.drop_shelf_enabled);
        if SERVICE_ENABLED.load(Ordering::SeqCst) {
            view.notif_permission = crate::tray::check_notification_permission();
            let now_secs = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            let due = view
                .settings
                .last_update_check_unix
                .is_none_or(|last| now_secs.saturating_sub(last) >= AUTO_UPDATE_INTERVAL_SECS);
            if due {
                view.settings.last_update_check_unix = Some(now_secs);
                view.settings.save();
                view.check_for_update(cx);
            }
        }
        cx.observe_window_activation(window, |this, window, _cx| {
            if window.is_window_active() {
                this.panel_was_active = true;
                this.auto_close_at = None;
                return;
            }
            if !this.panel_was_active {
                return;
            }
            this.panel_was_active = false;
            // Clicking another window (or the desktop) dismisses the panel,
            // matching a Win11 flyout. Give a to-be-started file drag a short
            // grace period first: dragging a file from Explorer deactivates
            // the panel on mouse-down, and that drag should still be able to
            // drop into the open panel. Never hide under our own file dialog.
            if this.revealed
                && !this.closing
                && this.settings.hide_panel_on_blur
                && !NATIVE_DIALOG_ACTIVE.load(Ordering::SeqCst)
            {
                this.auto_close_at = Some(Instant::now() + Duration::from_millis(320));
            }
        })
        .detach();
        view
    }

    /// Builds the panel from explicit settings without starting the receiver.
    ///
    /// The production constructor layers the saved settings and the autostart
    /// preference on top of this; headless layout tests call it directly with
    /// deterministic state.
    fn build(
        appearance: gpui::WindowAppearance,
        settings: Settings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let device_name_input = cx.new(|cx| {
            TextInput::new(
                "settings-device-name-input",
                settings.device_name.clone(),
                "输入本机广播名称",
                cx,
            )
        });
        cx.subscribe(&device_name_input, |this, _, event: &TextInputEvent, cx| {
            if let TextInputEvent::Submitted(name) = event {
                this.apply_device_name(name.clone(), cx);
            }
        })
        .detach();
        let app_search = cx.new(|cx| TextInput::new("notif-search", "", "搜索应用名称或包名", cx));
        cx.subscribe(&app_search, |this, _, event: &TextInputEvent, cx| {
            if let TextInputEvent::Changed(_) = event {
                this.scroll_handle("notif-app-scroll")
                    .set_offset(gpui::point(px(0.), px(0.)));
                cx.notify();
            }
        })
        .detach();
        let model_input =
            cx.new(|cx| TextInput::new("model-input", "", "输入型号，留空恢复自动识别", cx));
        cx.subscribe(&model_input, |this, _, event: &TextInputEvent, cx| {
            if let TextInputEvent::Submitted(name) = event {
                this.save_model(name, cx);
            }
        })
        .detach();
        let manual_addr_input = cx.new(|cx| {
            TextInput::new(
                "manual-peer-addr-input",
                "",
                "IP:端口，例如 192.168.1.2:35863",
                cx,
            )
        });
        cx.subscribe(&manual_addr_input, |this, _, event: &TextInputEvent, cx| {
            if let TextInputEvent::Submitted(addr) = event {
                let connect_mesh = this.tab == Tab::Clipboard;
                this.probe_manual_addr(addr.clone(), connect_mesh, cx);
            }
        })
        .detach();

        let wheel_pixels = settings.effective_mirror_wheel_pixels_per_line();
        let mirror_wheel_input = cx.new(|cx| {
            TextInput::new(
                "settings-mirror-wheel-input",
                wheel_pixels.to_string(),
                "输入 1–1024",
                cx,
            )
        });
        cx.subscribe(
            &mirror_wheel_input,
            |this, _, event: &TextInputEvent, cx| {
                if let TextInputEvent::Submitted(raw) = event {
                    this.apply_mirror_wheel_input(raw.clone(), cx);
                }
            },
        )
        .detach();
        let wheel_atomic = Arc::new(AtomicU32::new(wheel_pixels));
        let volume = settings.effective_mirror_volume();
        let mirror_volume_input = cx.new(|cx| {
            TextInput::new(
                "settings-mirror-volume-input",
                mirror_volume_percent(volume).to_string(),
                "输入 0–100",
                cx,
            )
        });
        cx.subscribe(
            &mirror_volume_input,
            |this, _, event: &TextInputEvent, cx| {
                if let TextInputEvent::Submitted(raw) = event {
                    this.apply_mirror_volume_input(raw.clone(), cx);
                }
            },
        )
        .detach();

        let mirror_default_volume = cx.new(|_| volume);
        let windows_hello_enabled = Arc::new(AtomicBool::new(settings.windows_hello_unlock));
        let view = Self {
            appearance,
            close_hovered: false,
            settings,
            service: Service::new(),
            status: Status::Stopped,
            log: vec![LogEntry::info("面板已就绪，点击开关启动互传")],
            login: LoginView::Idle,
            login_events: Arc::new(Mutex::new(Vec::new())),
            login_generation: 0,
            login_in_flight: false,
            account_name: login::masked_account_name(),
            tab: Tab::Share,
            transfers: Vec::new(),
            clipboard_logs: Vec::new(),
            peers: Vec::new(),
            device_list_open: false,
            advertised_names: Default::default(),
            model_input,
            editing_model: None,
            did: String::new(),
            account_hash: String::new(),
            picked: Vec::new(),
            explorer_batch: None,
            explorer_window: None,
            explorer_opening: false,
            pending_send_name: String::new(),
            discovering: false,
            strict_peer_refresh: false,
            next_mesh_discovery_at: None,
            hovered: std::cell::RefCell::new(std::collections::HashMap::new()),
            tab_epoch: 0,
            log_open: false,
            banner: None,
            notification_sync: NotificationSync::default(),
            notification_picker: false,
            notification_editor: None,
            app_search,
            notification_states: Default::default(),
            revealed: false,
            panel_was_active: false,
            auto_close_at: None,
            kept_panel_for_drag: false,
            reactivate_panel_at: None,
            closing: false,
            close_epoch: 0,
            log_epoch: 0,
            demo: false,
            mirror_windows: Vec::new(),
            app_picker_windows: Vec::new(),
            pending_app_windows: Vec::new(),
            app_windows_opening: 0,
            mirror_default_volume,
            windows_hello_enabled,
            mirror_wheel_pixels_per_line: wheel_atomic,
            camera_windows: Vec::new(),
            had_media_window: false,
            media_mesh_paused: false,
            media_notifications_suspended: false,
            clipboard_retry: ClipboardRetryState::default(),
            file_notifications: FileReceiveNotificationState::default(),
            custom_notify_store: Arc::new(Mutex::new(
                crate::custom_notify::CustomNotifyStore::default(),
            )),
            custom_notify_window: None,
            custom_notify_opening: false,
            custom_notify_count: 0,
            notification_history: NotificationHistory::default(),
            notification_filter: NotificationFilter::All,
            notifications_settings_open: false,
            sound_picker_open: false,
            last_conn_notice: None,
            clock_origin: Instant::now(),
            clipboard_connecting: false,
            clipboard_connect_started: None,
            clipboard_user_disconnected: false,
            meshes: Default::default(),
            mesh_reply: None,
            next_mesh_check: Instant::now(),
            notif_permission: crate::tray::NotificationPermission::Unknown,
            device_name_input,
            mirror_volume_input,
            mirror_wheel_input,
            manual_addr_input,
            manual_probe_connect_mesh: false,
            scroll_handles: std::cell::RefCell::new(std::collections::HashMap::new()),
            scroll_drag: None,
            scrollbars: std::cell::RefCell::new(std::collections::HashMap::new()),
            scroll_last_offset: std::cell::RefCell::new(std::collections::HashMap::new()),
            shelf_window: None,
            shelf_visible: false,
            shelf_hide_at: None,
            update_state: UpdateState::Idle,
        };

        cx.observe_window_appearance(window, |this, _window, cx| {
            this.appearance = cx.window_appearance();
            cx.notify();
        })
        .detach();

        // Automatic re-enrollment changed the DID several times on startup and
        // left HyperOS subscriptions/share targets pointing at stale identities.
        // Keep the stable enrolled identity by default; migration is explicit
        // opt-in only for deliberate experiments.
        if !cfg!(test) && std::env::var_os("MCL_AUTO_MIGRATE_IDENTITY").is_some() {
            login::migrate_platform_identity_if_needed(
                Arc::clone(&view.login_events),
                view.login_generation,
                Arc::new(|| {}),
            );
        }
        view.spawn_poller(cx);
        view
    }

    /// The tab that is showing (tests read it after a simulated click).
    #[cfg(all(test, feature = "headless-tests"))]
    fn current_tab(&self) -> Tab {
        self.tab
    }

    /// Registers the hidden shelf window created alongside the panel.
    pub(crate) fn attach_shelf(
        &mut self,
        shelf: gpui::WindowHandle<crate::drop_shelf::DropShelfView>,
    ) {
        self.shelf_window = Some(shelf);
    }

    /// Never silently retarget a drop when discovery loses the chosen phone.
    pub(crate) fn quick_target(&self) -> Option<&Peer> {
        match self.settings.pinned_did.as_deref() {
            Some(did) => self
                .peers
                .iter()
                .find(|peer| peer.did.eq_ignore_ascii_case(did)),
            None => self.peers.first(),
        }
    }

    pub(crate) fn missing_target(&self) -> bool {
        self.settings.pinned_did.is_some() && self.quick_target().is_none()
    }

    fn has_mesh(&self) -> bool {
        !self.meshes.active.is_empty()
    }
    fn clear_meshes(&mut self) {
        self.notification_states.clear();
        self.meshes = Default::default();
        self.mesh_reply = None;
        self.clipboard_connecting = false;
        self.clipboard_connect_started = None;
        self.manual_probe_connect_mesh = false;
    }

    fn sync_candidates(&self, now: f64) -> Vec<(String, std::net::SocketAddr)> {
        let mut seen = std::collections::HashSet::new();
        let mut addresses = std::collections::HashSet::new();
        self.peers
            .iter()
            .filter(|p| p.same_account && !p.did.is_empty() && p.port != 0)
            .filter(|p| {
                self.settings.clipboard || self.settings.notification_sources.includes(&p.did)
            })
            .filter(|p| self.meshes.ready(&p.did, now))
            .filter_map(|p| {
                let id = p.did.to_ascii_uppercase();
                let addr = format!("{}:{}", p.ip, p.port)
                    .parse::<std::net::SocketAddr>()
                    .ok()?;
                (seen.insert(id.clone()) && addresses.insert(addr)).then_some((id, addr))
            })
            .collect()
    }

    fn check_meshes(&mut self) -> bool {
        let now = self.now_secs();
        let expired = self.meshes.expire(now);
        let mut changed = !expired.is_empty();
        for did in expired {
            self.push_log(LogEntry::warn(format!("设备 {did} 同步超时，将单独重试")));
        }
        if let Some(reply) = self.mesh_reply.take() {
            match reply.try_recv() {
                Ok(ids) => {
                    let before = self.meshes.active.clone();
                    for id in &before {
                        if !ids.contains(id) {
                            self.meshes.lost(id, now);
                        }
                    }
                    for id in ids {
                        self.meshes.synced(&id);
                    }
                    changed |= before != self.meshes.active;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => self.mesh_reply = Some(reply),
                Err(_) => {}
            }
        }
        if self.has_mesh() && self.mesh_reply.is_none() && Instant::now() >= self.next_mesh_check {
            self.mesh_reply = self.service.mesh_snapshot();
            self.next_mesh_check = Instant::now() + Duration::from_secs(3);
        }
        changed
    }

    // The main list promotes the preferred phone. Cycle in a stable order
    // instead, otherwise three or more devices would bounce between two.
    fn switch_order(&self) -> Vec<&Peer> {
        let mut peers: Vec<_> = self.peers.iter().collect();
        peers.sort_by(|a, b| {
            b.same_account
                .cmp(&a.same_account)
                .then_with(|| a.name.cmp(&b.name))
                .then_with(|| a.did.cmp(&b.did))
        });
        peers
    }

    fn next_target(&self) -> Option<String> {
        let peers = self.switch_order();
        let index = self
            .quick_target()
            .and_then(|current| peers.iter().position(|p| p.did == current.did))
            .map_or(0, |i| (i + 1) % peers.len());
        peers.get(index).map(|peer| peer.did.clone())
    }

    pub(crate) fn shelf_peers(&self) -> Vec<Peer> {
        self.peers.clone()
    }

    /// Whether discovery is currently running (shown on the shelf).
    pub(crate) fn shelf_discovering(&self) -> bool {
        self.discovering
    }

    /// Whether the receiver service is running (shown on the shelf).
    pub(crate) fn shelf_is_running(&self) -> bool {
        self.service.is_running()
    }

    /// Starts a send initiated by dropping files onto a specific device card or
    /// pill in the quick-send shelf (falling back to the default preferred peer).
    pub(crate) fn shelf_send_files_to(
        &mut self,
        files: Vec<std::path::PathBuf>,
        target_did: Option<&str>,
        cx: &mut Context<Self>,
    ) -> Result<String, String> {
        if files.is_empty() {
            return Err("只能发送常规文件".to_owned());
        }
        if self.service.is_busy() {
            return Err("已有任务正在进行，请稍候再试".to_owned());
        }
        let peer = match target_did {
            Some(did) => self.peers.iter().find(|p| p.did.eq_ignore_ascii_case(did)),
            None => self.quick_target(),
        };
        let Some(peer) = peer.cloned() else {
            if target_did.is_none() && self.missing_target() {
                return Err("首选设备不在附近，请切换设备".to_owned());
            }
            if target_did.is_some() {
                return Err("目标设备不在附近，请重新选择设备".to_owned());
            }
            if self.service.is_running() && !self.discovering && self.service.discover() {
                self.discovering = true;
            }
            return Err("未发现附近的小米设备，请先打开手机上的「小米互传」".to_owned());
        };
        let count = files.len();
        let label = if count == 1 {
            files[0].file_name().map_or_else(
                || "文件".to_owned(),
                |name| name.to_string_lossy().into_owned(),
            )
        } else {
            format!("{count} 个文件")
        };
        self.pending_send_name.clone_from(&label);
        if !self.service.send(&peer, files) {
            return Err("发送失败：接收服务未启动或正忙".to_owned());
        }
        self.log.push(LogEntry::info(format!(
            "正在发送 {label} 到 {}…",
            peer.name
        )));
        self.shelf_hide_at = Some(Instant::now() + Duration::from_millis(2400));
        cx.notify();
        Ok(format!("正在发送 {label} 到 {}…", peer.name))
    }

    /// Hides the quick-send shelf and clears its pending auto-hide state.
    pub(crate) fn dismiss_shelf(&mut self, cx: &mut Context<Self>) {
        crate::tray::hide_shelf_window();
        self.shelf_visible = false;
        self.shelf_hide_at = None;
        self.kept_panel_for_drag = false;
        cx.notify();
    }

    fn local_time_hhmm() -> String {
        use windows::Win32::System::SystemInformation::GetLocalTime;
        let local = unsafe { GetLocalTime() };
        format!("{:02}:{:02}", local.wHour, local.wMinute)
    }

    fn peer_display_name(&self, did: &str) -> String {
        self.peers
            .iter()
            .find(|peer| peer.did.eq_ignore_ascii_case(did))
            .map(|peer| peer.name.clone())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| did.to_owned())
    }

    fn switch_tab(&mut self, next: Tab) {
        if next != self.tab {
            self.tab = next;
            self.tab_epoch = self.tab_epoch.wrapping_add(1);
        }
        if next == Tab::Notifications {
            self.notification_history.mark_all_read();
        }
    }

    fn to_toast_activation(action: &NotificationAction) -> Option<crate::tray::ToastActivation> {
        match action {
            NotificationAction::RevealFiles {
                paths,
                fallback_dir,
            } => Some(crate::tray::ToastActivation::RevealFiles {
                paths: paths.iter().map(std::path::PathBuf::from).collect(),
                fallback_dir: std::path::PathBuf::from(fallback_dir),
            }),
            NotificationAction::OpenPhoneApp {
                peer_did,
                peer_addr,
                package_name,
                app_name,
            } => Some(crate::tray::ToastActivation::OpenPhoneApp {
                peer_did: peer_did.clone(),
                peer_addr: peer_addr.clone(),
                package_name: package_name.clone(),
                app_name: app_name.clone(),
            }),
            NotificationAction::CopyClipboardText { text } => {
                Some(crate::tray::ToastActivation::CopyClipboardText { text: text.clone() })
            }
            NotificationAction::OpenTab { tab } => {
                Some(crate::tray::ToastActivation::OpenTab { tab: tab.clone() })
            }
            NotificationAction::ApproveTransfer { .. } => {
                Some(crate::tray::ToastActivation::OpenTab {
                    tab: "notifications".to_owned(),
                })
            }
        }
    }

    fn execute_notification_action(&mut self, action: NotificationAction, cx: &mut Context<Self>) {
        match action {
            NotificationAction::RevealFiles {
                paths,
                fallback_dir,
            } => {
                let paths: Vec<std::path::PathBuf> =
                    paths.into_iter().map(std::path::PathBuf::from).collect();
                let fallback = if fallback_dir.trim().is_empty() {
                    self.settings.inbox_dir()
                } else {
                    std::path::PathBuf::from(fallback_dir)
                };
                crate::tray::reveal_files_in_explorer(&paths, &fallback);
            }
            NotificationAction::OpenPhoneApp {
                peer_did,
                peer_addr,
                package_name,
                app_name,
            } => {
                self.open_app_from_notification(
                    crate::tray::ToastActivation::OpenPhoneApp {
                        peer_did,
                        peer_addr,
                        package_name,
                        app_name,
                    },
                    cx,
                );
            }
            NotificationAction::CopyClipboardText { text } => {
                if !text.is_empty() {
                    let _ = SystemPasteboard::new().write_text_local_only(&text);
                    self.banner = Some(Banner::transient("已复制到剪贴板", text));
                }
                self.switch_tab(Tab::Clipboard);
                if SERVICE_ENABLED.load(Ordering::SeqCst) {
                    self.reveal();
                    crate::tray::show_panel_window();
                }
                cx.notify();
            }
            NotificationAction::OpenTab { tab } => {
                let target = match tab.as_str() {
                    "clipboard" => Tab::Clipboard,
                    "notifications" => Tab::Notifications,
                    "account" => Tab::Account,
                    "settings" => Tab::Settings,
                    _ => Tab::Share,
                };
                self.switch_tab(target);
                if SERVICE_ENABLED.load(Ordering::SeqCst) {
                    self.reveal();
                    crate::tray::show_panel_window();
                }
                cx.notify();
            }
            NotificationAction::ApproveTransfer { .. } => {
                self.switch_tab(Tab::Notifications);
                if SERVICE_ENABLED.load(Ordering::SeqCst) {
                    self.reveal();
                    crate::tray::show_panel_window();
                }
                cx.notify();
            }
        }
    }

    fn respond_file_offer(&mut self, offer_id: u64, accept: bool, cx: &mut Context<Self>) {
        let _ = self.service.respond_file_offer(offer_id, accept);
        self.notification_history.resolve_approval(offer_id, accept);
        if let Ok(mut guard) = self.custom_notify_store.lock() {
            guard.resolve_approval(offer_id);
        }
        self.sync_custom_notify_window(cx);
        if accept {
            self.banner = Some(Banner::transient(
                "已接受文件传输",
                "正在接收来自手机的文件…",
            ));
            self.push_log(LogEntry::success(format!("已批准传入文件请求 #{offer_id}")));
        } else {
            self.banner = Some(Banner::transient(
                "已拒绝文件传输",
                "已拒收该次传入文件请求",
            ));
            self.push_log(LogEntry::warn(format!("已拒绝传入文件请求 #{offer_id}")));
        }
        cx.notify();
    }

    fn post_notification(&mut self, post: NotificationPost<'_>) {
        let prefs = self.settings.notification_prefs.clone();
        if !prefs.is_category_enabled(post.category) {
            return;
        }
        self.notification_history.record(NotificationRecord {
            id: post.id.clone(),
            category: post.category,
            title: post.title.clone(),
            subtitle: post.subtitle.clone(),
            body: post.body.clone(),
            time_label: Self::local_time_hhmm(),
            success: post.success,
            unread: self.tab != Tab::Notifications,
            action: post.action.clone(),
            approval: None,
        });
        if !prefs.should_show_popup(post.category) {
            return;
        }
        let activation = post.action.as_ref().and_then(Self::to_toast_activation);
        let play_sound = !post.silent && prefs.should_play_sound(post.category);
        match prefs.style {
            mc_core::file_notification::NotificationStyle::Custom => {
                if let Ok(mut guard) = self.custom_notify_store.lock() {
                    guard.post_message(crate::custom_notify::CustomMessage {
                        id: post.id,
                        category: post.category,
                        title: post.title,
                        subtitle: post.subtitle,
                        body: post.body,
                        icon: post.icon,
                        success: post.success,
                        activation,
                        ttl: Some(Duration::from_secs(u64::from(
                            prefs.effective_duration_secs(),
                        ))),
                    });
                }
                if play_sound && SERVICE_ENABLED.load(Ordering::SeqCst) {
                    crate::tray::play_notification_sound(&prefs);
                }
            }
            mc_core::file_notification::NotificationStyle::System => {
                if SERVICE_ENABLED.load(Ordering::SeqCst) {
                    crate::tray::notify_system_with_prefs(
                        &post.title,
                        &post.body,
                        &prefs,
                        post.toast_tag,
                        post.toast_group,
                        !play_sound,
                        activation,
                    );
                }
            }
            mc_core::file_notification::NotificationStyle::Off => {}
        }
    }

    fn dispatch_file_received_notification(
        &mut self,
        notif: &mc_core::file_notification::FileReceiveNotification,
        cx: &mut Context<Self>,
    ) {
        let prefs = self.settings.notification_prefs.clone();
        if !prefs.is_category_enabled(NotificationCategory::FileReceive) {
            return;
        }
        let action = NotificationAction::RevealFiles {
            paths: notif.paths.clone(),
            fallback_dir: notif.fallback_dir.clone(),
        };
        self.notification_history.record(NotificationRecord {
            id: notif.notification_id.clone(),
            category: NotificationCategory::FileReceive,
            title: notif.title.clone(),
            subtitle: Some("点击在资源管理器中定位并选中文件".to_owned()),
            body: notif.body.clone(),
            time_label: Self::local_time_hhmm(),
            success: true,
            unread: self.tab != Tab::Notifications,
            action: Some(action.clone()),
            approval: None,
        });
        if !prefs.should_show_popup(NotificationCategory::FileReceive) {
            return;
        }
        let play_sound =
            !notif.is_update && prefs.should_play_sound(NotificationCategory::FileReceive);
        match prefs.style {
            mc_core::file_notification::NotificationStyle::Custom => {
                let ttl = Duration::from_secs(u64::from(prefs.effective_duration_secs()));
                if let Ok(mut guard) = self.custom_notify_store.lock() {
                    guard.post_file_received(notif, ttl);
                }
                if play_sound && SERVICE_ENABLED.load(Ordering::SeqCst) {
                    crate::tray::play_notification_sound(&prefs);
                }
                self.sync_custom_notify_window(cx);
            }
            mc_core::file_notification::NotificationStyle::System => {
                if SERVICE_ENABLED.load(Ordering::SeqCst) {
                    crate::tray::notify_system_with_prefs(
                        &notif.title,
                        &notif.body,
                        &prefs,
                        Some(&notif.notification_id),
                        Some(mc_core::file_notification::NOTIFICATION_GROUP),
                        !play_sound,
                        Self::to_toast_activation(&action),
                    );
                }
            }
            mc_core::file_notification::NotificationStyle::Off => {}
        }
    }

    fn dispatch_warning_notification(
        &mut self,
        id: String,
        title: &str,
        body: &str,
        cx: &mut Context<Self>,
    ) {
        self.post_notification(NotificationPost {
            id,
            category: NotificationCategory::System,
            title: title.to_owned(),
            subtitle: None,
            body: body.to_owned(),
            icon: ui::Icon::Warning,
            success: false,
            silent: false,
            action: None,
            toast_tag: None,
            toast_group: None,
        });
        self.sync_custom_notify_window(cx);
    }

    fn tick_custom_notifications(&mut self, cx: &mut Context<Self>) {
        let (count, expired_any) = if let Ok(mut guard) = self.custom_notify_store.lock() {
            let expired = guard.prune_expired(Instant::now());
            (guard.items.len(), expired)
        } else {
            (0, false)
        };
        if count == 0 {
            if let Some(handle) = self.custom_notify_window.take() {
                let _ = handle.update(cx, |_, window, _| window.remove_window());
            }
            return;
        }
        if expired_any || count != self.custom_notify_count || self.custom_notify_window.is_none() {
            self.sync_custom_notify_window(cx);
        } else if let Some(handle) = self.custom_notify_window.as_ref()
            && handle.update(cx, |_, _, cx| cx.notify()).is_err()
        {
            self.custom_notify_window = None;
            self.sync_custom_notify_window(cx);
        }
    }

    fn sync_custom_notify_window(&mut self, cx: &mut Context<Self>) {
        let count = self
            .custom_notify_store
            .lock()
            .map(|guard| guard.items.len())
            .unwrap_or(0);
        self.custom_notify_count = count;
        if count == 0 {
            if let Some(handle) = self.custom_notify_window.take() {
                let _ = handle.update(cx, |_, window, _| window.remove_window());
            }
            return;
        }
        if let Some(handle) = self.custom_notify_window.as_ref() {
            let height = crate::custom_notify::overlay_height(count);
            if handle
                .update(cx, |_, window, cx| {
                    crate::tray::position_custom_notify_window(
                        window,
                        crate::custom_notify::NOTIFY_W,
                        height,
                    );
                    window.bounds_changed(cx);
                    cx.notify();
                })
                .is_ok()
            {
                return;
            }
            self.custom_notify_window = None;
        }
        if self.custom_notify_opening {
            return;
        }
        self.custom_notify_opening = true;
        let bounds = crate::custom_notify::overlay_bounds(cx, count);
        let height = crate::custom_notify::overlay_height(count);
        let store = Arc::clone(&self.custom_notify_store);
        let opened = cx.open_window(
            gpui::WindowOptions {
                window_bounds: Some(gpui::WindowBounds::Windowed(bounds)),
                window_background: gpui::WindowBackgroundAppearance::Opaque,
                titlebar: Some(gpui::TitlebarOptions {
                    title: Some(SharedString::from("MiConnectLite 通知")),
                    appears_transparent: true,
                    ..Default::default()
                }),
                focus: false,
                show: true,
                kind: gpui::WindowKind::PopUp,
                is_movable: false,
                is_resizable: false,
                is_minimizable: false,
                ..Default::default()
            },
            move |window, cx| {
                crate::tray::position_custom_notify_window(
                    window,
                    crate::custom_notify::NOTIFY_W,
                    height,
                );
                window.bounds_changed(cx);
                cx.new(|_| crate::custom_notify::CustomNotifyView::new(store))
            },
        );
        cx.spawn(async move |this, cx| {
            let result = opened.await;
            let _ = this.update(cx, |this, cx| {
                this.custom_notify_opening = false;
                let Ok(handle) = result else {
                    return;
                };
                let current_count = this
                    .custom_notify_store
                    .lock()
                    .map(|guard| guard.items.len())
                    .unwrap_or(0);
                if current_count == 0 {
                    let _ = handle.update(cx, |_, window, _| window.remove_window());
                    return;
                }
                let current_height = crate::custom_notify::overlay_height(current_count);
                let _ = handle.update(cx, |_, window, cx| {
                    crate::tray::position_custom_notify_window(
                        window,
                        crate::custom_notify::NOTIFY_W,
                        current_height,
                    );
                    window.bounds_changed(cx);
                    cx.notify();
                });
                this.custom_notify_count = current_count;
                this.custom_notify_window = Some(handle);
            });
        })
        .detach();
    }

    /// Background poll loop that folds worker events into the view.
    ///
    /// 60ms rather than 150ms: the tray's show/hide requests are picked up
    /// here, and the open/close animations should start on the click, not a
    /// sixth of a second later. The tick only swaps two atomics and drains a
    /// usually-empty event queue. The timer is the executor's, not smol's, so
    /// a test clock can advance it.
    fn spawn_poller(&self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(POLL_INTERVAL).await;
                let _ = this.update(cx, |view, cx| {
                    if crate::tray::take_app_quit_request() {
                        crate::QUITTING.store(true, Ordering::SeqCst);
                        cx.quit();
                        return;
                    }
                    let mut changed = view.poll();
                    changed |= view
                        .notification_editor
                        .as_mut()
                        .is_some_and(AppEditor::poll);
                    changed |= view.advance_app_launches(cx);
                    changed |= view.reconcile_media_windows(cx);
                    changed |= view.tick_scrollbars(cx);
                    view.tick_custom_notifications(cx);
                    if let Some(notif) = view.file_notifications.poll(view.now_secs()) {
                        view.dispatch_file_received_notification(&notif, cx);
                    }
                    let mut activations = crate::tray::take_toast_activations();
                    if let Ok(mut guard) = view.custom_notify_store.lock() {
                        activations.append(&mut guard.pending_activations);
                    }
                    for activation in activations {
                        match activation {
                            crate::tray::ToastActivation::OpenPhoneApp { .. } => {
                                view.open_app_from_notification(activation, cx);
                                changed = true;
                            }
                            crate::tray::ToastActivation::RevealFiles {
                                paths,
                                fallback_dir,
                            } => {
                                let fallback = if fallback_dir.as_os_str().is_empty() {
                                    view.settings.inbox_dir()
                                } else {
                                    fallback_dir
                                };
                                crate::tray::reveal_files_in_explorer(&paths, &fallback);
                            }
                            crate::tray::ToastActivation::CopyClipboardText { text } => {
                                view.execute_notification_action(
                                    NotificationAction::CopyClipboardText { text },
                                    cx,
                                );
                                changed = true;
                            }
                            crate::tray::ToastActivation::OpenTab { tab } => {
                                view.execute_notification_action(
                                    NotificationAction::OpenTab { tab },
                                    cx,
                                );
                                changed = true;
                            }
                            crate::tray::ToastActivation::RespondFileOffer { offer_id, accept } => {
                                view.respond_file_offer(offer_id, accept, cx);
                                changed = true;
                            }
                        }
                    }
                    if let Some(tab) = crate::screenshot::take_tab_request() {
                        view.stage_screenshot(tab, cx);
                        changed = true;
                    }
                    if crate::screenshot::finished() {
                        crate::tray::hide_panel();
                        cx.quit();
                        return;
                    }
                    if let Some(files) = crate::explorer::take_ready() {
                        view.stage_explorer_files(files, cx);
                        view.open_recipient_window(cx);
                    }
                    let toggle = crate::tray::take_toggle_request();
                    if crate::tray::take_show_request()
                        || (toggle && (!view.revealed || view.closing))
                    {
                        cx.set_reduce_motion(!crate::tray::animations_enabled());
                        view.reveal();
                        crate::tray::show_panel_window();
                        changed = true;
                    } else if toggle {
                        view.request_close(cx);
                    }
                    if crate::tray::take_wake_request() {
                        view.handle_system_wake();
                        changed = true;
                    }
                    let shelf_visible = crate::tray::is_shelf_window_visible();
                    if view.shelf_visible != shelf_visible {
                        view.shelf_visible = shelf_visible;
                        if !shelf_visible {
                            view.shelf_hide_at = None;
                        }
                    }
                    if crate::tray::take_shelf_show_request() {
                        if view.revealed && !view.closing && crate::tray::is_panel_window_visible()
                        {
                            // The main panel is open: keep it as the drop target
                            // and cancel any pending focus-loss close instead of
                            // covering it with the compact shelf.
                            view.auto_close_at = None;
                            view.kept_panel_for_drag = true;
                            changed = true;
                        } else {
                            crate::tray::show_shelf_window();
                            view.shelf_visible = true;
                            view.shelf_hide_at = None;
                            view.kept_panel_for_drag = false;
                            if let Some(shelf) = view.shelf_window {
                                let _ = shelf.update(cx, |shelf, window, cx| {
                                    // `show_shelf_window` resizes the hidden HWND via synchronous
                                    // `SetWindowPos` while `App` is borrowed, so GPUI's `on_resize`
                                    // callback cannot re-enter to update `viewport_size`. Sync it
                                    // here so card layout and drop hitboxes match `SHELF_W x SHELF_H`.
                                    window.bounds_changed(cx);
                                    shelf.reset();
                                    cx.notify();
                                });
                            }
                            if view.peers.is_empty() && !view.discovering && view.service.discover()
                            {
                                view.discovering = true;
                            }
                            changed = true;
                        }
                    }
                    if crate::tray::take_shelf_release_request() {
                        if view.kept_panel_for_drag {
                            // Let the OLE drop finish before restoring focus.
                            view.reactivate_panel_at =
                                Some(Instant::now() + Duration::from_millis(220));
                        } else if view.shelf_visible {
                            let _ = view
                                .shelf_hide_at
                                .get_or_insert_with(|| Instant::now() + Duration::from_millis(360));
                        }
                    }
                    if view
                        .reactivate_panel_at
                        .is_some_and(|deadline| Instant::now() >= deadline)
                    {
                        view.reactivate_panel_at = None;
                        view.kept_panel_for_drag = false;
                        if view.revealed && !view.closing {
                            crate::tray::activate_panel_window();
                        }
                    }
                    if view
                        .auto_close_at
                        .is_some_and(|deadline| Instant::now() >= deadline)
                    {
                        view.auto_close_at = None;
                        if view.revealed
                            && !view.closing
                            && !view.panel_was_active
                            && !NATIVE_DIALOG_ACTIVE.load(Ordering::SeqCst)
                        {
                            view.request_close(cx);
                        }
                    }
                    if view
                        .shelf_hide_at
                        .is_some_and(|deadline| Instant::now() >= deadline)
                    {
                        view.shelf_hide_at = None;
                        crate::tray::hide_shelf_window();
                        view.shelf_visible = false;
                        changed = true;
                    }
                    if view.shelf_visible
                        && let Some(shelf) = view.shelf_window
                    {
                        let _ = shelf.update(cx, |_shelf, _window, cx| cx.notify());
                    }
                    if changed {
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    /// Marks the panel as shown: the next frame starts the open animation.
    fn reveal(&mut self) {
        self.revealed = true;
        self.closing = false;
        self.auto_close_at = None;
        self.kept_panel_for_drag = false;
        self.reactivate_panel_at = None;
    }

    /// Dismisses the panel with the close animation, then hides the window.
    ///
    /// A close already in flight is left alone, and a reveal that lands while
    /// the animation plays wins: the pending hide then does nothing.
    pub fn request_close(&mut self, cx: &mut Context<Self>) {
        self.auto_close_at = None;
        self.reactivate_panel_at = None;
        self.kept_panel_for_drag = false;
        if self.closing {
            return;
        }
        if !self.revealed {
            // The view already believes it is hidden; make sure Win32 agrees
            // so the panel can never be left visible with no way to dismiss.
            crate::tray::hide_panel();
            schedule_idle_working_set_trim();
            return;
        }
        if cx.reduce_motion() || !crate::tray::animations_enabled() {
            crate::tray::hide_panel();
            self.revealed = false;
            schedule_idle_working_set_trim();
            cx.notify();
            return;
        }
        self.closing = true;
        self.close_epoch = self.close_epoch.wrapping_add(1);
        let epoch = self.close_epoch;
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(CLOSE_ANIMATION).await;
            let _ = this.update(cx, |view, cx| {
                if view.closing && view.close_epoch == epoch {
                    crate::tray::hide_panel();
                    view.closing = false;
                    view.revealed = false;
                    schedule_idle_working_set_trim();
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Appends a log line both to the in-memory flyout and to the rotating log file.
    fn push_log(&mut self, entry: LogEntry) {
        let tag = match entry.level {
            ui::LogLevel::Info => "INFO",
            ui::LogLevel::Success => "OK",
            ui::LogLevel::Warn => "WARN",
            ui::LogLevel::Error => "ERROR",
        };
        crate::logger::write_line(tag, &entry.message);
        self.log.push(entry);
    }

    /// Monotonic seconds elapsed since this view was created (clock for `mc-core::clipboard`).
    fn now_secs(&self) -> f64 {
        self.clock_origin.elapsed().as_secs_f64()
    }

    /// Sorts `self.peers` keeping the pinned device first, then same-account
    /// peers, then phones before other computers.
    fn sort_peers_with_pin(&mut self) {
        let pinned = self.settings.pinned_did.as_deref();
        self.peers.sort_by(|a, b| {
            let a_pin = pinned.is_some_and(|p| p.eq_ignore_ascii_case(&a.did));
            let b_pin = pinned.is_some_and(|p| p.eq_ignore_ascii_case(&b.did));
            b_pin
                .cmp(&a_pin)
                .then_with(|| b.same_account.cmp(&a.same_account))
                .then_with(|| a.is_computer().cmp(&b.is_computer()))
                .then_with(|| a.name.cmp(&b.name))
                .then_with(|| a.did.cmp(&b.did))
        });
    }

    fn apply_display_name(&mut self, peer: &mut Peer) {
        let key = peer.did.to_ascii_uppercase();
        let original = if peer.name.trim().is_empty() || peer.name.eq_ignore_ascii_case(&peer.did) {
            "小米设备".to_owned()
        } else {
            peer.name.clone()
        };
        self.advertised_names.insert(key.clone(), original.clone());
        peer.name = self
            .settings
            .model_aliases
            .get(&key)
            .cloned()
            .unwrap_or(original);
    }

    fn save_model(&mut self, name: &str, cx: &mut Context<Self>) {
        let Some(key) = self.editing_model.clone() else {
            return;
        };
        let name = name.trim();
        if name.chars().count() > 48 || name.chars().any(char::is_control) {
            self.banner = Some(Banner::error("型号请使用 48 个字符以内的单行文字"));
            cx.notify();
            return;
        }
        if name.is_empty() {
            self.settings.model_aliases.remove(&key);
        } else {
            self.settings
                .model_aliases
                .insert(key.clone(), name.to_owned());
        }
        self.settings.save();
        if let Some(peer) = self
            .peers
            .iter_mut()
            .find(|peer| peer.did.eq_ignore_ascii_case(&key))
        {
            peer.name = self
                .settings
                .model_aliases
                .get(&key)
                .or_else(|| self.advertised_names.get(&key))
                .cloned()
                .unwrap_or_else(|| "小米设备".to_owned());
        }
        self.editing_model = None;
        self.device_list_open = false;
        cx.notify();
    }

    fn choose_target(&mut self, did: Option<String>, cx: &mut Context<Self>) {
        self.editing_model = None;
        self.device_list_open = false;
        if let Some(id) = did.as_deref()
            && !self
                .peers
                .iter()
                .any(|peer| peer.did.eq_ignore_ascii_case(id))
        {
            self.banner = Some(Banner::error("设备列表已变化，请重新选择"));
            cx.notify();
            return;
        }
        self.settings.pinned_did = did;
        self.settings.save();
        self.sort_peers_with_pin();
        let target = self.quick_target().map(|peer| peer.name.clone());
        self.push_log(LogEntry::info(format!(
            "快传目标：{}",
            target.as_deref().unwrap_or("自动选择")
        )));
        // The preferred recipient only affects file transfers.
        cx.notify();
    }

    /// Updates the advertised device name from the Settings input and restarts the service.
    fn apply_device_name(&mut self, raw: String, cx: &mut Context<Self>) {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            self.banner = Some(Banner::error("本机广播名称不能为空"));
            cx.notify();
            return;
        }
        if trimmed == self.settings.device_name {
            return;
        }
        self.settings.device_name = trimmed.to_owned();
        self.settings.save();
        self.push_log(LogEntry::success(format!(
            "本机广播名称已更新为「{trimmed}」"
        )));
        self.banner = Some(Banner::transient(
            "已保存名称",
            format!("本机广播名称已改为「{trimmed}」，正在重启服务…"),
        ));
        self.restart_service();
        cx.notify();
    }

    /// Updates the selected `lyraDeviceType`, re-enrolling `Cert3` in the
    /// background when signed in so `Cert3` CN, mDNS, Hello, and Mesh stay aligned.
    fn apply_device_type(&mut self, device_type: u8, cx: &mut Context<Self>) {
        let effective = mc_proto::platform::set_lyra_device_type(device_type);
        if effective == self.settings.effective_device_type() {
            return;
        }
        self.settings.device_type = effective;
        self.settings.save();
        let label =
            mc_proto::platform::device_identity_option(effective).map_or("设备", |opt| opt.label);
        self.push_log(LogEntry::info(format!("已选择设备标识符：{label}")));

        let needs_reenroll = self.account_name.is_some()
            && mc_identity::account::StoredAccount::load(
                &mc_identity::account::StoredAccount::default_path(),
            )
            .is_ok()
            && mc_identity::cloud_cert::IdentityCertBundle::load(
                &mc_identity::cloud_cert::IdentityCertBundle::default_path(),
            )
            .ok()
            .map(|b| b.device_type)
                != Some(u32::from(effective));

        if needs_reenroll {
            self.login_in_flight = true;
            self.login_generation = self.login_generation.wrapping_add(1);
            self.banner = Some(Banner::transient(
                "正在更新设备标识符",
                format!("正在为「{label}」签发云端设备证书，完成后将自动重启服务…"),
            ));
            login::enroll_identity_for_device_type(
                effective,
                Arc::clone(&self.login_events),
                self.login_generation,
                Arc::new(|| {}),
            );
        } else {
            self.banner = Some(Banner::transient(
                "设备标识符已切换",
                format!("已切换为「{label}」，正在重启服务…"),
            ));
            self.restart_service();
        }
        cx.notify();
    }

    /// Probes a manually entered `IP:port` peer address and adds it to the device list.
    fn probe_manual_addr(&mut self, raw: String, connect_mesh: bool, cx: &mut Context<Self>) {
        let trimmed = raw.trim().to_owned();
        if trimmed.is_empty() {
            return;
        }
        self.manual_probe_connect_mesh = connect_mesh;
        if !self.service.is_running() {
            self.banner = Some(Banner::error("请先启动接收服务后再手动连接地址"));
            cx.notify();
            return;
        }
        if self.service.probe_manual(trimmed.clone()) {
            self.push_log(LogEntry::info(format!("正在探测地址 {trimmed}…")));
        }
        cx.notify();
    }

    /// Evaluates `mc_core::clipboard::should_auto_connect` and initiates mesh connection when due.
    fn maybe_auto_connect_clipboard(&mut self) -> bool {
        let demand = match (self.settings.clipboard, self.settings.notification_sync) {
            (false, false) => ConnectionDemand::None,
            (true, false) => ConnectionDemand::ClipboardOnly,
            (false, true) => ConnectionDemand::NotificationOnly,
            (true, true) => ConnectionDemand::Both,
        };
        let cert_enrolled = self.account_name.is_some()
            && !self.account_hash.is_empty()
            && self.account_hash != "0000";
        let conditions = AutoConnectConditions {
            connection_demand: demand,
            service_running: self.service.is_running(),
            // The receiver Mesh is always paused for media. Mirror owns its
            // own 00150323 registration and clipboard bridge for the session,
            // so allowing the receiver to reconnect would create a competing
            // registration for the same DID and make HyperOS reject cast.
            mirror_open: self.media_session_active(),
            attempt: ConnectionAttempt {
                connecting: self.clipboard_connecting && !self.settings.clipboard,
                user_disconnected: self.clipboard_user_disconnected,
            },
            account: AccountPrerequisites {
                use_account: self.settings.use_account,
                cert_enrolled,
            },
            service_link: ServiceLinkState {
                clipboard_active: false,
                mesh_synced: false,
            },
        };
        let now = self.now_secs();
        if !should_auto_connect(&self.clipboard_retry, &conditions, now) {
            return false;
        }
        let mut started = false;
        for (id, addr) in self.sync_candidates(now) {
            if self.service.connect_mesh(addr) {
                self.meshes.pending.insert(id.clone(), now);
                self.push_log(LogEntry::info(format!(
                    "正在连接同账号设备 {id}（{addr}）…"
                )));
                started = true;
            }
        }
        started
    }

    fn connect_all(&mut self, cx: &mut Context<Self>) {
        self.clipboard_user_disconnected = false;
        self.meshes.retries.clear();
        self.clipboard_retry = Default::default();
        if !self.service.is_running() {
            self.banner = Some(Banner::error("请先启动接收服务"));
        } else if !self.settings.clipboard {
            self.banner = Some(Banner::error("请先开启跨设备剪贴板"));
        } else if !self.settings.use_account || self.account_name.is_none() {
            self.banner = Some(Banner::error("请先登录小米账号并启用同账号互联"));
        } else if !self.media_session_active() {
            self.maybe_auto_connect_clipboard();
            if !self.discovering && self.service.discover_excluding(self.meshes.active.clone()) {
                self.discovering = true;
            }
        }
        cx.notify();
    }

    fn manual_connect_clipboard(&mut self, cx: &mut Context<Self>) {
        if self.media_session_active() {
            self.banner = Some(Banner::transient(
                "投屏中",
                "剪贴板由投屏通道自动同步，退出投屏后可恢复独立连接",
            ));
            cx.notify();
            return;
        }
        if !self.service.is_running() {
            self.banner = Some(Banner::error("请先启动接收服务"));
            cx.notify();
            return;
        }
        self.clipboard_user_disconnected = false;
        self.clipboard_retry
            .apply(ClipboardRetryEvent::ManualConnect, self.now_secs());
        let manual = self.manual_addr_input.read(cx).text().trim().to_owned();
        if !manual.is_empty() {
            if let Ok(addr) = manual.parse::<std::net::SocketAddr>() {
                if self.service.connect_mesh(addr) {
                    self.clipboard_connecting = true;
                    self.clipboard_connect_started = Some(Instant::now());
                    self.push_log(LogEntry::info(format!("正在手动连接剪贴板 {addr}…")));
                }
                cx.notify();
                return;
            }
            self.probe_manual_addr(manual, true, cx);
            return;
        }
        self.connect_all(cx);
    }

    /// Manually disconnects the clipboard mesh and inhibits auto-reconnect until re-enabled.
    fn manual_disconnect_clipboard(&mut self, cx: &mut Context<Self>) {
        self.clipboard_user_disconnected = true;
        self.clear_meshes();
        let _ = self.service.disconnect_mesh();
        self.push_log(LogEntry::info("已手动断开跨设备剪贴板连接"));
        cx.notify();
    }

    /// Pauses the same-account Mesh while a mirror or phone-camera session is
    /// open, matching the macOS client. The phone's DevRepo can only hold one
    /// immutable device type per DID at a time: keeping the notification Mesh
    /// (`TYPE_PAD`) alive alongside the cast primary (`TYPE_COMPUTER`) makes
    /// HyperOS reject synergy or tear down the mirror when the type changes.
    /// Closing the last media window reconnects the Mesh and resubscribes
    /// notifications automatically.
    ///
    /// Always queue `DisconnectMesh`: an inbound phone link can exist even
    /// when the optimistic `mesh_synced` flag is false. Wait briefly after a
    /// successful command so the receiver's persisted offline transition
    /// reaches the phone before the camera/mirror primary starts handshaking.
    fn pause_mesh_for_media(&mut self) {
        if self.media_mesh_paused {
            return;
        }
        let was_active =
            self.has_mesh() || !self.meshes.pending.is_empty() || self.clipboard_connecting;
        let disconnect_sent = self.service.disconnect_mesh();
        self.clear_meshes();
        if self.settings.notification_sync && !self.media_notifications_suspended {
            self.media_notifications_suspended = self.service.set_notification_sync(false);
        }
        self.media_mesh_paused = true;
        if was_active {
            self.push_log(LogEntry::info(
                "投屏/相机期间已暂停接收端同步连接，结束后自动恢复",
            ));
        }
        if disconnect_sent {
            std::thread::sleep(Duration::from_millis(80));
        }
    }

    /// Whether a mirror, camera, app window or pending launch owns the media slot.
    fn media_session_active(&self) -> bool {
        !self.mirror_windows.is_empty()
            || !self.camera_windows.is_empty()
            || !self.pending_app_windows.is_empty()
            || self.app_windows_opening > 0
    }

    /// Refresh while other devices are synced, but never probe a live link.
    fn mesh_discovery_due(&self, now: Instant) -> bool {
        (!self.has_mesh() || self.settings.clipboard || self.settings.notification_sync)
            && !self.clipboard_user_disconnected
            && self.meshes.pending.is_empty()
            && !self.clipboard_connecting
            && !self.media_session_active()
            && !self.discovering
            && self
                .next_mesh_discovery_at
                .is_some_and(|deadline| now >= deadline)
    }

    /// After Windows wakes from sleep/hibernation, the phone may have switched
    /// networks or UDP ports while the old UDP session looks half-open. Tear
    /// down stale Mesh state, reset the reconnect window, and trigger discovery.
    fn handle_system_wake(&mut self) {
        if !self.service.is_running()
            || self.media_session_active()
            || self.clipboard_user_disconnected
            || !(self.settings.clipboard || self.settings.notification_sync)
        {
            return;
        }
        let _ = self.service.disconnect_mesh();
        self.clear_meshes();
        self.clipboard_retry
            .apply(ClipboardRetryEvent::PeerDisconnected, self.now_secs());
        if !self.discovering && self.service.discover() {
            self.discovering = true;
            self.next_mesh_discovery_at = Some(Instant::now() + Duration::from_secs(8));
        }
        self.push_log(LogEntry::info(
            "系统已从休眠唤醒，正在重新发现设备并恢复同步连接…",
        ));
    }

    /// Prunes closed mirror/camera windows and schedules clipboard resumption once all close.
    fn reconcile_media_windows(&mut self, cx: &mut Context<Self>) -> bool {
        self.mirror_windows
            .retain(|(_, handle)| handle.update(cx, |_, _, _| {}).is_ok());
        self.camera_windows
            .retain(|(_, handle)| handle.update(cx, |_, _, _| {}).is_ok());
        let any_open = !self.mirror_windows.is_empty() || !self.camera_windows.is_empty();
        // A direct app-window launch already owns a mirror session while it
        // waits for the phone to unlock; keep the clipboard mesh paused too.
        let any_media =
            any_open || !self.pending_app_windows.is_empty() || self.app_windows_opening > 0;
        MEDIA_ACTIVE.store(usize::from(any_media), Ordering::Release);
        if self.had_media_window && !any_media {
            self.had_media_window = false;
            if self.media_notifications_suspended && self.settings.notification_sync {
                self.media_notifications_suspended = false;
                if self.service.is_running() {
                    // Do not flip the type-14 clipboard Mesh into a PAD Mesh
                    // in place: HyperOS caches the device type per DID and an
                    // in-place change leaves the next media/cast offer at
                    // status 3. Take it down and let the next connection do a
                    // fresh PAD registration.
                    let _ = self.service.disconnect_mesh();
                    let _ = self.service.set_notification_sync(true);
                    std::thread::sleep(Duration::from_millis(80));
                }
                self.clear_meshes();
                self.clipboard_connecting = false;
                self.clipboard_connect_started = None;
                self.push_log(LogEntry::info("投屏/相机窗口已关闭，正在恢复通知同步"));
            } else {
                self.media_notifications_suspended = false;
            }
            if self.media_mesh_paused {
                self.media_mesh_paused = false;
                self.clipboard_retry
                    .apply(ClipboardRetryEvent::ResumeAfterMirror, self.now_secs());
                self.push_log(LogEntry::info(
                    "投屏/相机窗口已关闭，即将恢复同账号同步连接与通知订阅",
                ));
            }
            schedule_idle_working_set_trim();
            return true;
        }
        self.had_media_window = any_media;
        !any_media && self.maybe_auto_connect_clipboard()
    }

    fn build_mirror_options(&self, peer: &Peer) -> Option<mc_daemon::native_mirror::MirrorOptions> {
        let ip = peer.ip.parse::<std::net::IpAddr>().ok()?;
        let (identity, identity_bundle) = self.service.mirror_identity();
        let sync_clipboard = self.settings.clipboard
            && self.settings.use_account
            && identity_bundle.is_some()
            && self.service.is_running()
            && !self.clipboard_user_disconnected;
        let trust_pub = self
            .settings
            .windows_hello_unlock
            .then(|| crate::trust::load_public_key_pkcs1(&crate::trust::default_key_path()))
            .flatten();
        let hello_avail =
            self.settings.windows_hello_unlock && crate::trust::is_windows_hello_available();
        let reporting_service = self.service.event_reporter();
        let file_router = Arc::clone(&self.service.file_router);
        file_router.update(
            &mc_daemon::receive_probe::ServiceCommand::SetTransferApproval {
                require_approval: self
                    .settings
                    .notification_prefs
                    .transfer
                    .require_transfer_approval,
            },
        );
        file_router.update(&mc_daemon::receive_probe::ServiceCommand::SetInboxDir(
            self.settings.inbox_dir(),
        ));
        Some(mc_daemon::native_mirror::MirrorOptions {
            identity,
            name: self.settings.device_name.clone(),
            peer: std::net::SocketAddr::new(ip, peer.port),
            identity_bundle,
            width: 1080,
            height: 2400,
            duration: None,
            trust_rsa_pub_pkcs1: trust_pub,
            touch_id_available: hello_avail,
            inbox_dir: Some(self.settings.inbox_dir()),
            file_router: Some(file_router),
            on_file_received: Some(Arc::new(move |path, name, bytes| {
                reporting_service.report_received_file(path, name, bytes);
            })),
            sync_clipboard,
        })
    }

    fn current_app_display_scale(&self) -> AppDisplayScale {
        AppDisplayScale::parse(&self.settings.app_display_scale).unwrap_or_default()
    }

    fn set_app_display_scale(&mut self, scale: AppDisplayScale, cx: &mut Context<Self>) {
        self.settings.app_display_scale = scale.as_str().to_owned();
        self.settings.save();
        cx.notify();
    }

    fn scale_changed(cx: &Context<Self>) -> crate::mirror::view::ScaleChanged {
        let root = cx.weak_entity();
        Rc::new(move |scale, app| {
            let _ = root.update(app, |this, cx| this.set_app_display_scale(scale, cx));
        })
    }

    /// Applies and persists mouse-wheel pixels per line to all open windows.
    fn set_mirror_wheel_lines(&mut self, pixels: u32, cx: &mut Context<Self>) {
        let pixels = pixels.clamp(
            mc_mirror::input::MIN_WHEEL_SWIPE_PIXELS_PER_LINE,
            mc_mirror::input::MAX_WHEEL_SWIPE_PIXELS_PER_LINE,
        );
        self.settings.mirror_wheel_pixels_per_line = pixels;
        self.mirror_wheel_pixels_per_line
            .store(pixels, Ordering::Relaxed);
        self.settings.save();
        self.mirror_wheel_input.update(cx, |input, cx| {
            input.set_text(pixels.to_string(), cx);
        });
    }

    /// Parses the wheel sensitivity input; invalid values revert.
    fn apply_mirror_wheel_input(&mut self, raw: String, cx: &mut Context<Self>) {
        match raw.trim().parse::<u32>() {
            Ok(requested) => {
                let pixels = requested.clamp(
                    mc_mirror::input::MIN_WHEEL_SWIPE_PIXELS_PER_LINE,
                    mc_mirror::input::MAX_WHEEL_SWIPE_PIXELS_PER_LINE,
                );
                self.set_mirror_wheel_lines(pixels, cx);
            }
            Err(_) => {
                let current = self.settings.mirror_wheel_pixels_per_line.to_string();
                self.mirror_wheel_input.update(cx, |input, cx| {
                    input.set_text(current, cx);
                });
                self.push_log(LogEntry::warn(
                    "滚轮速度需要输入 1–1024 的整数（手机像素/行）",
                ));
            }
        }
        cx.notify();
    }

    /// Applies and persists a 0–100 local mirror-volume percentage, updating
    /// open mirror windows and subscreens on every explicit save.
    fn set_mirror_volume_percent(&mut self, percent: u32, cx: &mut Context<Self>) {
        let max_percent = mirror_volume_percent(MAX_MIRROR_VOLUME);
        let percent = percent.min(max_percent);
        let volume = f32::from(u16::try_from(percent).unwrap_or(u16::MAX)) / 100.0;
        self.settings.mirror_default_volume = volume;
        self.settings.mirror_layout.last_volume = None;
        self.mirror_default_volume.write(cx, volume);
        self.settings.save();
        self.mirror_volume_input.update(cx, |input, cx| {
            input.set_text(percent.to_string(), cx);
        });
    }

    /// Parses and applies the Settings volume input (`0`–`100`, optional `%`);
    /// invalid text reverts and is reported in the log.
    fn apply_mirror_volume_input(&mut self, raw: String, cx: &mut Context<Self>) {
        let cleaned = raw.trim().trim_end_matches('%').trim();
        let max_percent = mirror_volume_percent(MAX_MIRROR_VOLUME);
        match cleaned.parse::<u32>() {
            Ok(requested) => {
                if requested > max_percent {
                    self.push_log(LogEntry::warn(format!(
                        "音量超出范围，已限制为 {max_percent}%"
                    )));
                }
                self.set_mirror_volume_percent(requested, cx);
            }
            Err(_) => {
                let current = mirror_volume_percent(self.settings.effective_mirror_volume());
                self.mirror_volume_input.update(cx, |input, cx| {
                    input.set_text(current.to_string(), cx);
                });
                self.push_log(LogEntry::warn(format!(
                    "音量需要输入 0–{max_percent} 的整数百分比"
                )));
            }
        }
        cx.notify();
    }

    /// Checks whether the Windows OEM HEVC Video Extension is installed; if absent,
    /// surfaces a warning banner with a one-click Microsoft Store link and returns `false`.
    fn check_hevc_and_warn(&mut self, cx: &mut Context<Self>) -> bool {
        let available = crate::mirror::decoder::is_hevc_decoder_available();
        if !available {
            self.banner = Some(Banner::warning_with_action(
                "未安装 HEVC 视频扩展",
                "未检测到 Windows HEVC 解码器（OEM 扩展），若手机发送 HEVC 画面将无法解码。",
                "前往 Microsoft Store 安装",
                crate::mirror::decoder::HEVC_EXTENSION_STORE_URL,
            ));
            self.push_log(LogEntry::warn(
                "未检测到 Windows HEVC 视频扩展，请前往 Microsoft Store 安装 OEM HEVC 扩展",
            ));
            cx.notify();
        }
        available
    }

    /// Closes any open recent-apps picker window.
    fn close_app_pickers(&mut self, cx: &mut Context<Self>) {
        let handles = std::mem::take(&mut self.app_picker_windows);
        for (_, handle) in handles {
            let _ = handle.update(cx, |_, window, _| window.remove_window());
        }
    }

    /// Closes pickers just after the current effect cycle. A picker's own
    /// click/key listener is still updating its entity while it calls back into
    /// `start_app_window`, so closing the handle synchronously would re-enter
    /// that entity update.
    fn schedule_close_app_pickers(&mut self, cx: &mut Context<Self>) {
        if self.app_picker_windows.is_empty() {
            return;
        }
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1))
                .await;
            let _ = this.update(cx, |this, cx| this.close_app_pickers(cx));
        })
        .detach();
    }

    /// Shows the compact recent-apps picker for「独立应用」without opening or
    /// raising the phone-screen mirror window (macOS `RecentAppsView` parity).
    /// Choosing an app later calls [`Self::start_app_window`], which uses a
    /// private hidden primary session or the already-open mirror as host.
    fn start_independent_app_picker(&mut self, peer: Peer, cx: &mut Context<Self>) {
        if let Some((_, handle)) = self
            .app_picker_windows
            .iter()
            .find(|(did, _)| did == &peer.did)
            && handle
                .update(cx, |_, window, _| window.activate_window())
                .is_ok()
        {
            return;
        }
        self.close_app_pickers(cx);
        let Some(options) = self.build_mirror_options(&peer) else {
            self.push_log(LogEntry::warn(format!(
                "无法打开独立应用选择器：{} 地址无效",
                peer.ip
            )));
            return;
        };
        let root = cx.weak_entity();
        let callback_peer = peer.clone();
        let on_open: crate::mirror::picker::OpenAppCallback =
            Rc::new(move |package, label, app: &mut gpui::App| {
                if let Some(root) = root.upgrade() {
                    let peer = callback_peer.clone();
                    root.update(app, |this, cx| {
                        this.start_app_window(peer.clone(), package.clone(), label.clone(), cx);
                    });
                }
            });
        let title = format!("独立应用 · {}", peer.name);
        let bounds = cx.primary_display().map_or_else(
            || {
                gpui::Bounds::new(
                    gpui::point(px(240.), px(180.)),
                    gpui::size(px(380.), px(430.)),
                )
            },
            |display| {
                let display = display.visible_bounds();
                gpui::Bounds::new(
                    gpui::point(
                        display.origin.x + (display.size.width - px(380.)) / 2.,
                        display.origin.y + (display.size.height - px(430.)) / 2.,
                    ),
                    gpui::size(px(380.), px(430.)),
                )
            },
        );
        let peer_name = peer.name.clone();
        let did = peer.did.clone();
        let opened = cx.open_window(
            gpui::WindowOptions {
                window_bounds: Some(gpui::WindowBounds::Windowed(bounds)),
                window_min_size: Some(gpui::size(px(340.), px(390.))),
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
                cx.new(|cx| {
                    crate::mirror::picker::AppPickerView::new(options, peer_name, on_open, cx)
                })
            },
        );
        cx.spawn(async move |this, cx| match opened.await {
            Ok(handle) => {
                let _ = this.update(cx, |this, cx| {
                    this.app_picker_windows
                        .retain(|(_, handle)| handle.update(cx, |_, _, _| {}).is_ok());
                    this.app_picker_windows.push((did.clone(), handle));
                    cx.notify();
                });
            }
            Err(error) => {
                let _ = this.update(cx, |this, cx| {
                    this.push_log(LogEntry::error(format!("无法打开独立应用选择器：{error}")));
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Opens the mirror window for a phone, or raises it when already open.
    ///
    /// The window owns the session: closing it tears the control channel down.
    fn start_mirror(&mut self, peer: Peer, cx: &mut Context<Self>) {
        if let Some((_, handle)) = self.mirror_windows.iter().find(|(did, _)| *did == peer.did)
            && handle
                .update(cx, |_, window, _| window.activate_window())
                .is_ok()
        {
            return;
        }
        let Some(options) = self.build_mirror_options(&peer) else {
            self.push_log(LogEntry::warn(format!("无法投屏到 {}：地址无效", peer.ip)));
            return;
        };
        let hevc_available = self.check_hevc_and_warn(cx);
        self.pause_mesh_for_media();
        let layout = self.settings.mirror_layout;
        let initial_volume = layout.starting_volume(self.settings.mirror_default_volume);
        let session =
            crate::mirror::MirrorSession::start(options, gpui::size(420, 880), initial_volume);
        let title = format!("投屏 · {}", peer.name);
        let config = crate::mirror::view::MirrorWindowConfig {
            title: title.clone(),
            peer_name: peer.name.clone(),
            initial_volume,
            wheel_pixels_per_line: Arc::clone(&self.mirror_wheel_pixels_per_line),
            default_volume: Some(self.mirror_default_volume.clone()),
            inbox_dir: self.settings.inbox_dir(),
            is_app_window: false,
            display_scale: self.current_app_display_scale(),
            windows_hello_enabled: Arc::clone(&self.windows_hello_enabled),
            hevc_available,
            on_scale_changed: Some(Self::scale_changed(cx)),
            on_show_main: None,
        };
        let bounds = layout.opening_bounds(cx);
        let root = cx.weak_entity();
        let retry_root = root.clone();
        let retry_peer = peer.clone();
        self.app_windows_opening += 1;
        let opened = cx.open_window(
            gpui::WindowOptions {
                window_bounds: Some(gpui::WindowBounds::Windowed(bounds)),
                window_min_size: Some(gpui::size(px(320.), px(540.))),
                is_resizable: true,
                show: true,
                kind: gpui::WindowKind::Normal,
                titlebar: Some(gpui::TitlebarOptions {
                    title: Some(title.into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            move |window, cx| {
                cx.new(|cx| {
                    let mut view = crate::mirror::view::MirrorView::with_session(
                        session,
                        config,
                        move |app| {
                            let root = retry_root.upgrade()?;
                            let root = root.read(app);
                            let peer = root
                                .peers
                                .iter()
                                .find(|p| p.did == retry_peer.did)
                                .unwrap_or(&retry_peer);
                            root.build_mirror_options(peer)
                        },
                        cx,
                    );
                    window.focus(&gpui::Focusable::focus_handle(&view, cx), cx);
                    view.remember_layout(layout, window, cx, move |layout, app| {
                        if let Some(root) = root.upgrade() {
                            root.update(app, |this, cx| {
                                this.settings.mirror_layout = layout;
                                this.settings.save();
                                cx.notify();
                            });
                        }
                    });
                    view
                })
            },
        );
        cx.spawn(async move |this, cx| match opened.await {
            Ok(handle) => {
                let message = format!("正在连接 {} 投屏…", peer.name);
                let _ = this.update(cx, |this, cx| {
                    this.app_windows_opening = this.app_windows_opening.saturating_sub(1);
                    this.mirror_windows.push((peer.did.clone(), handle));
                    this.had_media_window = true;
                    this.push_log(LogEntry::info(message));
                    cx.notify();
                });
            }
            Err(error) => {
                let message = format!("无法打开投屏窗口：{error}");
                let _ = this.update(cx, |this, cx| {
                    this.app_windows_opening = this.app_windows_opening.saturating_sub(1);
                    this.push_log(LogEntry::error(message));
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Opens an app-relay (empty `package`) or standalone app window directly for `peer`.
    ///
    /// The request is queued until the private primary mirror is streaming and
    /// the phone keyguard has cleared. Opening a subscreen earlier makes the
    /// phone show its lock screen (or the previous task for relay) instead of
    /// the requested app.
    fn start_app_window(
        &mut self,
        peer: Peer,
        package: String,
        app_label: String,
        cx: &mut Context<Self>,
    ) {
        // Choosing in (or otherwise launching after) the compact picker closes it.
        self.schedule_close_app_pickers(cx);
        // If the phone is already mirrored, route the app/relay request
        // through that primary session. Besides avoiding a second phone
        // mirror connection, its view already owns the keyguard/Windows Hello
        // flow and will open the subscreen once the phone is unlocked.
        let package_for_view = package.clone();
        let label_for_view = app_label.clone();
        if let Some((_, handle)) = self.mirror_windows.iter().find(|(key, _)| key == &peer.did)
            && handle
                .update(cx, |view, window, cx| {
                    window.activate_window();
                    view.request_subscreen(package_for_view, label_for_view, cx);
                })
                .is_ok()
        {
            return;
        }
        let Some(options) = self.build_mirror_options(&peer) else {
            self.push_log(LogEntry::warn(format!(
                "无法打开应用窗口：{} 地址无效",
                peer.ip
            )));
            return;
        };
        let hevc_available = self.check_hevc_and_warn(cx);
        self.pause_mesh_for_media();
        let scale = self.current_app_display_scale();
        let viewport = initial_app_viewport(scale);
        let primary = crate::mirror::MirrorSession::start(options, gpui::size(420, 880), 0.0);
        let link = primary.link();
        let Some(opener) = link.open_subscreen.clone() else {
            return;
        };
        let send = Arc::clone(&link.send);
        let volume = self.settings.mirror_default_volume;
        let host = primary.start_app_host(Arc::clone(&self.windows_hello_enabled));
        static NEXT_LAUNCH_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let launch_id = NEXT_LAUNCH_ID.fetch_add(1, Ordering::Relaxed);
        let label_preview = if app_label.is_empty() {
            "应用接力".to_owned()
        } else {
            app_label.clone()
        };
        let prompt_state = Arc::new(Mutex::new(
            crate::mirror::launch_prompt::LaunchPromptState {
                kind: crate::mirror::launch_prompt::LaunchPromptKind::WaitingUnlock,
                title: format!("正在打开 {label_preview}"),
                subtitle: peer.name.clone(),
                detail: "等待手机解锁…".to_owned(),
                can_trust_action: false,
                bound: false,
            },
        ));
        let pending = PendingAppWindow {
            launch_id,
            peer,
            package,
            app_label,
            primary,
            opener,
            send,
            host,
            viewport,
            scale,
            volume,
            fit: gpui::size(960, 640),
            hevc_available,
            started_at: Instant::now(),
            last_status_notice: None,
            cancelled: Arc::new(AtomicBool::new(false)),
            prompt_state,
            prompt_window: None,
            prompt_opening: false,
        };
        self.push_log(LogEntry::info(format!(
            "正在打开 {} 独立应用窗口，等待手机投屏就绪…",
            pending.label()
        )));
        self.pending_app_windows.push(pending);
        cx.notify();
    }

    /// Shows or updates the centered main-screen prompt for a pending app launch.
    fn show_pending_launch_prompt(
        &mut self,
        index: usize,
        state: crate::mirror::launch_prompt::LaunchPromptState,
        cx: &mut Context<Self>,
    ) {
        let Some(pending) = self.pending_app_windows.get_mut(index) else {
            return;
        };
        if let Ok(mut guard) = pending.prompt_state.lock() {
            *guard = state;
        }
        if let Some(handle) = pending.prompt_window.as_ref()
            && handle
                .update(cx, |view, window, cx| {
                    view.sync_from_shared();
                    window.activate_window();
                    cx.notify();
                })
                .is_ok()
        {
            return;
        }
        pending.prompt_window = None;
        if pending.prompt_opening {
            return;
        }
        pending.prompt_opening = true;
        let launch_id = pending.launch_id;
        let shared = Arc::clone(&pending.prompt_state);
        let send = Arc::clone(&pending.send);
        let host = Arc::clone(&pending.host);
        let cancelled = Arc::clone(&pending.cancelled);
        let hello_enabled = Arc::clone(&self.windows_hello_enabled);
        let title = format!("MiConnectLite · {}", pending.label());
        let bounds = crate::mirror::launch_prompt::centered_bounds(cx);
        let on_trust: std::rc::Rc<dyn Fn(bool)> = std::rc::Rc::new(move |bound| {
            if !hello_enabled.load(Ordering::Relaxed) {
                return;
            }
            send(if bound {
                mc_daemon::native_mirror::MirrorInputCommand::TrustUnlock { unlock_ui: true }
            } else {
                mc_daemon::native_mirror::MirrorInputCommand::TrustBind { unlock_ui: true }
            });
            if let Ok(mut guard) = host.lock() {
                guard.authenticating = true;
            }
        });
        let on_cancel: std::rc::Rc<dyn Fn(&mut gpui::App)> = std::rc::Rc::new(move |_app| {
            cancelled.store(true, Ordering::Relaxed);
        });
        let opened = cx.open_window(
            gpui::WindowOptions {
                window_bounds: Some(gpui::WindowBounds::Windowed(bounds)),
                is_resizable: false,
                focus: true,
                show: true,
                kind: gpui::WindowKind::Normal,
                titlebar: Some(gpui::TitlebarOptions {
                    title: Some(title.into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            move |_window, cx| {
                cx.new(|_cx| {
                    crate::mirror::launch_prompt::AppLaunchPromptView::new(
                        shared,
                        Some(on_trust),
                        Some(on_cancel),
                    )
                })
            },
        );
        cx.spawn(async move |this, cx| {
            if let Ok(handle) = opened.await {
                let _ = this.update(cx, |this, cx| {
                    if let Some(pending) = this
                        .pending_app_windows
                        .iter_mut()
                        .find(|p| p.launch_id == launch_id)
                    {
                        pending.prompt_opening = false;
                        pending.prompt_window = Some(handle);
                        let _ = handle.update(cx, |view, window, cx| {
                            view.sync_from_shared();
                            window.activate_window();
                            cx.notify();
                        });
                    } else {
                        let _ = handle.update(cx, |_, window, _| window.remove_window());
                    }
                });
            }
        })
        .detach();
    }

    /// Surfaces a standalone-app launch failure prominently on the main screen
    /// (updating any existing launch prompt or opening a centered error prompt)
    /// and posts a Windows toast fallback so it cannot be missed if the tray
    /// panel is closed.
    fn show_launch_failure_prompt(
        &mut self,
        pending: PendingAppWindow,
        reason: &str,
        cx: &mut Context<Self>,
    ) {
        let label = pending.label();
        let title = format!("无法打开 {label}");
        self.banner = Some(Banner::error(format!("{title}：{reason}")));
        self.push_log(LogEntry::error(format!("独立应用窗口失败：{reason}")));
        self.dispatch_warning_notification(
            format!("launch-err-{}", mc_daemon::now_millis()),
            &title,
            reason,
            cx,
        );

        let error_state = crate::mirror::launch_prompt::LaunchPromptState {
            kind: crate::mirror::launch_prompt::LaunchPromptKind::Error,
            title: title.clone(),
            subtitle: pending.peer.name.clone(),
            detail: reason.to_owned(),
            can_trust_action: false,
            bound: false,
        };
        if let Some(handle) = pending.prompt_window.as_ref()
            && handle
                .update(cx, |view, window, cx| {
                    view.set_state(error_state.clone());
                    window.activate_window();
                    cx.notify();
                })
                .is_ok()
        {
            return;
        }
        let shared = Arc::new(Mutex::new(error_state));
        let bounds = crate::mirror::launch_prompt::centered_bounds(cx);
        let opened = cx.open_window(
            gpui::WindowOptions {
                window_bounds: Some(gpui::WindowBounds::Windowed(bounds)),
                is_resizable: false,
                focus: true,
                show: true,
                kind: gpui::WindowKind::Normal,
                titlebar: Some(gpui::TitlebarOptions {
                    title: Some(format!("MiConnectLite · {title}").into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            move |_window, cx| {
                cx.new(|_cx| {
                    crate::mirror::launch_prompt::AppLaunchPromptView::new(shared, None, None)
                })
            },
        );
        cx.spawn(async move |_this, cx| {
            if let Ok(handle) = opened.await {
                let _ = handle.update(cx, |_, window, _| window.activate_window());
            }
        })
        .detach();
    }

    /// Advances queued direct app-window launches once their private primary
    /// session is streaming and the phone is unlocked.
    fn advance_app_launches(&mut self, cx: &mut Context<Self>) -> bool {
        if self.pending_app_windows.is_empty() {
            return false;
        }
        let now = Instant::now();
        let mut changed = false;
        let mut index = 0;
        while index < self.pending_app_windows.len() {
            if self.pending_app_windows[index]
                .cancelled
                .load(Ordering::Relaxed)
            {
                let pending = self.pending_app_windows.remove(index);
                if let Some(handle) = pending.prompt_window.as_ref() {
                    let _ = handle.update(cx, |_, window, _| window.remove_window());
                }
                self.push_log(LogEntry::info(format!("已取消打开 {}", pending.label())));
                changed = true;
                continue;
            }
            let status = self.pending_app_windows[index]
                .host
                .lock()
                .map(|guard| guard.clone())
                .unwrap_or_default();
            if let Some(reason) = status.stopped.clone() {
                let pending = self.pending_app_windows.remove(index);
                self.show_launch_failure_prompt(pending, &reason, cx);
                changed = true;
                continue;
            }
            if status.ready() {
                let pending = self.pending_app_windows.remove(index);
                if let Some(handle) = pending.prompt_window.as_ref() {
                    let _ = handle.update(cx, |_, window, _| window.remove_window());
                }
                if pending.last_status_notice.is_some()
                    && self
                        .banner
                        .as_ref()
                        .and_then(|banner| banner.title.as_deref())
                        == Some("等待手机解锁")
                {
                    self.banner = None;
                }
                match (pending.opener)(
                    pending.package.clone(),
                    pending.viewport,
                    pending.volume,
                    pending.fit,
                ) {
                    Ok(subscreen) => self.open_app_subscreen_window(pending, subscreen, cx),
                    Err(error) => {
                        self.banner = Some(Banner::error(format!("无法启动独立应用窗口：{error}")));
                        self.push_log(LogEntry::error(format!("独立应用窗口失败：{error}")));
                    }
                }
                changed = true;
                continue;
            }
            if status.authenticating || status.locked {
                let label = self.pending_app_windows[index].label();
                let peer_name = self.pending_app_windows[index].peer.name.clone();
                let hello_enabled = self.windows_hello_enabled.load(Ordering::Relaxed);
                let notice = if status.authenticating {
                    format!("正在等待 Windows Hello 解锁确认以打开 {label}…")
                } else if !status.message.is_empty() && status.message != "手机已锁屏" {
                    format!(
                        "手机处于锁屏状态（{}），解锁后将自动打开 {label}",
                        status.message
                    )
                } else if hello_enabled && !status.bound {
                    format!(
                        "手机处于锁屏状态，请解锁手机或点击下方按钮在手机上完成跨端解锁绑定后打开 {label}"
                    )
                } else {
                    format!("手机处于锁屏状态，请先解锁手机后继续打开 {label}")
                };
                if self.pending_app_windows[index]
                    .last_status_notice
                    .as_deref()
                    != Some(notice.as_str())
                {
                    self.pending_app_windows[index].last_status_notice = Some(notice.clone());
                    self.banner = Some(Banner {
                        severity: ui::Severity::Warning,
                        title: Some("等待手机解锁".to_owned()),
                        message: notice.clone(),
                        action: None,
                        expires: None,
                    });
                    self.push_log(LogEntry::info(notice.clone()));
                    self.show_pending_launch_prompt(
                        index,
                        crate::mirror::launch_prompt::LaunchPromptState {
                            kind: if status.authenticating {
                                crate::mirror::launch_prompt::LaunchPromptKind::Authenticating
                            } else {
                                crate::mirror::launch_prompt::LaunchPromptKind::WaitingUnlock
                            },
                            title: format!("正在打开 {label}"),
                            subtitle: peer_name,
                            detail: notice,
                            can_trust_action: hello_enabled
                                && status.locked
                                && !status.authenticating,
                            bound: status.bound,
                        },
                        cx,
                    );
                    changed = true;
                }
            }
            if now.duration_since(self.pending_app_windows[index].started_at)
                >= Duration::from_secs(25)
            {
                let pending = self.pending_app_windows.remove(index);
                let reason = if status.authenticating {
                    "等待 Windows Hello 解锁确认超时，请重试"
                } else if status.locked {
                    "手机仍处于锁屏状态，请先解锁手机；首次使用需先在手机上完成跨端解锁绑定"
                } else {
                    "等待手机投屏就绪超时，请确认手机已允许投屏并保持解锁"
                };
                self.show_launch_failure_prompt(pending, reason, cx);
                changed = true;
                continue;
            }
            index += 1;
        }
        changed
    }

    /// Creates the visible app window after its subscreen request succeeded.
    fn open_app_subscreen_window(
        &mut self,
        pending: PendingAppWindow,
        subscreen: crate::mirror::SubscreenSession,
        cx: &mut Context<Self>,
    ) {
        let PendingAppWindow {
            peer,
            app_label,
            primary,
            scale,
            volume,
            hevc_available,
            ..
        } = pending;
        let title = if app_label.is_empty() {
            format!("应用接力 · {}", peer.name)
        } else {
            format!("{app_label} · {}", peer.name)
        };
        let config = crate::mirror::view::MirrorWindowConfig {
            title: title.clone(),
            peer_name: peer.name.clone(),
            initial_volume: volume,
            wheel_pixels_per_line: Arc::clone(&self.mirror_wheel_pixels_per_line),
            default_volume: Some(self.mirror_default_volume.clone()),
            inbox_dir: self.settings.inbox_dir(),
            is_app_window: true,
            display_scale: scale,
            windows_hello_enabled: Arc::clone(&self.windows_hello_enabled),
            hevc_available,
            on_scale_changed: Some(Self::scale_changed(cx)),
            on_show_main: None,
        };
        let bounds = gpui::Bounds::new(
            gpui::point(px(160.), px(120.)),
            gpui::size(
                px(crate::mirror::view::APP_WINDOW_WIDTH),
                px(crate::mirror::view::APP_WINDOW_HEIGHT),
            ),
        );
        let did = peer.did.clone();
        self.app_windows_opening += 1;
        let opened = cx.open_window(
            gpui::WindowOptions {
                window_bounds: Some(gpui::WindowBounds::Windowed(bounds)),
                window_min_size: Some(gpui::size(px(360.), px(360.))),
                is_resizable: true,
                show: true,
                kind: gpui::WindowKind::Normal,
                titlebar: Some(gpui::TitlebarOptions {
                    title: Some(title.into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            |_window, cx| {
                cx.new(|cx| {
                    crate::mirror::view::MirrorView::with_subscreen(
                        subscreen,
                        Some(primary),
                        config,
                        cx,
                    )
                })
            },
        );
        cx.spawn(async move |this, cx| match opened.await {
            Ok(handle) => {
                let _ = this.update(cx, |this, cx| {
                    this.app_windows_opening = this.app_windows_opening.saturating_sub(1);
                    this.mirror_windows.push((format!("app:{did}"), handle));
                    this.had_media_window = true;
                    this.push_log(LogEntry::info(format!(
                        "已打开独立应用窗口（{}）",
                        peer.name
                    )));
                    cx.notify();
                });
            }
            Err(error) => {
                let _ = this.update(cx, |this, cx| {
                    this.app_windows_opening = this.app_windows_opening.saturating_sub(1);
                    this.push_log(LogEntry::error(format!("无法创建独立应用窗口：{error}")));
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Handles clicking a synced Windows Toast phone notification by launching
    /// the corresponding phone application in a standalone window.
    fn open_app_from_notification(
        &mut self,
        activation: crate::tray::ToastActivation,
        cx: &mut Context<Self>,
    ) {
        let crate::tray::ToastActivation::OpenPhoneApp {
            peer_did,
            peer_addr,
            package_name,
            app_name,
        } = activation
        else {
            return;
        };
        if package_name.is_empty() {
            return;
        }
        let target_peer = self
            .peers
            .iter()
            .find(|p| !peer_did.is_empty() && p.did.eq_ignore_ascii_case(&peer_did))
            .cloned()
            .or_else(|| {
                let addr = peer_addr.parse::<std::net::SocketAddr>().ok()?;
                Some(Peer {
                    did: peer_did.clone(),
                    name: "小米手机".to_owned(),
                    ip: addr.ip().to_string(),
                    port: addr.port(),
                    same_account: true,
                    device_type: None,
                    source: mc_core::peers::PeerSource::Connected,
                })
            })
            .or_else(|| {
                self.peers
                    .iter()
                    .find(|p| p.same_account && !p.is_computer())
                    .cloned()
            });
        if let Some(peer) = target_peer {
            self.start_app_window(peer, package_name, app_name, cx);
        } else {
            self.push_log(LogEntry::warn("点击通知打开应用失败：未找到目标同账号手机"));
        }
    }

    /// Opens the live native phone camera preview window for a same-account peer.
    fn start_camera(&mut self, peer: Peer, cx: &mut Context<Self>) {
        if let Some((_, handle)) = self.camera_windows.iter().find(|(did, _)| *did == peer.did)
            && handle
                .update(cx, |_, window, _| window.activate_window())
                .is_ok()
        {
            return;
        }
        if self.media_session_active() {
            self.banner = Some(Banner::error(
                "请先关闭妙享桌面或当前媒体窗口，再打开手机相机",
            ));
            cx.notify();
            return;
        }
        let Ok(ip) = peer.ip.parse::<std::net::IpAddr>() else {
            self.push_log(LogEntry::warn(format!(
                "无法打开手机相机：{} 地址无效",
                peer.ip
            )));
            return;
        };
        let (identity, Some(bundle)) = self.service.mirror_identity() else {
            self.banner = Some(Banner::error("手机相机需要登录同一小米账号并签发设备证书"));
            cx.notify();
            return;
        };
        let hevc_available = self.check_hevc_and_warn(cx);
        self.pause_mesh_for_media();
        let title = format!("手机相机 · {}", peer.name);
        let session = crate::camera::CameraSession::start(
            identity,
            self.settings.device_name.clone(),
            std::net::SocketAddr::new(ip, peer.port),
            bundle,
            gpui::size(960, 540),
        );
        let bounds = gpui::Bounds::new(
            gpui::point(px(180.), px(140.)),
            gpui::size(px(960.), px(600.)),
        );
        let view_title = title.clone();
        self.app_windows_opening += 1;
        let opened = cx.open_window(
            gpui::WindowOptions {
                window_bounds: Some(gpui::WindowBounds::Windowed(bounds)),
                window_min_size: Some(gpui::size(px(480.), px(360.))),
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
                cx.new(|cx| {
                    crate::camera::view::CameraView::with_session(
                        view_title,
                        session,
                        hevc_available,
                        cx,
                    )
                })
            },
        );
        cx.spawn(async move |this, cx| match opened.await {
            Ok(handle) => {
                let _ = this.update(cx, |this, cx| {
                    this.app_windows_opening = this.app_windows_opening.saturating_sub(1);
                    this.camera_windows.push((peer.did.clone(), handle));
                    this.had_media_window = true;
                    this.push_log(LogEntry::info(format!("正在连接 {} 手机相机…", peer.name)));
                    cx.notify();
                });
            }
            Err(error) => {
                let _ = this.update(cx, |this, cx| {
                    this.app_windows_opening = this.app_windows_opening.saturating_sub(1);
                    this.push_log(LogEntry::error(format!("无法打开手机相机窗口：{error}")));
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Starts the receiver with the current settings, logging the outcome.
    fn start_service(&mut self) {
        if !SERVICE_ENABLED.load(Ordering::SeqCst) {
            self.push_log(LogEntry::warn("接收服务已在测试中停用，未启动"));
            return;
        }
        match self.service.start(&self.settings) {
            Ok(true) => {
                self.push_log(LogEntry::info("正在启动互传接收服务…"));
                self.clipboard_retry
                    .apply(ClipboardRetryEvent::ServiceStarted, self.now_secs());
                self.clear_meshes();
                if self.settings.windows_hello_unlock {
                    let pub_hex =
                        crate::trust::load_public_key_hex(&crate::trust::default_key_path());
                    let avail = crate::trust::is_windows_hello_available();
                    let _ = self.service.update_trust_capability(pub_hex, avail);
                }
                if self.settings.notification_sync {
                    self.notification_sync.state = "waiting_mesh".to_owned();
                }
            }
            Ok(false) => {
                // A live worker already owns the receiver; never claim to have
                // started a second one.
            }
            Err(error) => self.push_log(LogEntry::error(format!("启动失败：{error}"))),
        }
    }

    /// Clears receiver-derived UI state after its worker has exited.
    fn reset_service_runtime(&mut self) {
        self.status = Status::Stopped;
        self.peers.clear();
        self.device_list_open = false;
        self.discovering = false;
        self.strict_peer_refresh = false;
        self.next_mesh_discovery_at = None;
        self.clear_meshes();
        self.did.clear();
        self.account_hash.clear();
        self.notification_sync = NotificationSync::default();
    }

    /// Folds pending worker events into the view; returns whether it changed.
    fn poll(&mut self) -> bool {
        let mut changed = false;
        if self.banner.as_ref().is_some_and(Banner::expired) {
            self.banner = None;
            changed = true;
        }
        if PICK_DONE.swap(false, std::sync::atomic::Ordering::SeqCst) {
            let picked = PICK_RESULT.lock().ok().and_then(|mut guard| guard.take());
            match picked {
                Some(Some(dir)) => {
                    self.settings.inbox_dir = Some(dir.clone());
                    self.settings.save();
                    // Push the new inbox directory to the running receiver (and
                    // any active file-transfer channel) without restarting so
                    // the phone keeps its discovered UDP port.
                    if self.service.is_running()
                        && !self.service.set_inbox_dir(std::path::PathBuf::from(&dir))
                    {
                        self.push_log(LogEntry::warn(
                            "接收目录已保存，但未能热更新运行中的接收服务，请重启服务",
                        ));
                    }
                    self.push_log(LogEntry::success(format!("接收目录已改为 {dir}")));
                    changed = true;
                }
                Some(None) => {
                    self.log.push(LogEntry::warn("已取消选择接收目录"));
                    changed = true;
                }
                None => {}
            }
        }
        if FILES_DONE.swap(false, std::sync::atomic::Ordering::SeqCst) {
            let picked = FILES_RESULT.lock().ok().and_then(|mut guard| guard.take());
            if let Some(picked) = picked
                && !picked.is_empty()
            {
                self.picked = picked;
                self.log.push(LogEntry::info(format!(
                    "已选择 {} 个文件，点击附近设备发送",
                    self.picked.len()
                )));
                changed = true;
            }
        }
        if SOUND_PICK_DONE.swap(false, std::sync::atomic::Ordering::SeqCst) {
            let picked = SOUND_PICK_RESULT
                .lock()
                .ok()
                .and_then(|mut guard| guard.take());
            if let Some(Some(path)) = picked {
                self.settings.notification_prefs.sound =
                    NotificationSound::CustomFile(path.clone());
                self.settings.notification_prefs.sound_enabled = true;
                self.settings.save();
                crate::tray::play_notification_sound(&self.settings.notification_prefs);
                self.push_log(LogEntry::success(format!("自定义通知音效已设置为 {path}")));
                changed = true;
            }
        }
        if UPDATE_DONE.swap(false, std::sync::atomic::Ordering::SeqCst) {
            let result = UPDATE_RESULT.lock().ok().and_then(|mut guard| guard.take());
            if let Some(result) = result {
                self.update_state = match result {
                    Ok(release) => {
                        if crate::update::is_newer(&release.tag, env!("CARGO_PKG_VERSION")) {
                            UpdateState::Available {
                                version: release.tag,
                                url: release.html_url,
                            }
                        } else {
                            UpdateState::UpToDate(release.tag)
                        }
                    }
                    Err(error) => UpdateState::Failed(error),
                };
                changed = true;
            }
        }
        for event in self.service.drain() {
            changed = true;
            match event {
                ServiceEvent::Started {
                    port,
                    did,
                    account_hash,
                } => {
                    self.status = Status::Running(port);
                    self.did = did;
                    self.account_hash = account_hash;
                    for peer in &self.peers {
                        if peer.same_account
                            && let Ok(ip) = peer.ip.parse::<std::net::IpAddr>()
                        {
                            let _ = self.service.allow_peer_ip(ip);
                        }
                    }
                    // The identity is registered by now, so the device list
                    // can fill itself in without waiting for a click.
                    if self.service.discover() {
                        self.discovering = true;
                    }
                    self.next_mesh_discovery_at = Some(Instant::now() + Duration::from_secs(8));
                    self.log
                        .push(LogEntry::success(format!("服务已启动，UDP 端口 {port}")));
                }
                ServiceEvent::Stopped => {
                    self.reset_service_runtime();
                    self.push_log(LogEntry::warn("服务已停止"));
                }
                ServiceEvent::WorkerError(error) => self.push_log(LogEntry::error(error)),
                ServiceEvent::FileTransferProgress(progress) => {
                    let category = match progress.direction {
                        mc_core::file_notification::TransferDirection::Receive => {
                            NotificationCategory::FileReceive
                        }
                        mc_core::file_notification::TransferDirection::Send => {
                            NotificationCategory::FileSend
                        }
                    };
                    if self.settings.notification_prefs.should_show_popup(category) {
                        match self.settings.notification_prefs.style {
                            mc_core::file_notification::NotificationStyle::Custom => {
                                if let Ok(mut guard) = self.custom_notify_store.lock() {
                                    guard.upsert_transfer(progress);
                                }
                            }
                            mc_core::file_notification::NotificationStyle::System => {
                                crate::tray::notify_transfer_progress(&progress);
                            }
                            mc_core::file_notification::NotificationStyle::Off => {}
                        }
                    }
                }
                ServiceEvent::FileTransferApprovalRequested {
                    offer_id,
                    peer_did,
                    sender_name,
                    file_count,
                    total_bytes,
                    summary,
                } => {
                    let peer_label = if sender_name.is_empty() {
                        self.peer_display_name(&peer_did)
                    } else {
                        sender_name
                    };
                    let size = format_bytes(total_bytes);
                    let title = format!("{peer_label} 请求发送文件");
                    let body = if file_count > 1 {
                        format!("{summary}（共 {size}）")
                    } else {
                        format!("{summary}（{size}）")
                    };
                    self.notification_history.record(NotificationRecord {
                        id: format!("offer-{offer_id}"),
                        category: NotificationCategory::FileApproval,
                        title: title.clone(),
                        subtitle: Some("需要电脑端批准接收".to_owned()),
                        body: body.clone(),
                        time_label: Self::local_time_hhmm(),
                        success: false,
                        unread: self.tab != Tab::Notifications,
                        action: Some(NotificationAction::ApproveTransfer { offer_id }),
                        approval: Some(ApprovalState::Pending),
                    });
                    if let Ok(mut guard) = self.custom_notify_store.lock() {
                        guard.post_approval(offer_id, title.clone(), body.clone());
                    }
                    if SERVICE_ENABLED.load(Ordering::SeqCst)
                        && self
                            .settings
                            .notification_prefs
                            .should_play_sound(NotificationCategory::FileApproval)
                    {
                        crate::tray::play_notification_sound(&self.settings.notification_prefs);
                    }
                    self.banner =
                        Some(Banner::transient(&title, format!("{body}，请在通知中确认")));
                    self.push_log(LogEntry::info(format!(
                        "收到传入文件审批请求 #{offer_id}：{peer_label} · {body}"
                    )));
                }
                ServiceEvent::FileReceived { path, name, bytes } => {
                    let size = format_bytes(bytes);
                    self.transfers.insert(
                        0,
                        Transfer {
                            direction: Direction::Inbound,
                            name: name.clone(),
                            size: size.clone(),
                            peer: None,
                            path: Some(path.clone()),
                        },
                    );
                    self.transfers.truncate(50);
                    self.push_log(LogEntry::success(format!("已接收 {name}（{size}）")));
                    self.banner = Some(Banner::transient(
                        "已接收文件",
                        format!("{name} · {size}，已保存到接收目录"),
                    ));
                    // Coalesce burst arrivals via the shared Rust batcher so a
                    // multi-file transfer posts one interactive Windows toast
                    // instead of flooding Notification Center.
                    self.file_notifications.push(
                        ReceivedFileItem {
                            path: path.to_string_lossy().into_owned(),
                            filename: name,
                            bytes,
                        },
                        self.now_secs(),
                    );
                }
                ServiceEvent::PeerConnected {
                    did,
                    addr,
                    same_account,
                    device_type,
                } => {
                    let observed_ip = addr
                        .parse::<std::net::SocketAddr>()
                        .ok()
                        .map(|socket| socket.ip());
                    if same_account && let Some(ip) = observed_ip {
                        let _ = self.service.allow_peer_ip(ip);
                    }
                    let observed_ip_str = observed_ip.map(|ip| ip.to_string());
                    let ip_changed = observed_ip_str.as_deref().is_some_and(|ip| {
                        self.peers
                            .iter()
                            .any(|peer| peer.did.eq_ignore_ascii_case(&did) && peer.ip != ip)
                    });
                    if let Some(ip) = observed_ip_str.as_deref() {
                        self.service.forget_stale_did_ip(&did, ip);
                    }
                    if ip_changed {
                        if let Some(ip) = observed_ip_str.as_deref() {
                            self.peers.retain(|peer| {
                                !peer.did.eq_ignore_ascii_case(&did) || peer.ip == ip
                            });
                        }
                        if self.service.discover() {
                            self.discovering = true;
                        }
                    } else if let Some(peer) = self
                        .peers
                        .iter_mut()
                        .find(|peer| peer.did.eq_ignore_ascii_case(&did))
                    {
                        peer.source = mc_core::peers::PeerSource::Connected;
                        if device_type.is_some() {
                            peer.device_type = device_type;
                        }
                    }
                    self.sort_peers_with_pin();
                    let peer_label = self.peer_display_name(&did);
                    let now = Instant::now();
                    let dup = self.last_conn_notice.as_ref().is_some_and(|(d, c, t)| {
                        d.eq_ignore_ascii_case(&did)
                            && *c
                            && now.duration_since(*t) < Duration::from_secs(2)
                    });
                    if !dup {
                        self.last_conn_notice = Some((did.clone(), true, now));
                        self.post_notification(NotificationPost {
                            id: format!("conn-up-{did}-{}", mc_daemon::now_millis()),
                            category: NotificationCategory::Connection,
                            title: format!("设备已连接 · {peer_label}"),
                            subtitle: Some(
                                if same_account {
                                    "同账号设备已连上"
                                } else {
                                    "局域网设备已连上"
                                }
                                .to_owned(),
                            ),
                            body: format!("设备 ID：{did}，点击查看设备列表"),
                            icon: ui::Icon::Phone,
                            success: true,
                            silent: false,
                            action: Some(NotificationAction::OpenTab {
                                tab: "share".to_owned(),
                            }),
                            toast_tag: None,
                            toast_group: None,
                        });
                    }
                    self.push_log(LogEntry::info(format!(
                        "设备已连接：{did}{}",
                        if same_account { "（同账号）" } else { "" }
                    )));
                }
                ServiceEvent::PeerDisconnected { did } => {
                    let was_mesh_peer = self.meshes.active.contains(&did.to_ascii_uppercase());
                    self.notification_states.remove(&did.to_ascii_uppercase());
                    self.meshes.lost(&did, self.now_secs());
                    let peer_label = self.peer_display_name(&did);
                    let now = Instant::now();
                    let dup = self.last_conn_notice.as_ref().is_some_and(|(d, c, t)| {
                        d.eq_ignore_ascii_case(&did)
                            && !*c
                            && now.duration_since(*t) < Duration::from_secs(2)
                    });
                    if !dup {
                        self.last_conn_notice = Some((did.clone(), false, now));
                        self.post_notification(NotificationPost {
                            id: format!("conn-down-{did}-{}", mc_daemon::now_millis()),
                            category: NotificationCategory::Connection,
                            title: format!("设备已断开 · {peer_label}"),
                            subtitle: Some(
                                if was_mesh_peer {
                                    "同账号连接已断开，将自动重连"
                                } else {
                                    "远端连接已断开"
                                }
                                .to_owned(),
                            ),
                            body: format!("设备 ID：{did}，点击前往互传页检查状态"),
                            icon: ui::Icon::Phone,
                            success: false,
                            silent: false,
                            action: Some(NotificationAction::OpenTab {
                                tab: "share".to_owned(),
                            }),
                            toast_tag: None,
                            toast_group: None,
                        });
                    }
                    self.push_log(LogEntry::info(format!("设备已断开：{did}")));
                }
                ServiceEvent::MeshSynced { did } => {
                    if self.clipboard_user_disconnected || self.media_session_active() {
                        let _ = self.service.disconnect_mesh();
                        continue;
                    }
                    // Discard an older status query that could predate this event.
                    self.mesh_reply = None;
                    self.meshes.synced(&did);
                    self.clipboard_connecting = false;
                    self.clipboard_connect_started = None;
                    if self.settings.notification_sync
                        && self.settings.notification_sources.includes(&did)
                        && self.notification_sync.state == "waiting_mesh"
                    {
                        let next = NotificationSync {
                            state: "subscribing".to_owned(),
                            subscribed_count: 0,
                            message: String::new(),
                        };
                        if next != self.notification_sync {
                            self.notification_sync = next;
                            self.push_log(LogEntry::info("通知同步：正在向手机申请通知同步…"));
                        }
                    }
                    self.push_log(LogEntry::success(format!("同账号 Mesh 已同步：{did}")));
                }
                ServiceEvent::ClipboardFailed { error } => {
                    // Failure events have no DID. The pending device's individual
                    // deadline will retry it without clearing unrelated sessions.
                    self.push_log(LogEntry::warn(format!("剪贴板连接失败：{error}")));
                }
                ServiceEvent::PeersDiscovered {
                    peers,
                    evicted_targets,
                } => {
                    if !evicted_targets.is_empty() {
                        self.peers.retain(|peer| {
                            let addr = format!("{}:{}", peer.ip, peer.port);
                            !evicted_targets.iter().any(|dead| dead.trim() == addr)
                        });
                    }
                    // Keep manually confirmed / connected endpoints for this
                    // DID even when a background mDNS round returns a stale or
                    // misparsed address for it.
                    let strict = std::mem::take(&mut self.strict_peer_refresh);
                    let verified: Vec<_> = self
                        .peers
                        .iter()
                        .filter(|p| {
                            !strict || self.meshes.active.contains(&p.did.to_ascii_uppercase())
                        })
                        .cloned()
                        .collect();
                    let mut peers = mc_core::peers::overlay_verified_peers(peers, &verified);
                    self.advertised_names.clear();
                    for peer in &mut peers {
                        self.apply_display_name(peer);
                        if peer.same_account
                            && let Ok(ip) = peer.ip.parse::<std::net::IpAddr>()
                        {
                            let _ = self.service.allow_peer_ip(ip);
                        }
                    }
                    let count = peers.len();
                    self.peers = peers;
                    self.sort_peers_with_pin();
                    self.discovering = false;
                    self.push_log(LogEntry::info(format!("发现 {count} 台附近设备")));
                    self.maybe_auto_connect_clipboard();
                    let interval = if self.has_mesh() || !self.meshes.pending.is_empty() {
                        45
                    } else {
                        8
                    };
                    self.next_mesh_discovery_at =
                        Some(Instant::now() + Duration::from_secs(interval));
                }
                ServiceEvent::ManualPeerProbed { peer, error } => {
                    if let Some(mut peer) = peer {
                        self.apply_display_name(&mut peer);
                        let addr = format!("{}:{}", peer.ip, peer.port);
                        let label = peer.name.clone();
                        if let Some(existing) = self
                            .peers
                            .iter_mut()
                            .find(|p| p.did.eq_ignore_ascii_case(&peer.did))
                        {
                            *existing = peer.clone();
                        } else {
                            self.peers.push(peer.clone());
                        }
                        self.sort_peers_with_pin();
                        self.banner = Some(Banner::transient(
                            "已连接设备",
                            format!("{label}（{addr}）"),
                        ));
                        self.push_log(LogEntry::success(format!(
                            "手动探测成功：{label}（{addr}）"
                        )));
                        if self.manual_probe_connect_mesh
                            && let Ok(sock) = addr.parse::<std::net::SocketAddr>()
                        {
                            self.clipboard_user_disconnected = false;
                            if self.service.connect_mesh(sock) {
                                self.clipboard_connecting = true;
                                self.clipboard_connect_started = Some(Instant::now());
                            }
                        }
                    } else if let Some(err) = error {
                        self.banner = Some(Banner::error(err.clone()));
                        self.push_log(LogEntry::error(err));
                    }
                    self.manual_probe_connect_mesh = false;
                }
                ServiceEvent::SendFinished { files, bytes, peer } => {
                    if let Some(batch) = &mut self.explorer_batch {
                        batch.finish(Ok(&peer));
                    }
                    if let Ok(mut guard) = self.custom_notify_store.lock() {
                        guard.clear_direction(mc_core::file_notification::TransferDirection::Send);
                    }
                    let size = format_bytes(bytes);
                    let label = if files == 1 {
                        self.pending_send_name.clone()
                    } else {
                        format!("{files} 个文件")
                    };
                    self.post_notification(NotificationPost {
                        id: format!("tx-done-{}", mc_daemon::now_millis()),
                        category: NotificationCategory::FileSend,
                        title: format!("已发送至 {peer}"),
                        subtitle: Some("电脑 → 手机传输完成".to_owned()),
                        body: format!("{label}（{size}）"),
                        icon: ui::Icon::ArrowUpload,
                        success: true,
                        silent: false,
                        action: Some(NotificationAction::OpenTab {
                            tab: "share".to_owned(),
                        }),
                        toast_tag: None,
                        toast_group: None,
                    });
                    self.transfers.insert(
                        0,
                        Transfer {
                            direction: Direction::Outbound,
                            name: label.clone(),
                            size: size.clone(),
                            peer: Some(peer.clone()),
                            path: None,
                        },
                    );
                    self.transfers.truncate(50);
                    self.pending_send_name.clear();
                    self.banner = Some(Banner::transient(
                        "已发送",
                        format!("{label} → {peer} · {size}"),
                    ));
                    self.push_log(LogEntry::success(format!(
                        "已发送 {label} 到 {peer}（{size}）"
                    )));
                }
                ServiceEvent::SendFailed(error) => {
                    if let Some(batch) = &mut self.explorer_batch {
                        batch.finish(Err(&error));
                    }
                    if let Ok(mut guard) = self.custom_notify_store.lock() {
                        guard.clear_direction(mc_core::file_notification::TransferDirection::Send);
                    }
                    self.post_notification(NotificationPost {
                        id: format!("tx-fail-{}", mc_daemon::now_millis()),
                        category: NotificationCategory::FileSend,
                        title: "文件发送失败".to_owned(),
                        subtitle: Some("电脑 → 手机传输中断".to_owned()),
                        body: error.clone(),
                        icon: ui::Icon::Warning,
                        success: false,
                        silent: false,
                        action: Some(NotificationAction::OpenTab {
                            tab: "share".to_owned(),
                        }),
                        toast_tag: None,
                        toast_group: None,
                    });
                    self.pending_send_name.clear();
                    self.banner = Some(Banner::error(error.clone()));
                    self.push_log(LogEntry::error(error));
                }
                ServiceEvent::PhoneNotification {
                    peer_did,
                    peer_addr,
                    package_name,
                    app_name,
                    device_name,
                    title,
                    content,
                    verify_code,
                    verify_code_copied,
                } => {
                    // Drop queued events from before a selection change, including OTPs.
                    if !self.settings.notification_sync
                        || !self.settings.notification_sources.includes(&peer_did)
                        || !self
                            .settings
                            .notification_profiles
                            .permits(&peer_did, &package_name)
                    {
                        continue;
                    }
                    let copied = verify_code.as_deref().filter(|code| {
                        verify_code_copied.unwrap_or_else(|| {
                            SystemPasteboard::new().write_text_local_only(code).is_ok()
                        })
                    });
                    let toast_title = if device_name.is_empty() {
                        app_name.clone()
                    } else {
                        format!("{app_name} · {device_name}")
                    };
                    let mut toast_body = if title.is_empty() {
                        content.clone()
                    } else {
                        format!("{title}\n{content}")
                    };
                    if let Some(code) = copied {
                        self.push_clipboard_log(
                            ClipboardDirection::Incoming,
                            "短信验证码已自动复制",
                            code,
                        );
                        toast_body.push_str(&format!("\n验证码 {code} 已复制到剪贴板"));
                        self.banner = Some(Banner::transient(
                            &app_name,
                            format!("验证码 {code} 已复制到剪贴板"),
                        ));
                    }
                    if verify_code.is_some() && copied.is_none() {
                        let message = "验证码未能写入 Windows 剪贴板";
                        toast_body.push_str(&format!("\n{message}"));
                        self.banner = Some(Banner::error(message));
                    }
                    let action =
                        (!package_name.is_empty()).then(|| NotificationAction::OpenPhoneApp {
                            peer_did,
                            peer_addr,
                            package_name,
                            app_name: app_name.clone(),
                        });
                    self.post_notification(NotificationPost {
                        id: format!("phone-{}", mc_daemon::now_millis()),
                        category: NotificationCategory::PhoneMessage,
                        title: toast_title,
                        subtitle: copied.as_ref().map(|c| format!("验证码 {c} 已复制")),
                        body: toast_body,
                        icon: ui::Icon::Phone,
                        success: false,
                        silent: false,
                        action,
                        toast_tag: None,
                        toast_group: None,
                    });
                    self.push_log(LogEntry::info(format!(
                        "手机通知：{app_name} {title}{}",
                        if copied.is_some() {
                            "（验证码已复制）"
                        } else {
                            ""
                        }
                    )));
                }
                ServiceEvent::TrustAuthRequest {
                    request_id,
                    operation,
                    peer_did,
                    payload_hex,
                } => {
                    self.push_log(LogEntry::info(format!(
                        "收到设备 {peer_did} 的跨端解锁请求（{operation}）"
                    )));
                    let outcome = crate::trust::handle_request(
                        &crate::trust::default_key_path(),
                        &operation,
                        &payload_hex,
                        self.settings.windows_hello_unlock,
                    );
                    let _ = self.service.submit_trust_response(
                        request_id,
                        outcome.ok,
                        outcome.data_hex,
                        outcome.error_code,
                    );
                }
                ServiceEvent::NotificationSync {
                    peer_did,
                    state,
                    subscribed_count,
                    message,
                } => {
                    if !self.settings.notification_sync
                        || (!peer_did.is_empty()
                            && !self.settings.notification_sources.includes(&peer_did))
                    {
                        continue;
                    }
                    if state == "awaiting_phone_permission" {
                        let device = self
                            .peers
                            .iter()
                            .find(|p| p.did.eq_ignore_ascii_case(&peer_did))
                            .map(|p| p.name.as_str())
                            .unwrap_or("手机");
                        self.banner = Some(Banner {
                            severity: ui::Severity::Warning,
                            title: Some("等待手机授权".to_owned()),
                            message: format!("请在「{device}」上允许同步通知"),
                            action: None,
                            expires: None,
                        });
                    }
                    let next = NotificationSync {
                        state,
                        subscribed_count,
                        message,
                    };
                    if !peer_did.is_empty() {
                        self.notification_states
                            .insert(peer_did.to_ascii_uppercase(), next.clone());
                        if !self
                            .notification_states
                            .values()
                            .any(|s| s.state == "awaiting_phone_permission")
                        {
                            self.dismiss_notification_prompt();
                        }
                    }
                    if next != self.notification_sync {
                        let summary = next.summary();
                        let error = next.state == "error";
                        self.notification_sync = next;
                        self.push_log(if error {
                            LogEntry::error(format!("通知同步：{summary}"))
                        } else {
                            LogEntry::info(format!("通知同步：{summary}"))
                        });
                    }
                }
                ServiceEvent::ClipboardReceived {
                    source_did,
                    preview,
                    char_count,
                    text,
                    applied,
                } => {
                    let summary = if applied {
                        self.push_log(LogEntry::info("手机文本已写入 Windows 剪贴板"));
                        format!("来自 {source_did}（{char_count} 字）")
                    } else {
                        let message =
                            "文本已收到，但未写入 Windows 剪贴板。请在剪贴板记录里点「复制」。";
                        self.banner = Some(Banner::error(message));
                        self.push_log(LogEntry::warn(message));
                        format!("未写入 · 来自 {source_did}（{char_count} 字）")
                    };
                    self.push_clipboard_log(ClipboardDirection::Incoming, summary, preview.clone());
                    self.clipboard_logs[0].copy_text = Some(text.clone().into());
                    let peer_label = self.peer_display_name(&source_did);
                    self.post_notification(NotificationPost {
                        id: format!("clip-rx-{}", mc_daemon::now_millis()),
                        category: NotificationCategory::Clipboard,
                        title: format!("收到剪贴板 · {peer_label}"),
                        subtitle: Some(format!("共 {char_count} 字 · 点击复制并查看")),
                        body: preview.clone(),
                        icon: ui::Icon::DocumentText,
                        success: applied,
                        silent: false,
                        action: Some(NotificationAction::CopyClipboardText { text }),
                        toast_tag: None,
                        toast_group: None,
                    });
                    self.push_log(LogEntry::info(format!("收到剪贴板（{char_count} 字符）")));
                }
                ServiceEvent::ClipboardSent {
                    sequence,
                    channel,
                    preview,
                } => {
                    let detail = if preview.is_empty() {
                        "已推送本地剪贴板更新".to_owned()
                    } else {
                        preview
                    };
                    self.push_clipboard_log(
                        ClipboardDirection::Outgoing,
                        format!("同步至手机（{channel} #{sequence}）"),
                        detail.clone(),
                    );
                    self.post_notification(NotificationPost {
                        id: format!("clip-tx-{sequence}-{}", mc_daemon::now_millis()),
                        category: NotificationCategory::Clipboard,
                        title: "剪贴板已同步至手机".to_owned(),
                        subtitle: Some("点击复制该条内容".to_owned()),
                        body: detail.clone(),
                        icon: ui::Icon::DocumentText,
                        success: false,
                        silent: false,
                        action: Some(NotificationAction::CopyClipboardText { text: detail }),
                        toast_tag: None,
                        toast_group: None,
                    });
                    self.push_log(LogEntry::info(format!(
                        "剪贴板已同步（{channel} #{sequence}）"
                    )));
                }
                ServiceEvent::Log(line) => self.push_log(LogEntry::info(line)),
            }
        }
        let events = self
            .login_events
            .lock()
            .map(|mut queue| std::mem::take(&mut *queue))
            .unwrap_or_default();
        for (generation, event) in events {
            if generation != self.login_generation {
                continue; // stale poll thread (cancelled / retried)
            }
            changed = true;
            match event {
                LoginEvent::Qr { matrix, tips } => {
                    self.login = LoginView::Waiting { matrix, tips };
                }
                LoginEvent::Enrolling => {
                    self.log
                        .push(LogEntry::info("正在签发小米证书（Cert2/Cert3）…"));
                }
                LoginEvent::Done { user, did } => {
                    self.login_in_flight = false;
                    self.login = LoginView::Done;
                    self.account_name = Some(user.clone());

                    self.log
                        .push(LogEntry::success(format!("登录成功：{user}，设备号 {did}")));
                    self.banner = Some(Banner::transient(
                        "登录成功",
                        format!("{user}，设备号 {did}，正在重启服务…"),
                    ));
                    self.restart_service();
                }
                LoginEvent::IdentityMigrated { user, did } => {
                    self.login_in_flight = false;
                    self.account_name = Some(user.clone());
                    let label = mc_proto::platform::device_identity_option(
                        self.settings.effective_device_type(),
                    )
                    .map_or("新设备类型", |opt| opt.label);
                    self.log.push(LogEntry::success(format!(
                        "设备证书已签发为「{label}」：{user}，设备号 {did}"
                    )));
                    self.banner = Some(Banner::transient(
                        "设备身份已更新",
                        format!("已切换为「{label}」（设备号 {did}），正在重启服务…"),
                    ));
                    self.restart_service();
                }
                LoginEvent::MigrationFailed(error) => {
                    self.login_in_flight = false;
                    self.banner = Some(Banner::error(format!("更新设备证书失败：{error}")));
                    self.log.push(LogEntry::warn(format!(
                        "更新设备标识符证书失败：{error}；可稍后重试或在登录页重新登录"
                    )));
                }
                LoginEvent::Failed(error) => {
                    self.login = LoginView::Failed;
                    self.login_in_flight = false;
                    self.banner = Some(Banner::error(format!("登录失败：{error}")));
                    self.log.push(LogEntry::error(format!("登录失败：{error}")));
                }
            }
        }
        changed |= self.check_meshes();
        if self.clipboard_connecting
            && self
                .clipboard_connect_started
                .is_some_and(|started| started.elapsed() >= Duration::from_secs(8))
        {
            self.clipboard_connecting = false;
            self.clipboard_connect_started = None;
            self.push_log(LogEntry::warn("手动连接超时，其他设备不受影响".to_owned()));
            changed = true;
        }
        if !self.demo && self.status != Status::Stopped && !self.service.is_running() {
            // The worker can also disappear without its final event (for
            // example if it panics before reporting). Never leave the header
            // claiming a receiver is running when the thread is already gone.
            self.reset_service_runtime();
            self.push_log(LogEntry::warn("接收服务线程已退出"));
            changed = true;
        }
        if self.service.is_running()
            && (self.settings.clipboard || self.settings.notification_sync)
            && self.mesh_discovery_due(Instant::now())
        {
            // mDNS can go quiet while the phone sleeps. Refresh periodically
            // so a wake-up finds the same-account mesh and starts clipboard sync
            // without requiring a manual "refresh" click.
            if self.service.discover_excluding(self.meshes.active.clone()) {
                self.discovering = true;
                self.next_mesh_discovery_at = Some(Instant::now() + Duration::from_secs(8));
            }
        }
        if self.log.len() > 200 {
            let drop = self.log.len() - 200;
            self.log.drain(0..drop);
        }
        changed
    }

    /// Prepends one clipboard sync row, keeping the newest 50 like macOS.
    fn push_clipboard_log(
        &mut self,
        direction: ClipboardDirection,
        summary: impl Into<String>,
        detail: impl Into<String>,
    ) {
        self.clipboard_logs.insert(
            0,
            ClipboardLog {
                direction,
                summary: summary.into(),
                detail: detail.into(),
                copy_text: None,
            },
        );
        self.clipboard_logs.truncate(CLIPBOARD_LOG_LIMIT);
    }

    /// Starts the QR login worker (ignored while one is already running).
    fn begin_login(&mut self) {
        if self.login_in_flight {
            return;
        }
        if let Ok(mut queue) = self.login_events.lock() {
            queue.clear();
        }
        self.login_generation += 1;
        self.login_in_flight = true;
        self.login = LoginView::Idle;
        login::start(
            Arc::clone(&self.login_events),
            self.login_generation,
            Arc::new(|| {}),
        );
    }

    /// Toggles the receiver.
    fn toggle_service(&mut self) {
        if self.status != Status::Stopped {
            self.service.stop();
            self.status = Status::Stopped;
            self.log.push(LogEntry::info("正在停止服务…"));
        } else {
            // The button is showing "启动", so it must always create a fresh
            // worker. `restart_service` also tears down a leftover worker in
            // case the UI and service state ever disagreed.
            self.restart_service();
        }
    }

    /// Flips the clipboard switch and restarts the receiver.
    fn toggle_clipboard(&mut self) {
        if self.media_session_active() {
            self.banner = Some(Banner::transient(
                "投屏中",
                "退出投屏/相机后再切换剪贴板同步开关",
            ));
            return;
        }
        self.settings.clipboard = !self.settings.clipboard;
        if self.settings.clipboard {
            // Re-enabling the switch should resume automatic connection even
            // if the user previously clicked manual disconnect.
            self.clipboard_user_disconnected = false;
        }
        self.settings.save();
        self.log.push(LogEntry::info(format!(
            "跨设备剪贴板已{}",
            if self.settings.clipboard {
                "开启"
            } else {
                "关闭"
            }
        )));
        self.restart_service();
    }

    fn dismiss_notification_prompt(&mut self) {
        if self.banner.as_ref().and_then(|b| b.title.as_deref()) == Some("等待手机授权") {
            self.banner = None;
        }
    }

    fn choose_notification_sources(
        &mut self,
        sources: NotificationSources,
        cx: &mut Context<Self>,
    ) {
        if sources == self.settings.notification_sources {
            return;
        }
        self.dismiss_notification_prompt();
        self.notification_states
            .retain(|id, _| sources.includes(id));
        self.settings.notification_sources = sources.clone();
        self.settings.save();
        if self.service.is_running() && !self.service.set_notification_sources(sources) {
            self.banner = Some(Banner::error("通知来源已保存，重启服务后生效"));
        }
        self.notification_sync = NotificationSync {
            state: if self.settings.notification_sync {
                "waiting_mesh"
            } else {
                "disabled"
            }
            .into(),
            ..Default::default()
        };
        if self.settings.notification_sync {
            self.maybe_auto_connect_clipboard();
        }
        cx.notify();
    }

    fn toggle_notification_source(&mut self, id: String, name: String, cx: &mut Context<Self>) {
        let mut selection = self
            .settings
            .notification_sources
            .0
            .clone()
            .unwrap_or_else(|| {
                self.peers
                    .iter()
                    .filter(|p| p.same_account)
                    .map(|peer| (peer.did.to_ascii_uppercase(), peer.name.clone()))
                    .collect()
            });
        if selection.remove(&id).is_none() {
            selection.insert(id, name);
        }
        self.choose_notification_sources(NotificationSources(Some(selection)), cx);
    }

    fn toggle_notification_sync(&mut self) {
        self.notification_states.clear();
        self.dismiss_notification_prompt();
        self.settings.notification_sync = !self.settings.notification_sync;
        self.settings.save();
        let enabled = self.settings.notification_sync;
        let media_active = self.media_session_active();
        if media_active {
            // Keep media's TYPE_COMPUTER registration intact until the last
            // media window closes; then reconcile_media_windows applies this.
            self.media_notifications_suspended = enabled;
            self.log.push(LogEntry::info(if enabled {
                "通知同步将在投屏/相机窗口关闭后生效"
            } else {
                "通知同步已关闭"
            }));
        } else if self.service.is_running() && !self.service.set_notification_sync(enabled) {
            self.log
                .push(LogEntry::warn("通知同步设置未能即时生效，请重启服务"));
        } else if !self.service.is_running() {
            self.log
                .push(LogEntry::info("通知同步设置将在服务启动后生效"));
        }
        self.notification_sync = NotificationSync {
            state: if !enabled {
                "disabled"
            } else if self.has_mesh() {
                "subscribing"
            } else {
                "waiting_mesh"
            }
            .to_owned(),
            ..NotificationSync::default()
        };
        self.log.push(LogEntry::info(format!(
            "手机锁屏通知同步已{}",
            if enabled { "开启" } else { "关闭" }
        )));
        if enabled && SERVICE_ENABLED.load(Ordering::SeqCst) {
            self.notif_permission = crate::tray::check_notification_permission();
        }
        if enabled
            && !media_active
            && self.service.is_running()
            && !self.discovering
            && self.service.discover()
        {
            // Discovery may already have completed while sync was off; run
            // another round so the handler opens the same-account mesh.
            self.discovering = true;
        }
    }

    /// Restarts the receiver so fresh settings take effect.
    fn restart_service(&mut self) {
        if self.service.is_running() {
            self.service.stop();
        }
        self.start_service();
    }

    /// Signs out: drops the Passport credentials and the device certificate
    /// bundle, then restarts the receiver in anonymous (no-account) mode.
    fn sign_out(&mut self) {
        let _ = std::fs::remove_file(mc_identity::account::StoredAccount::default_path());
        let _ = std::fs::remove_file(mc_identity::cloud_cert::IdentityCertBundle::default_path());
        self.account_name = None;

        self.restart_service();
        self.log
            .push(LogEntry::info("已退出小米账号，回到无账号广播"));
    }

    /// Opens the inbox folder in Explorer.
    fn open_inbox(&mut self) {
        let dir = self.settings.inbox_dir();
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::process::Command::new("explorer").arg(&dir).spawn();
    }

    /// Starts a GitHub release lookup without blocking the UI thread.
    fn check_for_update(&mut self, cx: &mut Context<Self>) {
        if matches!(self.update_state, UpdateState::Checking)
            || !SERVICE_ENABLED.load(Ordering::SeqCst)
        {
            return;
        }
        self.update_state = UpdateState::Checking;
        UPDATE_DONE.store(false, Ordering::SeqCst);
        if let Ok(mut slot) = UPDATE_RESULT.lock() {
            *slot = None;
        }
        std::thread::spawn(|| {
            let result = crate::update::fetch_latest();
            if let Ok(mut slot) = UPDATE_RESULT.lock() {
                *slot = Some(result);
            }
            UPDATE_DONE.store(true, Ordering::SeqCst);
        });
        cx.notify();
    }

    /// Opens a path or URL with its default handler, without a console window.
    fn open_external(target: &str) {
        let _ = std::process::Command::new("rundll32")
            .args(["url.dll,FileProtocolHandler", target])
            .spawn();
    }

    /// Applies the "start with Windows" preference to the HKCU Run key.
    fn set_launch_at_login(&mut self, enabled: bool) {
        self.settings.launch_at_login = enabled;
        self.settings.save();
        match crate::autostart::set_launch_at_login(enabled) {
            Ok(()) => self.log.push(LogEntry::info(if enabled {
                "已设置登录时自动启动"
            } else {
                "已取消登录时自动启动"
            })),
            Err(error) => {
                self.log
                    .push(LogEntry::error(format!("设置自动启动失败：{error}")));
            }
        }
    }

    /// Whether the panel presents itself as online: the receiver is running,
    /// or the screenshot mode staged its demo scene.
    fn online(&self) -> bool {
        self.demo || self.service.is_running()
    }

    /// Stages the README scene on `tab` for the off-screen screenshot mode.
    ///
    /// The first call replaces the live state with a representative one — a
    /// running receiver, a same-account phone, a few transfers, sync active —
    /// so the pictures show the panel as it looks in use, without needing a
    /// real device. Later calls only switch tabs (with the usual fade).
    pub fn stage_screenshot(&mut self, tab: u8, cx: &mut Context<Self>) {
        if !self.demo {
            self.demo = true;
            self.settings.device_name = "我的电脑".to_owned();
            self.status = Status::Running(60562);
            self.did = "1A2B3C4D".to_owned();
            self.account_hash = "8888".to_owned();
            self.account_name = Some("138****8888".to_owned());
            self.peers = vec![Peer {
                did: "28DD5FF0".to_owned(),
                name: "Xiaomi 16".to_owned(),
                ip: "192.168.1.2".to_owned(),
                port: 288,
                same_account: true,
                device_type: None,
                source: mc_core::peers::PeerSource::Discovery,
            }];
            self.peers.push(Peer {
                did: "6B33A101".to_owned(),
                name: "Xiaomi Pad 7".to_owned(),
                ip: "192.168.1.3".to_owned(),
                port: 288,
                same_account: true,
                device_type: None,
                source: mc_core::peers::PeerSource::Discovery,
            });
            self.settings.pinned_did = Some("28DD5FF0".to_owned());
            self.meshes.synced("28DD5FF0");
            self.meshes.synced("6B33A101");
            self.transfers = vec![
                Transfer {
                    direction: Direction::Inbound,
                    name: "IMG_20241215_083012.jpg".to_owned(),
                    size: "3.4 MB".to_owned(),
                    peer: None,
                    path: None,
                },
                Transfer {
                    direction: Direction::Outbound,
                    name: "年度总结.pdf".to_owned(),
                    size: "1.2 MB".to_owned(),
                    peer: Some("Xiaomi 16".to_owned()),
                    path: None,
                },
                Transfer {
                    direction: Direction::Inbound,
                    name: "会议纪要.docx".to_owned(),
                    size: "86 KB".to_owned(),
                    peer: None,
                    path: None,
                },
            ];
            self.clipboard_logs = vec![
                ClipboardLog {
                    copy_text: None,
                    direction: ClipboardDirection::Incoming,
                    summary: "来自 28DD5FF0（18 字）".to_owned(),
                    detail: "明天 10 点开会，会议室 A302".to_owned(),
                },
                ClipboardLog {
                    copy_text: None,
                    direction: ClipboardDirection::Outgoing,
                    summary: "同步至手机（mesh #7）".to_owned(),
                    detail: "https://github.com/rmmmhhh/mi-connect-lite-rm".to_owned(),
                },
                ClipboardLog {
                    copy_text: None,
                    direction: ClipboardDirection::Incoming,
                    summary: "来自 28DD5FF0（5 字）".to_owned(),
                    detail: "周末愉快！".to_owned(),
                },
            ];
            self.settings.inbox_dir = Some(r"C:\Users\you\Downloads".to_owned());
            self.settings.notification_sync = true;
            self.notification_picker = true;
            self.settings.notification_sources =
                NotificationSources(Some([("28DD5FF0".into(), "Xiaomi 16".into())].into()));
            self.notification_sync = NotificationSync {
                state: "active".to_owned(),
                subscribed_count: 12,
                message: String::new(),
            };
            self.notification_history.record(NotificationRecord {
                id: "demo-conn".to_owned(),
                category: NotificationCategory::Connection,
                title: "设备已连接 · Xiaomi 16".to_owned(),
                subtitle: Some("同账号设备已连上".to_owned()),
                body: "设备 ID：28DD5FF0，点击查看设备列表".to_owned(),
                time_label: "18:20".to_owned(),
                success: true,
                unread: false,
                action: Some(NotificationAction::OpenTab {
                    tab: "share".to_owned(),
                }),
                approval: None,
            });
            self.notification_history.record(NotificationRecord {
                id: "demo-clip".to_owned(),
                category: NotificationCategory::Clipboard,
                title: "收到剪贴板 · Xiaomi 16".to_owned(),
                subtitle: Some("共 18 字 · 点击复制并查看".to_owned()),
                body: "明天 10 点开会，会议室 A302".to_owned(),
                time_label: "18:24".to_owned(),
                success: true,
                unread: false,
                action: Some(NotificationAction::CopyClipboardText {
                    text: "明天 10 点开会，会议室 A302".to_owned(),
                }),
                approval: None,
            });
            self.notification_history.record(NotificationRecord {
                id: "demo-rx".to_owned(),
                category: NotificationCategory::FileReceive,
                title: "已接收文件".to_owned(),
                subtitle: Some("点击在资源管理器中定位并选中文件".to_owned()),
                body: "IMG_20241215_083012.jpg（3.4 MB）".to_owned(),
                time_label: "18:30".to_owned(),
                success: true,
                unread: false,
                action: Some(NotificationAction::RevealFiles {
                    paths: vec![r"C:\Users\you\Downloads\IMG_20241215_083012.jpg".to_owned()],
                    fallback_dir: r"C:\Users\you\Downloads".to_owned(),
                }),
                approval: None,
            });
            self.notification_states
                .insert("28DD5FF0".into(), self.notification_sync.clone());
            self.reveal();
        }
        // The file picker replaces the panel, so capture it last.
        if tab == 8 {
            self.appearance = gpui::WindowAppearance::Light;
            self.peers[0].name = "Redmi K70 Pro".into();
            self.peers[1].name = "EMM".into();
            self.stage_explorer_files(vec!["旅行计划.pdf".into()], cx);
            return;
        }
        self.appearance = if tab == 5 {
            gpui::WindowAppearance::Dark
        } else {
            gpui::WindowAppearance::Light
        };
        self.notification_editor = None;
        self.notifications_settings_open = matches!(tab, 4 | 7);
        let next = match tab {
            2 | 5 => Tab::Account,
            3 => Tab::Settings,
            4 => {
                self.edit_notification_apps("28DD5FF0".into(), "Xiaomi 16".into(), cx);
                if let Some(draft) = &mut self.notification_editor {
                    for (i, app) in draft.apps.iter_mut().enumerate() {
                        app.enabled = matches!(i, 0 | 1 | 3 | 7);
                    }
                }
                Tab::Notifications
            }
            6 | 7 => Tab::Notifications,
            _ => Tab::from_index(tab),
        };
        self.tab = next;
        self.tab_epoch = self.tab_epoch.wrapping_add(1);
        cx.notify();
    }

    /// The shared titlebar strip (from `ui`), fed with live status.
    fn render_titlebar(&self, p: &ui::Palette, cx: &mut Context<Self>) -> gpui::AnyElement {
        let status = match self.status {
            Status::Running(_) => format!("附近设备 · {} 台", self.peers.len()),
            Status::Stopped => "未运行".to_owned(),
        };
        let running = self.online();

        let on_close_hover = cx.listener(|this, hovered: &bool, _window, cx| {
            if this.close_hovered != *hovered {
                this.close_hovered = *hovered;
                cx.notify();
            }
        });
        let on_close = cx.listener(|this, _, _window, cx| this.request_close(cx));
        ui::titlebar(
            &status,
            running,
            p,
            self.close_hovered,
            on_close_hover,
            on_close,
        )
    }

    /// Renders the QR waiting screen.
    fn render_login(
        &self,
        p: &ui::Palette,
        matrix: &QrMatrix,
        tips: &str,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        use gpui::StatefulInteractiveElement;
        let cell = px(4.);
        let rows: Vec<_> = (0..matrix.width)
            .map(|y| {
                let row: Vec<_> = (0..matrix.width)
                    .map(|x| {
                        // Pure black on pure white regardless of the theme:
                        // a QR code is read by the phone's camera, not the user.
                        div()
                            .w(cell)
                            .h(cell)
                            .flex_shrink_0()
                            .bg(opaque(if matrix.row(y)[x] {
                                0x00_00_00
                            } else {
                                0xFF_FF_FF
                            }))
                    })
                    .collect();
                div().flex().flex_row().children(row)
            })
            .collect();
        let cancel = cx.listener(|this, _, _window, cx| {
            this.login_generation += 1; // stale poll results are dropped
            this.login_in_flight = false;
            this.login = LoginView::Idle;
            cx.notify();
        });
        let steps = [
            "在手机设置中打开「小米账号」",
            "点右上角「扫一扫」",
            "扫描本窗口的二维码",
            "在手机上点「确认登录」",
        ];
        div()
            .debug_selector(|| "login-root".into())
            .size_full()
            .bg(argb(p.bg))
            .text_color(argb(p.text))
            .flex()
            .flex_col()
            .child(self.render_titlebar(p, cx))
            .child(
                self.reveal_content(
                    div()
                        .id("login-scroll")
                        .overflow_y_scroll()
                        .flex_1()
                        .min_h(px(0.))
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(12.))
                        .pt(px(20.))
                        .px(px(ui::PAGE_PAD))
                        .child(
                            div()
                                .text_size(px(ui::SUBTITLE.size))
                                .line_height(px(ui::SUBTITLE.line))
                                .font_weight(ui::SUBTITLE.weight)
                                .child("扫码登录小米账号"),
                        )
                        .child(
                            // The code sits on a true white card in both themes.
                            div()
                                .debug_selector(|| "qr-card".into())
                                .flex_shrink_0()
                                .p(px(8.))
                                .rounded(px(8.))
                                .bg(opaque(0xFF_FF_FF))
                                .border_1()
                                .border_color(argb(p.card_stroke))
                                .flex()
                                .flex_col()
                                .children(rows)
                                .with_animation(
                                    ("qr-card", self.login_generation),
                                    Animation::new(Duration::from_millis(220))
                                        .with_easing(ui::ease_motion),
                                    |el, delta| el.opacity(delta),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(ui::CAPTION.size))
                                .line_height(px(ui::CAPTION.line))
                                .text_color(argb(p.text_secondary))
                                .text_center()
                                .max_w(px(320.))
                                .child(tips.to_owned()),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .rounded(px(ui::CARD_RADIUS))
                                .bg(argb(p.layer))
                                .p(px(14.))
                                .child(ui::step_list(&steps, p)),
                        ),
                ),
            )
            .child(
                div()
                    .px(px(ui::PAGE_PAD))
                    .pb(px(ui::PAGE_PAD))
                    .pt(px(8.))
                    .flex_shrink_0()
                    .flex()
                    .flex_row()
                    .justify_center()
                    .child(ui::button(
                        "cancel-login",
                        "取消登录",
                        ui::ButtonVariant::Standard,
                        p,
                        cancel,
                    )),
            )
            .into_any_element()
    }

    fn refresh_devices(&mut self, cx: &mut Context<Self>) {
        if !self.discovering {
            if self.service.discover_strict() {
                self.strict_peer_refresh = true;
                self.discovering = true;
            } else if !self.service.is_running() {
                self.banner = Some(Banner::error("请先启动接收服务"));
            }
            cx.notify();
        }
    }

    /// A persistent target strip with a one-click cycle and a direct picker.
    fn device_switcher(&self, p: &ui::Palette, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        use gpui::StatefulInteractiveElement;
        if (self.tab == Tab::Notifications
            && self.notifications_settings_open
            && self.notification_editor.is_some())
            || (self.peers.is_empty() && !self.missing_target())
        {
            return None;
        }
        let target = self.quick_target();
        let pinned = self.settings.pinned_did.is_some();
        let title = target.map_or("首选设备不在附近", |peer| peer.name.as_str());
        let detail = match target {
            None => "快传已暂停 · 请切换设备".to_owned(),
            Some(peer) => {
                let mode = if pinned {
                    "快传首选"
                } else {
                    "自动快传"
                };
                let label = if !peer.same_account {
                    "仅快传"
                } else if self.media_session_active() {
                    "同步暂停"
                } else if self.meshes.active.contains(&peer.did.to_ascii_uppercase()) {
                    "同步已连接"
                } else {
                    "同账号"
                };
                format!("{mode} · {label} · {}", peer.ip)
            }
        };
        let color = if target.is_some() {
            p.accent_text
        } else {
            p.critical
        };
        let mut row = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .px(px(10.))
            .h(px(54.))
            .flex_shrink_0()
            .child(
                div()
                    .w(px(32.))
                    .h(px(32.))
                    .flex_shrink_0()
                    .rounded(px(8.))
                    .bg(argb(p.attention_bg))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(ui::icon(
                        if let Some(peer) = target {
                            ui::device_icon(&peer.name)
                        } else {
                            ui::Icon::Warning
                        },
                        18.,
                        color,
                        true,
                    )),
            )
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .text_size(px(14.))
                            .line_height(px(20.))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_ellipsis()
                            .child(title.to_owned()),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .line_height(px(17.))
                            .text_color(argb(p.text_secondary))
                            .text_ellipsis()
                            .child(detail),
                    ),
            );
        if self.peers.len() > 1 || (target.is_none() && !self.peers.is_empty()) {
            let next = self.next_target();
            row = row.child(ui::button(
                "device-next",
                "下一台",
                ui::ButtonVariant::Accent,
                p,
                cx.listener(move |this, _, _, cx| this.choose_target(next.clone(), cx)),
            ));
        }
        let label = if self.device_list_open {
            "收起".to_owned()
        } else {
            format!("切换设备 ({})", self.peers.len())
        };
        row = row.child(ui::button(
            "device-list",
            &label,
            ui::ButtonVariant::Standard,
            p,
            cx.listener(|this, _, _, cx| {
                this.editing_model = None;
                this.device_list_open = !this.device_list_open;
                cx.notify();
            }),
        ));
        let mut strip = div()
            .flex()
            .flex_col()
            .rounded(px(9.))
            .bg(argb(p.layer))
            .border_1()
            .border_color(argb(p.card_stroke))
            .child(row);
        if self.tab == Tab::Share
            && !self.device_list_open
            && !self.picked.is_empty()
            && !self.service.is_busy()
            && let Some(peer) = target
        {
            let id = peer.did.clone();
            strip = strip.child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px(px(10.))
                    .pb(px(8.))
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(argb(p.text_secondary))
                            .child(format!("已选择 {} 项", self.picked.len())),
                    )
                    .child(ui::button(
                        "send-current",
                        "发送到此设备",
                        ui::ButtonVariant::Standard,
                        p,
                        cx.listener(move |this, _, _, cx| {
                            if let Some(current) = this
                                .quick_target()
                                .filter(|current| current.did == id)
                                .cloned()
                            {
                                this.send_to(current, cx);
                            } else {
                                this.banner = Some(Banner::error("目标设备已变化，请确认后再发送"));
                                cx.notify();
                            }
                        }),
                    )),
            );
        }
        if self.device_list_open {
            let mut list = div()
                .id("device-choices")
                .max_h(px(156.))
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .border_t_1()
                .border_color(argb(p.divider))
                .p(px(4.));
            for peer in self.switch_order() {
                let did = peer.did.clone();
                let active = target.is_some_and(|current| current.did == did);
                let kind = if peer.same_account {
                    "同账号"
                } else {
                    "仅快传"
                };
                let id = format!("choose-{did}");
                let hover = p.subtle_hover;
                list = list.child(
                    div()
                        .id(SharedString::from(id.clone()))
                        .debug_selector(move || id.clone())
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .flex_shrink_0()
                        .h(px(36.))
                        .px(px(8.))
                        .rounded(px(5.))
                        .cursor_pointer()
                        .bg(argb(if active { p.attention_bg } else { 0 }))
                        .hover(move |s| s.bg(argb(hover)))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.choose_target(Some(did.clone()), cx)
                        }))
                        .child(ui::icon(
                            if active {
                                ui::Icon::Checkmark
                            } else {
                                ui::device_icon(&peer.name)
                            },
                            16.,
                            if active {
                                p.accent_text
                            } else {
                                p.text_secondary
                            },
                            false,
                        ))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .text_size(px(14.))
                                .text_ellipsis()
                                .child(peer.name.clone()),
                        )
                        .child(
                            div()
                                .text_size(px(12.))
                                .text_color(argb(p.text_secondary))
                                .child(format!("{kind} · {}", peer.ip)),
                        ),
                );
            }
            let mut footer = div()
                .flex()
                .items_center()
                .justify_between()
                .px(px(4.))
                .py(px(3.))
                .border_t_1()
                .border_color(argb(p.divider))
                .child(ui::hyperlink_button(
                    "device-refresh".into(),
                    Some(ui::Icon::ArrowClockwise),
                    if self.discovering {
                        "查找中…"
                    } else {
                        "刷新设备"
                    },
                    !self.discovering,
                    p,
                    cx.listener(|this, _, _, cx| this.refresh_devices(cx)),
                ));
            if let Some(peer) = target {
                let key = peer.did.to_ascii_uppercase();
                footer = footer.child(ui::hyperlink_button(
                    "device-edit".into(),
                    None,
                    "修改型号",
                    true,
                    p,
                    cx.listener(move |this, _, window, cx| {
                        use gpui::Focusable;
                        if !this
                            .quick_target()
                            .is_some_and(|p| p.did.eq_ignore_ascii_case(&key))
                        {
                            return;
                        }
                        this.editing_model = Some(key.clone());
                        let original = this
                            .settings
                            .model_aliases
                            .get(&key)
                            .cloned()
                            .unwrap_or_default();
                        this.model_input
                            .update(cx, |input, cx| input.set_text(original, cx));
                        window.focus(&this.model_input.read(cx).focus_handle(cx), cx);
                        cx.notify();
                    }),
                ));
            }
            if pinned {
                footer = footer.child(ui::hyperlink_button(
                    "device-auto".into(),
                    None,
                    "恢复自动选择",
                    true,
                    p,
                    cx.listener(|this, _, _, cx| this.choose_target(None, cx)),
                ));
            }
            if let Some(key) = &self.editing_model
                && target.is_some_and(|peer| peer.did.eq_ignore_ascii_case(key))
            {
                strip = strip.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .px(px(8.))
                        .pb(px(8.))
                        .child(div().flex_1().min_w(px(0.)).child(self.model_input.clone()))
                        .child(ui::button(
                            "model-save",
                            "保存",
                            ui::ButtonVariant::Accent,
                            p,
                            cx.listener(|this, _, _, cx| {
                                let name = this.model_input.read(cx).text().to_owned();
                                this.save_model(&name, cx);
                            }),
                        )),
                );
            } else {
                strip = strip.child(list).child(footer);
            }
        }
        Some(
            div()
                .debug_selector(|| "target-strip".into())
                .pt(px(ui::HEADER_PAD))
                .px(px(ui::PAGE_PAD))
                .pb(px(6.))
                .flex_shrink_0()
                .child(strip)
                .into_any_element(),
        )
    }

    /// The header card shared by every tab: brand, status, DID and start/stop.
    fn render_header(&self, p: &ui::Palette, cx: &mut Context<Self>) -> gpui::AnyElement {
        let running = self.status != Status::Stopped;
        let detail = match self.status {
            Status::Running(port) => {
                let account = if self.account_hash.is_empty() || self.account_hash == "0000" {
                    "未登录".to_owned()
                } else {
                    format!("账号 {}", self.account_hash.to_uppercase())
                };
                let did = if self.did.is_empty() {
                    "—".to_owned()
                } else {
                    self.did.clone()
                };
                format!("DID {did} · 端口 {port} · {account}")
            }
            Status::Stopped => "接收服务未运行".to_owned(),
        };
        let on_action = cx.listener(|this, _, _window, cx| {
            this.toggle_service();
            cx.notify();
        });
        ui::status_header(
            &self.settings.device_name,
            self.online(),
            &detail,
            running,
            p,
            on_action,
        )
    }

    /// Tab: 互传 — nearby devices, sending, transfer history.
    fn render_share(&self, p: &ui::Palette, cx: &mut Context<Self>) -> gpui::AnyElement {
        let open_inbox = cx.listener(|this, _, _window, cx| {
            this.open_inbox();
            let _ = cx;
        });
        let refresh = cx.listener(|this, _, _, cx| this.refresh_devices(cx));
        let pick_files = cx.listener(|this, _, _window, cx| {
            this.pick_files();
            let _ = cx;
        });
        let clear_picked = cx.listener(|this, _, _window, cx| {
            this.picked.clear();
            cx.notify();
        });

        let has_files = !self.picked.is_empty();
        let busy = self.service.is_busy();

        let peer_list: gpui::AnyElement = if self.peers.is_empty() {
            if self.discovering {
                ui::empty_state(
                    "empty-peers",
                    ui::Icon::Phone,
                    "正在查找附近的小米设备…",
                    "请确认手机与本机连接同一个 Wi‑Fi",
                    p,
                )
            } else {
                ui::empty_state(
                    "empty-peers",
                    ui::Icon::Phone,
                    "未发现附近的小米设备",
                    "连接同一 Wi-Fi，点亮手机屏幕并打开「小米互传」，然后点击「刷新」。",
                    p,
                )
            }
        } else {
            let cards: Vec<_> = self
                .peers
                .iter()
                .map(|peer| {
                    let target = peer.clone();
                    let send = cx.listener(move |this, _, _window, cx| {
                        this.send_to(target.clone(), cx);
                    });
                    let is_computer = peer.is_computer();
                    let mirror_peer = peer.clone();
                    let on_mirror = (!is_computer).then(|| {
                        Box::new(cx.listener(move |this, _, _window, cx| {
                            this.start_mirror(mirror_peer.clone(), cx);
                        })) as ui::ClickHandler
                    });
                    let apps_peer = peer.clone();
                    let on_independent_apps = (peer.same_account && !is_computer).then(|| {
                        Box::new(cx.listener(move |this, _, _window, cx| {
                            this.start_independent_app_picker(apps_peer.clone(), cx);
                        })) as ui::ClickHandler
                    });
                    let relay_peer = peer.clone();
                    let on_app_relay = (peer.same_account && !is_computer).then(|| {
                        Box::new(cx.listener(move |this, _, _window, cx| {
                            this.start_app_window(
                                relay_peer.clone(),
                                String::new(),
                                String::new(),
                                cx,
                            );
                        })) as ui::ClickHandler
                    });
                    let cam_peer = peer.clone();
                    let on_camera = (peer.same_account && !is_computer).then(|| {
                        Box::new(cx.listener(move |this, _, _window, cx| {
                            this.start_camera(cam_peer.clone(), cx);
                        })) as ui::ClickHandler
                    });
                    let pin_did = peer.did.clone();
                    let pinned = self
                        .settings
                        .pinned_did
                        .as_deref()
                        .is_some_and(|p| p.eq_ignore_ascii_case(&peer.did));
                    let on_pin = cx.listener(move |this, _, _window, cx| {
                        cx.stop_propagation();
                        this.choose_target((!pinned).then(|| pin_did.clone()), cx);
                    });
                    ui::peer_card(
                        ui::PeerCardInfo {
                            did: &peer.did,
                            name: &peer.name,
                            addr: &format!("{}:{}", peer.ip, peer.port),
                            same_account: peer.same_account,
                            is_computer,
                            pinned,
                            enabled: has_files && !busy,
                            on_pin: Some(Box::new(on_pin) as ui::ClickHandler),
                            on_mirror,
                            on_independent_apps,
                            on_app_relay,
                            on_camera,
                        },
                        p,
                        (
                            &self.hover_flag_by(&peer.did),
                            self.on_hover_by(&peer.did, cx),
                        ),
                        send,
                    )
                })
                .collect();
            div()
                .flex()
                .flex_col()
                .gap(px(8.))
                .children(cards)
                .into_any_element()
        };

        let transfer_list: gpui::AnyElement = if self.transfers.is_empty() {
            ui::empty_state(
                "empty-transfers",
                ui::Icon::History,
                "还没有传输记录",
                "这里会显示你发送和接收的文件。",
                p,
            )
        } else {
            let rows: Vec<_> = self
                .transfers
                .iter()
                .enumerate()
                .map(|(index, t)| {
                    let inbound = t.direction == Direction::Inbound;
                    let detail = match &t.peer {
                        Some(peer) => format!("已发送至 {peer} · {}", t.size),
                        None => format!("已接收 · {}", t.size),
                    };
                    // Only a received file lives in the inbox, so only that
                    // row gets the "show in Explorer" button — selecting the
                    // exact file when its path is known.
                    let reveal = inbound.then(|| {
                        let target_path = t.path.clone();
                        Box::new(cx.listener(move |this, _, _window, _cx| {
                            let fallback = this.settings.inbox_dir();
                            if let Some(path) = &target_path {
                                crate::tray::reveal_in_explorer(path, &fallback);
                            } else {
                                this.open_inbox();
                            }
                        })) as ui::ClickHandler
                    });
                    // Keyed by position, not name: the same file can arrive twice.
                    ui::transfer_row(inbound, &t.name, &detail, &index.to_string(), reveal, p)
                })
                .collect();
            div()
                .flex()
                .flex_col()
                .gap(px(2.))
                .children(rows)
                .into_any_element()
        };

        let picked: Vec<String> = self
            .picked
            .iter()
            .map(|path| {
                path.file_name().map_or_else(
                    || path.to_string_lossy().to_string(),
                    |n| n.to_string_lossy().to_string(),
                )
            })
            .collect();

        let pick_folders = cx.listener(|this, _, _window, _cx| {
            this.pick_folders();
        });
        let probe_manual = cx.listener(|this, _, _window, cx| {
            let addr = this.manual_addr_input.read(cx).text().to_owned();
            this.probe_manual_addr(addr, false, cx);
        });
        let mut send_actions: Vec<gpui::AnyElement> = vec![ui::hyperlink_button(
            SharedString::from("pick-folders"),
            Some(ui::Icon::FolderOpen),
            "选择文件夹",
            !busy,
            p,
            pick_folders,
        )];
        if has_files {
            send_actions.push(ui::hyperlink_button(
                SharedString::from("clear-picked"),
                Some(ui::Icon::Dismiss),
                "清除",
                true,
                p,
                clear_picked,
            ));
        }

        let manual_row = div()
            .flex()
            .flex_row()
            .items_center()
            .gap(px(8.))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .child(self.manual_addr_input.clone()),
            )
            .child(ui::button(
                "share-manual-probe",
                "直连",
                ui::ButtonVariant::Standard,
                p,
                probe_manual,
            ))
            .into_any_element();

        // Drag-over state for the box: gpui reports every pointer move of a
        // drag to this listener, inside the box or out, so containment is
        // decided here rather than by hover (which gpui suppresses during
        // drags). Rendered only while the drag is actually in flight, so a
        // drag that leaves the window never leaves the box lit up.
        let drag_move = cx.listener(
            |this, event: &gpui::DragMoveEvent<gpui::ExternalPaths>, _window, cx| {
                let over = event.bounds.contains(&event.event.position);
                let flag = this.hover_flag_by("send-box-drag");
                if flag.get() != over {
                    flag.set(over);
                    cx.notify();
                }
            },
        );
        let send_drag_over = ui::hover_flag();
        send_drag_over.set(self.hover_flag_by("send-box-drag").get() && cx.has_active_drag());
        // Hover feedback: the dashed frame fades to accent while the pointer is
        // over the box. gpui suppresses hover during a drag, which is why the
        // drag state is tracked separately above.
        let send_hover = self.hover_flag_by("send-box-hover");
        let send_hover_listener = cx.listener(|this, hovered: &bool, _window, cx| {
            let flag = this.hover_flag_by("send-box-hover");
            if flag.get() != *hovered {
                flag.set(*hovered);
                cx.notify();
            }
        });

        self.scroll_page(
            "share-scroll",
            vec![
                ui::section_header("发送文件", send_actions),
                ui::send_box(
                    &picked,
                    match self.peers.len() {
                        0 => "可以先选文件，找到设备后再发送",
                        1 => "拖入后立即发送给上方设备，点击选择可先预览列表",
                        _ => "选好文件后，点击上方设备发送",
                    },
                    busy,
                    &send_hover,
                    &send_drag_over,
                    p,
                    ui::SendBoxHandlers {
                        pick: Box::new(pick_files),
                        hover: Box::new(send_hover_listener),
                        drag_move: Box::new(drag_move),
                        // The platform registers an OLE IDropTarget on the
                        // window and hands the CF_HDROP file list here.
                        drop: Box::new(cx.listener(
                            |this, paths: &gpui::ExternalPaths, _window, cx| {
                                this.hover_flag_by("send-box-drag").set(false);
                                this.handle_drop(paths.paths(), cx);
                            },
                        )),
                    },
                ),
                ui::section_gap(),
                ui::section_header(
                    "附近设备",
                    [ui::hyperlink_button(
                        SharedString::from("refresh-peers"),
                        Some(ui::Icon::ArrowClockwise),
                        if self.discovering {
                            "查找中…"
                        } else {
                            "刷新"
                        },
                        !self.discovering,
                        p,
                        refresh,
                    )],
                ),
                peer_list,
                manual_row,
                div().h(px(8.)).into_any_element(),
                ui::section_header(
                    "传输记录",
                    [ui::hyperlink_button(
                        SharedString::from("open-inbox"),
                        Some(ui::Icon::FolderOpen),
                        "打开接收目录",
                        true,
                        p,
                        open_inbox,
                    )],
                ),
                transfer_list,
            ],
            None,
            p,
            cx,
        )
    }

    /// Explorer always opens the recipient picker, even with only one peer.
    /// Replacing the list prevents files from a previous send being included.
    fn stage_explorer_files(&mut self, files: Vec<std::path::PathBuf>, cx: &mut Context<Self>) {
        // Keep the main panel's draft and navigation independent of Explorer.
        if !files.is_empty()
            && self.peers.is_empty()
            && self.service.is_running()
            && !self.discovering
            && !self.service.is_busy()
            && !self.media_session_active()
            && self.meshes.pending.is_empty()
            && self.service.discover()
        {
            self.discovering = true;
        }
        self.explorer_batch = Some(recipient::Batch::new(files));
        cx.notify();
    }

    /// Opens the native multi-file picker; the result lands in `picked` via
    /// the poll loop.
    fn pick_files(&mut self) {
        if self.service.is_busy() || !SERVICE_ENABLED.load(Ordering::SeqCst) {
            return;
        }
        NATIVE_DIALOG_ACTIVE.store(true, Ordering::SeqCst);
        std::thread::spawn(|| {
            let picked = crate::tray::pick_files("选择要发送的文件").unwrap_or_default();
            if let Ok(mut slot) = FILES_RESULT.lock() {
                *slot = Some(picked);
            }
            NATIVE_DIALOG_ACTIVE.store(false, Ordering::SeqCst);
            FILES_DONE.store(true, Ordering::SeqCst);
        });
    }

    /// Opens the native multi-folder picker and recursively expands chosen folders.
    fn pick_folders(&mut self) {
        if self.service.is_busy() || !SERVICE_ENABLED.load(Ordering::SeqCst) {
            return;
        }
        NATIVE_DIALOG_ACTIVE.store(true, Ordering::SeqCst);
        std::thread::spawn(|| {
            let folders = crate::tray::pick_folders("选择要发送的文件夹").unwrap_or_default();
            let expanded = mc_daemon::native_send::expand_send_paths(&folders);
            if let Ok(mut slot) = FILES_RESULT.lock() {
                *slot = Some(expanded);
            }
            NATIVE_DIALOG_ACTIVE.store(false, Ordering::SeqCst);
            FILES_DONE.store(true, Ordering::SeqCst);
        });
    }

    /// Returns the hover flag for `key`, creating it on first use.
    ///
    /// `RefCell` so render methods, which only get `&self`, can register new
    /// flags lazily instead of pre-declaring every key.
    fn hover_flag_by(&self, key: &str) -> ui::HoverFlag {
        self.hovered
            .borrow_mut()
            .entry(key.to_owned())
            .or_insert_with(ui::hover_flag)
            .clone()
    }

    /// A listener that mirrors the pointer state into `key`'s hover flag.
    fn on_hover_by(
        &self,
        key: &str,
        cx: &mut Context<Self>,
    ) -> impl Fn(&bool, &mut Window, &mut gpui::App) + 'static {
        let flag = self.hover_flag_by(key);
        cx.listener(move |_, state: &bool, _window, cx| {
            if flag.get() != *state {
                flag.set(*state);
                cx.notify();
            }
        })
    }

    /// Starts an outbound transfer right away.
    ///
    /// Used by drag-and-drop: Explorer hands us paths and a target in one
    /// gesture, so there is no intermediate "picked" state to show.
    fn send_files_now(
        &mut self,
        peer: Peer,
        files: Vec<std::path::PathBuf>,
        cx: &mut Context<Self>,
    ) {
        self.pending_send_name = files
            .first()
            .and_then(|path| path.file_name())
            .map_or_else(|| "文件".to_owned(), |n| n.to_string_lossy().to_string());
        if !self.service.send(&peer, files) {
            self.banner = Some(Banner::error(
                "暂时无法发送，请检查接收服务或等待当前任务结束",
            ));
        } else {
            self.picked.clear();
            self.log
                .push(LogEntry::info(format!("正在发送到 {}…", peer.name)));
        }
        cx.notify();
    }

    /// Files or folders dropped on the send box: recursively expand folders,
    /// stage them, and send straight away when exactly one device is known.
    fn handle_drop(&mut self, paths: &[std::path::PathBuf], cx: &mut Context<Self>) {
        let files = mc_daemon::native_send::expand_send_paths(paths);
        if files.is_empty() {
            self.push_log(LogEntry::warn("拖入路径中未找到可发送的常规文件"));
            cx.notify();
            return;
        }
        let count = files.len();
        if self.peers.len() == 1 {
            let peer = self.peers[0].clone();
            self.send_files_now(peer, files, cx);
        } else {
            self.picked = files;
            self.push_log(LogEntry::info(format!(
                "已拖入 {count} 个文件，点击附近设备发送"
            )));
            cx.notify();
        }
    }

    /// Sends the picked files to `peer`.
    ///
    /// The picked list is handed to the worker and cleared here so the send
    /// box empties immediately; a failure is reported through the log.
    fn send_to(&mut self, peer: Peer, cx: &mut Context<Self>) {
        if self.picked.is_empty() {
            self.log.push(LogEntry::warn("请先选择要发送的文件"));
            cx.notify();
            return;
        }
        let files = self.picked.clone();
        self.pending_send_name = files
            .first()
            .and_then(|path| path.file_name())
            .map_or_else(|| "文件".to_owned(), |n| n.to_string_lossy().to_string());
        if !self.service.send(&peer, files) {
            self.log
                .push(LogEntry::warn("已有任务正在进行，请稍候再试"));
        } else {
            self.log
                .push(LogEntry::info(format!("正在发送到 {}…", peer.name)));
        }
        cx.notify();
    }

    /// Tab: 剪贴板 — the cross-device clipboard switch, manual connection controls, and sync log.
    fn render_clipboard(&self, p: &ui::Palette, cx: &mut Context<Self>) -> gpui::AnyElement {
        let on_toggle = cx.listener(|this, _, _window, cx| {
            this.toggle_clipboard();
            cx.notify();
        });
        let on_connect = cx.listener(|this, _, _window, cx| {
            this.connect_all(cx);
        });
        let on_disconnect = cx.listener(|this, _, _window, cx| {
            this.manual_disconnect_clipboard(cx);
        });
        let paused = self.media_session_active();
        let connected = self.meshes.active.len();
        let eligible = self.peers.iter().filter(|peer| peer.same_account).count();
        let conn_status = if paused {
            "投屏或相机使用中，同步已暂停".to_owned()
        } else if !self.settings.clipboard {
            "剪贴板已关闭".to_owned()
        } else if self.clipboard_user_disconnected {
            "已全部断开".to_owned()
        } else if eligible == 0 && connected == 0 {
            "等待同账号设备".to_owned()
        } else {
            format!("已连接 {connected} / {} 台", eligible.max(connected))
        };
        let devices = self
            .peers
            .iter()
            .filter(|peer| peer.same_account && self.settings.clipboard)
            .map(|peer| {
                let id = peer.did.to_ascii_uppercase();
                let (label, color) = if paused {
                    ("已暂停", p.text_secondary)
                } else if self.clipboard_user_disconnected {
                    ("已断开", p.text_secondary)
                } else if self.meshes.active.contains(&id) {
                    ("已连接", p.success)
                } else if self.meshes.pending.contains_key(&id) {
                    ("连接中", p.accent_text)
                } else if self.meshes.retries.contains_key(&id) {
                    ("等待重试", p.text_secondary)
                } else {
                    ("等待连接", p.text_secondary)
                };
                div()
                    .debug_selector(move || format!("clip-peer-{id}"))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .h(px(25.))
                    .flex_shrink_0()
                    .child(div().size(px(7.)).rounded_full().bg(argb(color)))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .text_size(px(13.))
                            .text_ellipsis()
                            .child(peer.name.clone()),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(argb(color))
                            .child(label),
                    )
            });
        let conn_controls = div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .text_size(px(ui::CAPTION.size))
                            .line_height(px(ui::CAPTION.line))
                            .text_color(argb(if self.has_mesh() && self.settings.clipboard {
                                p.success
                            } else {
                                p.text_secondary
                            }))
                            .text_ellipsis()
                            .child(conn_status),
                    )
                    .child(ui::button(
                        "clip-connect",
                        "连接全部",
                        ui::ButtonVariant::Accent,
                        p,
                        on_connect,
                    ))
                    .children(
                        (self.settings.clipboard && !self.clipboard_user_disconnected).then(|| {
                            ui::button(
                                "clip-disconnect",
                                "全部断开",
                                ui::ButtonVariant::Standard,
                                p,
                                on_disconnect,
                            )
                        }),
                    ),
            )
            .children(devices)
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .child(self.manual_addr_input.clone()),
                    )
                    .child(if self.media_session_active() {
                        div()
                            .h(px(32.))
                            .px(px(11.))
                            .min_w(px(48.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(4.))
                            .bg(argb(p.control_disabled))
                            .text_size(px(ui::BODY.size))
                            .text_color(argb(p.text_disabled))
                            .child("直连已暂停")
                            .into_any_element()
                    } else {
                        ui::button(
                            "clip-manual-connect",
                            "直连",
                            ui::ButtonVariant::Standard,
                            p,
                            cx.listener(|this, _, _window, cx| {
                                this.manual_connect_clipboard(cx);
                            }),
                        )
                    }),
            )
            .into_any_element();
        let note = div()
            .text_size(px(ui::CAPTION.size))
            .line_height(px(ui::CAPTION.line))
            .text_color(argb(p.text_secondary))
            .child("不同步密码管理器和标记为敏感的内容。锁屏通知中的短信验证码只复制到本机。")
            .into_any_element();
        let logs: gpui::AnyElement = if self.clipboard_logs.is_empty() {
            ui::empty_state(
                "empty-clipboard-logs",
                ui::Icon::History,
                "暂无同步记录",
                "这里会显示手机和电脑之间最近 50 条文本同步记录。",
                p,
            )
        } else {
            let rows: Vec<_> = self
                .clipboard_logs
                .iter()
                .enumerate()
                .map(|(index, entry)| {
                    ui::clipboard_log_row(
                        entry.direction == ClipboardDirection::Incoming,
                        &entry.summary,
                        &entry.detail,
                        &index.to_string(),
                        p,
                        entry.copy_text.clone().map(|text| {
                            ui::hyperlink_button(
                                SharedString::from(format!("clip-copy-{index}")),
                                None,
                                "复制",
                                true,
                                p,
                                cx.listener(move |this, _, _, cx| {
                                    this.banner = Some(
                                        if SystemPasteboard::new().write_text(&text).is_ok() {
                                            Banner::transient("复制成功", "已写入 Windows 剪贴板")
                                        } else {
                                            Banner::error("无法写入 Windows 剪贴板，请稍后重试")
                                        },
                                    );
                                    cx.notify();
                                }),
                            )
                        }),
                    )
                })
                .collect();
            div()
                .flex()
                .flex_col()
                .gap(px(2.))
                .children(rows)
                .into_any_element()
        };
        self.scroll_page(
            "clipboard-scroll",
            vec![
                ui::section_header("跨设备剪贴板", []),
                ui::card(
                    "card-clipboard",
                    p,
                    [
                        self.switch_row(
                            "clip-row",
                            ("双向同步", "在电脑和已连接的同账号设备之间同步短文本"),
                            self.settings.clipboard,
                            p,
                            on_toggle,
                            cx,
                        ),
                        ui::divider(p),
                        conn_controls,
                        ui::divider(p),
                        note,
                    ],
                ),
                ui::section_gap(),
                ui::section_header("剪贴板同步日志", []),
                logs,
            ],
            None,
            p,
            cx,
        )
    }

    /// Tab: 通知 — sub-segmented between clickable notification history and
    /// full notification customization settings (keeps the Settings tab uncluttered).
    fn render_notifications(&self, p: &ui::Palette, cx: &mut Context<Self>) -> gpui::AnyElement {
        if self.notifications_settings_open
            && let Some(editor) = &self.notification_editor
        {
            return self.render_notification_apps(editor, p, cx);
        }
        let tint = p.accent_tint(0x22);
        let settings = self.notifications_settings_open;
        let sub_switch = div()
            .w_full()
            .p(px(3.))
            .rounded(px(8.))
            .bg(argb(p.layer))
            .border_1()
            .border_color(argb(p.card_stroke))
            .flex()
            .flex_row()
            .gap(px(4.))
            .child(
                div()
                    .id("notif-sub-history")
                    .debug_selector(|| "notif-sub-history".into())
                    .flex_1()
                    .py(px(5.))
                    .rounded(px(6.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(ui::CAPTION.size))
                    .line_height(px(ui::CAPTION.line))
                    .font_weight(if !self.notifications_settings_open {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(argb(if !self.notifications_settings_open {
                        p.accent_text
                    } else {
                        p.text_secondary
                    }))
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _, _window, cx| {
                        this.notifications_settings_open = false;
                        cx.notify();
                    }))
                    .child("历史通知")
                    .with_spring(
                        "notif-history-fill",
                        ui::spring(if !settings { 1. } else { 0. }, 38., 0.005),
                        move |el, t| {
                            let mut fill = argb(tint);
                            fill.a *= t;
                            el.bg(fill)
                        },
                    ),
            )
            .child(
                div()
                    .id("notif-sub-settings")
                    .debug_selector(|| "notif-sub-settings".into())
                    .flex_1()
                    .py(px(5.))
                    .rounded(px(6.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(ui::CAPTION.size))
                    .line_height(px(ui::CAPTION.line))
                    .font_weight(if self.notifications_settings_open {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(argb(if self.notifications_settings_open {
                        p.accent_text
                    } else {
                        p.text_secondary
                    }))
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _, _window, cx| {
                        this.notifications_settings_open = true;
                        cx.notify();
                    }))
                    .child("通知设置")
                    .with_spring(
                        "notif-settings-fill",
                        ui::spring(if settings { 1. } else { 0. }, 38., 0.005),
                        move |el, t| {
                            let mut fill = argb(tint);
                            fill.a *= t;
                            el.bg(fill)
                        },
                    ),
            );

        if self.notifications_settings_open {
            let mut items = vec![sub_switch.into_any_element(), ui::section_gap()];
            items.extend(self.render_notification_settings_sections(p, cx));
            return self.scroll_page("notifications-scroll", items, None, p, cx);
        }

        let clear_history = ui::hyperlink_button(
            SharedString::from("notif-clear-history"),
            None,
            "清空",
            !self.notification_history.items().is_empty(),
            p,
            cx.listener(|this, _, _window, cx| {
                this.notification_history.clear_resolved();
                cx.notify();
            }),
        );

        let subtle_hover = p.subtle_hover;
        let accent_hover = p.accent_hover;
        let control_hover = p.control_hover;
        let filters = [
            NotificationFilter::All,
            NotificationFilter::Files,
            NotificationFilter::Connection,
            NotificationFilter::Clipboard,
            NotificationFilter::Phone,
        ];
        let mut filter_bar = div().flex().flex_row().flex_wrap().gap(px(6.));
        for (idx, filter) in filters.into_iter().enumerate() {
            let active = self.notification_filter == filter;
            let sel = format!("notif-filter-{idx}");
            let sel_dbg = sel.clone();
            filter_bar = filter_bar.child(
                div()
                    .id(SharedString::from(sel))
                    .debug_selector(move || sel_dbg.clone())
                    .px(px(10.))
                    .py(px(4.))
                    .rounded(px(999.))
                    .border_1()
                    .border_color(argb(if active { p.accent } else { p.card_stroke }))
                    .bg(argb(if active { p.accent_tint(0x22) } else { p.layer }))
                    .text_size(px(ui::CAPTION.size))
                    .line_height(px(ui::CAPTION.line))
                    .font_weight(if active {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(argb(if active {
                        p.accent_text
                    } else {
                        p.text_secondary
                    }))
                    .cursor_pointer()
                    .hover(move |s| s.bg(argb(subtle_hover)))
                    .on_click(cx.listener(move |this, _, _window, cx| {
                        this.notification_filter = filter;
                        cx.notify();
                    }))
                    .child(filter.label()),
            );
        }

        let records: Vec<&NotificationRecord> = self
            .notification_history
            .filtered(self.notification_filter)
            .collect();

        let list_body: gpui::AnyElement = if records.is_empty() {
            ui::empty_state(
                "empty-notifications",
                ui::Icon::History,
                "暂无历史通知",
                "文件收发、传输审批、设备连接、剪贴板同步与手机通知都会记录在这里，点击即可直接操作。",
                p,
            )
        } else {
            let mut list = div().flex().flex_col().gap(px(6.));
            for (idx, rec) in records.into_iter().enumerate() {
                let icon = match rec.category {
                    NotificationCategory::FileReceive | NotificationCategory::FileApproval => {
                        ui::Icon::ArrowDownload
                    }
                    NotificationCategory::FileSend => ui::Icon::ArrowUpload,
                    NotificationCategory::Connection | NotificationCategory::PhoneMessage => {
                        ui::Icon::Phone
                    }
                    NotificationCategory::Clipboard => ui::Icon::DocumentText,
                    NotificationCategory::System => ui::Icon::Warning,
                };
                let accent = if rec.success {
                    p.success
                } else {
                    p.accent_text
                };
                let is_pending_approval = rec.approval == Some(ApprovalState::Pending);
                let pending_offer_id = match rec.action {
                    Some(NotificationAction::ApproveTransfer { offer_id })
                        if is_pending_approval =>
                    {
                        Some(offer_id)
                    }
                    _ => None,
                };
                let action_for_click = rec.action.clone();
                let id_for_remove = rec.id.clone();
                let card_sel = format!("notif-hist-{idx}");
                let card_sel_dbg = card_sel.clone();
                let del_sel = format!("notif-hist-del-{idx}");

                let mut text_col = div()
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
                                    .flex_1()
                                    .min_w(px(0.))
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .whitespace_nowrap()
                                    .text_size(px(13.))
                                    .line_height(px(18.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(argb(p.text))
                                    .child(rec.title.clone()),
                            )
                            .child(
                                div()
                                    .px(px(5.))
                                    .py(px(1.))
                                    .rounded(px(4.))
                                    .bg(argb(p.control))
                                    .text_size(px(10.))
                                    .line_height(px(14.))
                                    .text_color(argb(p.text_secondary))
                                    .flex_shrink_0()
                                    .child(rec.category.label()),
                            )
                            .child(
                                div()
                                    .text_size(px(10.5))
                                    .line_height(px(14.))
                                    .text_color(argb(p.text_tertiary))
                                    .flex_shrink_0()
                                    .child(rec.time_label.clone()),
                            ),
                    );
                if let Some(sub) = &rec.subtitle {
                    text_col = text_col.child(
                        div()
                            .w_full()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_size(px(11.))
                            .line_height(px(16.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(argb(accent))
                            .child(sub.clone()),
                    );
                }
                if !rec.body.is_empty() {
                    text_col = text_col.child(
                        div()
                            .w_full()
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_size(px(12.))
                            .line_height(px(16.))
                            .text_color(argb(p.text_secondary))
                            .child(rec.body.clone()),
                    );
                }
                if let Some(offer_id) = pending_offer_id {
                    let accept_sel = format!("notif-hist-accept-{offer_id}");
                    let accept_dbg = accept_sel.clone();
                    let reject_sel = format!("notif-hist-reject-{offer_id}");
                    let reject_dbg = reject_sel.clone();
                    text_col = text_col.child(
                        div()
                            .pt(px(4.))
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                div()
                                    .id(SharedString::from(accept_sel))
                                    .debug_selector(move || accept_dbg.clone())
                                    .px(px(10.))
                                    .py(px(3.))
                                    .rounded(px(4.))
                                    .bg(argb(p.accent))
                                    .hover(move |s| s.bg(argb(accent_hover)))
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(argb(p.on_accent))
                                    .cursor_pointer()
                                    .on_click(cx.listener(move |this, _, _window, cx| {
                                        cx.stop_propagation();
                                        this.respond_file_offer(offer_id, true, cx);
                                    }))
                                    .child("接受"),
                            )
                            .child(
                                div()
                                    .id(SharedString::from(reject_sel))
                                    .debug_selector(move || reject_dbg.clone())
                                    .px(px(10.))
                                    .py(px(3.))
                                    .rounded(px(4.))
                                    .bg(argb(p.control))
                                    .border_1()
                                    .border_color(argb(p.control_stroke))
                                    .hover(move |s| s.bg(argb(control_hover)))
                                    .text_size(px(11.5))
                                    .text_color(argb(p.text))
                                    .cursor_pointer()
                                    .on_click(cx.listener(move |this, _, _window, cx| {
                                        cx.stop_propagation();
                                        this.respond_file_offer(offer_id, false, cx);
                                    }))
                                    .child("拒绝"),
                            ),
                    );
                }

                let mut card = div()
                    .id(SharedString::from(card_sel))
                    .debug_selector(move || card_sel_dbg.clone())
                    .w_full()
                    .p(px(10.))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(argb(if is_pending_approval {
                        p.accent_tint(0x88)
                    } else {
                        p.card_stroke
                    }))
                    .bg(argb(if is_pending_approval {
                        p.accent_tint(0x10)
                    } else {
                        p.layer
                    }))
                    .flex()
                    .flex_row()
                    .items_start()
                    .gap(px(8.))
                    .child(ui::icon(icon, 16.0, accent, false))
                    .child(text_col);

                if !is_pending_approval {
                    card = card.child(
                        div()
                            .id(SharedString::from(del_sel))
                            .size(px(20.))
                            .rounded(px(4.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(move |s| s.bg(argb(subtle_hover)))
                            .on_click(cx.listener(move |this, _, _window, cx| {
                                cx.stop_propagation();
                                this.notification_history.remove(&id_for_remove);
                                cx.notify();
                            }))
                            .child(ui::icon(ui::Icon::Dismiss, 10.0, p.text_tertiary, false)),
                    );
                }

                if let Some(action) = action_for_click {
                    card = card
                        .cursor_pointer()
                        .hover(move |s| s.bg(argb(subtle_hover)))
                        .on_click(cx.listener(move |this, _, _window, cx| {
                            this.execute_notification_action(action.clone(), cx);
                        }));
                }

                list = list.child(card);
            }
            list.into_any_element()
        };

        self.scroll_page(
            "notifications-scroll",
            vec![
                sub_switch.into_any_element(),
                ui::section_gap(),
                ui::section_header("历史通知", [clear_history]),
                filter_bar.into_any_element(),
                list_body,
            ],
            None,
            p,
            cx,
        )
    }

    /// Notification customization cards displayed inside the Notifications tab.
    fn render_notification_settings_sections(
        &self,
        p: &ui::Palette,
        cx: &mut Context<Self>,
    ) -> Vec<gpui::AnyElement> {
        let toggle_notif = cx.listener(|this, _, _window, cx| {
            this.toggle_notification_sync();
            cx.notify();
        });
        let caption = |text: &str, colour| {
            ui::text(ui::CAPTION)
                .text_color(argb(colour))
                .child(text.to_owned())
                .into_any_element()
        };
        let field_label = |title: &str, detail: &str| {
            ui::label_pair(title, detail, p)
                .flex_none()
                .into_any_element()
        };
        let notif_on = self.settings.notification_sync;
        let notif_prefs = &self.settings.notification_prefs;
        let current_notif_style = notif_prefs.style;
        let notif_style_buttons = {
            use mc_core::file_notification::NotificationStyle;
            let choices = [
                ("notif-style-custom", "自绘通知", NotificationStyle::Custom),
                ("notif-style-system", "系统通知", NotificationStyle::System),
                ("notif-style-off", "关闭", NotificationStyle::Off),
            ];
            let mut row = div().flex().flex_row().flex_wrap().gap(px(6.));
            for (id, label, style) in choices {
                let variant = if current_notif_style == style {
                    ui::ButtonVariant::Accent
                } else {
                    ui::ButtonVariant::Standard
                };
                row = row.child(ui::button(
                    id,
                    label,
                    variant,
                    p,
                    cx.listener(move |this, _, _window, cx| {
                        this.settings.notification_prefs.style = style;
                        this.settings.notification_style = style;
                        this.settings.save();
                        if style != NotificationStyle::Custom {
                            if let Ok(mut guard) = this.custom_notify_store.lock() {
                                guard.items.clear();
                            }
                            if let Some(handle) = this.custom_notify_window.take() {
                                let _ = handle.update(cx, |_, window, _| window.remove_window());
                            }
                        }
                        cx.notify();
                    }),
                ));
            }
            row
        };
        let notif_style_hint = match current_notif_style {
            mc_core::file_notification::NotificationStyle::Custom => {
                "右下角自绘 Fluent 卡片（贴合 Windows 原生阴影），支持实时进度、文件审批与点击交互"
            }
            mc_core::file_notification::NotificationStyle::System => {
                "使用 Windows 系统通知中心（传输中同步推送原生进度条与速率）"
            }
            mc_core::file_notification::NotificationStyle::Off => {
                "已关闭常规弹窗，历史通知仍可在「通知」标签页查看（待批准文件仍会弹窗提醒）"
            }
        };

        let sound_enabled = notif_prefs.sound_enabled;
        let current_sound = notif_prefs.sound.clone();
        let win_sounds = crate::tray::list_windows_notification_sounds();
        let active_sound_path = match &current_sound {
            NotificationSound::CustomFile(path) if !path.trim().is_empty() => {
                path.trim().to_owned()
            }
            _ => win_sounds
                .first()
                .map(|(_, path)| path.clone())
                .unwrap_or_default(),
        };
        let active_sound_label = win_sounds
            .iter()
            .find(|(_, path)| path.eq_ignore_ascii_case(&active_sound_path))
            .map(|(name, _)| name.clone())
            .or_else(|| {
                std::path::Path::new(&active_sound_path)
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .map(ToOwned::to_owned)
            })
            .unwrap_or_else(|| "Windows Notify System Generic".to_owned());
        let pick_sound = cx.listener(|_this, _, _window, _cx| {
            if !SERVICE_ENABLED.load(Ordering::SeqCst) {
                return;
            }
            NATIVE_DIALOG_ACTIVE.store(true, Ordering::SeqCst);
            std::thread::spawn(|| {
                let picked = crate::tray::pick_sound_file("选择自定义通知音效")
                    .map(|p| p.to_string_lossy().into_owned());
                if let Ok(mut slot) = SOUND_PICK_RESULT.lock() {
                    *slot = Some(picked);
                }
                NATIVE_DIALOG_ACTIVE.store(false, Ordering::SeqCst);
                SOUND_PICK_DONE.store(true, Ordering::SeqCst);
            });
        });
        let preview_sound = cx.listener(|this, _, _window, _cx| {
            crate::tray::play_notification_sound(&this.settings.notification_prefs);
        });
        let toggle_sound_picker = cx.listener(|this, _, _window, cx| {
            this.sound_picker_open = !this.sound_picker_open;
            cx.notify();
        });
        let sound_dropdown_list = self.sound_picker_open.then(|| {
            let subtle_hover = p.subtle_hover;
            let mut list = div()
                .w_full()
                .p(px(4.))
                .rounded(px(6.))
                .border_1()
                .border_color(argb(p.card_stroke))
                .bg(argb(p.bg))
                .flex()
                .flex_col()
                .gap(px(2.));
            for (idx, (name, path)) in win_sounds.iter().enumerate() {
                let selected = path.eq_ignore_ascii_case(&active_sound_path);
                let path_for_click = path.clone();
                let item_id = format!("notif-win-sound-{idx}");
                list = list.child(
                    div()
                        .id(SharedString::from(item_id))
                        .w_full()
                        .px(px(8.))
                        .py(px(5.))
                        .rounded(px(4.))
                        .bg(argb(if selected {
                            p.accent_tint(0x22)
                        } else {
                            0x0000_0000
                        }))
                        .text_size(px(ui::CAPTION.size))
                        .line_height(px(ui::CAPTION.line))
                        .font_weight(if selected {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::NORMAL
                        })
                        .text_color(argb(if selected { p.accent_text } else { p.text }))
                        .cursor_pointer()
                        .hover(move |s| s.bg(argb(subtle_hover)))
                        .on_click(cx.listener(move |this, _, _window, cx| {
                            this.settings.notification_prefs.sound =
                                NotificationSound::CustomFile(path_for_click.clone());
                            this.sound_picker_open = false;
                            this.settings.save();
                            if SERVICE_ENABLED.load(Ordering::SeqCst) {
                                crate::tray::play_notification_sound(
                                    &this.settings.notification_prefs,
                                );
                            }
                            cx.notify();
                        }))
                        .child(name.clone()),
                );
            }
            list
        });

        let category_sound_row = div()
            .flex()
            .flex_row()
            .flex_wrap()
            .gap(px(6.))
            .child(ui::button(
                "notif-sound-file",
                if notif_prefs.core_sounds.sound_file {
                    "文件：有声"
                } else {
                    "文件：静音"
                },
                if notif_prefs.core_sounds.sound_file {
                    ui::ButtonVariant::Accent
                } else {
                    ui::ButtonVariant::Standard
                },
                p,
                cx.listener(|this, _, _window, cx| {
                    this.settings.notification_prefs.core_sounds.sound_file =
                        !this.settings.notification_prefs.core_sounds.sound_file;
                    this.settings.save();
                    cx.notify();
                }),
            ))
            .child(ui::button(
                "notif-sound-conn",
                if notif_prefs.core_sounds.sound_connection {
                    "连接：有声"
                } else {
                    "连接：静音"
                },
                if notif_prefs.core_sounds.sound_connection {
                    ui::ButtonVariant::Accent
                } else {
                    ui::ButtonVariant::Standard
                },
                p,
                cx.listener(|this, _, _window, cx| {
                    this.settings
                        .notification_prefs
                        .core_sounds
                        .sound_connection = !this
                        .settings
                        .notification_prefs
                        .core_sounds
                        .sound_connection;
                    this.settings.save();
                    cx.notify();
                }),
            ))
            .child(ui::button(
                "notif-sound-clip",
                if notif_prefs.message_sounds.sound_clipboard {
                    "剪贴板：有声"
                } else {
                    "剪贴板：静音"
                },
                if notif_prefs.message_sounds.sound_clipboard {
                    ui::ButtonVariant::Accent
                } else {
                    ui::ButtonVariant::Standard
                },
                p,
                cx.listener(|this, _, _window, cx| {
                    this.settings
                        .notification_prefs
                        .message_sounds
                        .sound_clipboard = !this
                        .settings
                        .notification_prefs
                        .message_sounds
                        .sound_clipboard;
                    this.settings.save();
                    cx.notify();
                }),
            ))
            .child(ui::button(
                "notif-sound-phone",
                if notif_prefs.message_sounds.sound_phone {
                    "手机通知：有声"
                } else {
                    "手机通知：静音"
                },
                if notif_prefs.message_sounds.sound_phone {
                    ui::ButtonVariant::Accent
                } else {
                    ui::ButtonVariant::Standard
                },
                p,
                cx.listener(|this, _, _window, cx| {
                    this.settings.notification_prefs.message_sounds.sound_phone =
                        !this.settings.notification_prefs.message_sounds.sound_phone;
                    this.settings.save();
                    cx.notify();
                }),
            ));

        let duration_secs = notif_prefs.effective_duration_secs();
        let duration_controls = {
            let mut row = div()
                .flex()
                .flex_row()
                .flex_wrap()
                .items_center()
                .gap(px(6.));
            row = row.child(ui::button(
                "notif-dur-dec",
                "-",
                ui::ButtonVariant::Standard,
                p,
                cx.listener(|this, _, _window, cx| {
                    let cur = this.settings.notification_prefs.effective_duration_secs();
                    this.settings.notification_prefs.duration_secs =
                        cur.saturating_sub(1).max(MIN_NOTIFICATION_DURATION_SECS);
                    this.settings.save();
                    cx.notify();
                }),
            ));
            row = row.child(
                div()
                    .debug_selector(|| "notif-dur-value".into())
                    .px(px(8.))
                    .text_size(px(ui::BODY_STRONG.size))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(argb(p.text))
                    .child(format!("{duration_secs} 秒")),
            );
            row = row.child(ui::button(
                "notif-dur-inc",
                "+",
                ui::ButtonVariant::Standard,
                p,
                cx.listener(|this, _, _window, cx| {
                    let cur = this.settings.notification_prefs.effective_duration_secs();
                    this.settings.notification_prefs.duration_secs =
                        cur.saturating_add(1).min(MAX_NOTIFICATION_DURATION_SECS);
                    this.settings.save();
                    cx.notify();
                }),
            ));
            for (id, label, preset_secs) in [
                ("notif-dur-3", "3秒", 3_u16),
                ("notif-dur-6", "6秒", 6),
                ("notif-dur-10", "10秒", 10),
                ("notif-dur-15", "15秒", 15),
            ] {
                row = row.child(ui::button(
                    id,
                    label,
                    if duration_secs == preset_secs {
                        ui::ButtonVariant::Accent
                    } else {
                        ui::ButtonVariant::Standard
                    },
                    p,
                    cx.listener(move |this, _, _window, cx| {
                        this.settings.notification_prefs.duration_secs = preset_secs;
                        this.settings.save();
                        cx.notify();
                    }),
                ));
            }
            if duration_secs != DEFAULT_NOTIFICATION_DURATION_SECS {
                row = row.child(ui::hyperlink_button(
                    SharedString::from("notif-dur-reset"),
                    None,
                    "恢复默认",
                    true,
                    p,
                    cx.listener(|this, _, _window, cx| {
                        this.settings.notification_prefs.duration_secs =
                            DEFAULT_NOTIFICATION_DURATION_SECS;
                        this.settings.save();
                        cx.notify();
                    }),
                ));
            }
            row
        };

        let mut notif_card_items: Vec<gpui::AnyElement> = vec![
            field_label("通知样式", notif_style_hint),
            notif_style_buttons.into_any_element(),
            ui::divider(p),
            self.switch_row(
                "notif-sound-enabled",
                (
                    "通知音效总开关",
                    "收到新通知时播放系统提示音或自定义 WAV 音效",
                ),
                sound_enabled,
                p,
                cx.listener(|this, _, _window, cx| {
                    this.settings.notification_prefs.sound_enabled =
                        !this.settings.notification_prefs.sound_enabled;
                    this.settings.save();
                    cx.notify();
                }),
                cx,
            ),
        ];
        if sound_enabled {
            notif_card_items.push(field_label(
                "分类声音提醒",
                "可分别开启或关闭文件、连接、剪贴板、手机通知的声音提醒",
            ));
            notif_card_items.push(category_sound_row.into_any_element());
            notif_card_items.push(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .overflow_hidden()
                            .text_ellipsis()
                            .whitespace_nowrap()
                            .text_size(px(ui::CAPTION.size))
                            .text_color(argb(p.text))
                            .child(active_sound_label),
                    )
                    .child(ui::button(
                        "notif-sound-list",
                        if self.sound_picker_open {
                            "系统音效 ▲"
                        } else {
                            "系统音效 ▼"
                        },
                        ui::ButtonVariant::Standard,
                        p,
                        toggle_sound_picker,
                    ))
                    .child(ui::button(
                        "notif-sound-pick",
                        "自定义…",
                        ui::ButtonVariant::Standard,
                        p,
                        pick_sound,
                    ))
                    .child(ui::button(
                        "notif-sound-test",
                        "试听",
                        ui::ButtonVariant::Standard,
                        p,
                        preview_sound,
                    ))
                    .into_any_element(),
            );
            if let Some(dropdown) = sound_dropdown_list {
                notif_card_items.push(dropdown.into_any_element());
            }
        }
        notif_card_items.extend([
            ui::divider(p),
            field_label(
                "弹窗停留时效",
                &format!(
                    "自绘通知自动消失时间（默认 {DEFAULT_NOTIFICATION_DURATION_SECS} 秒，范围 {MIN_NOTIFICATION_DURATION_SECS}–{MAX_NOTIFICATION_DURATION_SECS} 秒）"
                ),
            ),
            duration_controls.into_any_element(),
            ui::divider(p),
            self.switch_row(
                "notif-cat-receive",
                ("接收文件通知（手机 → 电脑）", "显示传入文件实时进度、速率与接收完成提醒"),
                notif_prefs.transfer.notify_file_receive,
                p,
                cx.listener(|this, _, _window, cx| {
                    this.settings.notification_prefs.transfer.notify_file_receive =
                        !this.settings.notification_prefs.transfer.notify_file_receive;
                    this.settings.save();
                    cx.notify();
                }),
                cx,
            ),
            self.switch_row(
                "notif-cat-send",
                ("发送文件通知（电脑 → 手机）", "显示发出文件实时进度及发送完成/失败提醒"),
                notif_prefs.transfer.notify_file_send,
                p,
                cx.listener(|this, _, _window, cx| {
                    this.settings.notification_prefs.transfer.notify_file_send =
                        !this.settings.notification_prefs.transfer.notify_file_send;
                    this.settings.save();
                    cx.notify();
                }),
                cx,
            ),
            self.switch_row(
                "notif-req-approval",
                (
                    "接收文件需电脑端批准",
                    "开启后手机发来文件时先弹窗询问，点击「接受」后才开始接收",
                ),
                notif_prefs.transfer.require_transfer_approval,
                p,
                cx.listener(|this, _, _window, cx| {
                    this.settings.notification_prefs.transfer.require_transfer_approval =
                        !this.settings.notification_prefs.transfer.require_transfer_approval;
                    this.settings.save();
                    let _ = this.service.set_transfer_approval(
                        this.settings.notification_prefs.transfer.require_transfer_approval,
                    );
                    cx.notify();
                }),
                cx,
            ),
            self.switch_row(
                "notif-cat-conn",
                ("远程连接状态通知", "远端手机连上或断开连接时弹出提醒"),
                notif_prefs.events.notify_connection,
                p,
                cx.listener(|this, _, _window, cx| {
                    this.settings.notification_prefs.events.notify_connection =
                        !this.settings.notification_prefs.events.notify_connection;
                    this.settings.save();
                    cx.notify();
                }),
                cx,
            ),
            self.switch_row(
                "notif-cat-clip",
                ("剪贴板同步通知", "手机与电脑同步新剪贴板内容时提醒，点击可复制"),
                notif_prefs.events.notify_clipboard,
                p,
                cx.listener(|this, _, _window, cx| {
                    this.settings.notification_prefs.events.notify_clipboard =
                        !this.settings.notification_prefs.events.notify_clipboard;
                    this.settings.save();
                    cx.notify();
                }),
                cx,
            ),
        ]);
        if let Some(warn) = self.notif_permission.warning() {
            notif_card_items.push(
                div()
                    .p(px(8.))
                    .rounded(px(4.))
                    .bg(argb(p.caution_bg))
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(caption(warn, p.caution))
                    .child(ui::hyperlink_button(
                        SharedString::from("open-win-notif-settings"),
                        None,
                        "打开 Windows 通知设置",
                        true,
                        p,
                        cx.listener(|_, _, _, _| {
                            Self::open_external("ms-settings:notifications");
                        }),
                    ))
                    .into_any_element(),
            );
        }

        vec![
            ui::section_header("手机通知", []),
            ui::card(
                "card-notification-sources",
                p,
                [
                    self.switch_row(
                        "notif-sync",
                        (
                            "同步手机锁屏通知",
                            "首次同步需在手机端允许，收到验证码后自动复制",
                        ),
                        notif_on,
                        p,
                        toggle_notif,
                        cx,
                    ),
                    self.render_notification_sources(p, cx),
                ],
            ),
            ui::section_gap(),
            ui::section_header("通知样式与提醒", []),
            ui::card("card-notifications", p, notif_card_items),
        ]
    }

    /// Tab: 账号 — signed in: identity + sign out; signed out: start login.
    fn render_account(&self, p: &ui::Palette, cx: &mut Context<Self>) -> gpui::AnyElement {
        let sign_out = cx.listener(|this, _, _window, cx| {
            this.sign_out();
            cx.notify();
        });
        let login = cx.listener(|this, _, _window, cx| {
            this.begin_login();
            cx.notify();
        });
        let footer = div()
            .flex()
            .flex_row()
            .justify_end()
            .child(match &self.account_name {
                Some(_) => ui::button(
                    "sign-out",
                    "退出登录",
                    ui::ButtonVariant::Critical,
                    p,
                    sign_out,
                ),
                None => ui::button("login", "扫码登录", ui::ButtonVariant::Accent, p, login),
            });
        let account_feature = |glyph, title: &str, detail: &str| {
            div()
                .flex()
                .items_center()
                .gap(px(12.))
                .child(ui::icon(glyph, 20., p.accent_text, false))
                .child(ui::label_pair(title, detail, p))
                .into_any_element()
        };
        let body: gpui::AnyElement = match &self.account_name {
            Some(name) => {
                let initial = name
                    .chars()
                    .find(|c| c.is_alphanumeric())
                    .map_or_else(|| "?".to_owned(), |c| c.to_string());
                ui::card(
                    "card-account",
                    p,
                    [div()
                        .flex()
                        .flex_row()
                        .items_center()
                        .gap(px(14.))
                        .child(
                            // A PersonPicture-style avatar with the initial.
                            div()
                                .w(px(56.))
                                .h(px(56.))
                                .flex_shrink_0()
                                .rounded_full()
                                .bg(argb(p.accent))
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_size(px(24.))
                                .line_height(px(28.))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(argb(p.on_accent))
                                .child(initial),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .flex()
                                .flex_col()
                                .gap(px(2.))
                                .child(ui::text(ui::SUBTITLE).text_ellipsis().child(name.clone()))
                                .child(
                                    ui::text(ui::CAPTION)
                                        .text_color(argb(p.text_secondary))
                                        .child("已登录 · 凭据与设备证书保存在本机"),
                                ),
                        )
                        .into_any_element()],
                )
            }
            None => ui::card(
                "card-account",
                p,
                [
                    ui::text(ui::BODY_STRONG)
                        .child("未登录 · 请使用与手机相同的小米账号")
                        .into_any_element(),
                    ui::divider(p),
                    account_feature(
                        ui::Icon::ArrowUpload,
                        "互传文件",
                        "同账号设备间发送文件，无需逐次确认",
                    ),
                    account_feature(
                        ui::Icon::DocumentText,
                        "跨设备剪贴板",
                        "在手机和电脑之间同步复制的内容",
                    ),
                    account_feature(
                        ui::Icon::Phone,
                        "锁屏通知",
                        "在电脑上查看手机锁屏时收到的通知",
                    ),
                ],
            ),
        };
        let mut sections = vec![ui::section_header("小米账号", []), body];
        if self.account_name.is_some() {
            let peers = self
                .peers
                .iter()
                .filter(|peer| peer.same_account)
                .map(|peer| {
                    let active = self.meshes.active.contains(&peer.did.to_ascii_uppercase());
                    div()
                        .flex()
                        .items_center()
                        .gap(px(12.))
                        .py(px(4.))
                        .child(ui::icon(
                            ui::device_icon(&peer.name),
                            20.,
                            p.accent_text,
                            false,
                        ))
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .text_size(px(14.))
                                .text_ellipsis()
                                .child(peer.name.clone()),
                        )
                        .child(ui::info_badge(
                            if active { "同步已连接" } else { "附近" },
                            if active { p.success_bg } else { p.attention_bg },
                            if active { p.success } else { p.accent_text },
                        ))
                        .into_any_element()
                })
                .collect::<Vec<_>>();
            sections.push(ui::section_header("附近的同账号设备", []));
            sections.push(if peers.is_empty() {
                ui::empty_state(
                    "account-empty",
                    ui::Icon::Phone,
                    "暂未发现同账号设备",
                    "请确认设备连接到同一局域网",
                    p,
                )
            } else {
                ui::card("account-peers", p, peers)
            });
        }
        self.scroll_page(
            "account-scroll",
            sections,
            Some(footer.into_any_element()),
            p,
            cx,
        )
    }

    /// Tab: 设置 — advertised name, inbox directory, behaviour switches and
    /// the about card, grouped into Win11 cards.
    fn render_notification_sources(
        &self,
        p: &ui::Palette,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        use gpui::StatefulInteractiveElement;
        let selected = &self.settings.notification_sources;
        let online: Vec<_> = self
            .switch_order()
            .into_iter()
            .filter(|peer| peer.same_account)
            .collect();
        let summary = match &selected.0 {
            None => "全部同账号设备".to_owned(),
            Some(map) if map.is_empty() => "未选择设备".to_owned(),
            Some(map) if map.len() == 1 => {
                let (id, name) = map.first_key_value().unwrap();
                online
                    .iter()
                    .find(|p| p.did.eq_ignore_ascii_case(id))
                    .map_or_else(|| format!("{name}（离线）"), |p| p.name.clone())
            }
            Some(map) => format!("已选择 {} 台设备", map.len()),
        };
        let mut panel = div().flex().flex_col().gap(px(4.)).w_full().child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(ui::icon(
                    if selected.0.as_ref().is_some_and(|map| map.len() == 1) {
                        ui::device_icon(&summary)
                    } else {
                        ui::Icon::Phone
                    },
                    16.,
                    p.accent_text,
                    false,
                ))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .text_size(px(13.))
                        .text_ellipsis()
                        .child(summary),
                )
                .child(ui::button(
                    "notif-picker",
                    if self.notification_picker {
                        "完成"
                    } else {
                        "设备与应用"
                    },
                    ui::ButtonVariant::Standard,
                    p,
                    cx.listener(|this, _, _, cx| {
                        this.notification_picker = !this.notification_picker;
                        cx.notify();
                    }),
                )),
        );
        if self.notification_picker {
            let mut choices: Vec<_> = online
                .iter()
                .map(|peer| {
                    (
                        peer.did.to_ascii_uppercase(),
                        peer.name.clone(),
                        Some(peer.ip.clone()),
                    )
                })
                .collect();
            if let Some(map) = &selected.0 {
                for (id, name) in map {
                    if !self
                        .peers
                        .iter()
                        .any(|peer| peer.did.eq_ignore_ascii_case(id))
                    {
                        choices.push((id.clone(), name.clone(), None));
                    }
                }
            }
            for (id, profile) in &self.settings.notification_profiles.0 {
                if !choices.iter().any(|(did, _, _)| did == id)
                    && !self.peers.iter().any(|p| p.did.eq_ignore_ascii_case(id))
                {
                    choices.push((id.clone(), profile.device_name.clone(), None));
                }
            }
            let mut list = div()
                .flex()
                .flex_col()
                .rounded(px(7.))
                .bg(argb(p.control))
                .border_1()
                .border_color(argb(p.card_stroke))
                .p(px(5.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(ui::hyperlink_button(
                            "notif-all".into(),
                            None,
                            "全部同账号设备",
                            true,
                            p,
                            cx.listener(|this, _, _, cx| {
                                this.choose_notification_sources(Default::default(), cx)
                            }),
                        ))
                        .child(ui::hyperlink_button(
                            "notif-none".into(),
                            None,
                            "清空",
                            true,
                            p,
                            cx.listener(|this, _, _, cx| {
                                this.choose_notification_sources(
                                    NotificationSources(Some(Default::default())),
                                    cx,
                                )
                            }),
                        )),
                );
            if choices.is_empty() {
                list = list.child(
                    div()
                        .text_size(px(12.))
                        .text_color(argb(p.text_secondary))
                        .p(px(8.))
                        .child("未发现同账号设备，请在互传页刷新"),
                );
            }
            for (id, name, ip) in choices {
                let checked = selected.includes(&id);
                let status = if ip.is_none() {
                    "离线"
                } else if !checked || !self.settings.notification_sync {
                    ""
                } else if self
                    .settings
                    .notification_profiles
                    .0
                    .get(&id)
                    .is_some_and(|s| !s.apps.iter().any(|a| a.enabled))
                {
                    "未选应用"
                } else if !self.meshes.active.contains(&id) {
                    "等待连接"
                } else {
                    match self.notification_states.get(&id).map(|s| s.state.as_str()) {
                        Some("active") => "已订阅",
                        Some("awaiting_phone_permission") => "待授权",
                        Some("switch_off") => "手机开关已关",
                        Some("error") => "订阅失败",
                        _ => "已连接",
                    }
                };
                let detail = match ip {
                    Some(ip) if status.is_empty() => ip,
                    Some(ip) => format!("{ip} · {status}"),
                    None => status.to_owned(),
                };
                let key = format!("notif-source-{id}");
                let key_only = format!("notif-only-{id}");
                let (app_id, app_name) = (id.clone(), name.clone());
                let apps_label = self.settings.notification_profiles.0.get(&id).map_or_else(
                    || "选应用".to_owned(),
                    |profile| {
                        format!(
                            "应用 · {}",
                            profile.apps.iter().filter(|a| a.enabled).count()
                        )
                    },
                );
                let (toggle_id, toggle_name) = (id.clone(), name.clone());
                let hover = p.subtle_hover;
                let mut check = div()
                    .size(px(18.))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(4.))
                    .border_1()
                    .border_color(argb(if checked {
                        p.accent
                    } else {
                        p.control_strong_stroke
                    }))
                    .bg(argb(if checked { p.accent } else { p.control_alt }));
                if checked {
                    check = check.child(ui::icon(ui::Icon::Checkmark, 13., p.on_accent, true));
                }
                list = list.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(2.))
                        .child(
                            div()
                                .id(SharedString::from(key.clone()))
                                .debug_selector(move || key.clone())
                                .flex_1()
                                .min_w(px(0.))
                                .h(px(46.))
                                .flex()
                                .items_center()
                                .gap(px(9.))
                                .px(px(7.))
                                .rounded(px(5.))
                                .cursor_pointer()
                                .hover(move |s| s.bg(argb(hover)))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.toggle_notification_source(
                                        toggle_id.clone(),
                                        toggle_name.clone(),
                                        cx,
                                    )
                                }))
                                .child(check)
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w(px(0.))
                                        .flex()
                                        .flex_col()
                                        .child(
                                            div()
                                                .text_size(px(13.))
                                                .line_height(px(18.))
                                                .text_ellipsis()
                                                .child(name.clone()),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(12.))
                                                .line_height(px(16.))
                                                .text_color(argb(p.text_secondary))
                                                .text_ellipsis()
                                                .child(detail),
                                        ),
                                ),
                        )
                        .child(ui::hyperlink_button(
                            format!("notif-apps-{app_id}").into(),
                            None,
                            &apps_label,
                            true,
                            p,
                            cx.listener(move |this, _, _, cx| {
                                this.edit_notification_apps(app_id.clone(), app_name.clone(), cx)
                            }),
                        ))
                        .child(ui::hyperlink_button(
                            key_only.into(),
                            None,
                            "仅此台",
                            true,
                            p,
                            cx.listener(move |this, _, _, cx| {
                                this.choose_notification_sources(
                                    NotificationSources(Some([(id.clone(), name.clone())].into())),
                                    cx,
                                );
                            }),
                        )),
                );
            }
            panel = panel.child(list);
        }
        let status = if selected.is_empty() {
            "勾选设备后才会接收通知".to_owned()
        } else if !self.settings.notification_sync {
            "可先选择设备，再开启通知同步".to_owned()
        } else if !self.notification_states.is_empty() {
            let active = self
                .notification_states
                .values()
                .filter(|s| s.state == "active")
                .count();
            let waiting = self
                .notification_states
                .values()
                .filter(|s| s.state == "awaiting_phone_permission")
                .count();
            if waiting > 0 {
                format!("已订阅 {active} 台，另有 {waiting} 台等待手机授权")
            } else if active > 0 {
                format!("已订阅 {active} 台设备的通知")
            } else {
                self.notification_sync.summary()
            }
        } else {
            self.notification_sync.summary()
        };
        panel
            .child(
                div()
                    .text_size(px(12.))
                    .line_height(px(17.))
                    .text_color(argb(p.text_secondary))
                    .child(status),
            )
            .into_any_element()
    }

    fn render_settings(&self, p: &ui::Palette, cx: &mut Context<Self>) -> gpui::AnyElement {
        let pick_inbox = cx.listener(|_this, _, _window, _cx| {
            if !SERVICE_ENABLED.load(Ordering::SeqCst) {
                return; // headless tests must not open a native dialog
            }
            NATIVE_DIALOG_ACTIVE.store(true, Ordering::SeqCst);
            std::thread::spawn(|| {
                let picked = crate::tray::pick_folder("选择文件接收目录")
                    .map(|dir| dir.to_string_lossy().into_owned());
                if let Ok(mut slot) = PICK_RESULT.lock() {
                    *slot = Some(picked);
                }
                NATIVE_DIALOG_ACTIVE.store(false, Ordering::SeqCst);
                PICK_DONE.store(true, Ordering::SeqCst);
            });
        });
        let open_inbox = cx.listener(|this, _, _window, cx| {
            this.open_inbox();
            cx.notify();
        });
        let configure_lan = cx.listener(|this, _, _window, cx| {
            if !SERVICE_ENABLED.load(Ordering::SeqCst)
                || NATIVE_DIALOG_ACTIVE.swap(true, Ordering::SeqCst)
            {
                return;
            }
            // The tray panel is topmost and would cover the elevated dialog.
            this.request_close(cx);
            std::thread::spawn(|| {
                if crate::firewall::open().is_err() {
                    crate::firewall::warn();
                }
                NATIVE_DIALOG_ACTIVE.store(false, Ordering::SeqCst);
            });
        });
        let toggle_launch = cx.listener(|this, _, _window, cx| {
            this.set_launch_at_login(!this.settings.launch_at_login);
            cx.notify();
        });
        let open_repo = cx.listener(|_this, _, _window, _cx| {
            Self::open_external(REPO_URL);
        });
        let check_update = cx.listener(|this, _, _window, cx| {
            this.check_for_update(cx);
            cx.notify();
        });
        let release_url = match &self.update_state {
            UpdateState::Available { url, .. } => Some(url.clone()),
            _ => None,
        };
        let open_release = cx.listener(move |_this, _, _window, _cx| {
            if let Some(url) = &release_url {
                Self::open_external(url);
            }
        });

        let caption = |text: &str, colour| {
            ui::text(ui::CAPTION)
                .text_color(argb(colour))
                .child(text.to_owned())
                .into_any_element()
        };
        let field_label = |title: &str, detail: &str| {
            ui::label_pair(title, detail, p)
                .flex_none()
                .into_any_element()
        };
        let selected_device_type = self.settings.effective_device_type();
        let selected_identity = mc_proto::platform::device_identity_option(selected_device_type);
        let preview_caption = selected_identity.map_or_else(
            || format!("当前类型：{selected_device_type}"),
            |opt| format!("手机端预计显示：{}", opt.phone_card_preview),
        );
        let mut device_type_buttons = div().flex().flex_row().flex_wrap().gap(px(6.));
        for opt in mc_proto::platform::COMPUTER_DEVICE_IDENTITIES {
            let dt = opt.device_type;
            let variant = if dt == selected_device_type {
                ui::ButtonVariant::Accent
            } else {
                ui::ButtonVariant::Standard
            };
            device_type_buttons = device_type_buttons.child(ui::button(
                opt.slug,
                opt.label,
                variant,
                p,
                cx.listener(move |this, _, _window, cx| {
                    this.apply_device_type(dt, cx);
                }),
            ));
        }

        let discoverable_by_everyone = self.settings.discoverable_by_everyone;
        let show_privacy_account_hint = !discoverable_by_everyone
            && (!self.settings.use_account || self.account_name.is_none());

        let mut identity_card_items: Vec<gpui::AnyElement> = vec![
            field_label(
                "本机名称",
                "用于局域网广播和投屏虚拟屏标题，保存后会重启服务。",
            ),
            div()
                .flex()
                .flex_row()
                .items_center()
                .gap(px(8.))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.))
                        .child(self.device_name_input.clone()),
                )
                .child(ui::button(
                    "save-device-name",
                    "保存",
                    ui::ButtonVariant::Standard,
                    p,
                    cx.listener(|this, _, _window, cx| {
                        let val = this.device_name_input.read(cx).text().to_owned();
                        this.apply_device_name(val, cx);
                    }),
                ))
                .into_any_element(),
            ui::divider(p),
            field_label(
                "手机端设备标识",
                "决定手机「小米互传」卡片的机型名称与图标（已登录时自动重签证书）。",
            ),
            device_type_buttons.into_any_element(),
            caption(&preview_caption, p.text_secondary),
            ui::divider(p),
            self.switch_row(
                "discoverable-everyone",
                (
                    "允许所有人发现",
                    if discoverable_by_everyone {
                        "已开启：同一局域网内所有小米手机都能在互传列表中看到本机"
                    } else {
                        "已关闭（仅自己可见）：不向全网组播，仅单播回复同账号手机并拦截陌生设备"
                    },
                ),
                discoverable_by_everyone,
                p,
                cx.listener(|this, _, _window, cx| {
                    this.settings.discoverable_by_everyone =
                        !this.settings.discoverable_by_everyone;
                    this.settings.save();
                    this.restart_service();
                    cx.notify();
                }),
                cx,
            ),
        ];
        if show_privacy_account_hint {
            identity_card_items.push(
                div()
                    .p(px(8.))
                    .rounded(px(4.))
                    .bg(argb(p.caution_bg))
                    .child(caption(
                        "当前未启用或未登录小米账号，需登录账号或开启「允许所有人发现」才能被手机搜到。",
                        p.caution,
                    ))
                    .into_any_element(),
            );
        }
        identity_card_items.extend([
            ui::divider(p),
            self.switch_row(
                "use-account",
                (
                    "使用小米账号证书",
                    "同账号设备互传免确认，并支持投屏、相机与通知同步",
                ),
                self.settings.use_account,
                p,
                cx.listener(|this, _, _window, cx| {
                    this.settings.use_account = !this.settings.use_account;
                    this.settings.save();
                    this.restart_service();
                    cx.notify();
                }),
                cx,
            ),
        ]);

        self.scroll_page(
            "settings-scroll",
            vec![
                ui::section_header("设备与隐私", []),
                ui::card("card-identity", p, identity_card_items),
                ui::section_gap(),
                ui::section_header("文件传输", []),
                ui::card(
                    "card-transfer",
                    p,
                    [
                        field_label("接收目录", "手机发来的文件会自动保存到这里。"),
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(8.))
                            .child(div().flex_1().min_w(px(0.)).child(ui::text_field(
                                &self.settings.inbox_dir().to_string_lossy(),
                                p,
                            )))
                            // Fit, not Grow: a secondary action should not take half
                            // the row away from the path it acts on.
                            .child(ui::button(
                                "inbox-pick",
                                "更改…",
                                ui::ButtonVariant::Standard,
                                p,
                                pick_inbox,
                            ))
                            .into_any_element(),
                        div()
                            .flex()
                            .flex_row()
                            .justify_between().flex_wrap()
                            .child(ui::hyperlink_button("settings-lan".into(),Some(ui::Icon::Settings),"配置接收防火墙",true,p,configure_lan))
                            .child(ui::hyperlink_button(
                                SharedString::from("settings-open-inbox"),
                                Some(ui::Icon::FolderOpen),
                                "打开接收目录",
                                true,
                                p,
                                open_inbox,
                            ))
                            .into_any_element(),
                        ui::divider(p),
                        self.switch_row(
                            "drop-shelf",
                            (
                                "全局拖拽快传小窗",
                                "从资源管理器拖动文件或文件夹时，在右下角显示置顶快传窗口",
                            ),
                            self.settings.drop_shelf_enabled,
                            p,
                            cx.listener(|this, _, _window, cx| {
                                this.settings.drop_shelf_enabled =
                                    !this.settings.drop_shelf_enabled;
                                this.settings.save();
                                crate::tray::set_drop_shelf_enabled(
                                    this.settings.drop_shelf_enabled,
                                );
                                cx.notify();
                            }),
                            cx,
                        ),
                    ],
                ),
                ui::section_gap(),
                ui::section_header("妙享桌面与安全", []),
                ui::card(
                    "card-mirror-prefs",
                    p,
                    [
                        self.switch_row(
                            "windows-hello-unlock",
                            (
                                "跨端 Windows Hello 解锁",
                                "手机锁屏开启投屏时，使用本机 Windows Hello 与独立 RSA-2048 密钥远程解锁",
                            ),
                            self.settings.windows_hello_unlock,
                            p,
                            cx.listener(|this, _, _window, cx| {
                                this.settings.windows_hello_unlock =
                                    !this.settings.windows_hello_unlock;
                                this.windows_hello_enabled.store(this.settings.windows_hello_unlock, Ordering::Relaxed);
                                this.settings.save();
                                let pub_hex = this.settings.windows_hello_unlock.then(|| {
                                    crate::trust::load_public_key_hex(
                                        &crate::trust::default_key_path(),
                                    )
                                }).flatten();
                                let avail = this.settings.windows_hello_unlock
                                    && crate::trust::is_windows_hello_available();
                                let _ = this.service.update_trust_capability(pub_hex, avail);
                                cx.notify();
                            }),
                            cx,
                        ),
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(8.))
                            .child(caption(
                                if crate::trust::load_public_key_hex(
                                    &crate::trust::default_key_path(),
                                )
                                .is_some()
                                {
                                    "本机已生成跨端解锁密钥"
                                } else {
                                    "尚未绑定，首次锁屏投屏时将自动生成"
                                },
                                p.text_secondary,
                            ))
                            .child(ui::hyperlink_button(
                                SharedString::from("reset-trust-key"),
                                None,
                                "重置绑定",
                                true,
                                p,
                                cx.listener(|this, _, _window, cx| {
                                    crate::trust::reset_key(&crate::trust::default_key_path());
                                    let _ = this.service.update_trust_capability(None, false);
                                    this.push_log(LogEntry::info("已重置跨端解锁密钥绑定"));
                                    cx.notify();
                                }),
                            ))
                            .into_any_element(),
                        ui::divider(p),
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(8.))
                            .child(field_label(
                                "妙享桌面滚轮速度",
                                "每格滚轮移动 1–1024 像素，默认 96。此设置不影响触控板。",
                            ))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(8.))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(0.))
                                            .child(self.mirror_wheel_input.clone()),
                                    )
                                    .child(ui::button(
                                        "save-mirror-wheel",
                                        "保存",
                                        ui::ButtonVariant::Standard,
                                        p,
                                        cx.listener(|this, _, _window, cx| {
                                            let raw =
                                                this.mirror_wheel_input.read(cx).text().to_owned();
                                            this.apply_mirror_wheel_input(raw, cx);
                                        }),
                                    )),
                            )
                            .into_any_element(),
                        ui::divider(p),
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(8.))
                            .child(field_label(
                                "妙享桌面默认音量",
                                &format!(
                                    "仅调节电脑音量，不改变手机音量（0–100，默认 {}）",
                                    mirror_volume_percent(crate::settings::DEFAULT_MIRROR_VOLUME)
                                ),
                            ))
                            .child(
                                div()
                                    .flex()
                                    .flex_row()
                                    .items_center()
                                    .gap(px(8.))
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w(px(0.))
                                            .child(self.mirror_volume_input.clone()),
                                    )
                                    .child(ui::button(
                                        "save-mirror-volume",
                                        "保存",
                                        ui::ButtonVariant::Standard,
                                        p,
                                        cx.listener(|this, _, _window, cx| {
                                            let raw =
                                                this.mirror_volume_input.read(cx).text().to_owned();
                                            this.apply_mirror_volume_input(raw, cx);
                                        }),
                                    )),
                            )
                            .into_any_element(),
                        ui::divider(p),
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(8.))
                            .child(ui::label_pair(
                                "独立应用显示密度",
                                "打开手机独立应用窗口时的默认虚拟分辨率档位",
                                p,
                            ))
                            .child(ui::button(
                                "mirror-default-scale",
                                match self.current_app_display_scale() {
                                    AppDisplayScale::Native => "省电 2×",
                                    AppDisplayScale::Tablet => "均衡 3×",
                                    AppDisplayScale::Compact => "高清 3.6×",
                                    AppDisplayScale::HighRes => "超紧凑 4×",
                                },
                                ui::ButtonVariant::Standard,
                                p,
                                cx.listener(|this, _, _window, cx| {
                                    let next = match this.current_app_display_scale() {
                                        AppDisplayScale::Native => AppDisplayScale::Tablet,
                                        AppDisplayScale::Tablet => AppDisplayScale::Compact,
                                        AppDisplayScale::Compact => AppDisplayScale::HighRes,
                                        AppDisplayScale::HighRes => AppDisplayScale::Native,
                                    };
                                    this.set_app_display_scale(next, cx);
                                }),
                            ))
                            .into_any_element(),
                    ],
                ),
                ui::section_gap(),
                ui::section_header("通用与关于", []),
                ui::card(
                    "card-service",
                    p,
                    [
                        self.switch_row(
                            "launch-at-login",
                            (
                                "登录时自动启动",
                                "将 MiConnectLite 添加到当前用户的 Windows 启动项，登录后在后台运行",
                            ),
                            self.settings.launch_at_login,
                            p,
                            toggle_launch,
                            cx,
                        ),
                        ui::divider(p),
                        self.switch_row(
                            "autostart",
                            (
                                "启动时自动开启接收服务",
                                "MiConnectLite 启动后立即广播并接收，不必再点「启动」",
                            ),
                            self.settings.autostart_service,
                            p,
                            cx.listener(|this, _, _window, cx| {
                                this.settings.autostart_service = !this.settings.autostart_service;
                                this.settings.save();
                                cx.notify();
                            }),
                            cx,
                        ),
                        ui::divider(p),
                        self.switch_row(
                            "hide-panel-on-blur",
                            (
                                "点击主面板外自动收起",
                                "关闭此选项后，切换窗口时主面板会保持显示",
                            ),
                            self.settings.hide_panel_on_blur,
                            p,
                            cx.listener(|this, _, _window, cx| {
                                this.settings.hide_panel_on_blur =
                                    !this.settings.hide_panel_on_blur;
                                this.auto_close_at = None;
                                this.settings.save();
                                cx.notify();
                            }),
                            cx,
                        ),
                        ui::divider(p),
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .w_full()
                            .gap(px(8.))
                            .child(
                                ui::text(ui::CAPTION)
                                    .debug_selector(|| "settings-log-path".into())
                                    .flex_1()
                                    .min_w(px(0.))
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis_middle()
                                    .text_color(argb(p.text_secondary))
                                    .child(crate::logger::log_path().to_string_lossy().into_owned()),
                            )
                            .child(div().flex_none().child(ui::hyperlink_button(
                                SharedString::from("settings-open-log"),
                                Some(ui::Icon::DocumentText),
                                "打开日志文件",
                                true,
                                p,
                                cx.listener(|_, _, _, _| {
                                    let path = crate::logger::ensure_exists();
                                    let parent = path
                                        .parent()
                                        .map_or_else(std::env::temp_dir, std::path::Path::to_path_buf);
                                    crate::tray::reveal_in_explorer(&path, &parent);
                                }),
                            )))
                            .into_any_element(),
                    ],
                ),
                {
                    let (update_text, update_colour) = match &self.update_state {
                        UpdateState::Idle => {
                            ("自动检查 rmmmhhh 发布的最新正式版".to_owned(), p.text_secondary)
                        }
                        UpdateState::Checking => ("正在检查更新…".to_owned(), p.text_secondary),
                        UpdateState::UpToDate(tag) => {
                            (format!("已是最新版本（{tag}）"), p.text_secondary)
                        }
                        UpdateState::Available { version, .. } => {
                            (format!("发现新版本 {version}"), p.accent_text)
                        }
                        UpdateState::Failed(error) => {
                            (format!("检查更新失败：{error}"), p.critical)
                        }
                    };
                    let mut about: Vec<gpui::AnyElement> = vec![
                        div()
                            .flex()
                            .flex_row()
                            .items_center()
                            .gap(px(12.))
                            .child(ui::brand_logo("about-logo", 40.0))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w(px(0.))
                                    .flex()
                                    .flex_col()
                                    .gap(px(2.))
                                    .child(ui::text(ui::BODY_STRONG).text_color(argb(p.text)).child("MiConnectLite-rm"))
                                    .child(caption(
                                        &format!(
                                            "版本 {} · Windows 多设备版（非官方）",
                                            env!("CARGO_PKG_VERSION")
                                        ),
                                        p.text_secondary,
                                    )),
                            )
                            .child(ui::hyperlink_button(
                                SharedString::from("about-repo"),
                                None,
                                "项目主页",
                                true,
                                p,
                                open_repo,
                            ))
                            .into_any_element(),
                    ];
                    about.push(
                        div()
                            .h(px(1.))
                            .w_full()
                            .bg(argb(p.divider))
                            .into_any_element(),
                    );
                    let mut actions =
                        div()
                            .flex()
                            .flex_row()
                            .flex_wrap()
                            .items_center()
                            .gap(px(8.))
                            .child(ui::button(
                                "check-updates",
                                if matches!(self.update_state, UpdateState::Checking) {
                                    "检查中…"
                                } else {
                                    "检查更新"
                                },
                                ui::ButtonVariant::Standard,
                                p,
                                check_update,
                            ));
                    if matches!(self.update_state, UpdateState::Available { .. }) {
                        actions = actions.child(ui::hyperlink_button(
                            SharedString::from("open-update"),
                            Some(ui::Icon::ArrowDownload),
                            "打开下载页",
                            true,
                            p,
                            open_release,
                        ));
                    }
                    actions = actions
                        .child(ui::hyperlink_button(
                            SharedString::from("about-changelog"),
                            None,
                            "更新说明",
                            true,
                            p,
                            cx.listener(|_, _, _, _| {
                                if env!("CARGO_PKG_VERSION").contains('-') {
                                    if let Ok(exe)=std::env::current_exe() && let Some(dir)=exe.parent() {
                                        let notes=dir.join("使用说明.txt");
                                        if notes.is_file() {
                                            Self::open_external(&notes.to_string_lossy());
                                            return;
                                        }
                                    }
                                    Self::open_external("https://github.com/rmmmhhh/mi-connect-lite-rm/releases");
                                } else {
                                    Self::open_external(concat!("https://github.com/rmmmhhh/mi-connect-lite-rm/releases/tag/",env!("CARGO_PKG_VERSION")));
                                }
                            }),
                        ))
                        .child(ui::hyperlink_button(
                            SharedString::from("about-upstream"),
                            None,
                            "原作者 · CakeAL",
                            true,
                            p,
                            cx.listener(|_, _, _, _| {
                                Self::open_external("https://github.com/CakeAL/mi-connect-lite");
                            }),
                        ));
                    about.push(actions.into_any_element());
                    about.push(caption(&update_text, update_colour));
                    ui::card("card-about", p, about)
                },
            ],
            None,
            p,
            cx,
        )
    }

    /// The persistent scroll handle for a page.
    fn scroll_handle(&self, key: &'static str) -> gpui::ScrollHandle {
        self.scroll_handles
            .borrow_mut()
            .entry(key)
            .or_default()
            .clone()
    }

    /// Builds a scrolling page with its Win11 overlay scrollbar.
    ///
    /// The scrollbar's interactions live here because they need the view's
    /// state and a repaint: paging, thumb dragging (offset follows the
    /// pointer), and the hover flag that widens the thumb.
    fn scroll_page(
        &self,
        key: &'static str,
        children: Vec<gpui::AnyElement>,
        footer: Option<gpui::AnyElement>,
        p: &ui::Palette,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let handle = self.scroll_handle(key);
        let show = self.hover_flag_by(&format!("scrollbar-show-{key}"));
        let expanded = self.hover_flag_by(&format!("scrollbar-expand-{key}"));

        // Win11 auto-hide: hovering the column shows the bar immediately,
        // expands the thumb after 400ms, and schedules the collapse/fade.
        let hover = cx.listener(move |this, hovered: &bool, _window, cx| {
            this.scrollbar_hover(key, *hovered, cx);
        });
        let track_press = {
            let handle = handle.clone();
            cx.listener(move |this, event: &gpui::MouseDownEvent, _window, cx| {
                // Page up when the click is above the thumb, down below it.
                let Some(metrics) = ui::scrollbar_metrics(&handle) else {
                    return;
                };
                let local_y = f32::from(event.position.y) - f32::from(handle.bounds().origin.y);
                let offset = f32::from(handle.offset().y);
                let step = (metrics.viewport_h * 0.9).min(metrics.max);
                let target = if local_y < metrics.thumb_top {
                    offset + step
                } else if local_y > metrics.thumb_top + metrics.thumb_h {
                    offset - step
                } else {
                    return;
                };
                let target = target.clamp(-metrics.max, 0.0);
                if (target - offset).abs() > 0.5 {
                    handle.set_offset(gpui::point(px(0.), px(target)));
                    this.scroll_drag = None;
                    cx.notify();
                }
            })
        };
        let thumb_press = {
            let handle = handle.clone();
            cx.listener(move |this, event: &gpui::MouseDownEvent, _window, cx| {
                // Do not also page: the press belongs to the thumb.
                cx.stop_propagation();
                this.scroll_drag = Some(ScrollDrag {
                    key,
                    pointer_y: f32::from(event.position.y),
                    offset_y: f32::from(handle.offset().y),
                });
            })
        };
        let drag_move = {
            let handle = handle.clone();
            cx.listener(move |this, event: &gpui::MouseMoveEvent, _window, cx| {
                let Some(drag) = this.scroll_drag.filter(|drag| drag.key == key) else {
                    return;
                };
                let Some(metrics) = ui::scrollbar_metrics(&handle) else {
                    return;
                };
                // The thumb follows the pointer one-to-one: a pointer delta of
                // dy moves the thumb by dy, which is a scroll delta of
                // dy * max / travel.
                let travel = (metrics.viewport_h - metrics.thumb_h).max(1.0);
                let dy = f32::from(event.position.y) - drag.pointer_y;
                let target = (drag.offset_y - dy * metrics.max / travel).clamp(-metrics.max, 0.0);
                handle.set_offset(gpui::point(px(0.), px(target)));
                cx.notify();
            })
        };
        let drag_end = cx.listener(|this, _event: &gpui::MouseUpEvent, _window, _cx| {
            this.scroll_drag = None;
        });
        let drag_end_out = cx.listener(|this, _event: &gpui::MouseUpEvent, _window, _cx| {
            this.scroll_drag = None;
        });

        ui::scroll_page(ui::ScrollPage {
            key,
            handle,
            show,
            expanded,
            handlers: ui::ScrollbarHandlers {
                hover: Box::new(hover),
                track_press: Box::new(track_press),
                thumb_press: Box::new(thumb_press),
                drag_move: Box::new(drag_move),
                drag_end: Box::new(drag_end),
                drag_end_out: Box::new(drag_end_out),
            },
            children,
            footer,
            p,
        })
    }

    /// The pointer entered or left a page's scrollbar column.
    ///
    /// Win11 keeps the bar visible while the column is hovered, widens the
    /// thumb after 400ms of hover, shrinks it 500ms after the pointer leaves,
    /// and fades the bar out 2s after the last activity. The delays are
    /// executor timers (not wall-clock deadlines) so the test clock can drive
    /// them; every timer checks the generation it was scheduled under, so a
    /// newer hover or scroll supersedes an older timer.
    fn scrollbar_hover(&mut self, key: &'static str, hovered: bool, cx: &mut Context<Self>) {
        let (hover_gen, activity_gen) = {
            let mut bars = self.scrollbars.borrow_mut();
            let state = bars.entry(key).or_default();
            state.hovered = hovered;
            state.hover_gen += 1;
            state.activity_gen += 1;
            (state.hover_gen, state.activity_gen)
        };
        let show = self.hover_flag_by(&format!("scrollbar-show-{key}"));
        if hovered {
            // Entering the column shows the bar at once (opacity change is a
            // quick 83ms fade) and arms the 400ms widen.
            show.set(true);
            cx.notify();
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(ui::SCROLLBAR_EXPAND_DELAY_MS))
                    .await;
                let _ = this.update(cx, |view, cx| {
                    let still = view
                        .scrollbars
                        .borrow()
                        .get(key)
                        .is_some_and(|state| state.hovered && state.hover_gen == hover_gen);
                    if still {
                        let expand = view.hover_flag_by(&format!("scrollbar-expand-{key}"));
                        if !expand.get() {
                            expand.set(true);
                            cx.notify();
                        }
                    }
                });
            })
            .detach();
        } else {
            // Leaving: shrink after 500ms, fade out after 2s unless the page
            // scrolls again first (tick_scrollbars restarts both).
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(ui::SCROLLBAR_COLLAPSE_DELAY_MS))
                    .await;
                let _ = this.update(cx, |view, cx| {
                    let still = view
                        .scrollbars
                        .borrow()
                        .get(key)
                        .is_some_and(|state| !state.hovered && state.hover_gen == hover_gen);
                    if still {
                        let expand = view.hover_flag_by(&format!("scrollbar-expand-{key}"));
                        if expand.get() {
                            expand.set(false);
                            cx.notify();
                        }
                    }
                });
            })
            .detach();
            cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(ui::SCROLLBAR_HIDE_DELAY_MS))
                    .await;
                let _ = this.update(cx, |view, cx| {
                    let idle =
                        view.scrollbars.borrow().get(key).is_some_and(|state| {
                            !state.hovered && state.activity_gen == activity_gen
                        });
                    if idle {
                        let show = view.hover_flag_by(&format!("scrollbar-show-{key}"));
                        if show.get() {
                            show.set(false);
                            cx.notify();
                        }
                    }
                });
            })
            .detach();
        }
    }

    /// Notices wheel / drag / page scrolling on every page and keeps the
    /// Win11 scrollbar auto-hide honest: scrolling shows the bar and restarts
    /// its 2s fade-out timer. Returns whether a flag changed.
    fn tick_scrollbars(&mut self, cx: &mut Context<Self>) -> bool {
        let keys: Vec<&'static str> = self.scroll_handles.borrow().keys().copied().collect();
        let mut changed = false;
        for key in keys {
            let offset = f32::from(self.scroll_handle(key).offset().y);
            let moved = {
                let mut last = self.scroll_last_offset.borrow_mut();
                // The first look at a page only records its offset; treating
                // it as movement lit the scrollbar for 2s on every fresh page.
                let moved = last.get(key).is_some_and(|prev| *prev != offset);
                last.insert(key, offset);
                moved
            };
            if !moved {
                continue;
            }
            let (activity_gen, hovered) = {
                let mut bars = self.scrollbars.borrow_mut();
                let state = bars.entry(key).or_default();
                state.activity_gen += 1;
                (state.activity_gen, state.hovered)
            };
            let show = self.hover_flag_by(&format!("scrollbar-show-{key}"));
            if !show.get() {
                show.set(true);
                changed = true;
            }
            if !hovered {
                // Restart the 2s fade-out; a hover or another scroll bumps
                // activity_gen and supersedes this timer.
                cx.spawn(async move |this, cx| {
                    cx.background_executor()
                        .timer(Duration::from_millis(ui::SCROLLBAR_HIDE_DELAY_MS))
                        .await;
                    let _ = this.update(cx, |view, cx| {
                        let idle = view.scrollbars.borrow().get(key).is_some_and(|state| {
                            !state.hovered && state.activity_gen == activity_gen
                        });
                        if idle {
                            let show = view.hover_flag_by(&format!("scrollbar-show-{key}"));
                            if show.get() {
                                show.set(false);
                                cx.notify();
                            }
                        }
                    });
                })
                .detach();
            }
        }
        changed
    }

    /// A Win11 toggle row whose knob, fill and transitions follow the
    /// `ToggleSwitch` storyboards; the previous frame's state is remembered so
    /// a first frame paints statically and every change animates from it.
    fn switch_row(
        &self,
        id: &'static str,
        (title, subtitle): (&str, &str),
        on: bool,
        p: &ui::Palette,
        on_toggle: impl Fn(&gpui::ClickEvent, &mut gpui::Window, &mut gpui::App) + 'static,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let hover = self.hover_flag_by(&format!("switch-hover-{id}"));
        let pressed = self.hover_flag_by(&format!("switch-pressed-{id}"));
        let visual = ui::SwitchVisual {
            on,
            hovered: hover.get(),
            pressed: pressed.get(),
        };
        let hover_listener = {
            let hover = hover.clone();
            cx.listener(move |_, hovered: &bool, _window, cx| {
                if hover.get() != *hovered {
                    hover.set(*hovered);
                    cx.notify();
                }
            })
        };
        let press = {
            let pressed = pressed.clone();
            cx.listener(move |_, _event: &gpui::MouseDownEvent, _window, cx| {
                if !pressed.get() {
                    pressed.set(true);
                    cx.notify();
                }
            })
        };
        let release = {
            let pressed = pressed.clone();
            cx.listener(move |_, _event: &gpui::MouseUpEvent, _window, cx| {
                if pressed.get() {
                    pressed.set(false);
                    cx.notify();
                }
            })
        };
        let release_out = {
            let pressed = pressed.clone();
            cx.listener(move |_, _event: &gpui::MouseUpEvent, _window, cx| {
                if pressed.get() {
                    pressed.set(false);
                    cx.notify();
                }
            })
        };
        ui::switch_row(
            id,
            title,
            subtitle,
            visual,
            p,
            ui::SwitchHandlers {
                click: Box::new(on_toggle),
                hover: Box::new(hover_listener),
                press: Box::new(press),
                release: Box::new(release),
                release_out: Box::new(release_out),
            },
        )
    }

    /// The log as a Win11 flyout: a centred floating card above the status
    /// bar, a little narrower than the panel, with a two-layer shadow. It
    /// floats over the page instead of shrinking it; clicking outside
    /// dismisses it (light dismiss, except over the status bar, whose 日志
    /// item is the toggle) while clicks inside the card do nothing.
    fn render_log_tooltip(&self, p: &ui::Palette, cx: &mut Context<Self>) -> gpui::AnyElement {
        let rows: Vec<_> = self
            .log
            .iter()
            .rev()
            .take(LOG_ROWS)
            .map(|entry| ui::log_row(entry.level, &entry.message, p))
            .collect();
        // Win11 flyout elevation: a soft ambient shadow under a tight key
        // shadow; deepens in dark theme where the surface needs the lift.
        let dark = matches!(
            self.appearance,
            gpui::WindowAppearance::Dark | gpui::WindowAppearance::VibrantDark
        );
        let (ambient, key) = if dark { (0.48, 0.30) } else { (0.14, 0.10) };
        let shadow = |alpha: f32, blur: f32, y: f32| gpui::BoxShadow {
            color: gpui::hsla(0., 0., 0., alpha),
            offset: gpui::point(px(0.), px(y)),
            blur_radius: px(blur),
            spread_radius: px(0.),
            inset: false,
        };
        div()
            .id("log-tooltip")
            .debug_selector(|| "log-tooltip".into())
            .absolute()
            .left(px(LOG_MARGIN))
            .bottom(px(ui::STATUS_BAR_H + LOG_GAP))
            .w(px(ui::PANEL_W - 2.0 * LOG_MARGIN))
            .max_h(px(LOG_MAX_H))
            .rounded(px(8.))
            .bg(argb(p.bg_tertiary))
            .border_1()
            .border_color(argb(p.card_stroke))
            .shadow(vec![shadow(ambient, 16., 8.), shadow(key, 2., 0.)])
            .overflow_hidden()
            .px(px(12.))
            .py(px(8.))
            .flex()
            .flex_col()
            .gap(px(4.))
            .on_mouse_down_out(
                cx.listener(|this, event: &gpui::MouseDownEvent, window, cx| {
                    // The status bar is the toggle: closing here first would make
                    // the click on 日志 re-open the card.
                    if this.log_open
                        && f32::from(event.position.y)
                            < f32::from(window.bounds().size.height) - ui::STATUS_BAR_H
                    {
                        this.log_open = false;
                        cx.notify();
                    }
                }),
            )
            .child(
                div()
                    .w_full()
                    .flex()
                    .flex_row()
                    .items_center()
                    .justify_between()
                    .pb(px(4.))
                    .border_b_1()
                    .border_color(argb(p.divider))
                    .child(
                        div()
                            .text_size(px(ui::CAPTION.size))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(argb(p.text_secondary))
                            .child("运行日志"),
                    )
                    .child(ui::hyperlink_button(
                        SharedString::from("log-flyout-open-file"),
                        Some(ui::Icon::FolderOpen),
                        "定位日志文件",
                        true,
                        p,
                        cx.listener(|_, _, _, _| {
                            let path = crate::logger::ensure_exists();
                            let parent = path
                                .parent()
                                .map_or_else(std::env::temp_dir, std::path::Path::to_path_buf);
                            crate::tray::reveal_in_explorer(&path, &parent);
                        }),
                    )),
            )
            .children(rows)
            .with_animation(
                ("log-tooltip", self.log_epoch),
                Animation::new(Duration::from_millis(160)).with_easing(ui::ease_motion),
                |el, delta| {
                    el.opacity(delta)
                        .bottom(px(ui::STATUS_BAR_H + LOG_GAP + 6. * (1. - delta)))
                },
            )
            .into_any_element()
    }
}

impl Render for RootView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = ui::palette(self.appearance);

        if self.demo && self.explorer_batch.is_some() {
            let size = recipient::ideal_size();
            if _window.bounds().size != size {
                _window.resize(size);
            }
            return self.recipient_content(cx.entity(), p);
        }

        // Keep the panel at its design size: Aero Snap (dragging the titlebar
        // to a screen edge) can leave the window stretched, and Win32-side
        // SetWindowPos does not always make gpui re-lay out the content.
        let height = f32::from(_window.bounds().size.height).clamp(ui::PANEL_MIN_H, ui::PANEL_H);
        let design = gpui::size(px(ui::PANEL_W), px(height));
        if _window.bounds().size != design {
            _window.resize(design);
        }

        if let LoginView::Waiting { matrix, tips } = &self.login {
            let matrix = matrix.clone();
            let tips = tips.clone();
            return self.render_login(p, &matrix, &tips, cx);
        }

        let on_select = cx.listener(|this, index: &u8, _window, cx| {
            let next = Tab::from_index(*index);
            this.switch_tab(next);
            cx.notify();
        });
        let dismiss_banner = cx.listener(|this, _, _window, cx| {
            this.banner = None;
            cx.notify();
        });
        let toggle_log = cx.listener(|this, _, _window, cx| {
            this.log_open = !this.log_open;
            this.log_epoch = this.log_epoch.wrapping_add(1);
            cx.notify();
        });
        let quit = cx.listener(|this, _, _window, cx| {
            // The status bar's power button must also ask GPUI's message loop
            // to exit. Raising the close-intercept flag alone generates no
            // close message, so it left the resident app running in the tray.
            this.log.push(LogEntry::info("正在退出…"));
            crate::request_quit(cx);
        });

        let page = div()
            .debug_selector({
                let tab = self.tab;
                // Keyed by tab so a test can tell "this page was drawn" from a
                // selector left over from an earlier frame.
                move || format!("page-{tab:?}")
            })
            .flex_1()
            .min_h(px(0.))
            .flex()
            .flex_col()
            .child(match self.tab {
                Tab::Share => self.render_share(p, cx),
                Tab::Clipboard => self.render_clipboard(p, cx),
                Tab::Notifications => self.render_notifications(p, cx),
                Tab::Account => self.render_account(p, cx),
                Tab::Settings => self.render_settings(p, cx),
            });
        // Keep the destination legible even on the first frame of rapid switching.
        let content: gpui::AnyElement = if self.tab_epoch == 0 {
            page.into_any_element()
        } else {
            page.with_animation(
                ("page", self.tab_epoch),
                Animation::new(Duration::from_millis(200)).with_easing(ui::ease_motion),
                |el, t| el.opacity(0.65 + 0.35 * t),
            )
            .into_any_element()
        };

        let banner = self.banner.as_ref().map(|banner| {
            let action = banner.action.as_ref().map(|(label, target)| {
                let target = target.clone();
                let handler = Box::new(cx.listener(move |_, _, _, _| {
                    if target == crate::mirror::decoder::HEVC_EXTENSION_STORE_URL {
                        crate::mirror::decoder::open_hevc_extension_store();
                    } else {
                        Self::open_external(&target);
                    }
                })) as ui::ClickHandler;
                (label.as_str(), handler)
            });
            div()
                .px(px(ui::PAGE_PAD))
                .pt(px(4.))
                .pb(px(4.))
                .child(ui::info_bar(
                    banner.severity,
                    banner.title.as_deref(),
                    &banner.message,
                    action,
                    p,
                    dismiss_banner,
                ))
        });

        // The log tooltip floats over the panel as a Win11 flyout: an absolute
        // card above the status bar, so the page keeps its height instead of
        // being pushed up by a drawer.
        let log_overlay: Vec<gpui::AnyElement> = if self.log_open {
            vec![self.render_log_tooltip(p, cx)]
        } else {
            Vec::new()
        };

        div()
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(argb(p.bg))
            .text_color(argb(p.text))
            .child(self.render_titlebar(p, cx))
            .child(div().h(px(1.)).w_full().flex_shrink_0().bg(argb(p.divider)))
            .child(
                div()
                    .bg(argb(p.layer))
                    .flex_shrink_0()
                    .px(px(ui::PAGE_PAD))
                    .py(px(ui::HEADER_PAD))
                    .child(self.render_header(p, cx)),
            )
            .child(div().h(px(1.)).w_full().flex_shrink_0().bg(argb(p.divider)))
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.))
                    .flex()
                    .child(ui::navigation(
                        self.tab.index(),
                        p,
                        move |index, window, cx| on_select(&index, window, cx),
                    ))
                    .child(
                        div()
                            .flex_1()
                            .min_w(px(0.))
                            .flex()
                            .flex_col()
                            .overflow_hidden()
                            .children(self.device_switcher(p, cx))
                            .children(banner)
                            .child(self.reveal_content(content)),
                    ),
            )
            .child(ui::status_bar(
                env!("CARGO_PKG_VERSION"),
                self.log_open,
                p,
                toggle_log,
                quit,
            ))
            .children(log_overlay)
            .into_any_element()
    }
}

impl RootView {
    /// Keep the window background and titlebar stationary. Windows may show
    /// the last frame before GPUI redraws, so only slide inside a clipped slot.
    fn reveal_content(&self, content: impl IntoElement) -> gpui::Div {
        let revealed = self.revealed;
        let visible = revealed && !self.closing;
        let mut slide = ui::spring(
            if visible { 1. } else { 0. },
            if visible { 26. } else { 34. },
            0.005,
        )
        .from(0.);
        if !revealed {
            slide = slide.playback(gpui::SpringPlayback::Completed);
        }
        div().flex_1().min_h(px(0.)).overflow_hidden().child(
            div()
                .relative()
                .size_full()
                .flex()
                .flex_col()
                .child(content)
                .with_spring("panel-position", slide, move |el, t| {
                    if revealed {
                        el.top(px((1. - t) * PANEL_SLIDE))
                    } else {
                        el
                    }
                }),
        )
    }
}

/// Serialises every headless test in the binary: gpui's test platform, the
/// tray request flags and the environment are process-wide, so two panels at
/// once once had one test's show request consumed by another's poller.
#[cfg(all(test, feature = "headless-tests"))]
pub(crate) fn headless_serial() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Headless layout tests: the real `RootView`, drawn through gpui's test
/// platform with no window ever shown.
///
/// These exist because "it compiles" has twice shipped an invisible panel
/// (transparent text, a blank logo). The test text system approximates glyph
/// widths, so the assertions are about the fixed geometry WinUI prescribes —
/// bar heights, paddings, where each control lands — and about hit-testing: a
/// simulated click on a tab header must select that tab.
#[cfg(all(test, feature = "headless-tests"))]
mod headless {
    use super::*;
    use gpui::{Bounds, Entity, Modifiers, Pixels, VisualTestContext, size};

    /// The drawn panel with a handle on its view.
    struct Panel {
        view: Entity<RootView>,
        cx: &'static mut VisualTestContext,
        /// Held for the panel's life: the tray request flags, the service
        /// seam and the environment are process-wide, so panels must not
        /// overlap (one test's show request was once consumed by another
        /// test's poller, which then played the open animation mid-assertion).
        _serial: std::sync::MutexGuard<'static, ()>,
    }

    fn serial() -> std::sync::MutexGuard<'static, ()> {
        super::headless_serial()
    }

    impl Panel {
        /// Opens the panel at its design size in the given theme, receiver off.
        fn new(appearance: gpui::WindowAppearance) -> Self {
            let _serial = serial();
            SERVICE_ENABLED.store(false, Ordering::SeqCst);
            // Toggles persist their state; keep that away from the user's real
            // settings.json for the whole test process.
            static ISOLATE_APPDATA: std::sync::Once = std::sync::Once::new();
            ISOLATE_APPDATA.call_once(|| {
                let dir = std::env::temp_dir()
                    .join("mcl-headless-tests")
                    .join("Roaming");
                let log_dir = std::env::temp_dir().join("mcl-headless-tests").join("Logs");
                let _ = std::fs::create_dir_all(&dir);
                let _ = std::fs::create_dir_all(&log_dir);
                // Every read of the environment in this process happens after
                // this point, on threads spawned later, so no reader races.
                unsafe {
                    std::env::set_var("APPDATA", dir);
                    std::env::set_var("MCL_LOG_DIR", log_dir);
                }
            });
            let mut cx = gpui::TestAppContext::single();
            let (view, _) = cx.add_window_view(|window, cx| {
                RootView::build(appearance, Settings::default(), window, cx)
            });
            let handle = cx.update(|app| {
                app.windows()
                    .into_iter()
                    .next()
                    .expect("the panel window is open")
            });
            let mut panel = Self {
                view,
                cx: VisualTestContext::from_window(handle, &cx).into_mut(),
                _serial,
            };
            // The test window opens at the test display's size; shrink it to the
            // panel's design size so the frame is laid out like the real one.
            panel
                .cx
                .simulate_resize(size(px(ui::PANEL_W), px(ui::PANEL_H)));
            panel.draw();
            panel
        }

        fn draw(&mut self) {
            // Two frame hand-offs. The first populates the ScrollHandle state
            // during layout; the scrollbar reads it back while rendering the
            // next frame. gpui's test platform does not run its animation-frame
            // callbacks on its own, so deliver them explicitly before drawing.
            for _ in 0..2 {
                self.cx.update(|window, cx| {
                    window.simulate_next_frame(cx);
                    window.refresh();
                    let _clear = window.draw(cx);
                });
                self.cx.run_until_parked();
            }
        }

        /// Mutates the view, then redraws.
        fn with(&mut self, f: impl FnOnce(&mut RootView, &mut Context<RootView>)) {
            let view = self.view.clone();
            self.cx.update(|_, app| {
                view.update(app, |view, cx| {
                    f(view, cx);
                    cx.notify();
                })
            });
            self.draw();
        }

        fn read<R>(&mut self, f: impl FnOnce(&RootView) -> R) -> R {
            let view = self.view.clone();
            self.cx.read(|app| f(view.read(app)))
        }

        /// Bounds of the element carrying the debug selector, or `None`.
        fn find(&mut self, selector: &'static str) -> Option<Bounds<Pixels>> {
            self.cx.debug_bounds(selector)
        }

        fn bounds(&mut self, selector: &'static str) -> Bounds<Pixels> {
            self.find(selector)
                .unwrap_or_else(|| panic!("no element with selector {selector}"))
        }

        /// Clicks the centre of the element with the given selector.
        fn click(&mut self, selector: &'static str) {
            let centre = self.bounds(selector).center();
            self.cx.simulate_mouse_move(centre, None, Modifiers::none());
            self.cx.simulate_click(centre, Modifiers::none());
            self.draw();
        }

        fn click_notification_setting(&mut self, key: &'static str) {
            let page = self.bounds(page_selector(Tab::Notifications));
            let delta = f32::from(page.center().y - self.bounds(key).center().y);
            self.with(|view, _| {
                let handle = view.scroll_handle("notifications-scroll");
                handle.set_offset(gpui::point(px(0.), handle.offset().y + px(delta)));
            });
            let button = self.bounds(key);
            assert!(
                top(button) >= top(page) && bottom(button) <= bottom(page),
                "{key} {button:?} outside {page:?}"
            );
            self.click(key);
        }

        /// Scrolls the element under `selector` by `lines` (negative = down).
        fn scroll(&mut self, selector: &'static str, lines: f32) {
            let centre = self.bounds(selector).center();
            self.cx.simulate_event(gpui::ScrollEvent {
                position: centre,
                delta: gpui::ScrollDelta::Lines(gpui::point(0.0, lines)),
                modifiers: Modifiers::none(),
                touch_phase: gpui::TouchPhase::Moved,
                source: gpui::ScrollSource::Pointer,
            });
            self.draw();
        }

        /// Switches to a tab by clicking its header, as a user would.
        fn open_tab(&mut self, tab: Tab) {
            self.click(match tab {
                Tab::Share => "seg-0",
                Tab::Clipboard => "seg-1",
                Tab::Notifications => "seg-2",
                Tab::Account => "seg-3",
                Tab::Settings => "seg-4",
            });
            assert_eq!(self.read(RootView::current_tab), tab);
            // Positive check only: the selector map is never pruned between
            // frames, so an absent element can only be inferred from geometry.
            assert!(
                self.find(page_selector(tab)).is_some(),
                "the {tab:?} page was not drawn"
            );
        }
    }

    /// Selector of the content area while `tab` is showing.
    fn page_selector(tab: Tab) -> &'static str {
        Box::leak(format!("page-{tab:?}").into_boxed_str())
    }

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 0.6
    }

    fn height(b: Bounds<Pixels>) -> f32 {
        f32::from(b.size.height)
    }

    fn width(b: Bounds<Pixels>) -> f32 {
        f32::from(b.size.width)
    }

    fn top(b: Bounds<Pixels>) -> f32 {
        f32::from(b.origin.y)
    }

    fn left(b: Bounds<Pixels>) -> f32 {
        f32::from(b.origin.x)
    }

    fn bottom(b: Bounds<Pixels>) -> f32 {
        top(b) + height(b)
    }

    fn right(b: Bounds<Pixels>) -> f32 {
        left(b) + width(b)
    }

    /// Titlebar (32) + divider (1) + header padding (10) + header row (40).
    const WORKSPACE_TOP: f32 = ui::TITLEBAR_H + 2. + 2. * ui::HEADER_PAD + 40.;
    const CONTENT_W: f32 = ui::WORKSPACE_W - 2.0 * ui::PAGE_PAD;
    const CONTENT_X: f32 = ui::RAIL_W + ui::PAGE_PAD;

    fn assert_fixed_frame(panel: &mut Panel) {
        let logo = panel.bounds("brand-logo");
        assert!(
            close(width(logo), 40.0) && close(height(logo), 40.0),
            "{logo:?}"
        );
        assert!(close(left(logo), ui::PAGE_PAD), "logo {logo:?}");

        let action = panel.bounds("header-action");
        assert!(close(height(action), 32.0), "{action:?}");
        assert!(width(action) >= 48.0 - 0.6, "{action:?}");
        assert!(
            close(right(action), ui::PANEL_W - ui::PAGE_PAD),
            "{action:?}"
        );
        // The button is vertically centred on the 40px header row.
        assert!(
            close(top(logo) + 20.0, top(action) + 16.0),
            "{logo:?} vs {action:?}"
        );

        for index in 0_u8..5 {
            let tab = panel.bounds(tab_selector(index));
            assert!(
                close(width(tab), ui::RAIL_W - 2. * ui::RAIL_INSET)
                    && close(height(tab), ui::NAV_ITEM_H),
                "{tab:?}"
            );
            assert!(
                close(left(tab), ui::RAIL_INSET)
                    && (top(tab)
                        - (WORKSPACE_TOP + ui::HEADER_PAD + f32::from(index) * ui::NAV_STEP))
                        .abs()
                        <= 1.0,
                "{tab:?}"
            );
        }

        assert!(bottom(panel.bounds("seg-4")) < top(panel.bounds("status-bar")));
        let bar = panel.bounds("status-bar");
        assert!(
            close(height(bar), 36.0)
                && close(width(bar), ui::PANEL_W)
                && close(left(bar), 0.0)
                && close(bottom(bar), ui::PANEL_H),
            "{bar:?}"
        );
    }

    fn assert_page_between(panel: &mut Panel, tab: Tab, expected_top: f32, expected_bottom: f32) {
        let page = panel.bounds(page_selector(tab));
        assert!(
            close(top(page), expected_top) && close(bottom(page), expected_bottom),
            "page {page:?}, expected {expected_top}..{expected_bottom}"
        );
    }

    fn tab_selector(index: u8) -> &'static str {
        match index {
            0 => "seg-0",
            1 => "seg-1",
            2 => "seg-2",
            3 => "seg-3",
            _ => "seg-4",
        }
    }

    fn assert_indicator_on_strip(panel: &mut Panel, index: u8) {
        let tab = panel.bounds(tab_selector(index));
        let indicator = panel.bounds("seg-indicator");
        assert!(
            close(width(indicator), 3.) && close(height(indicator), ui::NAV_MARK_H),
            "{indicator:?}"
        );
        assert!(
            close(left(indicator), 0.) && right(indicator) < left(tab),
            "{indicator:?} in {tab:?}"
        );
    }

    fn assert_indicator_aligned(panel: &mut Panel, index: u8) {
        assert_indicator_on_strip(panel, index);
        let tab = panel.bounds(tab_selector(index));
        let indicator = panel.bounds("seg-indicator");
        assert!(
            close(
                top(indicator) + height(indicator) / 2.,
                top(tab) + height(tab) / 2.
            ),
            "{indicator:?} vs {tab:?}"
        );
    }

    #[test]
    fn navigation_retargets_from_the_current_frame_and_respects_reduced_motion() {
        let mut panel = Panel::new(gpui::WindowAppearance::Light);
        panel.cx.update(|_, app| app.set_reduce_motion(false));
        let start = top(panel.bounds("seg-indicator"));
        panel.open_tab(Tab::Settings);
        advance(&mut panel, 65);
        let middle = top(panel.bounds("seg-indicator"));
        assert!(middle > start + 1. && middle < top(panel.bounds("seg-4")));
        panel.open_tab(Tab::Clipboard);
        assert!(close(top(panel.bounds("seg-indicator")), middle));
        advance(&mut panel, 350);
        assert_indicator_aligned(&mut panel, 1);
        panel.cx.update(|_, app| app.set_reduce_motion(true));
        panel.open_tab(Tab::Account);
        assert_indicator_aligned(&mut panel, 3);
    }

    #[test]
    fn long_device_name_leaves_room_for_status_and_action() {
        let mut panel = Panel::new(gpui::WindowAppearance::Dark);
        panel.with(|view, _| view.settings.device_name = "很长的设备名称".repeat(12));
        assert_fixed_frame(&mut panel);
        let name = panel.bounds("header-name");
        let state = panel.bounds("header-state");
        let action = panel.bounds("header-action");
        assert!(width(name) > 0. && right(name) < left(state));
        assert!(width(state) > 0. && right(state) < left(action));
    }

    #[test]
    fn share_page_has_the_fluent_frame() {
        let mut panel = Panel::new(gpui::WindowAppearance::Light);
        assert_fixed_frame(&mut panel);
        assert_indicator_aligned(&mut panel, 0);
        assert_page_between(&mut panel, Tab::Share, WORKSPACE_TOP, STATUS_TOP);

        let empty = panel.bounds("empty-peers");
        assert!(close(left(empty), CONTENT_X) && close(width(empty), CONTENT_W));
        assert!(height(empty) >= 100.0, "{empty:?}");
        let send = panel.bounds("send-box");
        assert!(
            close(width(send), CONTENT_W) && height(send) >= 84.0,
            "{send:?}"
        );
        assert!(top(empty) > bottom(send), "{empty:?} below {send:?}");
        let history = panel.bounds("empty-transfers");
        assert!(top(history) > bottom(empty), "{history:?} below {empty:?}");
    }

    #[test]
    fn clicking_a_tab_header_selects_that_tab() {
        let mut panel = Panel::new(gpui::WindowAppearance::Light);
        panel.open_tab(Tab::Settings);
        assert!(panel.find("card-service").is_some());
        assert!(panel.find("card-notification-sources").is_none());
        assert_indicator_on_strip(&mut panel, 4);
        panel.open_tab(Tab::Clipboard);
        let card = panel.bounds("card-clipboard");
        assert!(
            close(left(card), CONTENT_X) && close(width(card), CONTENT_W),
            "clipboard card {card:?}"
        );
        panel.open_tab(Tab::Notifications);
        assert!(panel.find("empty-notifications").is_some());
        assert_indicator_on_strip(&mut panel, 2);
        panel.open_tab(Tab::Account);
        let card = panel.bounds("card-account");
        assert!(
            close(left(card), CONTENT_X) && close(width(card), CONTENT_W),
            "account card {card:?}"
        );
        // The login button is pinned under the scrolling part, above the
        // status bar, not floating after the card.
        let login = panel.bounds("login");
        assert!(
            close(bottom(login), STATUS_TOP - ui::PAGE_PAD) && close(height(login), 32.0),
            "{login:?}"
        );
        panel.open_tab(Tab::Share);
        assert!(panel.find("send-box").is_some());
        assert_indicator_on_strip(&mut panel, 0);
    }

    #[test]
    fn notifications_tab_displays_clickable_history_and_approval_controls() {
        let mut panel = Panel::new(gpui::WindowAppearance::Dark);
        panel.with(|view, _| {
            view.peers = vec![peer("28DD5FF0", "Xiaomi 16", "192.168.1.2", true)];
            view.service
                .push_event_for_test(ServiceEvent::PeerConnected {
                    did: "28DD5FF0".to_owned(),
                    addr: "192.168.1.2:288".to_owned(),
                    same_account: true,
                    device_type: None,
                });
            view.service
                .push_event_for_test(ServiceEvent::FileTransferApprovalRequested {
                    offer_id: 42,
                    peer_did: "28DD5FF0".to_owned(),
                    sender_name: "Xiaomi 16".to_owned(),
                    file_count: 1,
                    total_bytes: 2_048_000,
                    summary: "report.pdf".to_owned(),
                });
            let _ = view.poll();
        });
        panel.open_tab(Tab::Notifications);
        assert!(panel.find("notif-hist-0").is_some());
        assert!(panel.find("notif-hist-accept-42").is_some());
        panel.click("notif-hist-accept-42");
        assert_eq!(
            panel.read(|view| view.notification_history.items()[0].approval),
            Some(ApprovalState::Accepted)
        );
        // Switch to Notification Settings inside the Notifications tab and toggle
        // independent per-category sound switches.
        panel.click("notif-sub-settings");
        assert!(panel.find("card-notifications").is_some());
        panel.click_notification_setting("notif-sound-file");
        panel.click_notification_setting("notif-sound-clip");
        assert!(panel.read(|view| {
            !view.settings.notification_prefs.core_sounds.sound_file
                && view
                    .settings
                    .notification_prefs
                    .core_sounds
                    .sound_connection
                && !view
                    .settings
                    .notification_prefs
                    .message_sounds
                    .sound_clipboard
                && view.settings.notification_prefs.message_sounds.sound_phone
        }));
        panel.click_notification_setting("notif-sub-history");
        // Clicking the connection record jumps back to the Share tab.
        panel.click("notif-hist-1");
        assert_eq!(panel.read(RootView::current_tab), Tab::Share);
    }

    fn assert_same_box(a: Bounds<Pixels>, b: Bounds<Pixels>, what: &str) {
        // Within the 1px border: the fade layer fills the padding box.
        assert!(
            (left(a) - left(b)).abs() <= 1.1
                && (top(a) - top(b)).abs() <= 1.1
                && (right(a) - right(b)).abs() <= 1.1
                && (bottom(a) - bottom(b)).abs() <= 1.1,
            "{what}: {a:?} vs {b:?}"
        );
    }

    /// The hover tint must sit exactly on its card. Taffy places an absolute
    /// child at the content-box origin, so while the card carried its own
    /// padding the tint came out shifted by the padding and hanging over the
    /// edge — the "crooked shadow" in the user's screenshot.
    #[test]
    fn hover_tints_align_with_their_surfaces() {
        let mut panel = Panel::new(gpui::WindowAppearance::Light);
        let send = panel.bounds("send-box");
        // The send box shell has no border or padding, so its outline and
        // both fade layers coincide with it exactly (they sat 1px inside while
        // the shell carried the border, which read as a crooked double frame).
        for layer in [
            "send-box-outline",
            "fade-send-box-hover",
            "fade-send-box-drag",
        ] {
            let box_ = panel.bounds(layer);
            assert!(
                close(left(box_), left(send))
                    && close(right(box_), right(send))
                    && close(top(box_), top(send))
                    && close(bottom(box_), bottom(send)),
                "{layer} {box_:?} must coincide with the send box {send:?}"
            );
        }
        panel.with(|view, _| {
            view.peers = vec![peer("28DD5FF0", "Xiaomi 16", "192.168.1.2", true)];
            view.picked = vec![std::path::PathBuf::from("C:/tmp/a.jpg")];
        });
        let card = panel.bounds("peer-28DD5FF0");
        assert_same_box(panel.bounds("fade-peer-28DD5FF0"), card, "device card");
    }

    /// The log opens as a Win11 flyout, not a drawer: a centred card above the
    /// status bar, a little narrower than the panel, floating over the page
    /// (which keeps its full height), dismissed by a click outside it — except
    /// on the status bar, whose 日志 item is the toggle.
    #[test]
    fn log_tooltip_floats_centered_above_the_status_bar() {
        let mut panel = Panel::new(gpui::WindowAppearance::Dark);
        // Closed at rest: the page reaches the status bar, no card.
        assert_page_between(&mut panel, Tab::Share, WORKSPACE_TOP, STATUS_TOP);
        assert!(panel.find("log-tooltip").is_none());

        panel.click("status-log");
        assert!(
            panel.read(|view| view.log_open),
            "clicking 日志 opens the card"
        );
        settle(&mut panel);
        let tip = panel.bounds("log-tooltip");
        assert!(
            close(width(tip), ui::PANEL_W - 2.0 * LOG_MARGIN)
                && close(left(tip), LOG_MARGIN)
                && close(right(tip), ui::PANEL_W - LOG_MARGIN),
            "the card is centred and a little narrower than the panel: {tip:?}"
        );
        assert!(
            close(bottom(tip), STATUS_TOP - LOG_GAP)
                && height(tip) > 20.0
                && height(tip) <= LOG_MAX_H,
            "the card floats LOG_GAP above the status bar: {tip:?}"
        );
        // It floats over the page: nothing gets pushed up.
        assert_page_between(&mut panel, Tab::Share, WORKSPACE_TOP, STATUS_TOP);
        assert_fixed_frame(&mut panel);
        // Clicking inside the card leaves it open.
        panel.click("log-tooltip");
        assert!(panel.read(|view| view.log_open));
        // Clicking the page outside it dismisses the card (light dismiss) and
        // the page keeps its geometry.
        let page = panel.bounds(page_selector(Tab::Share));
        panel
            .cx
            .simulate_mouse_move(page.center(), None, Modifiers::none());
        panel.cx.simulate_click(page.center(), Modifiers::none());
        panel.draw();
        assert!(
            !panel.read(|view| view.log_open),
            "a click outside the card dismisses it"
        );
        assert_page_between(&mut panel, Tab::Share, WORKSPACE_TOP, STATUS_TOP);

        // The status bar item toggles: open, then closed (the click on it is
        // not treated as an outside click that would reopen the card).
        panel.click("status-log");
        assert!(panel.read(|view| view.log_open));
        let item = panel.bounds("status-log");
        assert!(close(height(item), 28.0), "{item:?}");
        panel.click("status-log");
        assert!(!panel.read(|view| view.log_open));
        assert_page_between(&mut panel, Tab::Share, WORKSPACE_TOP, STATUS_TOP);
    }

    #[test]
    fn banner_pushes_the_page_down_by_its_own_height() {
        let mut panel = Panel::new(gpui::WindowAppearance::Light);
        assert_page_between(&mut panel, Tab::Share, WORKSPACE_TOP, STATUS_TOP);
        panel.with(|view, _| {
            view.banner = Some(Banner::transient(
                "已接收文件",
                "hqline.mp4 · 254.2 MB，已保存到接收目录",
            ));
        });
        let bar = panel.bounds("info-bar");
        assert!(
            height(bar) >= 48.0 && close(left(bar), CONTENT_X),
            "{bar:?}"
        );
        let close_button = panel.bounds("info-bar-close");
        assert!(close(height(close_button), 38.0), "{close_button:?}");
        // 4px below the bar (its container's bottom padding) before the page.
        assert_page_between(&mut panel, Tab::Share, bottom(bar) + 4.0, STATUS_TOP);
        panel.click("info-bar-close");
        assert!(panel.read(|view| view.banner.is_none()));
        assert_page_between(&mut panel, Tab::Share, WORKSPACE_TOP, STATUS_TOP);
    }

    /// The send box is the one place files come from: there is no second
    /// 选择文件 button in the header, a plain pointer pass lights nothing up,
    /// an Explorer drag lights the box while it is over it and only then, the
    /// drop reaches the handler, and a click opens the picker.
    #[test]
    fn send_box_is_the_single_pick_and_drop_target() {
        let mut panel = Panel::new(gpui::WindowAppearance::Light);
        assert!(
            panel.find("pick-files").is_none(),
            "the header must not carry a second pick button"
        );
        let send = panel.bounds("send-box");
        // Hovering the box drives the fade to the accent dashed frame.
        panel
            .cx
            .simulate_mouse_move(send.center(), None, Modifiers::none());
        panel.draw();
        assert!(
            panel.read(|view| view.hover_flag_by("send-box-hover").get()),
            "hovering the box lights the accent dashed frame"
        );
        assert!(
            !panel.read(|view| view.hover_flag_by("send-box-drag").get()),
            "a plain pointer pass is not a drag-over"
        );
        assert!(!panel.cx.read(|app| app.has_active_drag()));
        let away = panel.bounds("status-bar").center();
        panel.cx.simulate_mouse_move(away, None, Modifiers::none());
        panel.draw();
        assert!(
            !panel.read(|view| view.hover_flag_by("send-box-hover").get()),
            "leaving the box fades the accent back out"
        );
        panel
            .cx
            .simulate_mouse_move(send.center(), None, Modifiers::none());
        panel.draw();
        assert!(panel.read(|view| view.hover_flag_by("send-box-hover").get()));

        // What the platform sends for an Explorer drag: enter, then positions.
        panel.cx.simulate_event(gpui::FileDropEvent::Entered {
            position: send.center(),
            paths: gpui::ExternalPaths::default(),
        });
        panel.cx.simulate_event(gpui::FileDropEvent::Pending {
            position: send.center(),
        });
        panel.draw();
        assert!(
            panel.read(|view| view.hover_flag_by("send-box-drag").get()),
            "the drag is over the box"
        );
        // Moving the drag off the box clears it again.
        let elsewhere = panel.bounds("seg-1").center();
        panel.cx.simulate_event(gpui::FileDropEvent::Pending {
            position: elsewhere,
        });
        panel.draw();
        assert!(!panel.read(|view| view.hover_flag_by("send-box-drag").get()));
        panel.cx.simulate_event(gpui::FileDropEvent::Pending {
            position: send.center(),
        });
        panel.draw();
        assert!(panel.read(|view| view.hover_flag_by("send-box-drag").get()));

        panel.cx.simulate_event(gpui::FileDropEvent::Submit {
            position: send.center(),
        });
        panel.draw();
        assert!(
            !panel.cx.read(|app| app.has_active_drag()),
            "the drop ends the drag"
        );
        assert!(!panel.read(|view| view.hover_flag_by("send-box-drag").get()));
        // The drop reached the handler (the test double carries no paths, so
        // it is reported as "nothing droppable").
        let last = panel.read(|view| view.log.last().map(|entry| entry.message.clone()));
        assert!(
            last.as_deref()
                .is_some_and(|m| m.contains("未找到可发送的常规文件")),
            "{last:?}"
        );

        // Clicking the box is the picker (disabled under the test seam, so it
        // must simply be a no-op that leaves the frame intact).
        panel.click("send-box");
        assert_fixed_frame(&mut panel);
    }
    /// histories.
    #[test]
    fn long_lists_scroll_instead_of_squashing() {
        let mut panel = Panel::new(gpui::WindowAppearance::Light);
        panel.with(|view, _| {
            view.picked = (0..6)
                .map(|n| std::path::PathBuf::from(format!("C:/tmp/photo-{n}.jpg")))
                .collect();
            view.transfers = (0..8)
                .map(|n| Transfer {
                    direction: Direction::Inbound,
                    name: format!("clip-{n}.mp4"),
                    size: "1.0 MB".to_owned(),
                    peer: None,
                    path: None,
                })
                .collect();
        });
        let page = panel.bounds(page_selector(Tab::Share));
        let send = panel.bounds("send-box");
        assert!(
            height(send) > 84.0,
            "staged list keeps its height: {send:?}"
        );
        // The last row's reveal button is laid out at full size below the fold.
        let last = panel.bounds("transfer-open-7");
        assert!(close(height(last), 28.0), "{last:?}");
        assert!(top(last) > bottom(page), "{last:?} starts below {page:?}");
        panel.scroll(page_selector(Tab::Share), -40.0);
        let page = panel.bounds(page_selector(Tab::Share));
        let last = panel.bounds("transfer-open-7");
        assert!(
            bottom(last) <= bottom(page),
            "{last:?} scrolled into {page:?}"
        );
        assert!(close(height(last), 28.0), "{last:?}");
    }

    // A viewport-sized quad alone is insufficient: sliding its origin down
    // exposes the desktop between the native top border and the caption.
    fn assert_panel_covered(panel: &mut Panel) {
        panel.cx.update(|window, _| {
            let size = window.viewport_size().scale(window.scale_factor());
            assert!(
                window.painted_quads().iter().any(|q| {
                    q.bounds.origin == Default::default()
                        && q.bounds.size == size
                        && q.background
                            .as_solid()
                            .is_some_and(|color| color.is_opaque())
                }),
                "the opaque panel background must cover the viewport from (0, 0)"
            );
        });
        assert!(
            close(top(panel.bounds("caption-close")), 0.),
            "caption must remain at the top"
        );
    }

    #[test]
    fn panel_top_stays_covered_during_open_close_and_reversal() {
        for (theme, scale) in [
            (gpui::WindowAppearance::Light, 1.5),
            (gpui::WindowAppearance::Dark, 1.25),
        ] {
            let mut panel = Panel::new(theme);
            panel.cx.simulate_scale_factor_change(scale);
            panel.cx.update(|_, app| app.set_reduce_motion(false));
            panel.draw();
            assert_panel_covered(&mut panel);
            panel.with(|view, _| view.reveal());
            assert_panel_covered(&mut panel);
            for ms in [16, 32, 80, 200] {
                advance(&mut panel, ms);
                assert_panel_covered(&mut panel);
            }
            panel.with(|view, _| view.closing = true);
            advance(&mut panel, 64);
            assert_panel_covered(&mut panel);
            panel.with(|view, _| view.reveal());
            advance(&mut panel, 16);
            assert_panel_covered(&mut panel);
        }
    }

    #[test]
    fn tray_show_and_hide_requests_drive_the_reveal_state() {
        let mut panel = Panel::new(gpui::WindowAppearance::Light);
        panel.cx.simulate_scale_factor_change(1.5);
        panel.draw();
        assert!(panel.read(|view| !view.revealed && !view.closing));
        assert_panel_covered(&mut panel);
        assert_fixed_frame(&mut panel);

        let click_tray = |panel: &mut Panel| {
            crate::tray::toggle_panel();
            advance(panel, POLL_INTERVAL.as_millis() as u64);
            assert_panel_covered(panel);
        };
        click_tray(&mut panel);
        assert!(
            panel.read(|view| view.revealed && !view.closing),
            "a tray show request reveals the panel on the next poll tick"
        );

        if !crate::tray::animations_enabled() {
            return; // the user turned Windows animations off: no close state
        }
        click_tray(&mut panel);
        assert!(panel.read(|view| view.closing && view.revealed));

        // A tray click during the slide reopens the panel.
        click_tray(&mut panel);
        assert!(panel.read(|view| view.revealed && !view.closing));

        // Close again before the cancelled close timer expires.
        panel.with(|view, cx| view.request_close(cx));
        advance(
            &mut panel,
            (CLOSE_ANIMATION - POLL_INTERVAL).as_millis() as u64 + 1,
        );
        assert!(panel.read(|view| view.closing));
        advance(&mut panel, POLL_INTERVAL.as_millis() as u64);
        assert!(panel.read(|view| !view.revealed && !view.closing));
        assert_panel_covered(&mut panel);
        assert_fixed_frame(&mut panel);
    }

    /// Lets an animation (switch knob, log flyout) finish: draw so the
    /// animation starts, advance the executor clock past its duration (gpui
    /// drives animations from the executor clock, which the test scheduler
    /// controls) and draw again.
    fn settle(panel: &mut Panel) {
        panel.draw();
        panel
            .cx
            .executor()
            .advance_clock(Duration::from_millis(220));
        panel.cx.run_until_parked();
        panel.draw();
    }

    /// Advances the test clock in one step and lets the poller and any
    /// executor timers (scrollbar expand / collapse / hide) run.
    fn advance(panel: &mut Panel, ms: u64) {
        panel.cx.run_until_parked();
        panel.cx.executor().advance_clock(Duration::from_millis(ms));
        panel.cx.run_until_parked();
        panel.draw();
    }

    /// The caption ✕ must dismiss the panel. Its client-click path goes
    /// straight to `request_close` (the OS `WM_CLOSE` path is deferred in
    /// main.rs, because inside that callback the window is still on the update
    /// stack and re-entering it through `WindowHandle::update` fails — which is
    /// how the close button ended up dead), plays the close animation and
    /// ends hidden.
    #[test]
    fn caption_close_click_dismisses_the_panel() {
        let mut panel = Panel::new(gpui::WindowAppearance::Light);
        // Open the way the tray does: a show request picked up by the poller.
        panel.cx.run_until_parked();
        crate::tray::show_panel();
        panel.cx.executor().advance_clock(POLL_INTERVAL);
        panel.cx.run_until_parked();
        panel.draw();
        assert!(panel.read(|view| view.revealed && !view.closing));
        settle(&mut panel);

        panel.click("caption-close");
        assert!(
            panel.read(|view| view.closing || !view.revealed),
            "the click starts the close (animation, or an immediate hide)"
        );
        advance(&mut panel, CLOSE_ANIMATION.as_millis() as u64 + 50);
        assert!(
            panel.read(|view| !view.revealed && !view.closing),
            "the panel ends hidden"
        );
        assert_fixed_frame(&mut panel);
    }

    /// The status bar's power button must really ask GPUI to exit. Setting
    /// `tray::QUIT_REQUESTED` alone only opens the close interceptor; nothing
    /// generated the close message, so the app stayed resident in the tray.
    #[test]
    fn power_button_dispatches_app_quit() {
        struct ResetQuitFlags;
        impl Drop for ResetQuitFlags {
            fn drop(&mut self) {
                crate::QUITTING.store(false, Ordering::SeqCst);
                crate::tray::QUIT_REQUESTED.store(false, Ordering::SeqCst);
            }
        }

        let mut panel = Panel::new(gpui::WindowAppearance::Light);
        crate::QUITTING.store(false, Ordering::SeqCst);
        crate::tray::QUIT_REQUESTED.store(false, Ordering::SeqCst);
        let _reset = ResetQuitFlags;

        panel.click("status-quit");

        assert!(
            crate::tray::quit_requested(),
            "the power button must arm the close interceptor"
        );
        assert!(
            crate::QUITTING.load(Ordering::SeqCst),
            "the power button must dispatch app quit, not flip the close guard alone"
        );
        assert!(
            panel.read(|view| view.log.iter().any(|entry| entry.message == "正在退出…")),
            "the power button click must reach the quit handler"
        );
    }

    /// Win11 overlay scrollbar geometry: a 12px column at the right edge of
    /// the viewport; an 8px thumb inset `ScrollBarThumbOffset` (2px) from the
    /// edge, 30px minimum, parked at the top at offset zero and flush with
    /// the viewport bottom at the end; only on pages whose content overflows.
    #[test]
    fn scrollbar_matches_the_win11_geometry() {
        let mut panel = Panel::new(gpui::WindowAppearance::Light);
        // Empty lists fit without scrolling. Populated lists must still scroll.
        assert!(panel.find("scrollbar-share-scroll").is_none());
        assert!(bottom(panel.bounds("empty-transfers")) <= STATUS_TOP);
        panel.with(|view, _| {
            view.peers = vec![
                peer("28DD5FF0", "Xiaomi 16", "192.168.1.2", true),
                peer("11AA22BB", "Xiaomi 15", "192.168.1.3", false),
            ];
        });
        let share = panel.bounds("scrollbar-share-scroll");
        assert!(
            close(right(share), ui::PANEL_W) && close(width(share), ui::SCROLLBAR_W),
            "{share:?}"
        );
        // The per-device rows and the switcher can overflow the clipboard page.
        panel.open_tab(Tab::Clipboard);
        let clip = panel.bounds("scrollbar-clipboard-scroll");
        assert!(close(right(clip), ui::PANEL_W) && close(width(clip), ui::SCROLLBAR_W));
        panel.with(|view, _| view.peers.clear());
        assert!(panel.find("scrollbar-clipboard-scroll").is_none());
        panel.open_tab(Tab::Settings);
        let bar = panel.bounds("scrollbar-settings-scroll");
        let page = panel.bounds(page_selector(Tab::Settings));
        assert!(
            close(width(bar), ui::SCROLLBAR_W)
                && close(right(bar), ui::PANEL_W)
                && close(top(bar), top(page))
                && close(bottom(bar), bottom(page)),
            "scrollbar {bar:?} on page {page:?}"
        );
        let thumb = panel.bounds("scroll-thumb-settings-scroll");
        // Rest: 8px wide and 2px in from the edge — not flush with it.
        assert!(
            close(width(thumb), ui::SCROLLBAR_THUMB_W)
                && close(right(thumb), ui::PANEL_W - ui::SCROLLBAR_THUMB_INSET)
                && height(thumb) >= ui::SCROLLBAR_THUMB_MIN
                && close(top(thumb), top(page)),
            "thumb {thumb:?}"
        );
        // Scrolled to the end, the thumb sits flush with the viewport bottom.
        panel.with(|view, _| {
            let handle = view.scroll_handle("settings-scroll");
            handle.set_offset(gpui::point(px(0.), -handle.max_offset().y));
        });
        let page = panel.bounds(page_selector(Tab::Settings));
        let thumb = panel.bounds("scroll-thumb-settings-scroll");
        assert!(close(bottom(thumb), bottom(page)), "{thumb:?} in {page:?}");
    }

    /// Win11 scrollbar auto-hide: hidden at rest, shown at once by hovering the
    /// column (the thumb widens only after `ScrollBarExpandBeginTime` = 400ms,
    /// shrinks back 500ms after the pointer leaves) and by scrolling, and
    /// faded out 2s after the last activity (`ScrollBarContractDelay`).
    #[test]
    fn scrollbar_auto_hides_after_idle() {
        let mut panel = Panel::new(gpui::WindowAppearance::Light);
        panel.open_tab(Tab::Settings);
        let page = panel.bounds(page_selector(Tab::Settings));
        let bar = panel.bounds("scrollbar-settings-scroll");
        let show = |panel: &mut Panel| {
            panel.read(|view| view.hover_flag_by("scrollbar-show-settings-scroll").get())
        };
        let expand = |panel: &mut Panel| {
            panel.read(|view| view.hover_flag_by("scrollbar-expand-settings-scroll").get())
        };
        assert!(!show(&mut panel) && !expand(&mut panel), "hidden at rest");

        // Hovering the column shows the bar at once; the thumb waits 400ms.
        panel
            .cx
            .simulate_mouse_move(bar.center(), None, Modifiers::none());
        panel.draw();
        assert!(show(&mut panel), "hover shows the bar");
        advance(&mut panel, 350);
        assert!(!expand(&mut panel), "the thumb waits for the expand delay");
        advance(&mut panel, 100);
        assert!(expand(&mut panel), "400ms of hover widens the thumb");

        // Leaving: still shown, thumb shrinks after 500ms, the bar fades out
        // after 2s.
        panel
            .cx
            .simulate_mouse_move(page.center(), None, Modifiers::none());
        panel.draw();
        advance(&mut panel, 550);
        assert!(
            !expand(&mut panel),
            "the thumb shrinks after the contract delay"
        );
        assert!(show(&mut panel), "the bar stays for the contract delay");
        advance(&mut panel, 1300);
        assert!(show(&mut panel), "still shown before the 2s idle timeout");
        advance(&mut panel, 200);
        assert!(!show(&mut panel), "2s after leaving the bar fades out");

        // Scrolling shows it again; the idle timer restarts on every scroll.
        panel.scroll(page_selector(Tab::Settings), -3.0);
        advance(&mut panel, 80);
        assert!(show(&mut panel), "scrolling shows the bar");
        advance(&mut panel, 1100);
        assert!(show(&mut panel), "still shown 1.1s after the scroll");
        advance(&mut panel, 1100);
        assert!(!show(&mut panel), "2s after the last scroll the bar hides");
    }

    /// The wheel, a thumb drag (one-to-one with the pointer) and a track press
    /// all move the scroll offset; the thumb follows the offset and stays the
    /// same length; releasing the thumb ends the drag.
    #[test]
    fn scrollbar_thumb_follows_scroll_paging_and_dragging() {
        let mut panel = Panel::new(gpui::WindowAppearance::Light);
        panel.open_tab(Tab::Settings);
        let thumb0 = panel.bounds("scroll-thumb-settings-scroll");
        let bar = panel.bounds("scrollbar-settings-scroll");

        // The wheel scrolls, and the thumb follows while staying the same size.
        panel.scroll(page_selector(Tab::Settings), -3.0);
        let thumb1 = panel.bounds("scroll-thumb-settings-scroll");
        assert!(top(thumb1) > top(thumb0), "{thumb0:?} -> {thumb1:?}");
        assert!(close(height(thumb1), height(thumb0)));
        let offset1 = panel.read(|view| view.scroll_handle("settings-scroll").offset().y);
        assert!(offset1 < px(0.));

        // Dragging the thumb down scrolls, one-to-one with the pointer;
        // releasing ends the drag.
        let start = thumb1.center();
        panel.cx.simulate_mouse_move(start, None, Modifiers::none());
        panel
            .cx
            .simulate_mouse_down(start, gpui::MouseButton::Left, Modifiers::none());
        let dragged = gpui::Point {
            x: start.x,
            y: start.y + px(40.),
        };
        panel
            .cx
            .simulate_mouse_move(dragged, Some(gpui::MouseButton::Left), Modifiers::none());
        panel.draw();
        let offset2 = panel.read(|view| view.scroll_handle("settings-scroll").offset().y);
        assert!(
            offset2 < offset1,
            "dragging down scrolls: {offset1:?} -> {offset2:?}"
        );
        assert!(panel.read(|view| view.scroll_drag.is_some()));
        let thumb2 = panel.bounds("scroll-thumb-settings-scroll");
        assert!(
            close(top(thumb2) - top(thumb1), 40.0),
            "the thumb follows the pointer: {thumb1:?} -> {thumb2:?}"
        );
        panel
            .cx
            .simulate_mouse_up(dragged, gpui::MouseButton::Left, Modifiers::none());
        panel.draw();
        assert!(panel.read(|view| view.scroll_drag.is_none()));
        // Moving after release no longer scrolls.
        panel.cx.simulate_mouse_move(
            gpui::Point {
                x: start.x,
                y: start.y + px(90.),
            },
            None,
            Modifiers::none(),
        );
        panel.draw();
        assert_eq!(
            panel.read(|view| view.scroll_handle("settings-scroll").offset().y),
            offset2
        );

        // Pressing the track below the thumb pages down.
        let below = gpui::Point {
            x: bar.center().x,
            y: px(bottom(thumb2) + 12.0),
        };
        panel.cx.simulate_mouse_move(below, None, Modifiers::none());
        panel.cx.simulate_click(below, Modifiers::none());
        panel.draw();
        let offset3 = panel.read(|view| view.scroll_handle("settings-scroll").offset().y);
        assert!(
            offset3 < offset2,
            "paging down scrolls: {offset2:?} -> {offset3:?}"
        );
        let thumb3 = panel.bounds("scroll-thumb-settings-scroll");
        assert!(top(thumb3) > top(thumb2));
    }

    #[test]
    fn reversing_a_switch_does_not_jump_to_the_previous_endpoint() {
        let mut panel = Panel::new(gpui::WindowAppearance::Dark);
        panel.with(|view, _| view.settings.clipboard = false);
        panel.open_tab(Tab::Clipboard);
        let start = left(panel.bounds("clip-row-knob"));
        panel.with(|view, _| view.settings.clipboard = true);
        advance(&mut panel, 45);
        let middle = left(panel.bounds("clip-row-knob"));
        assert!(middle > start && middle < start + 22.);
        panel.with(|view, _| view.settings.clipboard = false);
        assert!(close(left(panel.bounds("clip-row-knob")), middle));
        advance(&mut panel, 300);
        assert!(close(left(panel.bounds("clip-row-knob")), start));
    }

    /// WinUI `ToggleSwitch` geometry: 40x20 track, a 12px knob 3px in from its
    /// active edge at rest (the on knob is 3px from the right edge, not 2px),
    /// 14px on hover and 17x14 while pressed; and the first frame already sits
    /// at the target position — no slide-in from the off end.
    #[test]
    fn switch_knob_matches_the_win11_geometry() {
        let mut panel = Panel::new(gpui::WindowAppearance::Light);
        panel.with(|view, _| view.settings.clipboard = true);
        panel.open_tab(Tab::Clipboard);
        let track = panel.bounds("clip-row-track");
        assert!(
            close(width(track), 40.0) && close(height(track), 20.0),
            "{track:?}"
        );
        let knob = panel.bounds("clip-row-knob");
        assert!(
            close(width(knob), 12.0)
                && close(height(knob), 12.0)
                && close(top(knob), top(track) + 4.0)
                && close(right(knob), right(track) - 3.0),
            "on knob {knob:?} in track {track:?}"
        );

        // Hover: 14x14, still 3px in from the right edge.
        panel
            .cx
            .simulate_mouse_move(track.center(), None, Modifiers::none());
        settle(&mut panel);
        let knob = panel.bounds("clip-row-knob");
        assert!(
            close(width(knob), 14.0)
                && close(height(knob), 14.0)
                && close(top(knob), top(track) + 3.0)
                && close(right(knob), right(track) - 3.0),
            "hover knob {knob:?} in track {track:?}"
        );

        // Pressed: 17x14, anchored 3px from the right edge.
        panel
            .cx
            .simulate_mouse_down(track.center(), gpui::MouseButton::Left, Modifiers::none());
        settle(&mut panel);
        let knob = panel.bounds("clip-row-knob");
        assert!(
            close(width(knob), 17.0)
                && close(height(knob), 14.0)
                && close(right(knob), right(track) - 3.0),
            "pressed knob {knob:?} in track {track:?}"
        );

        // Release over the switch toggles it off; while still hovered the off
        // knob sits 3px from the left edge and is 14px wide.
        panel
            .cx
            .simulate_mouse_up(track.center(), gpui::MouseButton::Left, Modifiers::none());
        settle(&mut panel);
        assert!(!panel.read(|view| view.settings.clipboard));
        let knob = panel.bounds("clip-row-knob");
        assert!(
            close(width(knob), 14.0)
                && close(height(knob), 14.0)
                && close(left(knob), left(track) + 3.0),
            "off hovered knob {knob:?} in track {track:?}"
        );

        // Away from the row: back to 12x12, 3px from the left edge.
        let page = panel.bounds(page_selector(Tab::Clipboard));
        panel
            .cx
            .simulate_mouse_move(page.center(), None, Modifiers::none());
        settle(&mut panel);
        let knob = panel.bounds("clip-row-knob");
        assert!(
            close(width(knob), 12.0)
                && close(height(knob), 12.0)
                && close(left(knob), left(track) + 3.0)
                && close(top(knob), top(track) + 4.0),
            "off knob {knob:?} in track {track:?}"
        );
    }

    #[test]
    fn clipboard_page_lists_each_sync_with_its_content() {
        let mut panel = Panel::new(gpui::WindowAppearance::Light);
        panel.open_tab(Tab::Clipboard);
        assert!(panel.find("empty-clipboard-logs").is_some());
        assert!(panel.find("clip-log-0").is_none());

        panel.with(|view, _| {
            view.service
                .push_event_for_test(ServiceEvent::ClipboardReceived {
                    source_did: "28DD5FF0".to_owned(),
                    preview: "手机复制的文本".to_owned(),
                    text: "手机复制的文本".to_owned(),
                    applied: true,
                    char_count: 7,
                });
            assert!(view.poll());
        });
        let logs = panel.read(|view| view.clipboard_logs.clone());
        assert_eq!(logs.len(), 1);
        assert_eq!(logs[0].direction, ClipboardDirection::Incoming);
        assert_eq!(logs[0].summary, "来自 28DD5FF0（7 字）");
        assert_eq!(logs[0].detail, "手机复制的文本");
        let first = panel.bounds("clip-log-0");
        assert!(
            close(width(first), CONTENT_W) && close(left(first), CONTENT_X),
            "clipboard row {first:?}"
        );

        panel.with(|view, _| {
            view.service
                .push_event_for_test(ServiceEvent::ClipboardSent {
                    sequence: 7,
                    channel: "mesh".to_owned(),
                    preview: "本机复制的文本".to_owned(),
                });
            view.poll();
        });
        let logs = panel.read(|view| view.clipboard_logs.clone());
        assert_eq!(logs.len(), 2);
        assert_eq!(logs[0].direction, ClipboardDirection::Outgoing);
        assert_eq!(logs[0].summary, "同步至手机（mesh #7）");
        assert_eq!(logs[0].detail, "本机复制的文本");
        assert_eq!(logs[1].detail, "手机复制的文本");
        let newest = panel.bounds("clip-log-0");
        let older = panel.bounds("clip-log-1");
        assert!(
            bottom(newest) <= top(older) + 0.6,
            "newest row comes first: {newest:?} {older:?}"
        );

        // A send without a decodable preview still gets a row with a fallback.
        panel.with(|view, _| {
            view.service
                .push_event_for_test(ServiceEvent::ClipboardSent {
                    sequence: 8,
                    channel: "channel".to_owned(),
                    preview: String::new(),
                });
            view.poll();
        });
        let logs = panel.read(|view| view.clipboard_logs.clone());
        assert_eq!(logs[0].summary, "同步至手机（channel #8）");
        assert_eq!(logs[0].detail, "已推送本地剪贴板更新");
        assert_fixed_frame(&mut panel);
    }

    #[test]
    fn clipboard_write_failure_retains_full_text_for_retry() {
        let mut panel = Panel::new(gpui::WindowAppearance::Light);
        panel.open_tab(Tab::Clipboard);
        let full = "测试文本".repeat(90);
        panel.with(|view, _| {
            view.service
                .push_event_for_test(ServiceEvent::ClipboardReceived {
                    source_did: "28DD5FF0".to_owned(),
                    preview: "测试文本…".to_owned(),
                    char_count: full.chars().count(),
                    text: full.clone(),
                    applied: false,
                });
            view.poll();
            assert_eq!(
                view.clipboard_logs[0].copy_text.as_deref(),
                Some(full.as_str())
            );
            assert!(view.clipboard_logs[0].summary.contains("未写入"));
            assert!(view.banner.as_ref().unwrap().message.contains("未写入"));
        });
        assert!(panel.find("clip-copy-0").is_some());
    }

    #[test]
    fn clipboard_log_keeps_fifty_rows_and_clamps_long_text() {
        let mut panel = Panel::new(gpui::WindowAppearance::Light);
        panel.open_tab(Tab::Clipboard);
        panel.with(|view, _| {
            for n in 1..=55_u64 {
                view.service
                    .push_event_for_test(ServiceEvent::ClipboardReceived {
                        source_did: "28DD5FF0".to_owned(),
                        preview: format!("第 {n} 条同步内容"),
                        text: format!("第 {n} 条同步内容"),
                        applied: true,
                        char_count: n as usize,
                    });
            }
            view.poll();
        });
        let logs = panel.read(|view| view.clipboard_logs.clone());
        assert_eq!(logs.len(), CLIPBOARD_LOG_LIMIT);
        assert_eq!(logs[0].summary, "来自 28DD5FF0（55 字）");
        assert_eq!(logs[0].detail, "第 55 条同步内容");
        assert_eq!(
            logs[CLIPBOARD_LOG_LIMIT - 1].summary,
            "来自 28DD5FF0（6 字）"
        );
        // Fifty rows overflow the fixed panel, so the page scrolls.
        assert!(panel.find("scrollbar-clipboard-scroll").is_some());

        // Keep the three-line preview inside the original 86px row.
        panel.with(|view, _| {
            view.clipboard_logs.clear();
            view.push_clipboard_log(
                ClipboardDirection::Incoming,
                "来自 28DD5FF0（800 字）",
                "长文本".repeat(160),
            );
        });
        let row = panel.bounds("clip-log-0");
        assert!(
            height(row) > 54.0 && height(row) <= 86.6,
            "long clipboard row should clamp to three lines: {row:?}"
        );
        assert_fixed_frame(&mut panel);
    }

    #[test]
    fn start_stop_button_is_live_without_a_receiver() {
        let mut panel = Panel::new(gpui::WindowAppearance::Light);
        panel.with(|view, _| view.status = Status::Running(60562));
        assert_fixed_frame(&mut panel);
        // The header follows its displayed state: while it says "停止" the
        // first click stops. It then says "启动", so the next click must reach
        // the start path (the test seam keeps it from binding a socket).
        panel.click("header-action");
        assert_eq!(panel.read(|view| view.status.clone()), Status::Stopped);
        panel.click("header-action");
        assert!(panel.read(|view| {
            view.log
                .iter()
                .any(|entry| entry.message.contains("测试中停用"))
        }));
        assert_fixed_frame(&mut panel);
    }

    #[test]
    fn poll_reconciles_a_running_header_after_its_worker_exits() {
        let mut panel = Panel::new(gpui::WindowAppearance::Dark);
        panel.with(|view, _| {
            view.status = Status::Running(60562);
            view.did = "28DD5FF0".to_owned();
            view.account_hash = "1651".to_owned();
            view.peers = vec![peer("28DD5FF0", "Xiaomi 16", "192.168.1.2", true)];
            view.notification_sync = NotificationSync {
                state: "active".to_owned(),
                subscribed_count: 2,
                message: String::new(),
            };
            // No worker thread was started in this test: it has exited.
            assert!(view.poll());
        });
        let reconciled = panel.read(|view| {
            (
                view.status.clone(),
                view.peers.is_empty(),
                view.did.is_empty(),
                view.account_hash.is_empty(),
                view.notification_sync.state.clone(),
                view.online(),
            )
        });
        assert_eq!(reconciled.0, Status::Stopped);
        assert!(reconciled.1 && reconciled.2 && reconciled.3);
        assert!(reconciled.4.is_empty());
        assert!(!reconciled.5, "a dead worker must no longer show as online");
        assert_fixed_frame(&mut panel);
    }

    #[test]
    fn unrelated_peer_disconnects_leave_phone_mesh_and_notification_state_intact() {
        let mut panel = Panel::new(gpui::WindowAppearance::Dark);
        panel.with(|view, _| {
            view.settings.notification_sync = true;
            view.notification_sync = NotificationSync {
                state: "waiting_mesh".to_owned(),
                ..NotificationSync::default()
            };

            view.service.push_event_for_test(ServiceEvent::MeshSynced {
                did: "9160C327".to_owned(),
            });
            assert!(view.poll());
            assert!(view.has_mesh());
            assert!(view.meshes.active.contains("9160C327"));
            assert_eq!(view.notification_sync.state, "subscribing");
            assert_eq!(view.notification_sync.summary(), "正在向手机申请通知同步…");

            view.service
                .push_event_for_test(ServiceEvent::NotificationSync {
                    peer_did: "9160C327".into(),
                    state: "active".to_owned(),
                    subscribed_count: 39,
                    message: String::new(),
                });
            assert!(view.poll());
            assert_eq!(view.notification_sync.state, "active");
            assert_eq!(view.notification_sync.subscribed_count, 39);

            // A stale/self peer disconnecting must not mark the real phone's
            // mesh as gone or make notifications look offline.
            view.service
                .push_event_for_test(ServiceEvent::PeerDisconnected {
                    did: "EEB3364B".to_owned(),
                });
            assert!(view.poll());
            assert!(view.has_mesh());
            assert!(view.meshes.active.contains("9160C327"));
            assert_eq!(view.notification_sync.state, "active");
            assert!(
                view.log
                    .iter()
                    .any(|entry| entry.message == "设备已断开：EEB3364B")
            );

            view.service
                .push_event_for_test(ServiceEvent::PeerDisconnected {
                    did: "9160c327".to_owned(),
                });
            assert!(view.poll());
            assert!(!view.has_mesh());
            assert!(view.meshes.active.is_empty());
        });
    }

    #[test]
    fn periodic_discovery_skips_handshakes_and_media_but_finds_new_devices() {
        let mut panel = Panel::new(gpui::WindowAppearance::Dark);
        panel.with(|view, _| {
            let now = Instant::now();
            view.next_mesh_discovery_at = Some(now);
            assert!(view.mesh_discovery_due(now));

            view.settings.clipboard = true;
            view.meshes.synced("A");
            assert!(view.mesh_discovery_due(now));
            view.meshes.pending.insert("B".into(), 0.);
            assert!(!view.mesh_discovery_due(now));
            view.clear_meshes();
            view.clipboard_connecting = true;
            assert!(
                !view.mesh_discovery_due(now),
                "an in-flight mesh handshake must stop discovery probes"
            );
            view.clipboard_connecting = false;

            view.app_windows_opening = 1;
            assert!(
                !view.mesh_discovery_due(now),
                "a pending media window must stop discovery"
            );
            view.app_windows_opening = 0;

            view.discovering = true;
            assert!(!view.mesh_discovery_due(now));
        });
    }

    #[test]
    fn re_enabling_clipboard_switch_clears_manual_disconnect() {
        let mut panel = Panel::new(gpui::WindowAppearance::Dark);
        panel.with(|view, _| {
            view.settings.clipboard = false;
            view.clipboard_user_disconnected = true;
            view.toggle_clipboard();
            assert!(view.settings.clipboard);
            assert!(
                !view.clipboard_user_disconnected,
                "turning clipboard back on must allow automatic reconnect"
            );
        });
    }

    #[test]
    fn media_open_pauses_mesh_and_last_media_close_schedules_resume() {
        let mut panel = Panel::new(gpui::WindowAppearance::Dark);
        panel.with(|view, _| {
            view.meshes.synced("9160C327");
            view.clipboard_connecting = true;
            view.had_media_window = true;
            view.pause_mesh_for_media();
            assert!(!view.has_mesh());
            assert!(!view.clipboard_connecting);
            assert!(view.meshes.active.is_empty());
            assert!(
                view.log
                    .iter()
                    .any(|entry| { entry.message.contains("暂停接收端同步连接") })
            );
        });
        panel.with(|view, cx| {
            // The mirror/camera window is still being created asynchronously:
            // polling during this gap must not auto-reconnect and race the
            // media primary's type-14 registration.
            view.app_windows_opening = 1;
            assert!(!view.reconcile_media_windows(cx));
            assert!(view.had_media_window);
        });
        panel.with(|view, cx| {
            // No mirror/camera/pending app windows remain: closing the last
            // media window must schedule the same automatic Mesh resume that
            // macOS performs after its mirror helper exits.
            view.app_windows_opening = 0;
            assert!(view.reconcile_media_windows(cx));
            assert!(!view.had_media_window);
            assert!(
                view.log
                    .iter()
                    .any(|entry| entry.message.contains("恢复同账号同步连接与通知订阅"))
            );
        });
    }

    #[test]
    fn media_pauses_the_type_computer_receiver_mesh_when_notifications_are_off() {
        let mut panel = Panel::new(gpui::WindowAppearance::Dark);
        panel.with(|view, _| {
            view.settings.notification_sync = false;
            view.settings.clipboard = true;
            view.meshes.synced("9160C327");
            view.pause_mesh_for_media();
            assert!(
                !view.has_mesh(),
                "receiver Mesh must stay paused while mirror owns the session"
            );
            assert!(view.media_mesh_paused);
            assert!(view.meshes.active.is_empty());
        });
    }

    fn peer(did: &str, name: &str, ip: &str, same_account: bool) -> Peer {
        peer_with_source(
            did,
            name,
            ip,
            same_account,
            mc_core::peers::PeerSource::Discovery,
        )
    }

    fn peer_with_source(
        did: &str,
        name: &str,
        ip: &str,
        same_account: bool,
        source: mc_core::peers::PeerSource,
    ) -> Peer {
        Peer {
            did: did.to_owned(),
            name: name.to_owned(),
            ip: ip.to_owned(),
            port: 288,
            same_account,
            device_type: None,
            source,
        }
    }

    #[test]
    fn model_editor_survives_refresh_and_restores_advertised_name() {
        let mut panel = Panel::new(gpui::WindowAppearance::Light);
        panel.with(|view, _| {
            let mut p = peer("aabbccdd", "平板", "192.0.2.4", true);
            view.apply_display_name(&mut p);
            view.peers = vec![p];
        });
        panel.click("device-list");
        panel.click("device-edit");
        panel.with(|view, cx| {
            view.model_input
                .update(cx, |input, cx| input.set_text("Xiaomi Pad 6 Pro", cx))
        });
        panel.click("model-save");
        panel.with(|view, _| {
            let mut p = peer("AABBCCDD", "平板", "192.0.2.55", true);
            view.apply_display_name(&mut p);
            assert_eq!(p.name, "Xiaomi Pad 6 Pro");
            assert_eq!(view.peers[0].name, p.name);
            view.peers = vec![p];
        });
        panel.click("device-list");
        panel.click("device-edit");
        panel.with(|view, cx| {
            view.model_input
                .update(cx, |input, cx| input.set_text("", cx))
        });
        panel.click("model-save");
        assert_eq!(panel.read(|v| v.peers[0].name.clone()), "平板");
    }

    #[test]
    fn explorer_stages_only_current_files_and_waits_for_recipient() {
        let mut panel = Panel::new(gpui::WindowAppearance::Light);
        panel.open_tab(Tab::Clipboard);
        panel.with(|view, cx| {
            view.peers = vec![peer("ABCDEF01", "平板", "192.0.2.5", true)];
            view.picked = vec!["stale.txt".into()];
            view.stage_explorer_files(vec!["中文 1.txt".into(), "second.jpg".into()], cx);
            assert_eq!(view.tab, Tab::Clipboard);
            assert_eq!(view.picked, vec![std::path::PathBuf::from("stale.txt")]);
            let batch = view.explorer_batch.as_ref().unwrap();
            assert_eq!(batch.files.len(), 2);
            assert_eq!(batch.files[0], std::path::PathBuf::from("中文 1.txt"));
            assert!(view.pending_send_name.is_empty());
            assert!(!view.service.is_busy());
        });
        panel.with(|view, cx| {
            view.stage_explorer_files(vec![], cx);
            assert!(view.explorer_batch.as_ref().unwrap().files.is_empty());
            assert_eq!(view.picked.len(), 1);
        });
    }

    #[test]
    fn explorer_picker_centers_recipients_and_keeps_footer_clear() {
        let mut panel = Panel::new(gpui::WindowAppearance::Light);
        panel.cx.simulate_resize(recipient::ideal_size());
        panel.with(|view, cx| {
            view.demo = true;
            view.peers = (0..5)
                .map(|i| {
                    peer(
                        &format!("ABCDEF0{i}"),
                        &format!("手机 {i}"),
                        "192.0.2.5",
                        true,
                    )
                })
                .collect();
            view.stage_explorer_files(vec!["中文 1.txt".into(), "旅行照片.jpg".into()], cx);
        });
        let pane = panel.bounds("recipient-files");
        let grid = panel.bounds("recipient-grid");
        let first = panel.bounds("recipient-ABCDEF00");
        let third = panel.bounds("recipient-ABCDEF02");
        let fourth = panel.bounds("recipient-ABCDEF03");
        let last = panel.bounds("recipient-ABCDEF04");
        assert!(close(width(pane), 240.) && right(pane) < left(first));
        assert!(close(top(first), top(third)) && bottom(first) < top(fourth));
        assert!(close(
            (left(fourth) + right(last)) / 2.,
            f32::from(grid.center().x)
        ));
        assert!(bottom(last) < top(panel.bounds("recipient-done")));
        assert!(panel.find("header-action").is_none());
    }

    #[test]
    fn concurrent_mesh_replies_are_independent_and_preserve_files() {
        let mut panel = Panel::new(gpui::WindowAppearance::Light);
        panel.with(|view, _| {
            view.peers = vec![peer("ABCDEF01", "平板", "192.168.1.3", true)];
            view.picked = vec!["queued.txt".into()];
        });
        panel.click("pin-ABCDEF01");
        panel.with(|view, _| {
            assert_eq!(view.settings.pinned_did.as_deref(), Some("ABCDEF01"));
            assert_eq!(view.picked.len(), 1);
            assert!(view.banner.is_none());
            view.meshes
                .pending
                .insert("ABCDEF01".into(), view.now_secs());
            for id in ["FFFFFFFF", "abcdef01", "ffffffff"] {
                view.service
                    .push_event_for_test(ServiceEvent::MeshSynced { did: id.into() });
            }
            view.poll();
            assert_eq!(view.meshes.active.len(), 2);
            assert!(view.meshes.pending.is_empty());
            view.service
                .push_event_for_test(ServiceEvent::ClipboardFailed {
                    error: "timeout".into(),
                });
            view.service
                .push_event_for_test(ServiceEvent::PeerDisconnected {
                    did: "ffffffff".into(),
                });
            view.poll();
            assert_eq!(view.meshes.active.len(), 1);
            assert!(view.meshes.active.contains("ABCDEF01"));
        });
    }

    #[test]
    fn cycle_across_tabs_is_stable_and_does_not_send_staged_files() {
        let mut panel = Panel::new(gpui::WindowAppearance::Dark);
        panel.with(|view, _| {
            view.peers = vec![
                peer("AAAA0001", "同名手机", "192.168.1.2", true),
                peer("AAAA0002", "同名手机", "192.168.1.3", true),
                peer("AAAA0003", "附近设备", "192.168.1.4", false),
            ];
            view.picked.push("pending.txt".into());
            assert_eq!(view.sync_candidates(0.).len(), 2);
            view.meshes.synced("AAAA0001");
        });
        assert_fixed_frame(&mut panel);
        panel.click("device-next");
        panel.with(|view, _| {
            assert_eq!(view.quick_target().unwrap().did, "AAAA0002");
            assert!(view.meshes.active.contains("AAAA0001"));
            assert_eq!(view.picked.len(), 1);
        });
        panel.open_tab(Tab::Clipboard);
        panel.click("device-next");
        panel.with(|view, _| {
            assert_eq!(view.quick_target().unwrap().did, "AAAA0003");
            assert_eq!(view.sync_candidates(0.).len(), 1);
            assert!(view.meshes.active.contains("AAAA0001"));
        });
        panel.click("device-next");
        assert_eq!(
            panel.read(|v| v.settings.pinned_did.clone()).as_deref(),
            Some("AAAA0001")
        );
        panel.open_tab(Tab::Settings);
        panel.click("device-list");
        let choice = panel.bounds("choose-AAAA0002");
        assert!(height(choice) >= 35. && bottom(choice) <= bottom(panel.bounds("target-strip")));
        panel.click("choose-AAAA0002");
        assert_eq!(
            panel.read(|v| v.settings.pinned_did.clone()).as_deref(),
            Some("AAAA0002")
        );
        assert!(!panel.read(|v| v.device_list_open));
    }

    #[test]
    fn missing_target_blocks_fallback_and_manual_disconnect_survives_switch() {
        let mut panel = Panel::new(gpui::WindowAppearance::Light);
        panel.with(|view, cx| {
            view.peers = vec![peer("AA123456", "备用手机", "192.168.1.2", true)];
            view.settings.pinned_did = Some("bb123456".to_owned());
            view.clipboard_user_disconnected = true;
            assert!(view.missing_target());
            assert_eq!(view.sync_candidates(0.).len(), 1);
            assert!(
                view.shelf_send_files_to(vec!["pending.txt".into()], None, cx)
                    .unwrap_err()
                    .contains("首选设备")
            );
        });
        panel.click("device-next");
        panel.with(|view, _| {
            assert!(view.clipboard_user_disconnected);
            assert_eq!(view.quick_target().unwrap().did, "AA123456");
            view.peers.clear();
        });
        panel.click("device-list");
        panel.click("device-auto");
        assert!(panel.read(|v| v.settings.pinned_did.is_none()));
    }

    #[test]
    fn peers_and_duplicate_transfer_names_render() {
        let mut panel = Panel::new(gpui::WindowAppearance::Light);
        panel.with(|view, _| {
            view.peers = vec![
                peer("28DD5FF0", "Xiaomi 16", "192.168.1.2", true),
                peer("11AA22BB", "Xiaomi 15", "192.168.1.3", false),
            ];
            view.picked = (0..6)
                .map(|n| std::path::PathBuf::from(format!("C:/tmp/photo-{n}.jpg")))
                .collect();
            // The same name twice is the macOS screenshot's exact history.
            view.transfers = vec![
                Transfer {
                    direction: Direction::Inbound,
                    name: "hqline.mp4".to_owned(),
                    size: "254.2 MB".to_owned(),
                    peer: None,
                    path: None,
                },
                Transfer {
                    direction: Direction::Inbound,
                    name: "hqline.mp4".to_owned(),
                    size: "1.1 MB".to_owned(),
                    peer: None,
                    path: None,
                },
                Transfer {
                    direction: Direction::Outbound,
                    name: "a.jpg".to_owned(),
                    size: "3.4 MB".to_owned(),
                    peer: Some("Xiaomi 16".to_owned()),
                    path: None,
                },
            ];
            view.status = Status::Running(60562);
            view.did = "4CFD1EE7".to_owned();
            view.account_hash = "1651".to_owned();
        });
        let first = panel.bounds("peer-28DD5FF0");
        let second = panel.bounds("peer-11AA22BB");
        // Every card offers 投屏 inside its right half (never clicked here:
        // that would open a real session to the phone's address).
        for did in ["28DD5FF0", "11AA22BB"] {
            let link = panel.bounds(Box::leak(format!("mirror-{did}").into_boxed_str()));
            let card = panel.bounds(Box::leak(format!("peer-{did}").into_boxed_str()));
            assert!(
                top(link) >= top(card)
                    && bottom(link) <= bottom(card)
                    && close(height(link), 28.0)
                    && left(link) > left(card) + CONTENT_W / 2.0
                    && right(link) <= right(card) - 12.0,
                "{link:?} in {card:?}"
            );
        }
        // Same-account devices expose「独立应用」directly in the action row,
        // before 接力, exactly where the other secondary actions live.
        let independent = panel.bounds("independent-28DD5FF0");
        let relay = panel.bounds("relay-28DD5FF0");
        let first_card = panel.bounds("peer-28DD5FF0");
        assert!(
            left(independent) < left(relay)
                && top(independent) >= top(first_card)
                && bottom(independent) <= bottom(first_card)
                && close(height(independent), 28.0),
            "independent app link {independent:?} should sit before relay {relay:?} in {first_card:?}"
        );
        for card in [first, second] {
            assert!(
                close(width(card), CONTENT_W) && height(card) >= 56.0,
                "{card:?}"
            );
        }
        assert!(
            top(second) > bottom(first),
            "cards stack: {first:?} {second:?}"
        );
        assert_fixed_frame(&mut panel);
        // Staged files turn the send box into a list taller than at rest.
        let send = panel.bounds("send-box");
        assert!(height(send) > 84.0, "{send:?}");
    }

    #[test]
    fn independent_app_card_opens_only_the_compact_picker_window() {
        let mut panel = Panel::new(gpui::WindowAppearance::Dark);
        panel.with(|view, _| {
            view.peers = vec![peer("28DD5FF0", "Xiaomi 16", "192.168.1.2", true)];
            view.status = Status::Running(60562);
        });
        assert!(panel.find("mirror-28DD5FF0").is_some());
        panel.click("independent-28DD5FF0");
        panel.cx.run_until_parked();
        let (mirror_windows, pending, pickers) = panel.read(|view| {
            (
                view.mirror_windows.len(),
                view.pending_app_windows.len(),
                view.app_picker_windows.len(),
            )
        });
        assert_eq!(mirror_windows, 0, "the mirror window must not be opened");
        assert_eq!(
            pending, 0,
            "no app launch happens before the user picks one"
        );
        assert_eq!(pickers, 1, "the compact recent-apps picker is showing");
        panel.with(|view, cx| view.close_app_pickers(cx));
        panel.cx.run_until_parked();
    }

    #[test]
    fn app_checkboxes_save_by_phone_filter_cancel_and_reset() {
        let mut panel = Panel::new(gpui::WindowAppearance::Light);
        panel.with(|view, _| {
            view.peers = vec![
                peer("AA11", "手机", "192.0.2.4", true),
                peer("BB22", "平板", "192.0.2.5", true),
            ];
            view.settings.notification_sync = false;
            view.notification_picker = true;
        });
        panel.open_tab(Tab::Notifications);
        panel.click("notif-sub-settings");
        let open = |panel: &mut Panel, key: &'static str| {
            panel.click_notification_setting(key);
            assert!(panel.find("notif-save").is_some());
        };
        open(&mut panel, "notif-apps-AA11");
        panel.click("notif-select-none");
        panel.click("notif-app-com.tencent.mm");
        panel.click("notif-save");
        assert_eq!(panel.read(RootView::current_tab), Tab::Notifications);
        assert!(panel.find("notif-apps-BB22").is_some());
        panel.with(|view, _| {
            let filters = &view.settings.notification_profiles;
            assert!(filters.permits("aa11", "com.tencent.mm"));
            assert!(!filters.permits("aa11", "com.android.mms"));
            assert!(filters.permits("BB22", "com.android.mms"));
            assert_eq!(filters.0.len(), 1);
        });
        open(&mut panel, "notif-apps-BB22");
        panel.with(|view, cx| {
            view.app_search
                .update(cx, |input, cx| input.set_text("微信", cx))
        });
        assert!(panel.find("notif-app-com.tencent.mm").is_some());
        assert!(panel.find("notif-app-com.android.mms").is_none());
        panel.click("notif-select-none");
        panel.click("notif-save");
        assert!(panel.read(|v| {
            !v.settings
                .notification_profiles
                .permits("bb22", "com.tencent.mm")
                && v.settings
                    .notification_profiles
                    .permits("BB22", "com.android.mms")
        }));
        open(&mut panel, "notif-apps-AA11");
        panel.click("notif-select-all");
        panel.click("notif-cancel");
        assert!(panel.read(|v| {
            !v.settings
                .notification_profiles
                .permits("AA11", "com.android.mms")
        }));
        open(&mut panel, "notif-apps-AA11");
        panel.click("notif-default");
        assert!(
            panel.read(|v| !v.settings.notification_profiles.0.contains_key("AA11")
                && v.settings.notification_profiles.0.contains_key("BB22"))
        );
    }
    #[test]
    fn long_peer_names_leave_the_shelf_drop_target_visible() {
        use crate::drop_shelf::{DropShelfView, SHELF_H, SHELF_W};
        let mut panel = Panel::new(gpui::WindowAppearance::Dark);
        panel.with(|view, _| {
            view.peers = vec![peer(
                "28DD5FF0",
                &"较长的设备名称".repeat(10),
                "192.168.1.2",
                true,
            )];
        });
        let root = panel.view.clone();
        let (_, shelf) = panel
            .cx
            .add_window_view(|window, cx| DropShelfView::new(root, window, cx));
        shelf.simulate_resize(size(px(SHELF_W), px(SHELF_H)));
        shelf.update(|window, app| {
            let _ = window.draw(app);
        });
        let target = shelf.debug_bounds("shelf-drop").unwrap();
        assert!(
            bottom(target) <= SHELF_H && height(target) >= 70.,
            "{target:?}"
        );
    }

    #[test]
    fn notification_picker_clicks_single_multi_none_and_all() {
        let mut panel = Panel::new(gpui::WindowAppearance::Dark);
        panel.with(|view, _| {
            view.peers = vec![
                peer("AA11", "手机", "192.0.2.4", true),
                peer("BB22", "平板", "192.0.2.5", true),
                peer("CC33", "其他账号", "192.0.2.6", false),
            ];
            view.settings.notification_sync = false;
        });
        panel.open_tab(Tab::Notifications);
        panel.click("notif-sub-settings");
        panel.click_notification_setting("notif-picker");
        assert!(panel.read(|v| v.notification_picker));
        assert!(panel.find("notif-source-CC33").is_none());
        panel.click_notification_setting("notif-only-AA11");
        assert!(
            panel.read(|v| v.settings.notification_sources.includes("AA11")
                && !v.settings.notification_sources.includes("BB22"))
        );
        panel.click_notification_setting("notif-source-BB22");
        assert!(
            panel.read(|v| v.settings.notification_sources.includes("BB22")
                && !v.settings.notification_sources.includes("DD44"))
        );
        panel.click_notification_setting("notif-none");
        assert!(panel.read(|v| v.settings.notification_sources.is_empty()));
        panel.click_notification_setting("notif-all");
        assert!(
            panel
                .read(|v| v.settings.notification_sources.0.is_none()
                    && !v.settings.notification_sync)
        );
        panel.click_notification_setting("notif-picker");
        assert!(!panel.read(|v| v.notification_picker));
    }

    #[test]
    fn notification_selection_never_retargets_clipboard_or_file_sharing() {
        let mut panel = Panel::new(gpui::WindowAppearance::Light);
        panel.with(|view, cx| {
            view.peers = vec![
                peer("aa11", "手机", "192.0.2.4", true),
                peer("BB22", "平板", "192.0.2.5", true),
                peer("CC33", "其他账号", "192.0.2.6", false),
            ];
            view.settings.pinned_did = Some("BB22".into());
            view.settings.notification_sync = true;
            view.settings.clipboard = true;
            view.choose_notification_sources(
                NotificationSources(Some([("AA11".into(), "手机".into())].into())),
                cx,
            );
            assert_eq!(view.sync_candidates(0.).len(), 2);
            assert_eq!(view.quick_target().unwrap().did, "BB22");
            view.settings.clipboard = false;
            assert_eq!(view.sync_candidates(0.)[0].0, "AA11");
            assert_eq!(view.sync_candidates(0.).len(), 1);
            view.toggle_notification_source("BB22".into(), "平板".into(), cx);
            assert_eq!(view.sync_candidates(0.).len(), 2);
            view.choose_notification_sources(NotificationSources(Some(Default::default())), cx);
            assert!(view.sync_candidates(0.).is_empty());
            view.service
                .push_event_for_test(ServiceEvent::PhoneNotification {
                    peer_did: "BB22".into(),
                    peer_addr: "".into(),
                    package_name: "test".into(),
                    app_name: "test".into(),
                    device_name: "".into(),
                    title: "hidden-source".into(),
                    content: "".into(),
                    verify_code: None,
                    verify_code_copied: None,
                });
            view.poll();
            assert!(
                !view
                    .log
                    .iter()
                    .any(|entry| entry.message.contains("hidden-source"))
            );
            view.choose_notification_sources(Default::default(), cx);
            assert_eq!(view.sync_candidates(0.).len(), 2);
        });
    }
    #[test]
    fn five_long_device_names_fit_and_a_disconnected_target_never_falls_back() {
        use crate::drop_shelf::{DropShelfView, SHELF_H, SHELF_W};
        let mut panel = Panel::new(gpui::WindowAppearance::Dark);
        panel.with(|view, cx| {
            view.peers = (0..5)
                .map(|i| {
                    peer(
                        &format!("DID{i}"),
                        &format!("Redmi K20 Pro Premium Edition {i}"),
                        "192.0.2.3",
                        true,
                    )
                })
                .collect();
            assert!(
                view.shelf_send_files_to(vec!["pending.txt".into()], Some("OFFLINE"), cx)
                    .unwrap_err()
                    .contains("目标设备")
            );
        });
        let root = panel.view.clone();
        let (_, shelf) = panel
            .cx
            .add_window_view(|w, cx| DropShelfView::new(root, w, cx));
        shelf.simulate_resize(size(px(SHELF_W), px(SHELF_H)));
        shelf.update(|window, app| {
            let _ = window.draw(app);
        });
        let zone = shelf.debug_bounds("shelf-drop").unwrap();
        let last = shelf.debug_bounds("shelf-pill-4").unwrap();
        assert!(
            right(last) < SHELF_W
                && bottom(last) <= top(zone)
                && bottom(zone) <= SHELF_H
                && height(zone) >= 70.,
            "{last:?} {zone:?}"
        );
    }

    #[test]
    fn direct_shelf_cards_keep_content_visible_within_shelf_bounds() {
        use crate::drop_shelf::{DropShelfView, SHELF_H, SHELF_W};
        let mut panel = Panel::new(gpui::WindowAppearance::Dark);
        panel.with(|view, _| {
            view.peers = vec![
                peer("28DD5FF0", "Xiaomi 16", "192.168.1.2", true),
                peer("39EE6AA1", "Redmi Pad", "192.168.1.3", false),
            ];
        });
        let root = panel.view.clone();
        let (_, shelf) = panel
            .cx
            .add_window_view(|window, cx| DropShelfView::new(root, window, cx));

        // Verify both the normal design viewport and an oversized stale viewport
        // (simulating an unresized hidden `CW_USEDEFAULT` Win32 popup).
        for viewport in [size(px(SHELF_W), px(SHELF_H)), size(px(1024.), px(768.))] {
            shelf.simulate_resize(viewport);
            shelf.update(|window, app| {
                let _ = window.draw(app);
            });
            for (idx, (card_id, name_id)) in [
                ("shelf-card-0", "shelf-card-0-name"),
                ("shelf-card-1", "shelf-card-1-name"),
            ]
            .into_iter()
            .enumerate()
            {
                let card = shelf
                    .debug_bounds(card_id)
                    .expect("direct card must render");
                let name = shelf
                    .debug_bounds(name_id)
                    .expect("card device name must render");
                assert!(
                    bottom(card) <= SHELF_H - 10. && height(card) >= 100.,
                    "viewport {viewport:?}: card {idx} clipped or collapsed: {card:?}"
                );
                assert!(
                    top(name) >= top(card)
                        && bottom(name) <= bottom(card)
                        && bottom(name) <= SHELF_H - 10.,
                    "viewport {viewport:?}: card {idx} name pushed outside card: {name:?} in {card:?}"
                );
            }
        }
    }

    fn scroll_settings_into_view(panel: &mut Panel, id: &'static str) {
        let page = panel.bounds(page_selector(Tab::Settings));
        for _ in 0..80 {
            let bounds = panel.bounds(id);
            if top(bounds) >= top(page) && bottom(bounds) <= bottom(page) {
                return;
            }
            let delta = if bottom(bounds) > bottom(page) {
                -6.0
            } else {
                6.0
            };
            panel.scroll(page_selector(Tab::Settings), delta);
        }
    }

    #[test]
    fn settings_log_path_leaves_the_full_action_inside_the_card() {
        for (theme, scale) in [
            (gpui::WindowAppearance::Light, 1.5),
            (gpui::WindowAppearance::Dark, 1.25),
        ] {
            let mut panel = Panel::new(theme);
            panel.cx.simulate_scale_factor_change(scale);
            panel.with(|view, _| {
                view.peers = vec![peer(
                    "AA11",
                    "Redmi K20 Pro Premium Edition",
                    "192.0.2.4",
                    true,
                )];
            });
            panel.open_tab(Tab::Settings);
            scroll_settings_into_view(&mut panel, "settings-open-log");
            let card = panel.bounds("card-service");
            let action = panel.bounds("settings-open-log");
            let track = panel.bounds("hide-panel-on-blur-track");
            assert!(
                close(right(action), right(track)),
                "log action {action:?} outside padding in {card:?}"
            );
            // The inbox link has the same icon box and six full-width characters,
            // without a long path alongside it. Compare in the active font/DPI.
            let inbox = panel.bounds("settings-open-inbox");
            assert!(
                width(action) + 1. >= width(inbox) && close(height(action), 28.),
                "truncated log action {action:?}"
            );
            let path = panel.bounds("settings-log-path");
            assert!(right(path) + 7. <= left(action) && width(path) > 0.);
            assert!(
                close(height(path), ui::CAPTION.line),
                "path should stay on one line: {path:?}"
            );
        }
    }

    #[test]
    fn settings_cards_hold_switches_at_their_right_edge() {
        let mut panel = Panel::new(gpui::WindowAppearance::Light);
        // Short texts on purpose: a card that only *shrinks to* its content
        // looks full width when the default strings happen to be long enough.
        panel.with(|view, _| {
            view.settings.device_name = "X".to_owned();
            view.settings.inbox_dir = Some("C:\\a".to_owned());
        });
        panel.open_tab(Tab::Settings);
        for key in [
            "card-identity",
            "card-transfer",
            "card-mirror-prefs",
            "card-service",
            "card-about",
        ] {
            let card = panel.bounds(key);
            assert!(
                close(left(card), CONTENT_X) && close(width(card), CONTENT_W),
                "{key} {card:?}"
            );
        }
        for (card_key, track_key) in [
            ("card-identity", "discoverable-everyone-track"),
            ("card-identity", "use-account-track"),
            ("card-transfer", "drop-shelf-track"),
            ("card-mirror-prefs", "windows-hello-unlock-track"),
            ("card-service", "launch-at-login-track"),
            ("card-service", "autostart-track"),
            ("card-service", "hide-panel-on-blur-track"),
        ] {
            let card = panel.bounds(card_key);
            let track = panel.bounds(track_key);
            assert!(
                close(width(track), 40.0) && close(height(track), 20.0),
                "{track_key} {track:?}"
            );
            assert!(
                // 16px padding inside the card's 1px border.
                close(right(track), right(card) - 17.0),
                "{track_key} {track:?} in {card_key} {card:?}"
            );
        }
        // Default privacy mode is same-account only; toggling flips & persists.
        assert!(panel.read(|view| !view.settings.discoverable_by_everyone));
        scroll_settings_into_view(&mut panel, "discoverable-everyone-track");
        panel.click("discoverable-everyone-track");
        assert!(panel.read(|view| view.settings.discoverable_by_everyone));
        panel.click("discoverable-everyone-track");
        assert!(panel.read(|view| !view.settings.discoverable_by_everyone));

        let page = panel.bounds(page_selector(Tab::Settings));
        assert!(close(bottom(page), STATUS_TOP), "{page:?}");
        scroll_settings_into_view(&mut panel, "autostart-track");
        panel.click("autostart-track");
        assert!(panel.read(|view| !view.settings.autostart_service));

        // Notification settings now live inside the Notifications tab.
        panel.open_tab(Tab::Notifications);
        panel.click("notif-sub-settings");
        let notif_page = panel.bounds(page_selector(Tab::Notifications));
        for _ in 0..80 {
            let bounds = panel.bounds("notif-sync-track");
            if top(bounds) >= top(notif_page) && bottom(bounds) <= bottom(notif_page) {
                break;
            }
            let delta = if bottom(bounds) > bottom(notif_page) {
                -6.0
            } else {
                6.0
            };
            panel.scroll(page_selector(Tab::Notifications), delta);
        }
        let track = panel.bounds("notif-sync-track");
        assert!(
            top(track) >= top(notif_page) && bottom(track) <= bottom(notif_page),
            "switch {track:?} must be inside the page {notif_page:?} after scrolling"
        );
        panel.click("notif-sync-track");
        let (enabled, log_tail) = panel.read(|view| {
            (
                view.settings.notification_sync,
                view.log
                    .iter()
                    .rev()
                    .take(2)
                    .map(|e| e.message.clone())
                    .collect::<Vec<_>>(),
            )
        });
        assert!(
            enabled,
            "clicking the switch must turn sync on; log: {log_tail:?}"
        );
        assert!(panel.find("notif-picker").is_some());
        assert!(panel.find("notif-devices").is_none());
        assert!(panel.find("notif-open-config").is_none());
        panel.click("notif-sync-track");
        assert!(panel.read(|view| !view.settings.notification_sync));
        assert!(
            panel.read(|view| view.notification_sync.state == "disabled"),
            "the sync state follows the switch"
        );
    }

    #[test]
    fn app_scale_survives_saving_the_main_mirror_layout() {
        let mut panel = Panel::new(gpui::WindowAppearance::Dark);
        let change = panel
            .cx
            .update(|_, app| panel.view.update(app, |_, cx| RootView::scale_changed(cx)));
        panel
            .cx
            .update(|_, app| change(AppDisplayScale::HighRes, app));
        panel.with(|root, _| {
            assert_eq!(root.current_app_display_scale(), AppDisplayScale::HighRes);
            root.settings.mirror_layout.rail_hidden = true;
            root.settings.save();
        });
        let saved = Settings::load();
        assert!(saved.mirror_layout.rail_hidden);
        assert_eq!(saved.app_display_scale, AppDisplayScale::HighRes.as_str());
    }

    #[test]
    fn mirror_volume_accepts_custom_percent_in_settings() {
        let mut panel = Panel::new(gpui::WindowAppearance::Dark);
        panel.open_tab(Tab::Settings);
        scroll_settings_into_view(&mut panel, "save-mirror-volume");

        // Defaults: 100% local volume and 96 phone pixels per wheel line.
        assert_eq!(
            panel.read(|view| view.settings.mirror_default_volume.to_bits()),
            1.0_f32.to_bits()
        );
        assert_eq!(
            panel.read(|view| view.settings.mirror_wheel_pixels_per_line),
            96
        );
        assert_eq!(
            panel.read(|view| view.mirror_wheel_pixels_per_line.load(Ordering::Relaxed)),
            96
        );
        assert!(panel.find("settings-mirror-wheel-input").is_some());
        assert!(panel.find("save-mirror-wheel").is_some());

        // The volume input and Save button are inside the scrolled viewport.
        let page = panel.bounds(page_selector(Tab::Settings));
        for id in [
            "settings-mirror-wheel-input",
            "save-mirror-wheel",
            "settings-mirror-volume-input",
            "save-mirror-volume",
        ] {
            let bounds = panel.bounds(id);
            assert!(
                top(bounds) >= top(page) && bottom(bounds) <= bottom(page),
                "setting {id} is outside the page: {bounds:?} vs {page:?}"
            );
        }

        // Volumes are typed as a percentage and stored as 0.0..=1.0.
        panel.with(|view, cx| {
            view.mirror_volume_input.update(cx, |input, cx| {
                input.set_text("55", cx);
            });
        });
        panel.click("save-mirror-volume");
        assert_eq!(
            panel.read(|view| view.settings.mirror_default_volume.to_bits()),
            0.55_f32.to_bits()
        );
        assert_eq!(
            panel.cx.read(|app| panel
                .view
                .read(app)
                .mirror_default_volume
                .read(app)
                .to_bits()),
            0.55_f32.to_bits()
        );
        let saved = Settings::load();
        assert_eq!(saved.mirror_default_volume.to_bits(), 0.55_f32.to_bits());
        assert_eq!(saved.settings_revision, crate::settings::SETTINGS_REVISION);

        // Out-of-range numbers clamp to the documented bounds and are shown
        // back in canonical form.
        panel.with(|view, cx| {
            view.mirror_volume_input.update(cx, |input, cx| {
                input.set_text("250%", cx);
            });
        });
        panel.click("save-mirror-volume");
        assert_eq!(
            panel.read(|view| view.settings.mirror_default_volume.to_bits()),
            1.0_f32.to_bits()
        );
        // Non-numeric text is rejected, reverts the field and leaves the
        // active setting untouched.
        panel.with(|view, cx| {
            view.mirror_volume_input.update(cx, |input, cx| {
                input.set_text("loud", cx);
            });
        });
        panel.click("save-mirror-volume");
        assert_eq!(
            panel.read(|view| view.settings.mirror_default_volume.to_bits()),
            1.0_f32.to_bits()
        );
        let volume_text = panel.cx.read(|app| {
            panel
                .view
                .read(app)
                .mirror_volume_input
                .read(app)
                .text()
                .to_owned()
        });
        assert_eq!(volume_text, "100");

        // Restore defaults so the isolated file does not leak into other tests.
        panel.with(|view, cx| {
            view.mirror_volume_input.update(cx, |input, cx| {
                input.set_text("100", cx);
            });
        });
        panel.click("save-mirror-volume");
        assert_eq!(
            Settings::load().mirror_default_volume.to_bits(),
            1.0_f32.to_bits()
        );

        // Real pointer + keyboard input, not just programmatic set_text: the
        // numeric field must focus on click and accept typed digits.
        let volume_input = panel.read(|view| view.mirror_volume_input.clone());
        let point = panel.bounds("settings-mirror-volume-input").center();
        panel.cx.simulate_mouse_move(point, None, Modifiers::none());
        panel.cx.simulate_click(point, Modifiers::none());
        panel.draw();
        panel
            .cx
            .simulate_keystrokes("backspace backspace backspace 5 5");
        assert_eq!(
            panel
                .cx
                .read(|app| volume_input.read(app).text().to_owned()),
            "55",
            "clicking the volume input and typing must edit its text"
        );
        panel.click("save-mirror-volume");
        assert_eq!(
            panel.read(|view| view.settings.mirror_default_volume.to_bits()),
            0.55_f32.to_bits()
        );
        panel.with(|view, cx| {
            view.mirror_volume_input.update(cx, |input, cx| {
                input.set_text("100", cx);
            });
        });
        panel.click("save-mirror-volume");
        assert_fixed_frame(&mut panel);
    }

    #[test]
    fn login_page_centres_the_qr_code() {
        let mut panel = Panel::new(gpui::WindowAppearance::Dark);
        let matrix =
            QrMatrix::encode("https://account.xiaomi.com/longPolling/login?qr=abc").expect("qr");
        let modules = matrix.width as f32;
        panel.with(|view, _| {
            view.login = LoginView::Waiting {
                matrix,
                tips: "打开手机小米账号扫一扫".to_owned(),
            };
        });
        assert!(
            panel.find("login-root").is_some(),
            "the login page is showing"
        );
        let qr = panel.bounds("qr-card");
        assert!(
            // 8px padding and a 1px border on each side of the 4px modules.
            close(width(qr), modules * 4.0 + 18.0) && close(height(qr), modules * 4.0 + 18.0),
            "{qr:?}"
        );
        assert!(close(left(qr), (ui::PANEL_W - width(qr)) / 2.0), "{qr:?}");
        let cancel = panel.bounds("cancel-login");
        assert!(
            bottom(cancel) <= ui::PANEL_H + 0.6 && close(height(cancel), 32.0),
            "{cancel:?}"
        );
        panel.click("cancel-login");
        assert!(panel.read(|view| matches!(view.login, LoginView::Idle)));
        assert_fixed_frame(&mut panel);
    }

    #[test]
    fn update_card_shows_status_and_download_link() {
        let mut panel = Panel::new(gpui::WindowAppearance::Dark);
        panel.with(|view, _| {
            view.update_state = UpdateState::Available {
                version: "v9.9.9".to_owned(),
                url: "https://github.com/rmmmhhh/mi-connect-lite-rm/releases/tag/v9.9.9".to_owned(),
            };
        });
        panel.open_tab(Tab::Settings);
        panel.scroll(page_selector(Tab::Settings), -100.0);
        let page = panel.bounds(page_selector(Tab::Settings));
        let card = panel.bounds("card-about");
        for id in ["about-repo", "about-upstream", "about-changelog"] {
            let bounds = panel.bounds(id);
            assert!(
                bounds.origin.x >= card.origin.x
                    && bounds.origin.x + bounds.size.width <= card.origin.x + card.size.width
            );
        }
        let check = panel.bounds("check-updates");
        let link = panel.bounds("open-update");
        assert!(top(check) >= top(card) && bottom(check) <= bottom(card));
        assert!(top(link) >= top(card) && bottom(link) <= bottom(card));
        assert!(
            top(check) >= top(page) && bottom(link) <= bottom(page),
            "update controls should scroll into the page: check={check:?} link={link:?} page={page:?}"
        );

        panel.with(|view, _| view.update_state = UpdateState::UpToDate("v0.2.0".to_owned()));
        assert!(panel.find("check-updates").is_some());
        assert!(
            panel.find("open-update").is_none(),
            "the download link is only shown when an update is available"
        );
        assert_fixed_frame(&mut panel);
    }

    #[test]
    fn compact_panel_preserves_navigation_and_app_actions() {
        let mut panel = Panel::new(gpui::WindowAppearance::Dark);
        panel
            .cx
            .simulate_resize(size(px(ui::PANEL_W), px(ui::PANEL_MIN_H)));
        panel.with(|view, cx| {
            view.peers = vec![peer("AA11", "手机", "192.0.2.4", true)];
            view.tab = Tab::Notifications;
            view.notifications_settings_open = true;
            view.edit_notification_apps("AA11".into(), "手机".into(), cx);
            view.settings.device_name = "很长的本机名称".repeat(20);
        });
        let status = panel.bounds("status-bar");
        assert!(close(bottom(status), ui::PANEL_MIN_H), "{status:?}");
        assert!(bottom(panel.bounds("seg-4")) < top(status));
        assert!(close(
            right(panel.bounds("header-action")),
            ui::PANEL_W - ui::PAGE_PAD
        ));
        let first = panel.bounds("notif-app-com.android.mms");
        let second = panel.bounds("notif-app-com.tencent.mm");
        assert!(right(first) < left(second) && close(top(first), top(second)));
        assert!(bottom(second) < top(panel.bounds("notif-save")));
        assert!(bottom(panel.bounds("notif-save")) < top(status));
        panel.click("notif-cancel");
        assert!(panel.find("notif-save").is_none());
        assert_eq!(panel.read(RootView::current_tab), Tab::Notifications);
        assert!(panel.find("notif-picker").is_some());
        panel.open_tab(Tab::Share);
        assert!(bottom(panel.bounds("send-box")) <= top(status));
    }

    #[test]
    fn every_page_renders_in_both_themes() {
        for appearance in [gpui::WindowAppearance::Light, gpui::WindowAppearance::Dark] {
            let mut panel = Panel::new(appearance);
            for tab in [Tab::Share, Tab::Clipboard, Tab::Account, Tab::Settings] {
                panel.open_tab(tab);
                assert_fixed_frame(&mut panel);
            }
            panel.with(|view, _| {
                view.banner = Some(Banner::error("发送到 Xiaomi 16 失败：连接超时"));
                view.notification_sync = NotificationSync {
                    state: "active".to_owned(),
                    subscribed_count: 12,
                    message: String::new(),
                };
            });
            assert!(panel.find("info-bar").is_some());
            panel.open_tab(Tab::Share);
            panel.with(|view, _| view.discovering = true);
            assert_fixed_frame(&mut panel);
        }
    }
}
