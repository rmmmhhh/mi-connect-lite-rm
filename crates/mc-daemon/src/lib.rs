//! Reusable native Lyra / `HyperConnect` daemon library components.
//!
//! Exposes configuration, mDNS discovery helpers, native file sending/receiving,
//! cross-device clipboard sync, and structured runtime events for both the `mcl`
//! CLI binary and external FFI hosts such as the macOS menu bar app.

use std::io;
use std::time::Instant;

use mc_proto::did::DidShort;
use mc_proto::discovery::{
    ComputerAdvert, MEDIUM_TYPE_OBSERVED, TXT_KEY_DEBUG_INFO, TXT_KEY_TIMESTAMP, TxtRecord,
};
use mc_proto::hello::{DeviceInfo, Hello};
use mc_proto::pb::Field;
use serde::Serialize;

pub mod config;
pub mod control;
mod mesh_initiator;
pub mod native_camera;
pub mod native_mirror;
pub mod native_send;
pub mod platform;
pub mod receive_probe;

/// Registry Run key that launches user processes at logon (Windows).
///
/// Shared by `mcl install` and the GPUI shell's "start with Windows" switch
/// so both claim the same value Task Manager lists.
#[cfg(windows)]
pub const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";

/// Value name under the Run key (Windows); see [`RUN_KEY`].
#[cfg(windows)]
pub const AUTOSTART_VALUE: &str = "MiConnectLite";

