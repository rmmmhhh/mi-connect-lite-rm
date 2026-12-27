//! Coalesced file-receive notification scheduling shared by macOS and Windows.
//!
//! When a peer sends a burst of files in one `MiShare` transfer, posting one OS
//! notification per file floods Notification Center and plays repeated sounds.
//! This state machine buffers closely spaced arrivals into a single summary
//! notification, updates slow multi-file batches in place under a stable
//! per-batch identifier, and computes the file selection targets used when the
//! user clicks the notification to reveal files in Finder or Explorer.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

/// Quiet period after the latest received file before flushing a notification.
pub const COALESCE_QUIET_SECS: f64 = 1.2;
/// Maximum wait after the first unflushed file before emitting an update so
/// long continuous transfers still surface progress promptly.
pub const MAX_PENDING_WAIT_SECS: f64 = 3.0;
/// Rolling window after a flushed batch during which newly arriving files
/// extend the same batch and replace its notification in place.
pub const BATCH_MERGE_WINDOW_SECS: f64 = 8.0;
/// Maximum number of file paths passed to Finder / Explorer selection for one
/// notification click.
pub const MAX_REVEAL_PATHS: usize = 64;
/// Shared notification group / thread identifier across platforms.
pub const NOTIFICATION_GROUP: &str = "mcl-rx";

const KIB: u64 = 1024;
const MIB: u64 = 1024 * KIB;
const GIB: u64 = 1024 * MIB;

/// User-selected notification presentation mode shared across desktop clients.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotificationStyle {
    /// Custom overlay banner supporting live transfer speed/progress and click actions.
    #[default]
    Custom,
    /// Native OS notifications (`UNUserNotificationCenter` on macOS, Toast on Windows).
    System,
    /// Notifications disabled.
    Off,
}

/// Direction of an active file transfer shown in progress notifications.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferDirection {
    /// Incoming file transfer from a phone or another computer.
    Receive,
    /// Outgoing file transfer sent from this computer.
    Send,
}

/// Live file transfer progress snapshot formatted for desktop notification UIs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferProgress {
    /// Stable identifier for updating one progress card/toast in place.
    pub transfer_id: String,
    /// Transfer direction (`receive` or `send`).
    pub direction: TransferDirection,
    /// Basename of the file currently transferring.
    pub filename: String,
    /// Bytes transferred so far.
    pub transferred_bytes: u64,
    /// Total expected bytes (`0` if unknown).
    pub total_bytes: u64,
    /// Smoothed transfer speed in bytes per second.
    pub bytes_per_sec: u64,
    /// Completion percentage clamped to `0..=100`.
    pub percent: u8,
    /// Human-readable speed string (e.g. `"24.6 MB/s"`).
    pub speed_text: String,
    /// Human-readable transferred / total summary (e.g. `"12.3 MB / 48.0 MB"`).
    pub progress_text: String,
}

impl TransferProgress {
    /// Builds a formatted live transfer snapshot from raw byte counters.
    #[must_use]
    pub fn new(
        transfer_id: impl Into<String>,
        direction: TransferDirection,
        filename: impl Into<String>,
        transferred_bytes: u64,
        total_bytes: u64,
        bytes_per_sec: u64,
    ) -> Self {
        let raw_name = filename.into();
        let filename = {
            let base = basename_of(raw_name.trim());
            if base.is_empty() {
                "文件".to_owned()
            } else {
                base.to_owned()
            }
        };
        let percent = compute_transfer_percent(transferred_bytes, total_bytes);
        let speed_text = format_transfer_speed(bytes_per_sec);
        let progress_text = if total_bytes > 0 {
            format!(
                "{} / {}",
                format_byte_size(transferred_bytes.min(total_bytes)),
                format_byte_size(total_bytes)
            )
        } else {
            format_byte_size(transferred_bytes)
        };
        Self {
            transfer_id: transfer_id.into(),
            direction,
            filename,
            transferred_bytes,
            total_bytes,
            bytes_per_sec,
            percent,
            speed_text,
            progress_text,
        }
    }
}

/// Computes an integer completion percentage clamped to `0..=100`.
#[must_use]
pub fn compute_transfer_percent(transferred_bytes: u64, total_bytes: u64) -> u8 {
    if total_bytes == 0 {
        return 0;
    }
    let clamped = transferred_bytes.min(total_bytes);
    let pct = (u128::from(clamped) * 100) / u128::from(total_bytes);
    u8::try_from(pct.min(100)).unwrap_or(100)
}

