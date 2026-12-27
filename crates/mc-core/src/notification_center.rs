//! Cross-platform notification customization, sound presets, event routing
//! preferences, and clickable notification history shared by desktop clients.

use serde::{Deserialize, Serialize};

use crate::file_notification::NotificationStyle;

/// Default auto-dismiss duration (seconds) for custom notification banners.
pub const DEFAULT_NOTIFICATION_DURATION_SECS: u16 = 6;
/// Minimum configurable notification duration in seconds.
pub const MIN_NOTIFICATION_DURATION_SECS: u16 = 2;
/// Maximum configurable notification duration in seconds.
pub const MAX_NOTIFICATION_DURATION_SECS: u16 = 30;
/// Maximum number of notification history entries retained in memory.
pub const MAX_NOTIFICATION_HISTORY: usize = 80;

/// Logical category of an application notification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotificationCategory {
    /// Incoming file transfer from phone/peer to this computer.
    FileReceive,
    /// Outgoing file transfer from this computer to phone/peer.
    FileSend,
    /// Incoming file offer awaiting explicit user approval on this computer.
    FileApproval,
    /// Remote device link or same-account mesh connect/disconnect state.
    Connection,
    /// Cross-device clipboard incoming or outgoing sync update.
    Clipboard,
    /// Forwarded phone lock-screen notification (`notifi_trans`).
    PhoneMessage,
    /// General warning or system status alert.
    System,
}

impl NotificationCategory {
    /// Compact localized badge label shown in notification cards and history.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::FileReceive => "文件接收",
            Self::FileSend => "文件发送",
            Self::FileApproval => "传输审批",
            Self::Connection => "连接状态",
            Self::Clipboard => "剪贴板",
            Self::PhoneMessage => "手机通知",
            Self::System => "系统提醒",
        }
    }
}

/// Filter buckets displayed at the top of the notification history tab.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotificationFilter {
    /// Show every notification category.
    #[default]
    All,
    /// File receive, send, and transfer approval notifications.
    Files,
    /// Remote device connect/disconnect notifications.
    Connection,
    /// Cross-device clipboard sync notifications.
    Clipboard,
    /// Forwarded phone lock-screen notifications.
    Phone,
}

impl NotificationFilter {
    /// Localized tab chip label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::All => "全部",
            Self::Files => "文件",
            Self::Connection => "连接",
            Self::Clipboard => "剪贴板",
            Self::Phone => "手机",
        }
    }

    /// Returns whether `category` belongs to this filter bucket.
    #[must_use]
    pub const fn matches(self, category: NotificationCategory) -> bool {
        match self {
            Self::All => true,
            Self::Files => matches!(
                category,
                NotificationCategory::FileReceive
                    | NotificationCategory::FileSend
                    | NotificationCategory::FileApproval
            ),
            Self::Connection => matches!(category, NotificationCategory::Connection),
            Self::Clipboard => matches!(category, NotificationCategory::Clipboard),
            Self::Phone => matches!(category, NotificationCategory::PhoneMessage),
        }
    }
}

/// Built-in system notification sound presets mapped to OS sound aliases.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SystemSoundPreset {
    /// OS default notification tone.
    #[default]
    Default,
    /// Crisp mail / arrival chime.
    Mail,
    /// Calendar reminder tone.
    Reminder,
    /// Instant message pop tone.
    Im,
    /// Soft exclamation / chime tone.
    Chime,
}

impl SystemSoundPreset {
    /// Win32 `PlaySoundW` system sound alias (`SND_ALIAS`).
    #[must_use]
    pub const fn windows_sound_alias(self) -> &'static str {
        match self {
            Self::Default => "SystemNotification",
            Self::Mail => "MailBeep",
            Self::Reminder => "SystemExclamation",
            Self::Im => "SystemAsterisk",
            Self::Chime => "SystemDefault",
        }
    }

    /// Windows `WinRT` Toast `<audio src="..."/>` URI.
    #[must_use]
    pub const fn windows_toast_audio_uri(self) -> &'static str {
        match self {
            Self::Default => "ms-winsoundevent:Notification.Default",
            Self::Mail => "ms-winsoundevent:Notification.Mail",
            Self::Reminder => "ms-winsoundevent:Notification.Reminder",
            Self::Im => "ms-winsoundevent:Notification.IM",
            Self::Chime => "ms-winsoundevent:Notification.SMS",
        }
    }

    /// macOS `NSSound(named:)` built-in system sound name (`Pop` = "Bubble").
    #[must_use]
    pub const fn macos_sound_name(self) -> &'static str {
        match self {
            Self::Default => "Pop",
            Self::Mail => "Ping",
            Self::Reminder => "Glass",
            Self::Im => "Purr",
            Self::Chime => "Submarine",
        }
    }
}