/// Workspace version, injected by Cargo at build time.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Structured runtime events emitted by the native receiver and clipboard loops.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum NativeEvent {
    /// Native UDP receiver and mDNS responder started listening.
    ServerStarted {
        /// Bound local UDP port.
        port: u16,
        /// Short device ID advertised over mDNS.
        did: String,
        /// Four-hex-character account hash (`"0000"` when signed out).
        account_hash: String,
    },
    /// A peer initiated a KCP primary link.
    PeerConnected {
        /// Peer short device ID.
        peer_did: String,
        /// Peer socket address (`ip:port`).
        peer_addr: String,
        /// Whether the peer shares the local Xiaomi account hash.
        same_account: bool,
        /// Optional Lyra device type reported in the peer's `Hello` frame.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        device_type: Option<u8>,
    },
    /// An active peer primary link timed out or closed.
    PeerDisconnected {
        /// Peer short device ID.
        peer_did: String,
    },
    /// Same-account `00150323` `MessageCenter` mesh synchronization completed.
    MeshSynced {
        /// Peer short device ID.
        peer_did: String,
    },
    /// Clipboard negotiation or its service channel failed.
    ClipboardFailed {
        /// Human-readable failure description for the clipboard caller.
        error: String,
    },
    /// Live progress and speed snapshot for an in-flight file transfer.
    FileTransferProgress {
        /// Stable transfer identifier (`rx-<stream_id>` or `tx-<task_id>`).
        transfer_id: String,
        /// Direction (`"receive"` or `"send"`).
        direction: String,
        /// Basename of the file currently transferring.
        filename: String,
        /// Bytes transferred so far.
        transferred_bytes: u64,
        /// Expected total bytes (`0` if unknown).
        total_bytes: u64,
        /// Current transfer rate in bytes per second.
        bytes_per_sec: u64,
    },
    /// An incoming file transfer offer is waiting for explicit user approval.
    FileTransferApprovalRequested {
        /// Unique correlation ID to pass back to `ServiceCommand::RespondFileOffer`.
        offer_id: u64,
        /// Sender peer short device ID.
        peer_did: String,
        /// Sender display name reported in the offer (may be empty).
        sender_name: String,
        /// Number of files included in this offer.
        file_count: usize,
        /// Combined size of offered files in bytes.
        total_bytes: u64,
        /// Human-readable file summary (e.g. `"photo.jpg"` or `"photo.jpg 等 3 个文件"`).
        summary: String,
    },
    /// A file sent by a peer completed verification and was published to disk.
    FileReceived {
        /// Express stream identifier.
        stream_id: i32,
        /// Published local file path.
        path: String,
        /// Basename of the published file.
        filename: String,
        /// Total file size in bytes.
        bytes: u64,
        /// Lowercase SHA-256 hex digest.
        sha256_hex: String,
    },
    /// An incoming Express file stream failed.
    FileReceiveFailed {
        /// Express stream identifier.
        stream_id: i32,
        /// Human-readable failure description.
        error: String,
    },
    /// Remote clipboard text arrived and was applied to the local pasteboard.
    ClipboardReceived {
        /// Source device short ID.
        source_did: String,
        /// Truncated UTF-8 preview of the received text.
        preview: String,
        /// Total Unicode scalar count of the received text.
        char_count: usize,
        /// Full decoded UTF-8 clipboard text (for external host pasteboard integration).
        text: String,
    },
    /// Text arrived, but the system pasteboard rejected the write.
    ClipboardWriteFailed {
        /// Source device short ID.
        source_did: String,
        /// Full text available for a manual retry.
        text: String,
        /// Short preview for the history list.
        preview: String,
    },
    /// Local clipboard update was pushed to a connected peer.
    ClipboardSent {
        /// Local pasteboard sequence counter.
        sequence: u64,
        /// Transport channel name (`"mesh"` or `"channel"`).
        channel: String,
        /// Truncated UTF-8 preview of the clipboard text that was sent.
        preview: String,
    },
    /// Remote phone requested `MiTrustService` biometric bind or Touch ID unlock signing.
    TrustAuthRequest {
        /// Unique correlation ID to pass back to [`receive_probe::ServiceCommand::SubmitTrustResponse`].
        request_id: u64,
        /// `"bind"` or `"auth"`.
        operation: String,
        /// Requesting phone short device ID.
        peer_did: String,
        /// Empty for `"bind"`; lowercase hex TLV prefix to sign via RSA PKCS#1 v1.5 SHA-256 for `"auth"`.
        payload_hex: String,
    },
    /// Lock-screen notification pushed by a synced phone over `00150323` `notifi_trans`.
    PhoneNotificationReceived {
        /// Requesting phone short device ID.
        peer_did: String,
        /// Phone socket address (`ip:port`) when known.
        peer_addr: String,
        /// Phone market / display name (e.g. `"Xiaomi 16"`).
        device_name: String,
        /// Source Android package name (e.g. `"com.tencent.mm"`).
        package_name: String,
        /// Human-readable app label (e.g. `"微信"`).
        app_name: String,
        /// Android notification ID.
        notification_id: i32,
        /// Android `StatusBarNotification.getKey()`.
        notification_key: String,
        /// Optional Android notification category (e.g. `"msg"`).
        category: Option<String>,
        /// Notification title.
        title: String,
        /// Notification body text.
        content: String,
        /// Post timestamp in milliseconds since Unix epoch.
        timestamp: i64,
        /// Optional extracted verification code.
        verify_code: Option<String>,
        /// None when the host must perform the local-only copy.
        #[serde(skip_serializing_if = "Option::is_none")]
        verify_code_copied: Option<bool>,
    },
    /// Cross-device notification subscription state changed.
    NotificationSyncStateChanged {
        /// Peer short device ID (empty if not yet connected).
        peer_did: String,
        /// Lifecycle state (`"disabled"`, `"waiting_mesh"`, `"subscribing"`,
        /// `"awaiting_phone_permission"`, `"switch_off"`, `"active"`, `"error"`).
        state: String,
        /// Number of subscribed phone apps when active.
        subscribed_count: usize,
        /// Optional detail / error message.
        message: String,
    },
    /// Non-fatal diagnostic message surfaced for GUI logs (no clipboard payload text).
    DiagnosticLog {
        /// Human-readable diagnostic line.
        message: String,
    },
    /// The FFI host's bounded event queue discarded older events before delivery.
    ///
    /// Native daemon loops never emit this themselves; it is inserted by the in-process
    /// event bridge so a stalled host does not lose failures without a trace.
    EventsDropped {
        /// Number of older queued events this notice accounts for, including any
        /// unread notice it replaces.
        count: u64,
    },
}

enum HelloRole {
    Initiator,
    Responder,
}

impl HelloRole {
    fn build(self, identity: DidShort, name: &str, account_hash: &str) -> Hello {
        self.build_with_device_type(
            identity,
            name,
            account_hash,
            u64::from(mc_proto::platform::lyra_device_type()),
        )
    }

    /// Builds Hello using the enrolled certificate's device type.
    ///
    /// `AccountPair` checks this plaintext field against the Xiaomi-signed `Cert3`
    /// CN. A Windows build enrolled before the 21-type rollout still has a
    /// 14-type cert and must keep using 14 until it re-enrolls; new Windows
    /// enrollments get 21 in both the CN and Hello. Peers without a bundle use
    /// the platform default.
    fn build_for_bundle(
        self,
        identity: DidShort,
        name: &str,
        account_hash: &str,
        bundle: Option<&mc_identity::cloud_cert::IdentityCertBundle>,
    ) -> Hello {
        let device_type = bundle.map_or(
            u64::from(mc_proto::platform::lyra_device_type()),
            |bundle| u64::from(bundle.device_type),
        );
        self.build_with_device_type(identity, name, account_hash, device_type)
    }

