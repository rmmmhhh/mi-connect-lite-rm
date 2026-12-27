//! Persisted user preferences for the desktop shell.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// Primary mirror placement and playback preferences in logical coordinates.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub(crate) struct MirrorLayout {
    /// Last visible, non-maximised normal window (x, y, width, height).
    pub bounds: Option<[f32; 4]>,
    /// Whether the user collapsed the side rail.
    pub rail_hidden: bool,
    /// User-adjusted main window gain. Standalone applications retain their own levels.
    pub last_volume: Option<f32>,
}

impl MirrorLayout {
    pub(crate) fn starting_volume(&self, default: f32) -> f32 {
        self.last_volume
            .filter(|v| v.is_finite())
            .unwrap_or(default)
            .clamp(0., 1.)
    }

    pub(crate) fn opening_bounds(self, cx: &gpui::App) -> gpui::Bounds<gpui::Pixels> {
        let screens = cx.displays();
        let target = self
            .bounds
            .and_then(|[x, y, w, h]| {
                let centre = gpui::point(gpui::px(x + w / 2.), gpui::px(y + h / 2.));
                screens
                    .iter()
                    .find(|display| display.bounds().contains(&centre))
                    .cloned()
            })
            .or_else(|| cx.primary_display());
        let visible = target
            .map(|display| display.visible_bounds())
            .unwrap_or_else(|| {
                gpui::Bounds::new(
                    gpui::point(gpui::px(0.), gpui::px(0.)),
                    gpui::size(gpui::px(1280.), gpui::px(1024.)),
                )
            });
        self.fit(visible)
    }

    fn fit(self, visible: gpui::Bounds<gpui::Pixels>) -> gpui::Bounds<gpui::Pixels> {
        use gpui::{Bounds, point, px, size};
        let left = f32::from(visible.left()) + 8.;
        let top = f32::from(visible.top()) + 8.;
        let max_w = (f32::from(visible.size.width) - 16.).max(320.);
        let max_h = (f32::from(visible.size.height) - 52.).max(540.);
        let saved = self
            .bounds
            .filter(|r| r.iter().all(|v| v.is_finite()) && r[2] >= 320. && r[3] >= 540.);
        let [x, y, w, h] = saved.unwrap_or([
            left + (max_w - 468.) / 2.,
            top + (max_h - 950.) / 2.,
            468.,
            950.,
        ]);
        let w = w.min(max_w);
        let h = h.min(max_h);
        Bounds::new(
            point(
                px(x.clamp(left, left + (max_w - w))),
                px(y.clamp(top, top + (max_h - h))),
            ),
            size(px(w), px(h)),
        )
    }
}

