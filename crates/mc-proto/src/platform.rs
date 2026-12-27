//! Platform identity defaults and selectable Lyra device-type metadata.
//!
//! The phone uses these values to label the computer and pick an icon on its
//! same-account `MiShare` card. Users on both Windows and macOS can select any
//! supported computer `lyraDeviceType` in Settings; Windows defaults to
//! [`crate::discovery::TYPE_OTHER_PC`] (`21`, Windows 笔记本, LAN-only) while
//! macOS defaults to [`crate::discovery::TYPE_COMPUTER`] (`14`, `MacBook`).
//!
//! Runtime defaults that need the machine name (for example the CLI's `--name`
//! fallback) live in `mc-daemon::platform`.

use std::sync::atomic::{AtomicU8, Ordering};

use crate::discovery::{
    TYPE_COMPUTER, TYPE_IMAC, TYPE_MAC_MINI, TYPE_MAC_PRO, TYPE_MAC_STUDIO, TYPE_OTHER_PC, TYPE_PC,
    is_computer_device_type,
};

/// Neutral fallback name used when no caller-supplied device name is available.
pub const FALLBACK_DEVICE_NAME: &str = "MiConnectLite";

/// One user-selectable computer `lyraDeviceType` option surfaced in Settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeviceIdentityOption {
    /// Wire `lyraDeviceType` value embedded in `Cert3` CN, mDNS, Hello, and Mesh frames.
    pub device_type: u8,
    /// Stable ASCII identifier for config files and CLI flags.
    pub slug: &'static str,
    /// Concise user-facing label in Settings.
    pub label: &'static str,
    /// Expected same-account card title/icon hint on the Xiaomi phone.
    pub phone_card_preview: &'static str,
}

/// All user-selectable computer `lyraDeviceType` options shared by Windows and macOS.
///
/// `TYPE_PC (4)` ("小米笔记本") is intentionally excluded until concurrent
/// Wi-Fi Direct P2P is implemented: `HyperOS` rejects LAN-only phone-to-PC
/// transfers on type `4` with `LOGI_CONN_DISCONNECT reason = 36018`
/// (`MISHARE_P2P_CONFLICT`). See `docs/wifi-direct-p2p.md`.
pub const COMPUTER_DEVICE_IDENTITIES: &[DeviceIdentityOption] = &[
    DeviceIdentityOption {
        device_type: TYPE_OTHER_PC,
        slug: "other_pc",
        label: "Windows 笔记本 (21)",
        phone_card_preview: "我的 笔记本（Windows 图标）",
    },
    DeviceIdentityOption {
        device_type: TYPE_COMPUTER,
        slug: "macbook",
        label: "MacBook (14)",
        phone_card_preview: "我的 MacBook",
    },
    DeviceIdentityOption {
        device_type: TYPE_IMAC,
        slug: "imac",
        label: "iMac (13)",
        phone_card_preview: "我的 iMac",
    },
    DeviceIdentityOption {
        device_type: TYPE_MAC_STUDIO,
        slug: "mac_studio",
        label: "Mac Studio (15)",
        phone_card_preview: "我的 Mac Studio",
    },
    DeviceIdentityOption {
        device_type: TYPE_MAC_MINI,
        slug: "mac_mini",
        label: "Mac Mini (16)",
        phone_card_preview: "我的 Mac Mini",
    },
    DeviceIdentityOption {
        device_type: TYPE_MAC_PRO,
        slug: "mac_pro",
        label: "Mac Pro (17)",
        phone_card_preview: "我的 Mac Pro",
    },
];

/// Platform default `lyraDeviceType`: `14` (`MacBook`) on macOS, `21`
/// (`TYPE_OTHER_PC`, LAN-only Windows laptop) on Windows and Linux.
///
/// `HyperOS` requires concurrent Wi-Fi Direct P2P for phone-to-PC transfers on
/// `TYPE_PC (4)` (failing over LAN with `LOGI_CONN_DISCONNECT reason = 36018` /
/// `MISHARE_P2P_CONFLICT`), whereas `TYPE_OTHER_PC (21)` works bidirectionally
/// over LAN.
#[must_use]
pub const fn default_lyra_device_type() -> u8 {
    if cfg!(target_os = "macos") {
        TYPE_COMPUTER
    } else {
        TYPE_OTHER_PC
    }
}

/// Returns whether `device_type` is selectable for LAN-only local advertising.
#[must_use]
pub const fn is_selectable_lyra_device_type(device_type: u8) -> bool {
    is_computer_device_type(device_type) && device_type != TYPE_PC
}

static ACTIVE_LYRA_DEVICE_TYPE: AtomicU8 = AtomicU8::new(default_lyra_device_type());

/// Validates `device_type` against selectable LAN-ready computer types, falling
/// back to [`default_lyra_device_type`] when unsupported (including `TYPE_PC (4)`
/// while Wi-Fi Direct P2P is not yet implemented).
#[must_use]
pub const fn normalize_lyra_device_type(device_type: u8) -> u8 {
    if is_selectable_lyra_device_type(device_type) {
        device_type
    } else {
        default_lyra_device_type()
    }
}

/// Looks up the metadata entry for a supported computer `device_type`.
#[must_use]
pub fn device_identity_option(device_type: u8) -> Option<&'static DeviceIdentityOption> {
    COMPUTER_DEVICE_IDENTITIES
        .iter()
        .find(|opt| opt.device_type == device_type)
}