    fn build_with_device_type(
        self,
        identity: DidShort,
        name: &str,
        account_hash: &str,
        device_type: u64,
    ) -> Hello {
        let (role, body_field) = match self {
            Self::Initiator => (1, 3),
            Self::Responder => (2, 4),
        };
        let now = now_millis();
        let name = crate::platform::effective_device_name(name);
        // `TYPE_PC (4)` triggers Wi-Fi Direct P2P negotiation on HyperOS MiShare
        // (`reason = 36018 MISHARE_P2P_CONFLICT`) when `wifi_proto` (field 10) is
        // advertised without a real P2P link. Report LAN-only mediums (`128 | 256`)
        // and omit `wifi_proto` for `TYPE_PC` so phone-to-PC transfers stay on LAN.
        let device_extras = if device_type == u64::from(mc_proto::discovery::TYPE_PC) {
            vec![
                (9, Field::Varint(128 | 256)),
                (12, Field::Bytes(vec![0x08, 0x01])),
                (13, Field::Varint(256)),
            ]
        } else {
            vec![
                (9, Field::Varint(262_274)),
                (10, Field::Bytes(vec![0x0d, 0x01, 0x10, 0x00, 0x00])),
                (12, Field::Bytes(vec![0x08, 0x01])),
                (13, Field::Varint(256)),
            ]
        };
        Hello {
            message_id: now & u64::from(u32::MAX),
            role,
            body_field,
            sent_at_ms: now,
            device: DeviceInfo {
                device_id: identity.to_text(),
                marker: 1,
                account_hash: account_hash.to_owned(),
                device_type,
                name,
                app_version: VERSION.to_owned(),
                // Field 15 identifies the hardware family to the peer. Left at the
                // default it is empty, and the phone then guesses from the oldest
                // capture — which is how a Windows host showed up as a MacBook.
                hardware: mc_proto::hello::platform_hardware().to_owned(),
                sdk_version: mc_proto::hello::platform_sdk_version().to_owned(),
                extras: device_extras,
            },
            advert: Vec::new(),
            extras: vec![
                (3, Field::Varint(256)),
                (6, Field::Bytes(vec![0x08, 0x80, 0x02, 0x2a, 0x00])),
                (6, Field::Bytes(vec![0x08, 0x80, 0x40, 0x2a, 0x00])),
                (7, Field::Bytes(Vec::new())),
            ],
        }
    }
}

/// Builds a computer TXT record from a captured template and local identity/port.
pub fn computer_txt(
    path: &std::path::Path,
    did: DidShort,
    name: &str,
    link_port: Option<u16>,
) -> std::io::Result<TxtRecord> {
    use base64::Engine as _;
    use std::io::{Error, ErrorKind::InvalidData};
    let text = std::fs::read_to_string(path)?;
    let raw = base64::engine::general_purpose::STANDARD
        .decode(text.trim())
        .map_err(|error| Error::new(InvalidData, error))?;
    let mut computer =
        ComputerAdvert::parse(&raw).map_err(|error| Error::new(InvalidData, error))?;
    if let Some(port) = link_port {
        computer
            .set_link_port(port)
            .map_err(|error| Error::new(InvalidData, error))?;
    }
    Ok(computer_record(&computer, did, name))
}

/// Builds a TXT record from a [`ComputerAdvert`], device ID, and advertised name.
///
/// The advert is stamped with the active `lyraDeviceType`
/// ([`mc_proto::platform::lyra_device_type`]) so a captured template or cloned
/// advert cannot drift from the configured identity.
#[must_use]
pub fn computer_record(computer: &ComputerAdvert, did: DidShort, name: &str) -> TxtRecord {
    computer_record_with_device_type(computer, did, name, mc_proto::platform::lyra_device_type())
}