/// Source of the notification alert sound.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum NotificationSound {
    /// Built-in operating system sound preset.
    System(SystemSoundPreset),
    /// User-selected local audio file path (e.g. `.wav`).
    CustomFile(String),
}

impl Default for NotificationSound {
    fn default() -> Self {
        Self::System(SystemSoundPreset::Default)
    }
}

/// File-transfer notification & approval toggles (serialized flat inside
/// [`NotificationPreferences`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TransferNotificationSwitches {
    /// Notify on incoming file transfers (phone -> computer).
    pub notify_file_receive: bool,
    /// Notify on outgoing file transfers (computer -> phone).
    pub notify_file_send: bool,
    /// Require explicit user approval on this computer before accepting incoming file offers.
    pub require_transfer_approval: bool,
}

impl Default for TransferNotificationSwitches {
    fn default() -> Self {
        Self {
            notify_file_receive: true,
            notify_file_send: true,
            require_transfer_approval: false,
        }
    }
}

/// Connection, clipboard, and phone-message notification toggles (serialized
/// flat inside [`NotificationPreferences`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct EventNotificationSwitches {
    /// Notify when remote devices connect or disconnect.
    pub notify_connection: bool,
    /// Notify when clipboard text is synced between devices.
    pub notify_clipboard: bool,
    /// Notify on forwarded phone lock-screen notifications (when phone sync is enabled).
    pub notify_phone_messages: bool,
}

impl Default for EventNotificationSwitches {
    fn default() -> Self {
        Self {
            notify_connection: true,
            notify_clipboard: true,
            notify_phone_messages: true,
        }
    }
}

/// Per-category sound switches for file transfer and connection alerts
/// (serialized flat inside [`NotificationPreferences`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CoreSoundSwitches {
    /// Play sound on file receive, file send, and incoming transfer approval alerts.
    pub sound_file: bool,
    /// Play sound on remote peer connect / disconnect alerts.
    pub sound_connection: bool,
}

impl Default for CoreSoundSwitches {
    fn default() -> Self {
        Self {
            sound_file: true,
            sound_connection: true,
        }
    }
}

/// Per-category sound switches for clipboard and forwarded phone notifications
/// (serialized flat inside [`NotificationPreferences`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MessageSoundSwitches {
    /// Play sound on clipboard sync alerts.
    pub sound_clipboard: bool,
    /// Play sound on forwarded phone lock-screen notifications.
    pub sound_phone: bool,
}

impl Default for MessageSoundSwitches {
    fn default() -> Self {
        Self {
            sound_clipboard: true,
            sound_phone: true,
        }
    }
}

/// User-customizable notification preferences shared across platforms.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NotificationPreferences {
    /// Presentation style (`custom` / `system` / `off`).
    pub style: NotificationStyle,
    /// Whether notification alert audio is played.
    pub sound_enabled: bool,
    /// Selected system sound preset or custom audio file.
    pub sound: NotificationSound,
    /// Custom notification auto-dismiss duration in seconds (`2..=30`, default `6`).
    pub duration_secs: u16,
    /// File receive, file send, and incoming transfer approval toggles.
    #[serde(flatten)]
    pub transfer: TransferNotificationSwitches,
    /// Remote connection, clipboard sync, and phone notification toggles.
    #[serde(flatten)]
    pub events: EventNotificationSwitches,
    /// Independent sound toggles for file and connection notifications.
    #[serde(flatten)]
    pub core_sounds: CoreSoundSwitches,
    /// Independent sound toggles for clipboard and phone notifications.
    #[serde(flatten)]
    pub message_sounds: MessageSoundSwitches,
}

impl Default for NotificationPreferences {
    fn default() -> Self {
        Self {
            style: NotificationStyle::Custom,
            sound_enabled: true,
            sound: NotificationSound::default(),
            duration_secs: DEFAULT_NOTIFICATION_DURATION_SECS,
            transfer: TransferNotificationSwitches::default(),
            events: EventNotificationSwitches::default(),
            core_sounds: CoreSoundSwitches::default(),
            message_sounds: MessageSoundSwitches::default(),
        }
    }
}