/// Formats a byte rate into a compact speed label (`B/s`, `KB/s`, `MB/s`, `GB/s`).
#[must_use]
pub fn format_transfer_speed(bytes_per_sec: u64) -> String {
    format!("{}/s", format_byte_size(bytes_per_sec))
}

/// One received file added to the notification batcher.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReceivedFileItem {
    /// Absolute path where the received file was saved.
    pub path: String,
    /// Display filename shown in notification text.
    pub filename: String,
    /// File size in bytes.
    pub bytes: u64,
}

/// Summary notification ready to hand to the host OS notification API.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileReceiveNotification {
    /// Stable per-batch notification identifier (`tag` on Windows `WinRT` Toast,
    /// `identifier` on macOS `UNNotificationRequest`).
    pub notification_id: String,
    /// Notification title (e.g. `"已接收文件"` or `"已接收 5 个文件"`).
    pub title: String,
    /// Human-readable summary naming the file(s) and total size.
    pub body: String,
    /// Deduplicated file paths sharing `fallback_dir` to select in Finder or
    /// Explorer when the user clicks the notification (capped at
    /// [`MAX_REVEAL_PATHS`]).
    pub paths: Vec<String>,
    /// Primary file path to select when only a single target can be highlighted.
    pub primary_path: String,
    /// Containing directory to open if the file(s) were moved or deleted before
    /// the user clicked the notification.
    pub fallback_dir: String,
    /// Total number of received files represented by this notification.
    pub file_count: usize,
    /// Combined size of all received files in this batch, in bytes.
    pub total_bytes: u64,
    /// `true` when updating a notification already emitted for the same batch
    /// (hosts should replace it in place and suppress duplicate alert sound).
    pub is_update: bool,
}

/// Deterministic, clock-injected state machine for coalescing inbound file
/// notifications across platforms.
///
/// All `now` parameters use seconds on a single caller-owned clock (monotonic
/// or wall clock).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileReceiveNotificationState {
    #[serde(default)]
    batch_seq: u64,
    #[serde(default)]
    active_batch_id: Option<u64>,
    #[serde(default)]
    files: Vec<ReceivedFileItem>,
    #[serde(default)]
    has_unflushed: bool,
    #[serde(default)]
    emitted_for_batch: bool,
    #[serde(default)]
    first_unflushed_at: Option<f64>,
    #[serde(default)]
    last_received_at: Option<f64>,
}

impl FileReceiveNotificationState {
    /// Records a newly received file at timestamp `now` (in seconds).
    pub fn push(&mut self, item: ReceivedFileItem, now: f64) {
        let should_start_new_batch = self.active_batch_id.is_none()
            || (!self.has_unflushed
                && self
                    .last_received_at
                    .is_none_or(|last| now < last || (now - last) > BATCH_MERGE_WINDOW_SECS));

        if should_start_new_batch {
            self.batch_seq = self.batch_seq.saturating_add(1);
            self.active_batch_id = Some(self.batch_seq);
            self.files.clear();
            self.emitted_for_batch = false;
            self.first_unflushed_at = None;
        }

        self.files.push(item);
        if !self.has_unflushed {
            self.first_unflushed_at = Some(now);
        }
        self.has_unflushed = true;
        self.last_received_at = Some(now);
    }

    /// Whether there are received files waiting to be emitted.
    #[must_use]
    pub fn has_pending(&self) -> bool {
        self.has_unflushed && !self.files.is_empty()
    }

    /// Remaining seconds until the pending batch should flush, or `None` when
    /// nothing is waiting.
    #[must_use]
    pub fn next_flush_delay_secs(&self, now: f64) -> Option<f64> {
        if !self.has_pending() {
            return None;
        }
        let last = self.last_received_at.unwrap_or(now);
        let first = self.first_unflushed_at.unwrap_or(now);
        if now < last || now < first {
            return Some(0.0);
        }
        let flush_at = (last + COALESCE_QUIET_SECS).min(first + MAX_PENDING_WAIT_SECS);
        Some((flush_at - now).max(0.0))
    }

