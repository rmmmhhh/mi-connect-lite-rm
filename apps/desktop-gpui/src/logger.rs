//! Persistent rotating runtime log for the Windows GPUI shell.
//!
//! Writes timestamped lines to `%LOCALAPPDATA%\MiConnectLite\miconnectlite.log`
//! (or `%MCL_LOG_DIR%\miconnectlite.log` when overridden in tests), truncating
//! back to the tail once the file exceeds 2 MiB — matching the macOS app's
//! `~/Library/Logs/mcl/miconnectlite.log` policy.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
#[cfg(any(not(windows), test))]
use std::time::{SystemTime, UNIX_EPOCH};

/// Maximum log file size before rotating/truncating to half size (2 MiB).
const MAX_LOG_BYTES: u64 = 2 * 1024 * 1024;
/// Tail kept when rotating so recent history survives a rotation.
const KEEP_TAIL_BYTES: usize = 512 * 1024;

static LOG_LOCK: Mutex<()> = Mutex::new(());

/// Returns the active runtime log file path.
#[must_use]
pub fn log_path() -> PathBuf {
    if let Some(dir) = std::env::var_os("MCL_LOG_DIR") {
        return PathBuf::from(dir).join("miconnectlite.log");
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        return PathBuf::from(local)
            .join("MiConnectLite")
            .join("miconnectlite.log");
    }
    std::env::temp_dir()
        .join("MiConnectLite")
        .join("miconnectlite.log")
}

/// Appends one tagged line to the persistent log file.
pub fn write_line(level: &str, message: &str) {
    let path = log_path();
    write_line_to(&path, level, message);
}

/// Appends one tagged line to a specific log path, rotating if it exceeds [`MAX_LOG_BYTES`].
pub fn write_line_to(path: &Path, level: &str, message: &str) {
    let _guard = LOG_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    rotate_if_needed(path, MAX_LOG_BYTES, KEEP_TAIL_BYTES);
    let ts = current_timestamp();
    let clean = message.replace(['\r', '\n'], " ");
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(file, "[{ts}] [{level}] {clean}");
    }
}

/// Ensures the log file exists on disk so Explorer / editor can open it even on a fresh run.
pub fn ensure_exists() -> PathBuf {
    let path = log_path();
    let _guard = LOG_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if !path.exists() {
        let _ = OpenOptions::new().create(true).append(true).open(&path);
    }
    path
}

fn rotate_if_needed(path: &Path, max_bytes: u64, keep_tail: usize) {
    let Ok(meta) = fs::metadata(path) else {
        return;
    };
    if meta.len() <= max_bytes {
        return;
    }
    let Ok(bytes) = fs::read(path) else {
        let _ = fs::write(path, b"");
        return;
    };
    let start = bytes.len().saturating_sub(keep_tail);
    let aligned = bytes[start..]
        .iter()
        .position(|&b| b == b'\n')
        .map_or(start, |offset| start + offset + 1);
    let _ = fs::write(path, &bytes[aligned.min(bytes.len())..]);
}

/// Formats the current wall-clock time in the local timezone with an explicit
/// offset (`YYYY-MM-DD HH:MM:SS+HH:MM` or `Z` when UTC).
fn current_timestamp() -> String {
    #[cfg(windows)]
    {
        use windows::Win32::System::SystemInformation::GetLocalTime;
        use windows::Win32::System::Time::{GetTimeZoneInformation, TIME_ZONE_INFORMATION};
        const TIME_ZONE_ID_STANDARD: u32 = 1;
        const TIME_ZONE_ID_DAYLIGHT: u32 = 2;
        unsafe {
            let local = GetLocalTime();
            let mut tzi = TIME_ZONE_INFORMATION::default();
            let tz_id = GetTimeZoneInformation(&mut tzi);
            let active_bias = match tz_id {
                TIME_ZONE_ID_DAYLIGHT => tzi.DaylightBias,
                TIME_ZONE_ID_STANDARD => tzi.StandardBias,
                _ => 0,
            };
            // Win32 defines Bias as UTC = local + Bias, so UTC+8 is -480.
            let offset_minutes = -(tzi.Bias.saturating_add(active_bias));
            format_local_timestamp(
                local.wYear,
                local.wMonth,
                local.wDay,
                local.wHour,
                local.wMinute,
                local.wSecond,
                offset_minutes,
            )
        }
    }
    #[cfg(not(windows))]
    {
        format_utc_timestamp(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_secs()),
        )
    }
}

/// Formats local calendar fields with an explicit UTC offset (`Z` when zero).
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
fn format_local_timestamp(
    year: u16,
    month: u16,
    day: u16,
    hour: u16,
    min: u16,
    sec: u16,
    offset_minutes: i32,
) -> String {
    if offset_minutes == 0 {
        return format!("{year:04}-{month:02}-{day:02} {hour:02}:{min:02}:{sec:02}Z");
    }
    let sign = if offset_minutes >= 0 { '+' } else { '-' };
    let abs = offset_minutes.unsigned_abs();
    let off_h = abs / 60;
    let off_m = abs % 60;
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{min:02}:{sec:02}{sign}{off_h:02}:{off_m:02}")
}

/// Formats Unix epoch seconds as `YYYY-MM-DD HH:MM:SSZ` without external datetime crates.
#[cfg_attr(windows, allow(dead_code))]
fn format_utc_timestamp(secs: u64) -> String {
    let days = secs / 86_400;
    let rem = secs % 86_400;
    let hour = rem / 3600;
    let min = (rem % 3600) / 60;
    let sec = rem % 60;
    // Howard Hinnant's civil-from-days algorithm.
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    format!("{year:04}-{m:02}-{d:02} {hour:02}:{min:02}:{sec:02}Z")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_timestamped_lines_and_rotates_on_limit() {
        let dir = std::env::temp_dir().join(format!(
            "mcl-logger-test-{}",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let path = dir.join("miconnectlite.log");
        write_line_to(&path, "INFO", "hello\nworld");
        let content = fs::read_to_string(&path).expect("log file written");
        assert!(content.contains("[INFO] hello world"));

        // Force rotation with small limits.
        for i in 0..20 {
            write_line_to(&path, "INFO", &format!("line-{i:02}-padding-0123456789"));
        }
        rotate_if_needed(&path, 120, 80);
        let rotated = fs::read_to_string(&path).expect("rotated log");
        assert!(rotated.len() <= 120, "rotated size was {}", rotated.len());
        assert!(rotated.contains("line-19"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn formats_known_utc_timestamps() {
        assert_eq!(format_utc_timestamp(0), "1970-01-01 00:00:00Z");
        assert_eq!(format_utc_timestamp(1_700_000_000), "2023-11-14 22:13:20Z");
    }

    #[test]
    fn formats_local_timestamps_with_explicit_offset() {
        assert_eq!(
            format_local_timestamp(2026, 12, 19, 14, 5, 25, 480),
            "2026-12-19 14:05:25+08:00"
        );
        assert_eq!(
            format_local_timestamp(2026, 12, 19, 6, 5, 25, 0),
            "2026-12-19 06:05:25Z"
        );
        assert_eq!(
            format_local_timestamp(2026, 12, 19, 1, 30, 0, -300),
            "2026-12-19 01:30:00-05:00"
        );
    }
}