/// Active `lyraDeviceType` reported to peers in mDNS adverts, Hello, and
/// `00150323` same-account `SyncFrame` / `ReplySyncFrame` device info when no
/// explicit bundle override is present.
#[must_use]
pub fn lyra_device_type() -> u8 {
    normalize_lyra_device_type(ACTIVE_LYRA_DEVICE_TYPE.load(Ordering::Relaxed))
}

/// Updates the process-wide active `lyraDeviceType` (used when loading or
/// changing the user's Settings preference) and returns the effective type.
pub fn set_lyra_device_type(device_type: u8) -> u8 {
    let effective = normalize_lyra_device_type(device_type);
    ACTIVE_LYRA_DEVICE_TYPE.store(effective, Ordering::Relaxed);
    effective
}

/// Returns the model label reported in `TrustedDeviceInfo` fields 20 & 24 for
/// the selected `device_type`.
#[must_use]
pub const fn model_name_for_device_type(device_type: u8) -> &'static str {
    match device_type {
        TYPE_PC => "Xiaomi Book",
        TYPE_OTHER_PC => "Windows PC",
        TYPE_IMAC => "iMac",
        TYPE_COMPUTER => "MacBook",
        TYPE_MAC_STUDIO => "Mac Studio",
        TYPE_MAC_MINI => "Mac Mini",
        TYPE_MAC_PRO => "Mac Pro",
        _ => model_name(),
    }
}

/// Hardware family reported in the Hello device block (field 15).
#[must_use]
pub const fn hardware_family() -> &'static str {
    if cfg!(target_os = "macos") {
        "Mac"
    } else if cfg!(windows) {
        "Windows"
    } else if cfg!(target_os = "linux") {
        "Linux"
    } else {
        "Unknown"
    }
}

/// SDK version tag reported in the Hello device block (field 11).
#[must_use]
pub const fn sdk_version() -> &'static str {
    if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(windows) {
        "windows"
    } else if cfg!(target_os = "linux") {
        "linux"
    } else {
        "unknown"
    }
}

/// Operating system name reported in same-account device info and DM binds.
#[must_use]
pub const fn os_name() -> &'static str {
    if cfg!(target_os = "macos") {
        "macOS"
    } else if cfg!(windows) {
        "Windows"
    } else if cfg!(target_os = "linux") {
        "Linux"
    } else {
        "Unknown"
    }
}

/// Device model / hardware product name reported to peers.
///
/// macOS keeps the captured `MacBook` value; Windows and Linux report a neutral
/// PC model so the same-account device list never labels a Windows host as a Mac.
#[must_use]
pub const fn model_name() -> &'static str {
    if cfg!(target_os = "macos") {
        "MacBook"
    } else if cfg!(windows) {
        "Windows PC"
    } else if cfg!(target_os = "linux") {
        "Linux PC"
    } else {
        "PC"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_strings_match_the_build_target() {
        if cfg!(windows) {
            assert_eq!(hardware_family(), "Windows");
            assert_eq!(sdk_version(), "windows");
            assert_eq!(os_name(), "Windows");
            assert_eq!(model_name(), "Windows PC");
            for value in [hardware_family(), sdk_version(), os_name(), model_name()] {
                assert!(!value.contains("MacBook"));
                assert!(!value.contains("macOS"));
            }
        } else if cfg!(target_os = "macos") {
            assert_eq!(hardware_family(), "Mac");
            assert_eq!(sdk_version(), "macos");
            assert_eq!(os_name(), "macOS");
            assert_eq!(model_name(), "MacBook");
        } else if cfg!(target_os = "linux") {
            assert_eq!(hardware_family(), "Linux");
            assert_eq!(sdk_version(), "linux");
            assert_eq!(os_name(), "Linux");
            assert_eq!(model_name(), "Linux PC");
        }
        assert_eq!(FALLBACK_DEVICE_NAME, "MiConnectLite");
    }

    #[test]
    fn lyra_device_type_defaults_by_platform_and_normalizes_options() {
        if cfg!(target_os = "macos") {
            assert_eq!(default_lyra_device_type(), TYPE_COMPUTER);
        } else {
            assert_eq!(default_lyra_device_type(), TYPE_OTHER_PC);
        }
        for opt in COMPUTER_DEVICE_IDENTITIES {
            assert_eq!(normalize_lyra_device_type(opt.device_type), opt.device_type);
            assert_eq!(device_identity_option(opt.device_type), Some(opt));
            assert_ne!(model_name_for_device_type(opt.device_type), "");
        }
        assert_eq!(normalize_lyra_device_type(0), default_lyra_device_type());
        assert_eq!(normalize_lyra_device_type(99), default_lyra_device_type());
        assert_eq!(
            normalize_lyra_device_type(TYPE_PC),
            default_lyra_device_type()
        );
        assert_eq!(device_identity_option(TYPE_PC), None);
        assert_eq!(model_name_for_device_type(TYPE_PC), "Xiaomi Book");
        assert_eq!(model_name_for_device_type(TYPE_OTHER_PC), "Windows PC");
        assert_eq!(model_name_for_device_type(TYPE_IMAC), "iMac");
        assert_eq!(model_name_for_device_type(TYPE_COMPUTER), "MacBook");
        assert_eq!(model_name_for_device_type(TYPE_MAC_STUDIO), "Mac Studio");
        assert_eq!(model_name_for_device_type(TYPE_MAC_MINI), "Mac Mini");
        assert_eq!(model_name_for_device_type(TYPE_MAC_PRO), "Mac Pro");
    }
}