/// Builds a TXT record stamped with an explicit `device_type` (for example the
/// enrolled `Cert3` device type in same-account mode).
#[must_use]
pub fn computer_record_with_device_type(
    computer: &ComputerAdvert,
    did: DidShort,
    name: &str,
    device_type: u8,
) -> TxtRecord {
    let name = crate::platform::effective_device_name(name);
    let mut computer = computer.clone();
    computer.device_type = mc_proto::platform::normalize_lyra_device_type(device_type);
    let mut record = TxtRecord {
        appdata_base64: Some(computer.to_base64(did, &name)),
        medium_type: Some(MEDIUM_TYPE_OBSERVED),
        ..TxtRecord::default()
    };
    record.insert(TXT_KEY_DEBUG_INFO, "{msg:hello, ifname:probe}");
    record.insert(TXT_KEY_TIMESTAMP, &now_millis().to_string());
    record
}

/// Milliseconds since `started`, modulo the KCP clock width.
#[must_use]
#[allow(clippy::cast_possible_truncation)]
pub fn link_tick(started: Instant) -> u32 {
    started.elapsed().as_millis() as u32
}

/// Whether a UDP receive error is an expected transient socket event.
///
/// Windows reports an ICMP port-unreachable queued by an earlier `send_to` as
/// `WSAECONNRESET` (`ConnectionReset`) on the next `recv_from` of an
/// unconnected UDP socket. Native links are reliable at the protocol layer, so
/// dropping one failed receive must not tear down the whole session.
#[must_use]
pub(crate) fn udp_recv_error_is_benign(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::WouldBlock
            | io::ErrorKind::TimedOut
            | io::ErrorKind::Interrupted
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::ConnectionRefused
    )
}

/// Milliseconds since the Unix epoch.
#[must_use]
pub fn now_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| {
            u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
        })
}

/// Reads `--flag <value>` from the argument list.
#[must_use]
pub fn flag_value(args: &[String], flag: &str) -> Option<String> {
    let mut iter = args.iter().skip(1);
    while let Some(arg) = iter.next() {
        if arg == flag {
            return iter.next().cloned();
        }
    }
    None
}

/// Loads the configuration named by `--config`, or the default path.
pub fn load_config(args: &[String]) -> Result<config::Config, config::ConfigError> {
    let path = flag_value(args, "--config")
        .map_or_else(config::Config::default_path, std::path::PathBuf::from);
    config::Config::load(&path)
}