/// User preferences stored as JSON under the roaming app-data directory.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Schema revision of this file. Files written before the audible-by-default
    /// mirror change have no revision (0) and are migrated once by [`Self::load`].
    #[serde(default)]
    pub settings_revision: u32,
    /// Name advertised over mDNS and shown in Xiaomi Share.
    pub device_name: String,
    /// Selected Lyra computer `device_type` advertised to Xiaomi phones
    /// (`21` OtherPc by default on Windows; `13..=17` Mac models).
    #[serde(default = "default_device_type")]
    pub device_type: u8,
    /// Whether the cross-device clipboard channel is served.
    pub clipboard: bool,
    /// Whether the receiver starts with the shell.
    pub autostart_service: bool,
    /// Whether Windows launches the shell at login (mirrors the HKCU Run
    /// value; the registry is the truth, this is what the toggle shows).
    pub launch_at_login: bool,
    /// Directory received files are published to; `None` uses the default
    /// `%USERPROFILE%\Downloads\MiConnect`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inbox_dir: Option<String>,
    /// UDP port the receiver binds.
    ///
    /// Fixed rather than ephemeral: the phone remembers the port it discovered
    /// and keeps dialling it, so a restart that moved to a new port broke
    /// sharing until the phone forgot the device. 0 means "pick one".
    #[serde(default = "default_listen_port")]
    pub listen_port: u16,
    /// Whether lock-screen phone notifications are forwarded to Windows toasts
    /// (`notifi_trans`, same-account phones only). Off by default: the phone
    /// must approve the subscription on first use.
    pub notification_sync: bool,
    /// None selects all same-account devices, including future arrivals.
    pub notification_sources: mc_core::notification::NotificationSources,
    /// Per-device overrides for phone notification subscriptions.
    pub notification_profiles: mc_core::notification::NotificationProfiles,
    /// Whether dragging files from Explorer pops the floating quick-send shelf.
    #[serde(default = "default_true")]
    pub drop_shelf_enabled: bool,
    /// Whether clicking outside the main panel dismisses it like a Win11
    /// flyout. Disable this to keep the panel open while working in other apps.
    #[serde(default = "default_true")]
    pub hide_panel_on_blur: bool,
    /// Preferred phone short DID pinned by the user, sorted first and used by
    /// the quick-send shelf and clipboard auto-connect.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_did: Option<String>,
    /// Local model overrides indexed by the uppercase short device ID.
    pub model_aliases: std::collections::BTreeMap<String, String>,
    /// Whether the Xiaomi account certificate bundle is used (turning this off
    /// switches back to anonymous `00 40 0e` discovery).
    #[serde(default = "default_true")]
    pub use_account: bool,
    /// Whether all Xiaomi devices on the LAN can discover and send to this PC.
    ///
    /// Defaults to `false` (same-account only): suppresses multicast mDNS
    /// announcements, replies unicast only to verified same-account peer IPs,
    /// and rejects unsolicited connections from non-same-account peers.
    #[serde(default)]
    pub discoverable_by_everyone: bool,
    /// Preferred standalone app display scale (`native` / `tablet` / `compact` / `high_res`).
    #[serde(default = "default_app_display_scale")]
    pub app_display_scale: String,
    /// Default local audio playback volume for mirror windows (`0.0` muted .. `1.0`).
    #[serde(default = "default_mirror_volume")]
    pub mirror_default_volume: f32,
    /// Last normal mirror layout, saved separately from the media session.
    pub(crate) mirror_layout: MirrorLayout,
    /// User-selectable mouse-wheel travel in phone pixels per host scroll line.
    #[serde(default = "default_mirror_wheel_pixels_per_line")]
    pub mirror_wheel_pixels_per_line: u32,
    /// Whether Windows Hello biometric unlock is advertised to the phone.
    #[serde(default = "default_true")]
    pub windows_hello_unlock: bool,
    /// Notification presentation mode (`custom` / `system` / `off`).
    /// Kept in sync with [`Self::notification_prefs`] for backwards compatibility.
    #[serde(default)]
    pub notification_style: mc_core::file_notification::NotificationStyle,
    /// Full custom notification preferences (style, sound, duration, per-event toggles).
    #[serde(default)]
    pub notification_prefs: mc_core::notification_center::NotificationPreferences,
    /// Unix timestamp (seconds) of the last automatic GitHub release check.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_update_check_unix: Option<u64>,
}

const fn default_true() -> bool {
    true
}

const fn default_device_type() -> u8 {
    mc_proto::platform::default_lyra_device_type()
}

const fn default_mirror_volume() -> f32 {
    DEFAULT_MIRROR_VOLUME
}

const fn default_mirror_wheel_pixels_per_line() -> u32 {
    mc_mirror::input::DEFAULT_WHEEL_SWIPE_PIXELS_PER_LINE
}

/// Current settings schema revision.
pub const SETTINGS_REVISION: u32 = 2;
/// Default local mirror volume: audible at full volume instead of the old mute.
pub const DEFAULT_MIRROR_VOLUME: f32 = 1.0;
/// Upper bound for the percent value accepted by the mirror-volume input.
pub const MAX_MIRROR_VOLUME: f32 = 1.0;

