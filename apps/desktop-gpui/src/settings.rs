//! Persisted user preferences for the desktop shell.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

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
    /// Preferred standalone app display scale (`native` / `tablet` / `compact` / `high_res`).
    #[serde(default = "default_app_display_scale")]
    pub app_display_scale: String,
    /// Default local audio playback volume for mirror windows (`0.0` muted .. `1.0`).
    #[serde(default = "default_mirror_volume")]
    pub mirror_default_volume: f32,
    /// User-selectable mouse-wheel travel in phone pixels per host scroll line.
    #[serde(default = "default_mirror_wheel_pixels_per_line")]
    pub mirror_wheel_pixels_per_line: u32,
    /// Whether Windows Hello biometric unlock is advertised to the phone.
    #[serde(default = "default_true")]
    pub windows_hello_unlock: bool,
    /// Unix timestamp (seconds) of the last automatic GitHub release check.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_update_check_unix: Option<u64>,
}

const fn default_true() -> bool {
    true
}

const fn default_mirror_volume() -> f32 {
    DEFAULT_MIRROR_VOLUME
}

const fn default_mirror_wheel_pixels_per_line() -> u32 {
    mc_mirror::input::DEFAULT_WHEEL_SWIPE_PIXELS_PER_LINE
}

/// Current settings schema revision.
pub const SETTINGS_REVISION: u32 = 1;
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
            device_name: "MiConnectLite-Windows".to_owned(),
            clipboard: true,
            autostart_service: true,
            launch_at_login: false,
            inbox_dir: None,
            listen_port: default_listen_port(),
            notification_sync: false,
            notification_sources: Default::default(),
            notification_profiles: Default::default(),
            drop_shelf_enabled: true,
            pinned_did: None,
            model_aliases: Default::default(),
            use_account: true,
            app_display_scale: default_app_display_scale(),
            mirror_default_volume: DEFAULT_MIRROR_VOLUME,
            mirror_wheel_pixels_per_line: mc_mirror::input::DEFAULT_WHEEL_SWIPE_PIXELS_PER_LINE,
            windows_hello_unlock: true,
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
        let mut settings: Self = std::fs::read_to_string(Self::path())
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        let needs_migration = settings.settings_revision < SETTINGS_REVISION;
        settings.migrate();
        if needs_migration {
            // Persist the revision as well as the new volume so later explicit
            // mute choices at 0% are not mistaken for the old silent default.
            settings.save();
        }
        settings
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
        let text = serde_json::to_string_pretty(self)?;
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
    /// The old Windows shell persisted its default of `0.0` whenever any other
    /// setting was saved, leaving every mirror window silent. Revision 0 files
    /// therefore adopt the new audible default; once revision 1 is written, an
    /// explicit choice of 0% is preserved across launches.
    fn migrate(&mut self) {
        if self.settings_revision < SETTINGS_REVISION {
            if self.mirror_default_volume <= 0.000_1 {
                self.mirror_default_volume = DEFAULT_MIRROR_VOLUME;
            }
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
}