impl NotificationPreferences {
    /// Returns the effective banner duration clamped to `MIN..=MAX` seconds.
    #[must_use]
    pub const fn effective_duration_secs(&self) -> u16 {
        clamp_duration_secs(self.duration_secs)
    }

    /// Returns a normalized copy with `duration_secs` clamped into bounds.
    #[must_use]
    pub fn normalized(mut self) -> Self {
        self.duration_secs = self.effective_duration_secs();
        self
    }

    /// Returns whether a popup/toast should be presented for `category`.
    ///
    /// Note that incoming transfer approval requests are always surfaced when
    /// `require_transfer_approval` is enabled (even if regular notifications
    /// are muted, the user still needs to accept or reject the transfer).
    #[must_use]
    pub const fn should_show_popup(&self, category: NotificationCategory) -> bool {
        if matches!(category, NotificationCategory::FileApproval) {
            return self.transfer.require_transfer_approval;
        }
        if matches!(self.style, NotificationStyle::Off) {
            return false;
        }
        self.is_category_enabled(category)
    }

    /// Returns whether `category` is enabled in the user's event switches.
    #[must_use]
    pub const fn is_category_enabled(&self, category: NotificationCategory) -> bool {
        match category {
            NotificationCategory::FileReceive => self.transfer.notify_file_receive,
            NotificationCategory::FileSend => self.transfer.notify_file_send,
            NotificationCategory::FileApproval => self.transfer.require_transfer_approval,
            NotificationCategory::Connection => self.events.notify_connection,
            NotificationCategory::Clipboard => self.events.notify_clipboard,
            NotificationCategory::PhoneMessage => self.events.notify_phone_messages,
            NotificationCategory::System => true,
        }
    }

    /// Returns whether alert audio should play for `category`.
    #[must_use]
    pub const fn should_play_sound(&self, category: NotificationCategory) -> bool {
        if !self.sound_enabled {
            return false;
        }
        match category {
            NotificationCategory::FileReceive
            | NotificationCategory::FileSend
            | NotificationCategory::FileApproval => self.core_sounds.sound_file,
            NotificationCategory::Connection => self.core_sounds.sound_connection,
            NotificationCategory::Clipboard => self.message_sounds.sound_clipboard,
            NotificationCategory::PhoneMessage => self.message_sounds.sound_phone,
            NotificationCategory::System => true,
        }
    }

    /// Returns the custom audio file path when configured and non-empty.
    #[must_use]
    pub fn custom_sound_path(&self) -> Option<&str> {
        match &self.sound {
            NotificationSound::CustomFile(path) if !path.trim().is_empty() => Some(path.trim()),
            _ => None,
        }
    }
}

/// Clamps a user-supplied notification lifetime in seconds to the supported range.
#[must_use]
pub const fn clamp_duration_secs(secs: u16) -> u16 {
    if secs < MIN_NOTIFICATION_DURATION_SECS {
        MIN_NOTIFICATION_DURATION_SECS
    } else if secs > MAX_NOTIFICATION_DURATION_SECS {
        MAX_NOTIFICATION_DURATION_SECS
    } else {
        secs
    }
}

/// Click action associated with both live banners and notification history rows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum NotificationAction {
    /// Open Finder / Explorer and highlight the received files.
    RevealFiles {
        /// File paths to select.
        paths: Vec<String>,
        /// Containing directory fallback when files were moved/removed.
        fallback_dir: String,
    },
    /// Open a synced phone application in a standalone mirror window.
    OpenPhoneApp {
        /// Target phone short DID.
        peer_did: String,
        /// Target phone `ip:port` socket address.
        peer_addr: String,
        /// Android package name.
        package_name: String,
        /// Display name of the app.
        app_name: String,
    },
    /// Copy clipboard text back to the local pasteboard and switch to Clipboard.
    CopyClipboardText {
        /// Full or preview text to copy.
        text: String,
    },
    /// Switch the main window to a named tab (`"share"`, `"clipboard"`, `"notifications"`).
    OpenTab {
        /// Target tab identifier.
        tab: String,
    },
    /// Pending incoming file transfer offer awaiting Accept / Reject.
    ApproveTransfer {
        /// Correlation ID matching `ServiceCommand::RespondFileOffer`.
        offer_id: u64,
    },
}