/// Rounds a `0.0..=1.0` local mirror volume to the percentage shown in Settings.
#[must_use]
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub fn mirror_volume_percent(volume: f32) -> u32 {
    (volume.clamp(0.0, MAX_MIRROR_VOLUME) * 100.0).round() as u32
}

fn default_app_display_scale() -> String {
    mc_core::mirror::AppDisplayScale::default()
        .as_str()
        .to_owned()
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            settings_revision: SETTINGS_REVISION,
            device_name: mc_daemon::platform::host_name()
                .unwrap_or_else(|| "MiConnectLite-Windows".to_owned()),
            device_type: default_device_type(),
            clipboard: true,
            autostart_service: true,
            launch_at_login: false,
            inbox_dir: None,
            listen_port: default_listen_port(),
            notification_sync: false,
            notification_sources: Default::default(),
            notification_profiles: Default::default(),
            drop_shelf_enabled: true,
            hide_panel_on_blur: true,
            pinned_did: None,
            model_aliases: Default::default(),
            use_account: true,
            discoverable_by_everyone: false,
            app_display_scale: default_app_display_scale(),
            mirror_default_volume: DEFAULT_MIRROR_VOLUME,
            mirror_layout: MirrorLayout::default(),
            mirror_wheel_pixels_per_line: mc_mirror::input::DEFAULT_WHEEL_SWIPE_PIXELS_PER_LINE,
            windows_hello_unlock: true,
            notification_style: mc_core::file_notification::NotificationStyle::Custom,
            notification_prefs: mc_core::notification_center::NotificationPreferences::default(),
            last_update_check_unix: None,
        }
    }
}

impl Settings {
    /// Path of the settings file under the roaming app-data directory.
    #[must_use]
    pub fn path() -> PathBuf {
        let base = std::env::var_os("APPDATA").map_or_else(|| PathBuf::from("."), PathBuf::from);
        base.join("MiConnectLite").join("settings.json")
    }

    /// Loads the settings, falling back to defaults on any error.
    #[must_use]
    pub fn load() -> Self {
        let raw = std::fs::read_to_string(Self::path()).ok();
        let has_notif_prefs = raw
            .as_deref()
            .and_then(|text| serde_json::from_str::<serde_json::Value>(text).ok())
            .and_then(|val| val.get("notification_prefs").cloned())
            .is_some();
        let mut settings: Self = raw
            .as_deref()
            .and_then(|text| serde_json::from_str(text).ok())
            .unwrap_or_default();
        if !has_notif_prefs {
            // Preserve the user's earlier `notification_style` choice on upgrade.
            settings.notification_prefs.style = settings.notification_style;
        } else {
            settings.notification_style = settings.notification_prefs.style;
        }
        settings.notification_prefs.duration_secs =
            settings.notification_prefs.effective_duration_secs();
        let needs_migration = settings.settings_revision < SETTINGS_REVISION;
        settings.migrate();
        if needs_migration {
            // Persist the revision as well as the new volume so later explicit
            // mute choices at 0% are not mistaken for the old silent default.
            settings.save();
        }
        settings.device_type = mc_proto::platform::set_lyra_device_type(settings.device_type);
        settings
    }

    /// Validated `lyraDeviceType` selected in Settings.
    #[must_use]
    pub const fn effective_device_type(&self) -> u8 {
        mc_proto::platform::normalize_lyra_device_type(self.device_type)
    }

    /// Writes the settings back to disk, ignoring failures.
    pub fn save(&self) {
        let _ = self.try_save();
    }

    pub fn try_save(&self) -> std::io::Result<()> {
        let path = Self::path();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut persisted = self.clone();
        persisted.notification_style = persisted.notification_prefs.style;
        persisted.notification_prefs.duration_secs =
            persisted.notification_prefs.effective_duration_secs();
        let text = serde_json::to_string_pretty(&persisted)?;
        std::fs::write(path, text)
    }