    /// Emits a coalesced notification if the quiet window or max-wait cap has
    /// elapsed by `now`.
    #[must_use]
    pub fn poll(&mut self, now: f64) -> Option<FileReceiveNotification> {
        if self
            .next_flush_delay_secs(now)
            .is_some_and(|delay| delay <= 0.0)
        {
            self.flush_now()
        } else {
            None
        }
    }

    /// Immediately flushes any pending files as a notification summary.
    #[must_use]
    pub fn flush_now(&mut self) -> Option<FileReceiveNotification> {
        if !self.has_pending() {
            return None;
        }
        let batch_id = self.active_batch_id.unwrap_or(1);
        let file_count = self.files.len();
        let total_bytes = self
            .files
            .iter()
            .fold(0_u64, |acc, item| acc.saturating_add(item.bytes));
        let (title, body) = format_summary(&self.files, total_bytes);
        let (primary_path, fallback_dir, paths) = resolve_reveal_targets(&self.files);
        let is_update = self.emitted_for_batch;

        self.has_unflushed = false;
        self.emitted_for_batch = true;
        self.first_unflushed_at = None;

        Some(FileReceiveNotification {
            notification_id: format!("{NOTIFICATION_GROUP}-{batch_id}"),
            title,
            body,
            paths,
            primary_path,
            fallback_dir,
            file_count,
            total_bytes,
            is_update,
        })
    }
}

/// Formats a byte count into a concise human-readable string (`B`, `KB`, `MB`, `GB`).
#[must_use]
pub fn format_byte_size(bytes: u64) -> String {
    if bytes < KIB {
        format!("{bytes} B")
    } else if bytes < MIB {
        format_scaled(bytes, KIB, 10, "KB")
    } else if bytes < GIB {
        format_scaled(bytes, MIB, 10, "MB")
    } else {
        format_scaled(bytes, GIB, 100, "GB")
    }
}

fn format_scaled(bytes: u64, unit: u64, scale: u128, suffix: &str) -> String {
    let unit = u128::from(unit);
    let rounded = (u128::from(bytes) * scale + unit / 2) / unit;
    let whole = rounded / scale;
    let frac = rounded % scale;
    if scale == 100 {
        format!("{whole}.{frac:02} {suffix}")
    } else {
        format!("{whole}.{frac} {suffix}")
    }
}

fn display_name(item: &ReceivedFileItem) -> &str {
    let trimmed = item.filename.trim();
    if !trimmed.is_empty() {
        return trimmed;
    }
    basename_of(item.path.trim())
}

fn basename_of(path: &str) -> &str {
    let trimmed = path.trim_end_matches(['/', '\\']);
    if trimmed.is_empty() {
        return path;
    }
    match trimmed.rfind(['/', '\\']) {
        Some(idx) => &trimmed[idx + 1..],
        None => trimmed,
    }
}

/// Extracts the parent directory of `path`, supporting both POSIX (`/`) and
/// Windows (`\`) separators regardless of the host OS.
#[must_use]
pub fn parent_dir_of(path: &str) -> String {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let without_trailing = trimmed.trim_end_matches(['/', '\\']);
    if without_trailing.is_empty() {
        return trimmed
            .chars()
            .next()
            .map_or_else(String::new, String::from);
    }
    let Some(sep) = without_trailing.rfind(['/', '\\']) else {
        return String::new();
    };
    if sep == 0 {
        return without_trailing[..1].to_owned();
    }
    // Preserve Windows drive root (`C:\`) and UNC share prefix.
    if sep == 2 && without_trailing.as_bytes()[1] == b':' {
        return format!("{}\\", &without_trailing[..2]);
    }
    without_trailing[..sep].to_owned()
}

fn format_summary(files: &[ReceivedFileItem], total_bytes: u64) -> (String, String) {
    let size = format_byte_size(total_bytes);
    match files {
        [] => (String::from("已接收文件"), size),
        [one] => (
            String::from("已接收文件"),
            format!("{}（{size}）", display_name(one)),
        ),
        [first, second] => (
            String::from("已接收 2 个文件"),
            format!(
                "{}、{}（共 {size}）",
                display_name(first),
                display_name(second)
            ),
        ),
        [first, ..] => {
            let count = files.len();
            (
                format!("已接收 {count} 个文件"),
                format!("{} 等 {count} 个文件（共 {size}）", display_name(first)),
            )
        }
    }
}