/// Resolution status for an interactive approval notification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalState {
    /// Waiting for user choice.
    Pending,
    /// User accepted the transfer.
    Accepted,
    /// User rejected the transfer.
    Rejected,
}

/// One item stored in [`NotificationHistory`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotificationRecord {
    /// Stable identifier (matching coalesced notifications so updates replace in place).
    pub id: String,
    /// Notification category for badges and filtering.
    pub category: NotificationCategory,
    /// Primary heading.
    pub title: String,
    /// Optional accent subtitle (e.g. verification code or click hint).
    pub subtitle: Option<String>,
    /// Secondary detail text.
    pub body: String,
    /// Short local wall-clock time label (e.g. `"18:35"`).
    pub time_label: String,
    /// Accent tone (`true` = success green, `false` = system accent).
    pub success: bool,
    /// Whether this record has not yet been viewed in the Notifications tab.
    pub unread: bool,
    /// Optional clickable action executed when the user clicks this history card.
    pub action: Option<NotificationAction>,
    /// Optional approval resolution state when `category == FileApproval`.
    pub approval: Option<ApprovalState>,
}

/// Bounded newest-first notification history shared across desktop clients.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotificationHistory {
    items: Vec<NotificationRecord>,
}

impl NotificationHistory {
    /// Inserts a new record at the top, or replaces an existing record with the same `id`.
    pub fn record(&mut self, item: NotificationRecord) {
        if let Some(pos) = self.items.iter().position(|cur| cur.id == item.id) {
            self.items.remove(pos);
        }
        self.items.insert(0, item);
        self.items.truncate(MAX_NOTIFICATION_HISTORY);
    }

    /// All recorded notifications, newest first.
    #[must_use]
    pub fn items(&self) -> &[NotificationRecord] {
        &self.items
    }

    /// Filtered view matching `filter`, newest first.
    pub fn filtered(
        &self,
        filter: NotificationFilter,
    ) -> impl Iterator<Item = &NotificationRecord> {
        self.items
            .iter()
            .filter(move |item| filter.matches(item.category))
    }

    /// Number of unread notification entries.
    #[must_use]
    pub fn unread_count(&self) -> usize {
        self.items.iter().filter(|item| item.unread).count()
    }

    /// Marks every entry as read (called when opening the Notifications tab).
    pub fn mark_all_read(&mut self) {
        for item in &mut self.items {
            item.unread = false;
        }
    }

    /// Marks a pending file-offer approval entry as accepted or rejected.
    pub fn resolve_approval(&mut self, offer_id: u64, accepted: bool) {
        let next_state = if accepted {
            ApprovalState::Accepted
        } else {
            ApprovalState::Rejected
        };
        let suffix = if accepted {
            "已批准接收"
        } else {
            "已拒绝接收"
        };
        for item in &mut self.items {
            if matches!(
                item.action,
                Some(NotificationAction::ApproveTransfer { offer_id: id }) if id == offer_id
            ) {
                item.approval = Some(next_state);
                item.subtitle = Some(suffix.to_owned());
                item.success = accepted;
                item.action = Some(NotificationAction::OpenTab {
                    tab: "share".to_owned(),
                });
            }
        }
    }

    /// Removes a single entry by `id`.
    pub fn remove(&mut self, id: &str) {
        self.items.retain(|item| item.id != id);
    }