    /// Default directory received files are published to.
    #[must_use]
    pub fn default_inbox_dir() -> PathBuf {
        std::env::var_os("USERPROFILE")
            .map_or_else(std::env::temp_dir, PathBuf::from)
            .join("Downloads")
            .join("MiConnect")
    }

    /// Effective inbox: the user's choice when set, otherwise the default.
    #[must_use]
    pub fn inbox_dir(&self) -> PathBuf {
        self.inbox_dir
            .as_ref()
            .map_or_else(Self::default_inbox_dir, PathBuf::from)
    }

    /// Effective mouse-wheel travel per line, clamped to the Settings range.
    #[must_use]
    pub fn effective_mirror_wheel_pixels_per_line(&self) -> u32 {
        self.mirror_wheel_pixels_per_line.clamp(
            mc_mirror::input::MIN_WHEEL_SWIPE_PIXELS_PER_LINE,
            mc_mirror::input::MAX_WHEEL_SWIPE_PIXELS_PER_LINE,
        )
    }

    /// Mirror volume clamped to `0.0..=1.0`.
    #[must_use]
    pub fn effective_mirror_volume(&self) -> f32 {
        self.mirror_default_volume.clamp(0.0, 1.0)
    }

    /// One-time migration of files written by older versions.
    ///
    /// * Revision 0 persisted a muted `mirror_default_volume: 0.0` default;
    ///   revision 1 adopts the audible default while preserving later explicit
    ///   mutes.
    /// * Revision 1 and older persisted the hardcoded `"MiConnectLite-Windows"`
    ///   device name, making two Windows PCs look identical in nearby-device
    ///   lists; revision 2 replaces that untouched default with the real host
    ///   name while preserving custom names.
    fn migrate(&mut self) {
        if self.settings_revision < 1 && self.mirror_default_volume <= 0.000_1 {
            self.mirror_default_volume = DEFAULT_MIRROR_VOLUME;
        }
        if self.settings_revision < 2 && self.device_name == "MiConnectLite-Windows" {
            self.device_name = mc_daemon::platform::host_name()
                .unwrap_or_else(|| "MiConnectLite-Windows".to_owned());
        }
        if self.settings_revision < SETTINGS_REVISION {
            self.settings_revision = SETTINGS_REVISION;
        }
        self.mirror_default_volume = self.effective_mirror_volume();
    }
}