fn resolve_reveal_targets(files: &[ReceivedFileItem]) -> (String, String, Vec<String>) {
    let primary_path = files
        .iter()
        .map(|item| item.path.trim())
        .find(|path| !path.is_empty())
        .unwrap_or_default()
        .to_owned();
    let fallback_dir = parent_dir_of(&primary_path);
    let mut seen = HashSet::new();
    let mut paths = Vec::new();
    for item in files {
        let path = item.path.trim();
        if path.is_empty() {
            continue;
        }
        if !fallback_dir.is_empty() && parent_dir_of(path) != fallback_dir {
            continue;
        }
        if seen.insert(path.to_owned()) {
            paths.push(path.to_owned());
            if paths.len() >= MAX_REVEAL_PATHS {
                break;
            }
        }
    }
    if paths.is_empty() && !primary_path.is_empty() {
        paths.push(primary_path.clone());
    }
    (primary_path, fallback_dir, paths)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(path: &str, filename: &str, bytes: u64) -> ReceivedFileItem {
        ReceivedFileItem {
            path: path.to_owned(),
            filename: filename.to_owned(),
            bytes,
        }
    }

    #[test]
    fn single_file_waits_for_quiet_window_then_emits_once() {
        let mut state = FileReceiveNotificationState::default();
        state.push(
            item("/Users/me/Downloads/photo.jpg", "photo.jpg", 2048),
            10.0,
        );

        assert!(state.has_pending());
        assert_eq!(state.poll(10.5), None);
        assert_eq!(state.poll(11.1), None);

        let notif = state
            .poll(11.2)
            .expect("notification flushes after quiet window");
        assert_eq!(notif.notification_id, "mcl-rx-1");
        assert_eq!(notif.title, "已接收文件");
        assert_eq!(notif.body, "photo.jpg（2.0 KB）");
        assert_eq!(notif.paths, vec!["/Users/me/Downloads/photo.jpg"]);
        assert_eq!(notif.primary_path, "/Users/me/Downloads/photo.jpg");
        assert_eq!(notif.fallback_dir, "/Users/me/Downloads");
        assert_eq!(notif.file_count, 1);
        assert_eq!(notif.total_bytes, 2048);
        assert!(!notif.is_update);
        assert!(!state.has_pending());
        assert_eq!(state.poll(15.0), None);
    }

    #[test]
    fn burst_of_files_coalesces_into_one_notification() {
        let mut state = FileReceiveNotificationState::default();
        state.push(item(r"C:\Users\me\Downloads\a.jpg", "a.jpg", 1024), 10.0);
        state.push(item(r"C:\Users\me\Downloads\b.jpg", "b.jpg", 2048), 10.3);
        state.push(item(r"C:\Users\me\Downloads\c.jpg", "c.jpg", 3072), 10.7);

        // Quiet window resets on each arriving file.
        assert_eq!(state.poll(11.5), None);

        let notif = state
            .poll(11.95)
            .expect("burst flushes once after final file quiet window");
        assert_eq!(notif.notification_id, "mcl-rx-1");
        assert_eq!(notif.title, "已接收 3 个文件");
        assert_eq!(notif.body, "a.jpg 等 3 个文件（共 6.0 KB）");
        assert_eq!(
            notif.paths,
            vec![
                r"C:\Users\me\Downloads\a.jpg",
                r"C:\Users\me\Downloads\b.jpg",
                r"C:\Users\me\Downloads\c.jpg",
            ]
        );
        assert_eq!(notif.primary_path, r"C:\Users\me\Downloads\a.jpg");
        assert_eq!(notif.fallback_dir, r"C:\Users\me\Downloads");
        assert_eq!(notif.file_count, 3);
        assert_eq!(notif.total_bytes, 6144);
        assert!(!notif.is_update);
    }

    #[test]
    fn slow_follow_up_within_merge_window_updates_same_notification_in_place() {
        let mut state = FileReceiveNotificationState::default();
        state.push(item("/dl/clip1.mp4", "clip1.mp4", 5 * MIB), 10.0);
        let first = state.poll(11.3).expect("first emit");
        assert_eq!(first.notification_id, "mcl-rx-1");
        assert!(!first.is_update);

        // Second large file arrives 4s later (inside 8s merge window).
        state.push(item("/dl/clip2.mp4", "clip2.mp4", 7 * MIB), 14.0);
        let second = state.poll(15.3).expect("second emit updates in place");
        assert_eq!(second.notification_id, "mcl-rx-1");
        assert!(second.is_update);
        assert_eq!(second.title, "已接收 2 个文件");
        assert_eq!(second.body, "clip1.mp4、clip2.mp4（共 12.0 MB）");
        assert_eq!(second.paths, vec!["/dl/clip1.mp4", "/dl/clip2.mp4"]);

        // A later transfer after the merge window starts a fresh batch ID.
        state.push(item("/dl/later.pdf", "later.pdf", 512), 30.0);
        let fresh = state.poll(31.3).expect("new transfer emits fresh batch");
        assert_eq!(fresh.notification_id, "mcl-rx-2");
        assert!(!fresh.is_update);
        assert_eq!(fresh.title, "已接收文件");
        assert_eq!(fresh.body, "later.pdf（512 B）");
        assert_eq!(fresh.paths, vec!["/dl/later.pdf"]);
    }

    #[test]
    fn continuous_stream_hits_max_wait_cap_and_keeps_single_id() {
        let mut state = FileReceiveNotificationState::default();
        for idx in 0..8 {
            let t = 10.0 + f64::from(idx) * 0.5;
            state.push(
                item(&format!("/dl/f{idx}.jpg"), &format!("f{idx}.jpg"), 1024),
                t,
            );
            if idx < 6 {
                assert_eq!(state.poll(t), None);
            }
        }
        // At t = 13.5, 3.5s elapsed since first unflushed file at t = 10.0.
        let interim = state.poll(13.5).expect("max-wait cap forces flush");
        assert_eq!(interim.notification_id, "mcl-rx-1");
        assert!(!interim.is_update);
        assert_eq!(interim.file_count, 8);

        state.push(item("/dl/f8.jpg", "f8.jpg", 1024), 14.0);
        let final_notif = state.poll(15.3).expect("final quiet flush");
        assert_eq!(final_notif.notification_id, "mcl-rx-1");
        assert!(final_notif.is_update);
        assert_eq!(final_notif.file_count, 9);
    }

    #[test]
    fn reveal_targets_stay_in_primary_directory_and_handle_drive_roots() {
        let mut state = FileReceiveNotificationState::default();
        state.push(item(r"C:\Downloads\a.txt", "a.txt", 10), 1.0);
        state.push(item(r"C:\Downloads\sub\b.txt", "b.txt", 20), 1.1);
        state.push(item(r"C:\Downloads\c.txt", "c.txt", 30), 1.2);
        let notif = state.poll(3.0).expect("flush");
        assert_eq!(notif.fallback_dir, r"C:\Downloads");
        assert_eq!(
            notif.paths,
            vec![r"C:\Downloads\a.txt", r"C:\Downloads\c.txt"]
        );

        assert_eq!(parent_dir_of(r"C:\rootfile.txt"), r"C:\");
        assert_eq!(parent_dir_of("/rootfile.txt"), "/");
    }

    #[test]
    fn formats_byte_sizes_without_float_drift() {
        assert_eq!(format_byte_size(0), "0 B");
        assert_eq!(format_byte_size(1023), "1023 B");
        assert_eq!(format_byte_size(1536), "1.5 KB");
        assert_eq!(format_byte_size(3 * MIB + 512 * KIB), "3.5 MB");
        assert_eq!(format_byte_size(2 * GIB + 256 * MIB), "2.25 GB");
    }

    #[test]
    fn formats_transfer_progress_speed_and_notification_style() {
        let progress = TransferProgress::new(
            "rx-7",
            TransferDirection::Receive,
            "/tmp/video.mp4",
            12 * MIB,
            48 * MIB,
            24 * MIB,
        );
        assert_eq!(progress.filename, "video.mp4");
        assert_eq!(progress.percent, 25);
        assert_eq!(progress.speed_text, "24.0 MB/s");
        assert_eq!(progress.progress_text, "12.0 MB / 48.0 MB");
        assert_eq!(compute_transfer_percent(500, 0), 0);
        assert_eq!(
            serde_json::to_string(&NotificationStyle::default()).unwrap(),
            "\"custom\""
        );
        assert_eq!(
            serde_json::from_str::<NotificationStyle>("\"system\"").unwrap(),
            NotificationStyle::System
        );
        assert_eq!(
            serde_json::from_str::<NotificationStyle>("\"off\"").unwrap(),
            NotificationStyle::Off
        );
    }
}