/// Registers termination signals and returns a shared stop flag.
pub fn install_signal_flag() -> Result<std::sync::Arc<std::sync::atomic::AtomicBool>, String> {
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    for signal in [signal_hook::consts::SIGTERM, signal_hook::consts::SIGINT] {
        signal_hook::flag::register(signal, std::sync::Arc::clone(&stop))
            .map_err(|error| format!("cannot install the signal handler: {error}"))?;
    }
    Ok(stop)
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine as _;
    use mc_proto::discovery::ComputerAdvert;
    use mc_proto::hello::Hello;

    #[test]
    fn transient_udp_errors_do_not_terminate_a_native_session() {
        for kind in [
            io::ErrorKind::WouldBlock,
            io::ErrorKind::TimedOut,
            io::ErrorKind::Interrupted,
            io::ErrorKind::ConnectionReset,
            io::ErrorKind::ConnectionAborted,
            io::ErrorKind::ConnectionRefused,
        ] {
            assert!(udp_recv_error_is_benign(&io::Error::from(kind)));
        }
        assert!(!udp_recv_error_is_benign(&io::Error::other(
            "socket closed"
        )));
    }

    #[test]
    fn hello_reports_platform_identity_and_caller_name() {
        let did = DidShort::parse("0F1E2D3C").expect("literal did");
        let hello = HelloRole::Initiator.build(did, "MiConnectLite-Windows", "A1B2");
        assert_eq!(hello.device.name, "MiConnectLite-Windows");
        assert_eq!(
            hello.device.device_type,
            u64::from(mc_proto::platform::lyra_device_type())
        );
        let parsed = Hello::parse(&hello.to_bytes()).expect("round trip");
        assert_eq!(parsed.device.name, "MiConnectLite-Windows");
        assert_eq!(parsed.device.device_type, hello.device.device_type);
        if cfg!(windows) {
            assert_eq!(
                hello.device.device_type,
                u64::from(mc_proto::discovery::TYPE_OTHER_PC),
                "Windows defaults to OtherPc (21) for LAN-only MiShare"
            );
            assert_eq!(hello.device.hardware, "Windows");
            assert_eq!(hello.device.sdk_version, "windows");
            let raw = String::from_utf8_lossy(&hello.to_bytes()).into_owned();
            assert!(!raw.contains("MacBook"));
            assert!(!raw.contains("macOS"));
        } else if cfg!(target_os = "macos") {
            assert_eq!(
                hello.device.device_type,
                u64::from(mc_proto::discovery::TYPE_COMPUTER)
            );
            assert_eq!(hello.device.hardware, "Mac");
            assert_eq!(hello.device.sdk_version, "macos");
        }
    }

    #[test]
    fn hello_and_txt_fall_back_to_a_non_mac_name_on_windows() {
        let did = DidShort::parse("0F1E2D3C").expect("literal did");
        let hello = HelloRole::Responder.build(did, "", "A1B2");
        let advert = ComputerAdvert::with_account(did, [0xA1, 0xB2], "", 60_562);
        let record = computer_record(&advert, did, "");
        let encoded = record.appdata_base64.expect("appdata");
        let raw = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .expect("base64");
        let parsed = ComputerAdvert::parse(&raw).expect("advert");
        assert_eq!(
            hello.device.device_type,
            u64::from(mc_proto::platform::lyra_device_type())
        );
        assert_eq!(parsed.device_type, mc_proto::platform::lyra_device_type());
        if cfg!(windows) {
            assert_eq!(
                hello.device.device_type,
                u64::from(mc_proto::discovery::TYPE_OTHER_PC),
                "Windows defaults to OtherPc (21) for LAN-only MiShare"
            );
            assert_eq!(parsed.device_type, mc_proto::discovery::TYPE_OTHER_PC);
            let expected = crate::platform::effective_device_name("");
            assert_ne!(expected, "");
            assert_eq!(hello.device.name, expected);
            assert_eq!(parsed.name, expected);
            assert_eq!(hello.device.hardware, "Windows");
            assert_eq!(hello.device.sdk_version, "windows");
            let hello_raw = String::from_utf8_lossy(&hello.to_bytes()).into_owned();
            assert!(!hello_raw.contains("macOS"));
            if crate::platform::host_name().is_none() {
                assert!(!expected.contains("MacBook"));
            }
        } else {
            assert_eq!(hello.device.name, "");
            assert_eq!(parsed.name, "");
        }
    }

    #[test]
    fn hello_matches_the_enrolled_certificate_type() {
        let did = DidShort::parse("0F1E2D3C").expect("literal did");
        for device_type in [4, 13, 14, 15, 16, 17, 21] {
            let bundle = mc_identity::cloud_cert::IdentityCertBundle {
                user_id: "2400000000".to_owned(),
                uid_hash_hex: "A1B2".to_owned(),
                did_long: did.to_text(),
                did_short: did.to_text(),
                uni_did: "00000000-0000-4000-8000-000000000001".to_owned(),
                device_type,
                private_key_hex: String::new(),
                cert2_pem: String::new(),
                cert3_pem: String::new(),
                enrolled_at_unix: 0,
            };
            let hello = HelloRole::Initiator.build_for_bundle(
                did,
                "MiConnectLite-Windows",
                "A1B2",
                Some(&bundle),
            );
            assert_eq!(hello.device.device_type, u64::from(device_type));
            let reply = HelloRole::Responder.build_for_bundle(
                did,
                "MiConnectLite-Windows",
                "A1B2",
                Some(&bundle),
            );
            assert_eq!(reply.device.device_type, u64::from(device_type));
        }
        let anonymous =
            HelloRole::Initiator.build_for_bundle(did, "MiConnectLite-Windows", "0000", None);
        assert_eq!(
            anonymous.device.device_type,
            u64::from(mc_proto::platform::lyra_device_type())
        );
    }

    #[test]
    fn txt_advert_carries_the_caller_name() {
        let did = DidShort::parse("0F1E2D3C").expect("literal did");
        let advert = ComputerAdvert::with_account(did, [0xA1, 0xB2], "ignored", 60_562);
        let record = computer_record(&advert, did, "MiConnectLite-Windows");
        let encoded = record.appdata_base64.expect("appdata");
        let raw = base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .expect("base64");
        let parsed = ComputerAdvert::parse(&raw).expect("advert");
        assert_eq!(parsed.name, "MiConnectLite-Windows");
        assert_eq!(
            parsed.device_type,
            mc_proto::platform::lyra_device_type(),
            "computer_record must stamp the local platform device type"
        );
        let text = String::from_utf8_lossy(&raw);
        assert!(!text.contains("MacBook"));
        assert!(!text.contains("macOS"));
    }
}