/// Port the receiver binds unless the user overrides it.
///
/// Matches the range Xiaomi's own client uses so the value looks plausible to
/// the peer; the exact number does not matter as long as it is stable.
#[must_use]
pub const fn default_listen_port() -> u16 {
    60562
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_display_and_old_settings_restore_a_visible_normal_window() {
        use gpui::{Bounds, point, px, size};
        let s: Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(s.mirror_layout, MirrorLayout::default());
        assert_eq!(s.mirror_layout.starting_volume(0.33), 0.33);
        let legacy: Settings = serde_json::from_str(
            r#"{"mirror_layout":{"auto_hide":true,"hide_nav":true,"last_volume":0.4}}"#,
        )
        .unwrap();
        let saved = serde_json::to_value(legacy.mirror_layout).unwrap();
        assert!(saved.get("auto_hide").is_none() && saved.get("hide_nav").is_none());
        assert_eq!(legacy.mirror_layout.starting_volume(1.), 0.4);
        let area = Bounds::new(point(px(-1280.), px(0.)), size(px(1280.), px(720.)));
        let layout = MirrorLayout {
            bounds: Some([3000., 2000., 900., 1800.]),
            rail_hidden: true,
            last_volume: Some(0.04),
        };
        let result = layout.fit(area);
        assert_eq!(layout.starting_volume(1.), 0.04);
        assert!(area.contains(&result.origin));
        assert!(result.bottom() < area.bottom());
        assert!(result.right() < area.right());
        let json = serde_json::to_string(&layout).unwrap();
        assert_eq!(serde_json::from_str::<MirrorLayout>(&json).unwrap(), layout);
    }

    #[test]
    fn mirror_volume_defaults_to_full_and_clamps() {
        let mut settings = Settings::default();
        assert_eq!(settings.mirror_default_volume, 1.0);

        settings.mirror_default_volume = 1.5;
        assert_eq!(settings.effective_mirror_volume(), 1.0);
        settings.mirror_default_volume = -0.5;
        assert_eq!(settings.effective_mirror_volume(), 0.0);
    }

    #[test]
    fn legacy_wheel_speed_setting_is_ignored_after_switching_to_raw_scroll() {
        let settings: Settings = serde_json::from_str(
            r#"{"device_name":"old","mirror_wheel_lines":240,"mirror_default_volume":0.7}"#,
        )
        .expect("legacy settings still load");
        assert_eq!(settings.device_name, "old");
        assert_eq!(settings.mirror_default_volume, 0.7);
    }

    #[test]
    fn revision_zero_migrates_the_old_muted_default_to_audible() {
        let mut old: Settings = serde_json::from_str(
            r#"{"device_name":"old","mirror_default_volume":0.0,"mirror_wheel_lines":30}"#,
        )
        .expect("old settings");
        assert_eq!(old.settings_revision, 0);
        old.migrate();
        assert_eq!(old.settings_revision, SETTINGS_REVISION);
        assert_eq!(old.mirror_default_volume, 1.0);
    }

    #[test]
    fn explicit_mute_at_the_current_revision_is_preserved() {
        let mut settings: Settings =
            serde_json::from_str(r#"{"settings_revision":1,"mirror_default_volume":0.0}"#)
                .expect("current settings");
        settings.migrate();
        assert_eq!(settings.mirror_default_volume, 0.0);
        assert_eq!(settings.settings_revision, SETTINGS_REVISION);
    }

    #[test]
    fn hide_panel_on_blur_defaults_on_and_preserves_an_explicit_choice() {
        assert!(Settings::default().hide_panel_on_blur);
        let legacy: Settings = serde_json::from_str(r#"{"device_name":"old"}"#).unwrap();
        assert!(legacy.hide_panel_on_blur);
        let pinned: Settings = serde_json::from_str(r#"{"hide_panel_on_blur":false}"#).unwrap();
        assert!(!pinned.hide_panel_on_blur);
    }

    #[test]
    fn discoverable_by_everyone_defaults_off_and_preserves_explicit_choice() {
        assert!(!Settings::default().discoverable_by_everyone);
        let legacy: Settings = serde_json::from_str(r#"{"device_name":"old"}"#).unwrap();
        assert!(!legacy.discoverable_by_everyone);
        let everyone: Settings =
            serde_json::from_str(r#"{"discoverable_by_everyone":true}"#).unwrap();
        assert!(everyone.discoverable_by_everyone);
    }

    #[test]
    fn revision_one_migrates_legacy_default_windows_name_but_preserves_custom_name() {
        let mut legacy: Settings = serde_json::from_str(
            r#"{"settings_revision":1,"device_name":"MiConnectLite-Windows"}"#,
        )
        .unwrap();
        legacy.migrate();
        assert_eq!(legacy.settings_revision, SETTINGS_REVISION);
        if let Some(host) = mc_daemon::platform::host_name() {
            assert_eq!(legacy.device_name, host);
        }

        let mut custom: Settings =
            serde_json::from_str(r#"{"settings_revision":1,"device_name":"Office-PC"}"#).unwrap();
        custom.migrate();
        assert_eq!(custom.settings_revision, SETTINGS_REVISION);
        assert_eq!(custom.device_name, "Office-PC");

        let mut explicit: Settings = serde_json::from_str(
            r#"{"settings_revision":2,"device_name":"MiConnectLite-Windows"}"#,
        )
        .unwrap();
        explicit.migrate();
        assert_eq!(explicit.device_name, "MiConnectLite-Windows");
    }
}