    /// Clears all non-pending entries (pending transfer approvals stay until decided).
    pub fn clear_resolved(&mut self) {
        self.items
            .retain(|item| item.approval == Some(ApprovalState::Pending));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_duration_clamping_work() {
        let prefs = NotificationPreferences::default();
        assert_eq!(prefs.style, NotificationStyle::Custom);
        assert!(prefs.sound_enabled);
        assert_eq!(
            prefs.effective_duration_secs(),
            DEFAULT_NOTIFICATION_DURATION_SECS
        );
        assert!(!prefs.transfer.require_transfer_approval);
        assert!(prefs.should_show_popup(NotificationCategory::FileReceive));
        assert!(prefs.should_show_popup(NotificationCategory::FileSend));
        assert!(prefs.should_show_popup(NotificationCategory::Connection));
        assert!(prefs.should_show_popup(NotificationCategory::Clipboard));
        assert!(!prefs.should_show_popup(NotificationCategory::FileApproval));

        assert_eq!(clamp_duration_secs(0), MIN_NOTIFICATION_DURATION_SECS);
        assert_eq!(clamp_duration_secs(1), MIN_NOTIFICATION_DURATION_SECS);
        assert_eq!(clamp_duration_secs(9), 9);
        assert_eq!(clamp_duration_secs(99), MAX_NOTIFICATION_DURATION_SECS);
    }

    #[test]
    fn approval_popup_still_shows_when_require_approval_is_enabled() {
        let mut prefs = NotificationPreferences {
            style: NotificationStyle::Off,
            ..NotificationPreferences::default()
        };
        prefs.transfer.require_transfer_approval = true;
        assert!(!prefs.should_show_popup(NotificationCategory::Clipboard));
        assert!(prefs.should_show_popup(NotificationCategory::FileApproval));
    }

    #[test]
    fn category_sound_toggles_control_audio_independently() {
        let mut prefs = NotificationPreferences::default();
        assert!(prefs.should_play_sound(NotificationCategory::FileReceive));
        assert!(prefs.should_play_sound(NotificationCategory::Connection));
        assert!(prefs.should_play_sound(NotificationCategory::Clipboard));
        assert!(prefs.should_play_sound(NotificationCategory::PhoneMessage));

        prefs.core_sounds.sound_file = false;
        prefs.message_sounds.sound_clipboard = false;
        assert!(!prefs.should_play_sound(NotificationCategory::FileReceive));
        assert!(!prefs.should_play_sound(NotificationCategory::FileSend));
        assert!(!prefs.should_play_sound(NotificationCategory::FileApproval));
        assert!(prefs.should_play_sound(NotificationCategory::Connection));
        assert!(!prefs.should_play_sound(NotificationCategory::Clipboard));
        assert!(prefs.should_play_sound(NotificationCategory::PhoneMessage));

        prefs.sound_enabled = false;
        assert!(!prefs.should_play_sound(NotificationCategory::Connection));
        assert!(!prefs.should_play_sound(NotificationCategory::PhoneMessage));
    }

    #[test]
    fn history_deduplicates_filters_and_resolves_approvals() {
        let mut history = NotificationHistory::default();
        history.record(NotificationRecord {
            id: "offer-7".to_owned(),
            category: NotificationCategory::FileApproval,
            title: "Xiaomi 16 请求发送文件".to_owned(),
            subtitle: Some("等待电脑端批准".to_owned()),
            body: "demo.zip（12.0 MB）".to_owned(),
            time_label: "18:35".to_owned(),
            success: false,
            unread: true,
            action: Some(NotificationAction::ApproveTransfer { offer_id: 7 }),
            approval: Some(ApprovalState::Pending),
        });
        history.record(NotificationRecord {
            id: "clip-1".to_owned(),
            category: NotificationCategory::Clipboard,
            title: "剪贴板已同步".to_owned(),
            subtitle: None,
            body: "hello world".to_owned(),
            time_label: "18:36".to_owned(),
            success: false,
            unread: true,
            action: Some(NotificationAction::CopyClipboardText {
                text: "hello world".to_owned(),
            }),
            approval: None,
        });

        assert_eq!(history.unread_count(), 2);
        assert_eq!(history.filtered(NotificationFilter::Files).count(), 1);
        assert_eq!(history.filtered(NotificationFilter::Clipboard).count(), 1);

        // Clearing keeps pending approvals so user cannot accidentally lose an offer.
        history.clear_resolved();
        assert_eq!(history.items().len(), 1);

        history.resolve_approval(7, true);
        let item = &history.items()[0];
        assert_eq!(item.approval, Some(ApprovalState::Accepted));
        assert!(item.success);
        assert_eq!(
            item.action,
            Some(NotificationAction::OpenTab {
                tab: "share".to_owned()
            })
        );
    }

    #[test]
    fn history_respects_capacity_limit() {
        let mut history = NotificationHistory::default();
        for idx in 0..(MAX_NOTIFICATION_HISTORY + 15) {
            history.record(NotificationRecord {
                id: format!("n-{idx}"),
                category: NotificationCategory::Connection,
                title: format!("事件 {idx}"),
                subtitle: None,
                body: String::new(),
                time_label: "18:40".to_owned(),
                success: false,
                unread: true,
                action: None,
                approval: None,
            });
        }
        assert_eq!(history.items().len(), MAX_NOTIFICATION_HISTORY);
        assert_eq!(
            history.items()[0].id,
            format!("n-{}", MAX_NOTIFICATION_HISTORY + 14)
        );
    }
}
