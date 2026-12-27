//! C-ABI static library exposing `mi-connect-lite` native capabilities to Swift.
//!
//! All functions use a uniform UTF-8 JSON envelope (`{"ok": ...}` or `{"error": "..."}`)
//! returned as heap-allocated C strings freed via [`mc_string_free`]. Raw `unsafe`
//! pointer handling is isolated in [`capi`].

use std::collections::VecDeque;
use std::net::{SocketAddr, UdpSocket};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use mc_daemon::NativeEvent;
use mc_daemon::config::Config;
use mc_daemon::native_mirror::{MirrorController, MirrorInputCommand, MirrorOptions};
use mc_daemon::native_send::{
    SendOptions, default_peer_cache_path, discover_peer, discover_peers, load_cached_peers,
    probe_peer_hello, save_cached_peers, send_files_with_progress, try_load_cached_peers,
    write_cached_peers,
};
use mc_daemon::receive_probe::{
    OfferMode, ReceiveOptions, ServiceCommand, notification_config_path, run_with_stop_and_commands,
};
use mc_identity::account::{AccountMaterial, StoredAccount};
use mc_identity::cloud_cert::{
    CloudSession, DEFAULT_CLOUD_ORIGIN, IdentityCertBundle, enroll_device_certs,
    enroll_device_certs_with_type,
};
use mc_identity::passport::{
    PASSPORT_ORIGIN, QrLoginSession, generate_passport_device_id, poll_qr_login, start_qr_login,
};
use mc_identity::tokens::SID_LYRA;
use mc_proto::did::DidShort;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const PASSPORT_UA: &str = "HyperConnect/1.0";
const MAX_QUEUED_EVENTS: usize = 256;

/// Opaque handle owning the single native receiver/mesh/clipboard worker thread.
pub struct McServiceHandle {
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
    state: Arc<Mutex<ServiceState>>,
    events: Arc<Mutex<VecDeque<NativeEvent>>>,
    event_seq: Arc<AtomicU64>,
    cmd_tx: Mutex<Sender<ServiceCommand>>,
    wake_socket: Option<UdpSocket>,
}

/// Opaque handle owning a native `PhoneMirror` (秒享桌面) worker session.
pub struct McMirrorHandle {
    controller: MirrorController,
}

#[derive(Debug, Clone, Serialize)]
#[allow(clippy::struct_excessive_bools)]
struct ServiceStatusSnapshot {
    running: bool,
    listen_port: u16,
    did_short: String,
    uid_hash_hex: String,
    peer_did: Option<String>,
    peer_connected: bool,
    mesh_synced: bool,
    received_count: u64,
    clipboard_active: bool,
    clipboard_peer_addr: Option<String>,
    last_error: Option<String>,
}

#[derive(Debug, Clone)]
#[allow(clippy::struct_excessive_bools)]
struct ServiceState {
    running: bool,
    listen_port: u16,
    did_short: String,
    uid_hash_hex: String,
    peer_did: Option<String>,
    peer_connected: bool,
    mesh_synced: bool,
    received_count: u64,
    clipboard_active: bool,
    clipboard_peer_addr: Option<String>,
    last_error: Option<String>,
    clipboard_error: Option<String>,
}

impl ServiceState {
    fn snapshot(&self) -> ServiceStatusSnapshot {
        ServiceStatusSnapshot {
            running: self.running,
            listen_port: self.listen_port,
            did_short: self.did_short.clone(),
            uid_hash_hex: self.uid_hash_hex.clone(),
            peer_did: self.peer_did.clone(),
            peer_connected: self.peer_connected,
            mesh_synced: self.mesh_synced,
            received_count: self.received_count,
            clipboard_active: self.clipboard_active,
            clipboard_peer_addr: self.clipboard_peer_addr.clone(),
            last_error: self.last_error.clone(),
        }
    }
}

#[derive(Debug, Deserialize)]
struct MirrorStartRequest {
    #[serde(default)]
    target: Option<String>,
    #[serde(default = "default_device_name")]
    device_name: String,
    #[serde(default = "default_mirror_width")]
    width: u32,
    #[serde(default = "default_mirror_height")]
    height: u32,
    #[serde(default = "default_true")]
    use_account: bool,
    #[serde(default)]
    trust_rsa_pub_pkcs1_hex: Option<String>,
    #[serde(default)]
    touch_id_available: bool,
    #[serde(default)]
    sync_clipboard: bool,
}

fn default_mirror_width() -> u32 {
    1080
}

fn default_mirror_height() -> u32 {
    2400
}

#[derive(Debug, Serialize)]
struct AccountStatusDto {
    logged_in: bool,
    source: String,
    user_id_masked: Option<String>,
    uid_hash_hex: String,
    cert_enrolled: bool,
    device_type: Option<u32>,
    did_short: Option<String>,
    did_long: Option<String>,
    account_path: String,
    cert_path: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct QrSessionDto {
    login_url: String,
    qr_image_url: String,
    lp_url: String,
    qr_tips: String,
    timeout_secs: u64,
}

#[derive(Debug, Deserialize)]
struct SendFilesRequest {
    target: Option<String>,
    #[serde(default = "default_device_name")]
    device_name: String,
    files: Vec<String>,
    #[serde(default = "default_send_timeout_secs")]
    timeout_secs: u64,
    #[serde(default = "default_true")]
    use_account: bool,
}

#[derive(Debug, Deserialize)]
#[allow(clippy::struct_excessive_bools)]
struct ServiceConfigRequest {
    #[serde(default = "default_device_name")]
    device_name: String,
    inbox_dir: Option<String>,
    #[serde(default = "default_true")]
    auto_accept: bool,
    #[serde(default = "default_true")]
    clipboard_enabled: bool,
    #[serde(default)]
    notification_sync: bool,
    #[serde(default)]
    external_clipboard: bool,
    #[serde(default = "default_true")]
    use_account: bool,
    #[serde(default)]
    discoverable_by_everyone: bool,
    #[serde(default)]
    port: u16,
    #[serde(default)]
    device_type: Option<u8>,
}

fn default_device_name() -> String {
    mc_daemon::platform::ffi_default_device_name()
}

fn default_send_timeout_secs() -> u64 {
    120
}

fn default_true() -> bool {
    true
}

fn mask_id(value: &str) -> String {
    let chars: Vec<char> = value.chars().collect();
    if chars.len() <= 4 {
        return "*".repeat(chars.len());
    }
    let head: String = chars.iter().take(2).collect();
    let tail: String = chars.iter().skip(chars.len() - 2).collect();
    format!("{head}****{tail}")
}

fn notification_config_path_value() -> Result<Value, String> {
    let path = mc_core::notification::ensure_config_file(&notification_config_path())
        .map_err(|e| e.to_string())?;
    Ok(json!(path.display().to_string()))
}

fn account_status_value() -> Result<Value, String> {
    let account_path = StoredAccount::default_path();
    let cert_path = IdentityCertBundle::default_path();

    let (logged_in, source, user_id_masked, mut uid_hash) = match AccountMaterial::load_standalone()
    {
        Ok((material, _)) => (
            material.is_complete(),
            "standalone".to_owned(),
            Some(mask_id(&material.user_id)),
            material.uid_hash_hex(),
        ),
        Err(_) => (false, "none".to_owned(), None, "0000".to_owned()),
    };

    let (cert_enrolled, device_type, did_short, did_long) =
        match IdentityCertBundle::load(&cert_path) {
            Ok(bundle) => {
                if uid_hash == "0000" {
                    uid_hash.clone_from(&bundle.uid_hash_hex);
                }
                (
                    true,
                    Some(bundle.device_type),
                    Some(bundle.did_short),
                    Some(bundle.did_long),
                )
            }
            Err(_) => (false, None, None, None),
        };

    let dto = AccountStatusDto {
        logged_in,
        source,
        user_id_masked,
        uid_hash_hex: uid_hash,
        cert_enrolled,
        device_type,
        did_short,
        did_long,
        account_path: account_path.display().to_string(),
        cert_path: cert_path.display().to_string(),
    };
    serde_json::to_value(dto).map_err(|e| e.to_string())
}

fn qr_login_start_value() -> Result<Value, String> {
    let session =
        start_qr_login(PASSPORT_ORIGIN, SID_LYRA, PASSPORT_UA).map_err(|e| e.to_string())?;
    let dto = QrSessionDto {
        login_url: session.login_url,
        qr_image_url: session.qr_image_url,
        lp_url: session.lp_url,
        qr_tips: session.qr_tips,
        timeout_secs: session.timeout_secs,
    };
    serde_json::to_value(dto).map_err(|e| e.to_string())
}

fn qr_login_poll_value(session_json: &str, auto_enroll: bool) -> Result<Value, String> {
    let dto: QrSessionDto =
        serde_json::from_str(session_json).map_err(|e| format!("invalid session JSON: {e}"))?;
    let session = QrLoginSession {
        login_url: dto.login_url,
        qr_image_url: dto.qr_image_url,
        lp_url: dto.lp_url,
        qr_tips: dto.qr_tips,
        timeout_secs: dto.timeout_secs,
    };
    let result = poll_qr_login(&session, PASSPORT_UA).map_err(|e| e.to_string())?;
    let now_unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let stored = StoredAccount {
        user_id: result.user_id,
        c_user_id: result.c_user_id,
        pass_token: result.pass_token,
        device_id: generate_passport_device_id(),
        logged_in_at_unix: now_unix,
    };
    let account_path = StoredAccount::default_path();
    stored.save(&account_path).map_err(|e| e.to_string())?;

    if auto_enroll {
        let cert_path = IdentityCertBundle::default_path();
        let expected_type = u32::from(mc_proto::platform::lyra_device_type());
        let existing_matches = IdentityCertBundle::load(&cert_path)
            .is_ok_and(|b| b.user_id == stored.user_id && b.device_type == expected_type);
        if !existing_matches {
            let cloud_session =
                CloudSession::from_stored_account(&account_path).map_err(|e| e.to_string())?;
            let bundle =
                enroll_device_certs_with_type(DEFAULT_CLOUD_ORIGIN, &cloud_session, expected_type)
                    .map_err(|e| e.to_string())?;
            bundle.save(&cert_path).map_err(|e| e.to_string())?;
        }
    }
    account_status_value()
}

fn cert_enroll_value(force: bool) -> Result<Value, String> {
    let cert_path = IdentityCertBundle::default_path();
    if cert_path.exists() && !force {
        let _ = IdentityCertBundle::load(&cert_path).map_err(|e| e.to_string())?;
        return account_status_value();
    }
    let session = CloudSession::from_stored_account(&StoredAccount::default_path())
        .map_err(|e| e.to_string())?;
    let bundle = enroll_device_certs(DEFAULT_CLOUD_ORIGIN, &session).map_err(|e| e.to_string())?;
    bundle.save(&cert_path).map_err(|e| e.to_string())?;
    account_status_value()
}

fn account_logout_value(remove_cert: bool) -> Result<Value, String> {
    let account_path = StoredAccount::default_path();
    if account_path.exists() {
        std::fs::remove_file(&account_path)
            .map_err(|e| format!("failed to remove {}: {e}", account_path.display()))?;
    }
    if remove_cert {
        let cert_path = IdentityCertBundle::default_path();
        if cert_path.exists() {
            std::fs::remove_file(&cert_path)
                .map_err(|e| format!("failed to remove {}: {e}", cert_path.display()))?;
        }
    }
    account_status_value()
}

fn resolve_local_identity(
    use_account: bool,
) -> Result<(DidShort, Option<IdentityCertBundle>), String> {
    let bundle = if use_account {
        let cert_path = IdentityCertBundle::default_path();
        IdentityCertBundle::load(&cert_path).ok()
    } else {
        None
    };
    let config = Config::load(&Config::default_path()).map_err(|e| e.to_string())?;
    let did = match bundle.as_ref().and_then(|b| b.parsed_did_short().ok()) {
        Some(enrolled) => enrolled,
        None => config.device_id().map_err(|e| e.to_string())?,
    };
    Ok((did, bundle))
}

#[derive(serde::Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case")]
enum PeerRequest {
    Remembered {
        existing: Vec<mc_core::peers::DiscoveredPeer>,
        fresh: Vec<mc_core::peers::DiscoveredPeer>,
        limit: Option<usize>,
    },
    Refresh {
        snapshot: mc_core::peers::PeerSnapshot,
        discovered: Vec<mc_core::peers::DiscoveredPeer>,
        now: f64,
        ttl: Option<f64>,
    },
    Plan {
        mdns: Vec<mc_core::peers::DiscoveredPeer>,
        hints: Vec<mc_ble::BleHint>,
        cached: Vec<mc_core::peers::DiscoveredPeer>,
        local_did: Option<String>,
        local_hash: Option<String>,
    },
    LoadFile {
        path: String,
    },
    SaveFile {
        path: String,
        peers: Vec<mc_core::peers::DiscoveredPeer>,
    },
    Probe {
        targets: Vec<String>,
        device_name: String,
        timeout_ms: u32,
        #[serde(default)]
        discovered: Vec<mc_core::peers::DiscoveredPeer>,
        #[serde(default)]
        cached: Vec<mc_core::peers::DiscoveredPeer>,
    },
    /// Probes one manually entered `IP:port` and marks a response as `manual`
    /// so later discovery rounds cannot displace it.
    ProbeManual {
        target: String,
        device_name: String,
        timeout_ms: u32,
    },
}

fn peer_request_value(input: &str) -> Result<Value, String> {
    use mc_core::peers::{plan_probes, remembered};
    let request: PeerRequest = serde_json::from_str(input).map_err(|e| e.to_string())?;
    let value = match request {
        PeerRequest::Remembered {
            existing,
            fresh,
            limit,
        } => serde_json::to_value(remembered(existing, fresh, limit)).map_err(|e| e.to_string())?,
        PeerRequest::Refresh {
            mut snapshot,
            discovered,
            now,
            ttl,
        } => {
            snapshot.refresh(discovered, now, ttl);
            serde_json::to_value(snapshot).map_err(|e| e.to_string())?
        }
        PeerRequest::Plan {
            mdns,
            hints,
            cached,
            local_did,
            local_hash,
        } => serde_json::to_value(plan_probes(
            &mdns,
            hints,
            &cached,
            local_did.as_deref(),
            local_hash.as_deref(),
        ))
        .map_err(|e| e.to_string())?,
        PeerRequest::LoadFile { path } => {
            let peers = try_load_cached_peers(std::path::Path::new(&path))
                .map_err(|error| error.to_string())?;
            serde_json::to_value(peers).map_err(|e| e.to_string())?
        }
        PeerRequest::SaveFile { path, peers } => {
            write_cached_peers(std::path::Path::new(&path), &peers)
                .map_err(|error| error.to_string())?;
            Value::Bool(true)
        }
        PeerRequest::Probe {
            targets,
            device_name,
            timeout_ms,
            discovered,
            cached,
        } => probe_peers_value(&targets, &device_name, timeout_ms, &discovered, &cached)?,
        PeerRequest::ProbeManual {
            target,
            device_name,
            timeout_ms,
        } => {
            let peer = probe_manual_peer_value(&target, &device_name, timeout_ms)?;
            serde_json::to_value(peer).map_err(|e| e.to_string())?
        }
    };
    Ok(value)
}

#[derive(serde::Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case")]
enum ClipboardPolicyRequest {
    Apply {
        state: mc_core::clipboard::ClipboardRetryState,
        event: mc_core::clipboard::ClipboardRetryEvent,
        now: f64,
    },
    AutoConnect {
        state: mc_core::clipboard::ClipboardRetryState,
        conditions: mc_core::clipboard::AutoConnectConditions,
        now: f64,
    },
    HasSensitiveType {
        types: Vec<String>,
    },
}

fn clipboard_policy_request_value(input: &str) -> Result<Value, String> {
    let request: ClipboardPolicyRequest = serde_json::from_str(input).map_err(|e| e.to_string())?;
    match request {
        ClipboardPolicyRequest::Apply {
            mut state,
            event,
            now,
        } => {
            state.apply(event, now);
            serde_json::to_value(state).map_err(|e| e.to_string())
        }
        ClipboardPolicyRequest::AutoConnect {
            state,
            conditions,
            now,
        } => serde_json::to_value(mc_core::clipboard::should_auto_connect(
            &state,
            &conditions,
            now,
        ))
        .map_err(|e| e.to_string()),
        ClipboardPolicyRequest::HasSensitiveType { types } => Ok(Value::Bool(
            mc_core::clipboard::has_sensitive_pasteboard_type(&types),
        )),
    }
}

#[derive(serde::Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case")]
enum UpdateRequest {
    Compare {
        lhs: String,
        rhs: String,
    },
    Evaluate {
        status: u16,
        body: String,
        current_version: String,
    },
}

fn update_request_value(input: &str) -> Result<Value, String> {
    let request: UpdateRequest = serde_json::from_str(input).map_err(|e| e.to_string())?;
    match request {
        UpdateRequest::Compare { lhs, rhs } => {
            let cmp = match mc_core::update::compare_versions(&lhs, &rhs) {
                std::cmp::Ordering::Less => -1_i32,
                std::cmp::Ordering::Equal => 0_i32,
                std::cmp::Ordering::Greater => 1_i32,
            };
            Ok(Value::from(cmp))
        }
        UpdateRequest::Evaluate {
            status,
            body,
            current_version,
        } => serde_json::to_value(mc_core::update::evaluate_release_response(
            status,
            &body,
            &current_version,
        ))
        .map_err(|e| e.to_string()),
    }
}

#[derive(serde::Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case")]
enum FileNotificationRequest {
    Push {
        state: mc_core::file_notification::FileReceiveNotificationState,
        item: mc_core::file_notification::ReceivedFileItem,
        now: f64,
    },
    Poll {
        state: mc_core::file_notification::FileReceiveNotificationState,
        now: f64,
    },
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct FileNotificationResponse {
    state: mc_core::file_notification::FileReceiveNotificationState,
    notification: Option<mc_core::file_notification::FileReceiveNotification>,
    next_flush_delay_secs: Option<f64>,
}

#[derive(serde::Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case")]
enum NotificationCenterRequest {
    NormalizePrefs {
        prefs: mc_core::notification_center::NotificationPreferences,
    },
    Evaluate {
        prefs: mc_core::notification_center::NotificationPreferences,
        category: mc_core::notification_center::NotificationCategory,
    },
    HistoryRecord {
        history: mc_core::notification_center::NotificationHistory,
        item: mc_core::notification_center::NotificationRecord,
    },
    HistoryMarkAllRead {
        history: mc_core::notification_center::NotificationHistory,
    },
    HistoryResolveApproval {
        history: mc_core::notification_center::NotificationHistory,
        offer_id: u64,
        accepted: bool,
    },
    HistoryClearResolved {
        history: mc_core::notification_center::NotificationHistory,
    },
    HistoryRemove {
        history: mc_core::notification_center::NotificationHistory,
        id: String,
    },
}

#[derive(serde::Serialize)]
#[serde(rename_all = "snake_case")]
struct NotificationEvaluateResponse {
    category_enabled: bool,
    should_show_popup: bool,
    should_play_sound: bool,
    effective_duration_secs: u16,
    macos_sound_name: Option<&'static str>,
    custom_sound_path: Option<String>,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "snake_case")]
struct NotificationHistoryResponse {
    history: mc_core::notification_center::NotificationHistory,
    unread_count: usize,
}

#[derive(serde::Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case")]
enum DeviceIdentityRequest {
    Options,
    Set {
        #[serde(rename = "deviceType")]
        device_type: u8,
    },
    Enroll {
        #[serde(rename = "deviceType")]
        device_type: u8,
        #[serde(default)]
        force: bool,
    },
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct DeviceIdentityOptionDto {
    device_type: u8,
    slug: &'static str,
    label: &'static str,
    phone_card_preview: &'static str,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct DeviceIdentityCatalogDto {
    default_device_type: u8,
    active_device_type: u8,
    options: Vec<DeviceIdentityOptionDto>,
}

fn device_identity_request_value(input: &str) -> Result<Value, String> {
    let request: DeviceIdentityRequest = serde_json::from_str(input).map_err(|e| e.to_string())?;
    match request {
        DeviceIdentityRequest::Options => {
            let options = mc_proto::platform::COMPUTER_DEVICE_IDENTITIES
                .iter()
                .map(|opt| DeviceIdentityOptionDto {
                    device_type: opt.device_type,
                    slug: opt.slug,
                    label: opt.label,
                    phone_card_preview: opt.phone_card_preview,
                })
                .collect();
            serde_json::to_value(DeviceIdentityCatalogDto {
                default_device_type: mc_proto::platform::default_lyra_device_type(),
                active_device_type: mc_proto::platform::lyra_device_type(),
                options,
            })
            .map_err(|e| e.to_string())
        }
        DeviceIdentityRequest::Set { device_type } => {
            let effective = mc_proto::platform::set_lyra_device_type(device_type);
            Ok(json!({ "activeDeviceType": effective }))
        }
        DeviceIdentityRequest::Enroll { device_type, force } => {
            let effective = mc_proto::platform::set_lyra_device_type(device_type);
            let target_type = u32::from(effective);
            let cert_path = IdentityCertBundle::default_path();
            if cert_path.exists()
                && !force
                && let Ok(bundle) = IdentityCertBundle::load(&cert_path)
                && bundle.device_type == target_type
            {
                return account_status_value();
            }
            let session = CloudSession::from_stored_account(&StoredAccount::default_path())
                .map_err(|e| e.to_string())?;
            let bundle = enroll_device_certs_with_type(DEFAULT_CLOUD_ORIGIN, &session, target_type)
                .map_err(|e| e.to_string())?;
            bundle.save(&cert_path).map_err(|e| e.to_string())?;
            account_status_value()
        }
    }
}

fn file_notification_request_value(input: &str) -> Result<Value, String> {
    let request: FileNotificationRequest =
        serde_json::from_str(input).map_err(|e| e.to_string())?;
    match request {
        FileNotificationRequest::Push {
            mut state,
            item,
            now,
        } => {
            state.push(item, now);
            let next_flush_delay_secs = state.next_flush_delay_secs(now);
            serde_json::to_value(FileNotificationResponse {
                state,
                notification: None,
                next_flush_delay_secs,
            })
            .map_err(|e| e.to_string())
        }
        FileNotificationRequest::Poll { mut state, now } => {
            let notification = state.poll(now);
            let next_flush_delay_secs = state.next_flush_delay_secs(now);
            serde_json::to_value(FileNotificationResponse {
                state,
                notification,
                next_flush_delay_secs,
            })
            .map_err(|e| e.to_string())
        }
    }
}

fn notification_center_request_value(input: &str) -> Result<Value, String> {
    let request: NotificationCenterRequest =
        serde_json::from_str(input).map_err(|e| e.to_string())?;
    match request {
        NotificationCenterRequest::NormalizePrefs { prefs } => {
            serde_json::to_value(prefs.normalized()).map_err(|e| e.to_string())
        }
        NotificationCenterRequest::Evaluate { prefs, category } => {
            let macos_sound_name = match &prefs.sound {
                mc_core::notification_center::NotificationSound::System(preset) => {
                    Some(preset.macos_sound_name())
                }
                mc_core::notification_center::NotificationSound::CustomFile(_) => None,
            };
            serde_json::to_value(NotificationEvaluateResponse {
                category_enabled: prefs.is_category_enabled(category),
                should_show_popup: prefs.should_show_popup(category),
                should_play_sound: prefs.should_play_sound(category),
                effective_duration_secs: prefs.effective_duration_secs(),
                macos_sound_name,
                custom_sound_path: prefs.custom_sound_path().map(str::to_owned),
            })
            .map_err(|e| e.to_string())
        }
        NotificationCenterRequest::HistoryRecord { mut history, item } => {
            history.record(item);
            let unread_count = history.unread_count();
            serde_json::to_value(NotificationHistoryResponse {
                history,
                unread_count,
            })
            .map_err(|e| e.to_string())
        }
        NotificationCenterRequest::HistoryMarkAllRead { mut history } => {
            history.mark_all_read();
            let unread_count = history.unread_count();
            serde_json::to_value(NotificationHistoryResponse {
                history,
                unread_count,
            })
            .map_err(|e| e.to_string())
        }
        NotificationCenterRequest::HistoryResolveApproval {
            mut history,
            offer_id,
            accepted,
        } => {
            history.resolve_approval(offer_id, accepted);
            let unread_count = history.unread_count();
            serde_json::to_value(NotificationHistoryResponse {
                history,
                unread_count,
            })
            .map_err(|e| e.to_string())
        }
        NotificationCenterRequest::HistoryClearResolved { mut history } => {
            history.clear_resolved();
            let unread_count = history.unread_count();
            serde_json::to_value(NotificationHistoryResponse {
                history,
                unread_count,
            })
            .map_err(|e| e.to_string())
        }
        NotificationCenterRequest::HistoryRemove { mut history, id } => {
            history.remove(&id);
            let unread_count = history.unread_count();
            serde_json::to_value(NotificationHistoryResponse {
                history,
                unread_count,
            })
            .map_err(|e| e.to_string())
        }
    }
}

fn discover_peers_value(timeout_ms: u32) -> Result<Value, String> {
    let (did, bundle) = resolve_local_identity(true)?;
    let local_hash = bundle.as_ref().map(|b| b.uid_hash_hex.as_str());
    let timeout = Duration::from_millis(u64::from(timeout_ms.clamp(300, 15_000)));
    let peers = discover_peers(did, local_hash, timeout).map_err(|e| e.to_string())?;
    if !peers.is_empty() {
        let _ = save_cached_peers(&default_peer_cache_path(), &peers);
    }
    serde_json::to_value(peers).map_err(|e| e.to_string())
}

fn probe_peer_value(
    peer_addr_raw: &str,
    device_name: &str,
    timeout_ms: u32,
) -> Result<Value, String> {
    let peer = parse_peer_socket_address(peer_addr_raw)?;
    let (did, bundle) = resolve_local_identity(true)?;
    let local_hash = bundle.as_ref().map(|b| b.uid_hash_hex.as_str());
    let timeout = Duration::from_millis(u64::from(timeout_ms.clamp(300, 10_000)));
    let name = if device_name.trim().is_empty() {
        "MiConnectLite"
    } else {
        device_name.trim()
    };
    let peer = probe_peer_hello(did, name, peer, local_hash, timeout).map_err(|e| e.to_string())?;
    let _ = save_cached_peers(&default_peer_cache_path(), std::slice::from_ref(&peer));
    serde_json::to_value(peer).map_err(|e| e.to_string())
}

/// Probes a manually entered address and keeps the result as `manual`.
///
/// The returned JSON is one peer object, unlike `probe` which reports a batch.
fn probe_manual_peer_value(
    peer_addr_raw: &str,
    device_name: &str,
    timeout_ms: u32,
) -> Result<mc_core::peers::DiscoveredPeer, String> {
    let peer = parse_peer_socket_address(peer_addr_raw)?;
    let (did, bundle) = resolve_local_identity(true)?;
    let local_hash = bundle.as_ref().map(|b| b.uid_hash_hex.as_str());
    let timeout = Duration::from_millis(u64::from(timeout_ms.clamp(300, 10_000)));
    let name = if device_name.trim().is_empty() {
        "MiConnectLite"
    } else {
        device_name.trim()
    };
    let mut probed =
        probe_peer_hello(did, name, peer, local_hash, timeout).map_err(|e| e.to_string())?;
    // The user typed this address, and the peer just answered a `Hello` probe,
    // so this endpoint outranks unverified mDNS refreshes for the same DID.
    mc_core::peers::PeerSource::mark_manual(&mut probed);
    Ok(probed)
}

fn parse_peer_socket_address(raw: &str) -> Result<SocketAddr, String> {
    raw.trim()
        .parse()
        .map_err(|error| format!("invalid peer socket address {raw:?}: {error}"))
}

fn probe_peers_value(
    targets: &[String],
    device_name: &str,
    timeout_ms: u32,
    discovered: &[mc_core::peers::DiscoveredPeer],
    cached_hint: &[mc_core::peers::DiscoveredPeer],
) -> Result<Value, String> {
    if targets.is_empty() {
        return Ok(json!({"peers": [], "failures": [], "evicted_targets": []}));
    }
    let (did, bundle) = resolve_local_identity(true)?;
    let local_hash = bundle.as_ref().map(|b| b.uid_hash_hex.as_str());
    let timeout = Duration::from_millis(u64::from(timeout_ms.clamp(300, 10_000)));
    let (peers, mut failures) =
        mc_daemon::native_send::probe_peers_batch(did, device_name, targets, local_hash, timeout);

    let cache_path = default_peer_cache_path();
    let mut disk_cached = load_cached_peers(&cache_path);
    let combined_cached = if cached_hint.is_empty() {
        disk_cached.clone()
    } else {
        mc_core::peers::remembered(disk_cached.clone(), cached_hint.to_vec(), None)
    };
    let mut fresh_all = discovered.to_vec();
    fresh_all.extend(peers.iter().cloned());
    let evicted_targets = mc_core::peers::evictable_probe_targets(
        targets,
        &peers,
        &failures,
        &fresh_all,
        &combined_cached,
    );
    if !evicted_targets.is_empty()
        && mc_core::peers::prune_unreachable_endpoints(&mut disk_cached, &evicted_targets) > 0
        && let Err(error) = write_cached_peers(&cache_path, &disk_cached)
    {
        failures.push(format!("prune peer cache: {error}"));
    }
    if !peers.is_empty()
        && let Err(error) = save_cached_peers(&cache_path, &peers)
    {
        failures.push(format!("save peer cache: {error}"));
    }
    Ok(json!({
        "peers": peers,
        "failures": failures,
        "evicted_targets": evicted_targets,
    }))
}

fn probe_cached_peer_fallback(
    self_did: DidShort,
    device_name: &str,
    local_hash: Option<&str>,
    target: Option<&str>,
) -> Option<(String, SocketAddr)> {
    let needle = target.map(str::to_lowercase);
    let cache_path = default_peer_cache_path();
    for cached in load_cached_peers(&cache_path) {
        let sock_text = format!("{}:{}", cached.ip, cached.port);
        if let Some(needle) = &needle {
            let matches = cached.did.to_lowercase().contains(needle)
                || cached.name.to_lowercase().contains(needle)
                || sock_text.to_lowercase() == *needle;
            if !matches {
                continue;
            }
        }
        let Ok(addr) = sock_text.parse::<SocketAddr>() else {
            continue;
        };
        if let Ok(probed) = probe_peer_hello(
            self_did,
            device_name,
            addr,
            local_hash,
            Duration::from_millis(1500),
        ) {
            let label = format!("{} ({})", probed.name, probed.did);
            let _ = save_cached_peers(&cache_path, std::slice::from_ref(&probed));
            return Some((label, addr));
        }
    }
    None
}

type ActiveServiceSink = (
    std::sync::Weak<Mutex<VecDeque<NativeEvent>>>,
    std::sync::Weak<Mutex<ServiceState>>,
    std::sync::Weak<AtomicU64>,
);

static ACTIVE_SERVICE_SINK: Mutex<Option<ActiveServiceSink>> = Mutex::new(None);

fn register_active_service_sink(
    events: &Arc<Mutex<VecDeque<NativeEvent>>>,
    state: &Arc<Mutex<ServiceState>>,
    event_seq: &Arc<AtomicU64>,
) {
    if let Ok(mut guard) = ACTIVE_SERVICE_SINK.lock() {
        *guard = Some((
            Arc::downgrade(events),
            Arc::downgrade(state),
            Arc::downgrade(event_seq),
        ));
    }
}

fn emit_to_active_service(event: NativeEvent) {
    let sink = ACTIVE_SERVICE_SINK
        .lock()
        .ok()
        .and_then(|guard| guard.clone());
    if let Some((events, state, seq)) = sink
        && let (Some(events), Some(state), Some(seq)) =
            (events.upgrade(), state.upgrade(), seq.upgrade())
    {
        push_event(&events, &state, &seq, event);
    }
}

fn send_files_value(request_json: &str) -> Result<Value, String> {
    let req: SendFilesRequest = serde_json::from_str(request_json)
        .map_err(|e| format!("invalid send request JSON: {e}"))?;
    if req.files.is_empty() {
        return Err("no files selected to send".to_owned());
    }
    let (did, bundle) = resolve_local_identity(req.use_account)?;
    let target = req
        .target
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let explicit_addr = target.and_then(|raw| raw.parse::<SocketAddr>().ok());
    let local_hash = bundle.as_ref().map(|b| b.uid_hash_hex.as_str());
    let (mut peer_label, mut peer_addr) = if let Some(addr) = explicit_addr {
        (target.unwrap_or_default().to_owned(), addr)
    } else {
        match discover_peer(did, target, Duration::from_secs(5)) {
            Ok(found) => found,
            Err(err) => {
                if let Some(found) =
                    probe_cached_peer_fallback(did, &req.device_name, local_hash, target)
                {
                    found
                } else {
                    return Err(err.to_string());
                }
            }
        }
    };

    let files: Vec<PathBuf> = req.files.into_iter().map(PathBuf::from).collect();
    let timeout = Duration::from_secs(req.timeout_secs.clamp(10, 600));
    let send_id = format!("tx-{}", mc_daemon::now_millis());
    let mut emit_progress = |filename: &str, transferred: u64, total: u64, rate: u64| {
        emit_to_active_service(NativeEvent::FileTransferProgress {
            transfer_id: send_id.clone(),
            direction: "send".to_owned(),
            filename: filename.to_owned(),
            transferred_bytes: transferred,
            total_bytes: total,
            bytes_per_sec: rate,
        });
    };
    let mut attempt = send_files_with_progress(
        &SendOptions {
            identity: did,
            name: req.device_name.clone(),
            peer: peer_addr,
            files: files.clone(),
            timeout,
            identity_bundle: bundle.clone(),
        },
        &mut emit_progress,
    );

    if let Err(err) = &attempt {
        let msg = err.to_string();
        if explicit_addr.is_some()
            && (msg.contains("Hello") || msg.contains("timed out"))
            && let Ok((fresh_label, fresh_addr)) = discover_peer(did, None, Duration::from_secs(4))
            && fresh_addr != peer_addr
        {
            peer_label = fresh_label;
            peer_addr = fresh_addr;
            attempt = send_files_with_progress(
                &SendOptions {
                    identity: did,
                    name: req.device_name,
                    peer: peer_addr,
                    files,
                    timeout,
                    identity_bundle: bundle,
                },
                &mut emit_progress,
            );
        }
    }

    let report = attempt.map_err(|e| e.to_string())?;

    Ok(json!({
        "task_id": report.task_id,
        "files_sent": report.files_sent,
        "total_bytes": report.total_bytes,
        "peer_addr": peer_addr.to_string(),
        "peer_label": peer_label,
    }))
}

fn push_event(
    events: &Arc<Mutex<VecDeque<NativeEvent>>>,
    state: &Arc<Mutex<ServiceState>>,
    event_seq: &Arc<AtomicU64>,
    event: NativeEvent,
) {
    if let Ok(mut guard) = state.lock() {
        match &event {
            NativeEvent::ServerStarted {
                port,
                did,
                account_hash,
            } => {
                guard.listen_port = *port;
                guard.did_short.clone_from(did);
                guard.uid_hash_hex.clone_from(account_hash);
                guard.last_error = None;
            }
            NativeEvent::PeerConnected { peer_did, .. } => {
                guard.peer_did = Some(peer_did.clone());
                guard.peer_connected = true;
            }
            NativeEvent::PeerDisconnected { .. } => {
                guard.peer_connected = false;
                guard.mesh_synced = false;
                guard.clipboard_active = false;
                guard.clipboard_peer_addr = None;
            }
            NativeEvent::MeshSynced { peer_did } => {
                if !peer_did.is_empty() {
                    guard.peer_did = Some(peer_did.clone());
                }
                guard.mesh_synced = true;
            }
            NativeEvent::FileReceived { .. } => {
                guard.received_count = guard.received_count.saturating_add(1);
            }
            NativeEvent::FileReceiveFailed { error, .. } => {
                guard.last_error = Some(error.clone());
            }
            NativeEvent::ClipboardFailed { error } => {
                // Return the error to the caller without triggering the global service banner.
                if !guard.mesh_synced {
                    guard.clipboard_error = Some(error.clone());
                    guard.clipboard_active = false;
                    guard.clipboard_peer_addr = None;
                }
            }
            NativeEvent::FileTransferProgress { .. }
            | NativeEvent::FileTransferApprovalRequested { .. }
            | NativeEvent::ClipboardReceived { .. }
            | NativeEvent::ClipboardWriteFailed { .. }
            | NativeEvent::ClipboardSent { .. }
            | NativeEvent::TrustAuthRequest { .. }
            | NativeEvent::PhoneNotificationReceived { .. }
            | NativeEvent::NotificationSyncStateChanged { .. }
            | NativeEvent::DiagnosticLog { .. }
            | NativeEvent::EventsDropped { .. } => {}
        }
    }
    if let Ok(mut queue) = events.lock() {
        enqueue_event(&mut queue, event);
    } else {
        eprintln!("mc-ffi: event queue lock poisoned; event dropped");
    }
    event_seq.fetch_add(1, Ordering::Release);
}

/// Appends an event while keeping one spare queue slot for an [`NativeEvent::EventsDropped`]
/// notice. Without that reserved slot, overflow would remove the oldest event without
/// telling the host that anything was lost.
fn enqueue_event(queue: &mut VecDeque<NativeEvent>, event: NativeEvent) {
    const REGULAR_CAPACITY: usize = MAX_QUEUED_EVENTS - 1;

    let mut dropped = 0_u64;
    if let Some(NativeEvent::EventsDropped { count }) = queue.back() {
        dropped = dropped.saturating_add(*count);
        queue.pop_back();
    }
    while queue.len() >= REGULAR_CAPACITY {
        match queue.pop_front() {
            Some(NativeEvent::EventsDropped { count }) => {
                dropped = dropped.saturating_add(count);
            }
            Some(_) => dropped = dropped.saturating_add(1),
            None => break,
        }
    }
    queue.push_back(event);
    if dropped > 0 {
        queue.push_back(NativeEvent::EventsDropped { count: dropped });
    }
}

fn nudge_service_socket(handle: &McServiceHandle) {
    let port = handle
        .state
        .lock()
        .ok()
        .map_or(0, |guard| guard.listen_port);
    if port == 0 {
        return;
    }
    let target = SocketAddr::from(([127, 0, 0, 1], port));
    if let Some(sock) = &handle.wake_socket {
        let _ = sock.send_to(&[0_u8], target);
    } else if let Ok(sock) = UdpSocket::bind("127.0.0.1:0") {
        let _ = sock.send_to(&[0_u8], target);
    }
}

fn start_service_inner(config_json: &str) -> Result<Box<McServiceHandle>, String> {
    let cfg: ServiceConfigRequest = if config_json.trim().is_empty() {
        serde_json::from_str("{}").map_err(|e| e.to_string())?
    } else {
        serde_json::from_str(config_json).map_err(|e| format!("invalid service config: {e}"))?
    };
    if let Some(device_type) = cfg.device_type {
        let _ = mc_proto::platform::set_lyra_device_type(device_type);
    }

    let (identity, identity_bundle) = resolve_local_identity(cfg.use_account)?;
    let default_cfg = Config::load(&Config::default_path()).map_err(|e| e.to_string())?;
    let inbox_dir = cfg
        .inbox_dir
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_else(|| default_cfg.receive_directory(), PathBuf::from);
    if !inbox_dir.exists() {
        std::fs::create_dir_all(&inbox_dir)
            .map_err(|e| format!("cannot create inbox {}: {e}", inbox_dir.display()))?;
    }

    let uid_hash = identity_bundle
        .as_ref()
        .map_or_else(|| "0000".to_owned(), |b| b.uid_hash_hex.clone());
    let stop = Arc::new(AtomicBool::new(false));
    let state = Arc::new(Mutex::new(ServiceState {
        running: true,
        listen_port: 0,
        did_short: identity.to_text(),
        uid_hash_hex: uid_hash,
        peer_did: None,
        peer_connected: false,
        mesh_synced: false,
        received_count: 0,
        clipboard_active: false,
        clipboard_peer_addr: None,
        last_error: None,
        clipboard_error: None,
    }));
    let events = Arc::new(Mutex::new(VecDeque::with_capacity(64)));
    let event_seq = Arc::new(AtomicU64::new(0));

    let stop_worker = Arc::clone(&stop);
    let state_worker = Arc::clone(&state);
    let events_worker = Arc::clone(&events);
    let seq_worker = Arc::clone(&event_seq);
    let worker_name = cfg.device_name;
    let bundle_clone = identity_bundle.clone();
    let (cmd_tx, cmd_rx) = mpsc::channel();

    let worker = thread::Builder::new()
        .name("mc-ffi-service".to_owned())
        .spawn(move || {
            let options = ReceiveOptions {
                template: None,
                identity,
                name: &worker_name,
                phone: None,
                port: cfg.port,
                duration: None,
                offer_mode: OfferMode::ReceiveFiles,
                inbox_dir,
                auto_accept: cfg.auto_accept,
                clipboard: cfg.clipboard_enabled,
                external_clipboard: cfg.external_clipboard,
                notification_sync: cfg.notification_sync && bundle_clone.is_some(),
                discoverable_by_everyone: cfg.discoverable_by_everyone,
                identity_bundle: bundle_clone,
            };
            let cb = |ev: NativeEvent| push_event(&events_worker, &state_worker, &seq_worker, ev);
            if let Err(error) =
                run_with_stop_and_commands(&options, &stop_worker, Some(&cmd_rx), Some(&cb))
                && let Ok(mut guard) = state_worker.lock()
            {
                guard.last_error = Some(error.to_string());
                seq_worker.fetch_add(1, Ordering::Release);
            }
            if let Ok(mut guard) = state_worker.lock() {
                guard.running = false;
                guard.clipboard_active = false;
                guard.clipboard_peer_addr = None;
                guard.mesh_synced = false;
            }
            seq_worker.fetch_add(1, Ordering::Release);
        })
        .map_err(|e| format!("failed to spawn service thread: {e}"))?;

    let mut worker_slot = Some(worker);
    wait_for_service_ready(&state, &stop, &mut worker_slot)?;

    let wake_socket = UdpSocket::bind("127.0.0.1:0").ok();
    register_active_service_sink(&events, &state, &event_seq);
    Ok(Box::new(McServiceHandle {
        stop,
        worker: worker_slot,
        state,
        events,
        event_seq,
        cmd_tx: Mutex::new(cmd_tx),
        wake_socket,
    }))
}

fn wait_for_service_ready(
    state: &Arc<Mutex<ServiceState>>,
    stop: &AtomicBool,
    worker: &mut Option<JoinHandle<()>>,
) -> Result<(), String> {
    let deadline = Instant::now() + Duration::from_millis(500);
    while Instant::now() < deadline {
        if let Ok(guard) = state.lock() {
            if !guard.running {
                let err = guard
                    .last_error
                    .clone()
                    .unwrap_or_else(|| "service failed to start".to_owned());
                drop(guard);
                stop.store(true, Ordering::SeqCst);
                if let Some(handle) = worker.take() {
                    let _ = handle.join();
                }
                return Err(err);
            }
            if guard.listen_port != 0 {
                return Ok(());
            }
        }
        thread::sleep(Duration::from_millis(10));
    }
    Ok(())
}

fn service_status_value(handle: &McServiceHandle) -> Result<Value, String> {
    let guard = handle
        .state
        .lock()
        .map_err(|_| "service state lock poisoned".to_owned())?;
    serde_json::to_value(guard.snapshot()).map_err(|e| e.to_string())
}

fn service_poll_events_value(handle: &McServiceHandle) -> Result<Value, String> {
    let drained: Vec<NativeEvent> = {
        let mut queue = handle
            .events
            .lock()
            .map_err(|_| "event queue lock poisoned".to_owned())?;
        queue.drain(..).collect()
    };
    serde_json::to_value(drained).map_err(|e| e.to_string())
}

fn send_command(handle: &McServiceHandle, cmd: ServiceCommand) -> Result<(), String> {
    let tx = handle
        .cmd_tx
        .lock()
        .map_err(|_| "service command lock poisoned".to_owned())?;
    tx.send(cmd)
        .map_err(|_| "service worker loop has stopped".to_owned())?;
    drop(tx);
    nudge_service_socket(handle);
    Ok(())
}

fn stop_outbound_clipboard(handle: &McServiceHandle) {
    let _ = send_command(handle, ServiceCommand::DisconnectMesh);
    if let Ok(mut state_guard) = handle.state.lock() {
        state_guard.clipboard_active = false;
        state_guard.clipboard_peer_addr = None;
        state_guard.mesh_synced = false;
    }
    handle.event_seq.fetch_add(1, Ordering::Release);
}

fn service_connect_clipboard_value(
    handle: &McServiceHandle,
    peer_addr_raw: &str,
) -> Result<Value, String> {
    service_connect_clipboard_value_with_timeout(handle, peer_addr_raw, Duration::from_millis(2500))
}

fn service_connect_clipboard_value_with_timeout(
    handle: &McServiceHandle,
    peer_addr_raw: &str,
    timeout: Duration,
) -> Result<Value, String> {
    let peer: SocketAddr = peer_addr_raw
        .trim()
        .parse()
        .map_err(|e| format!("invalid peer socket address {peer_addr_raw:?}: {e}"))?;

    if let Ok(mut state_guard) = handle.state.lock() {
        state_guard.clipboard_active = true;
        state_guard.clipboard_peer_addr = Some(peer.to_string());
        state_guard.clipboard_error = None;
        state_guard.mesh_synced = false;
    }
    handle.event_seq.fetch_add(1, Ordering::Release);

    if let Err(error) = send_command(handle, ServiceCommand::ConnectMesh(peer)) {
        if let Ok(mut state_guard) = handle.state.lock() {
            state_guard.clipboard_active = false;
            state_guard.clipboard_peer_addr = None;
            state_guard.clipboard_error = Some(error.clone());
        }
        handle.event_seq.fetch_add(1, Ordering::Release);
        return Err(error);
    }

    let deadline = Instant::now() + timeout;
    loop {
        if let Ok(guard) = handle.state.lock() {
            if !guard.running || !guard.clipboard_active {
                let err = guard
                    .clipboard_error
                    .as_ref()
                    .or(guard.last_error.as_ref().filter(|_| !guard.running))
                    .cloned()
                    .unwrap_or_else(|| "clipboard connection failed".to_owned());
                return Err(err);
            }
            if guard.mesh_synced {
                let snapshot = guard.snapshot();
                drop(guard);
                return serde_json::to_value(snapshot).map_err(|e| e.to_string());
            }
        }
        if Instant::now() >= deadline {
            break;
        }
        thread::sleep(Duration::from_millis(25));
    }

    // A host-side timeout must release the optimistic `clipboard_active`
    // latch. Returning Ok(active=true) here made should_auto_connect keep
    // skipping retries until the app restarted, even though the Mesh never
    // synced.
    let mut state_guard = handle
        .state
        .lock()
        .map_err(|_| "service state lock poisoned".to_owned())?;
    if state_guard.mesh_synced {
        let snapshot = state_guard.snapshot();
        drop(state_guard);
        return serde_json::to_value(snapshot).map_err(|e| e.to_string());
    }
    if !state_guard.running || !state_guard.clipboard_active {
        return Err(state_guard
            .clipboard_error
            .clone()
            .or_else(|| {
                state_guard
                    .last_error
                    .clone()
                    .filter(|_| !state_guard.running)
            })
            .unwrap_or_else(|| "clipboard connection failed".to_owned()));
    }
    state_guard.clipboard_active = false;
    state_guard.clipboard_peer_addr = None;
    let error = "连接剪贴板超时，请重试".to_owned();
    state_guard.clipboard_error = Some(error.clone());
    drop(state_guard);
    // Cancel the stalled outbound handshake on the receiver worker so it
    // does not linger and fire a late disconnect after the caller moved on.
    let _ = send_command(handle, ServiceCommand::DisconnectMesh);
    handle.event_seq.fetch_add(1, Ordering::Release);
    Err(error)
}

fn service_push_clipboard_text_value(
    handle: &McServiceHandle,
    text: &str,
) -> Result<Value, String> {
    send_command(handle, ServiceCommand::PushClipboardText(text.to_owned()))?;
    Ok(json!(true))
}

fn service_update_trust_capability(
    handle: &McServiceHandle,
    rsa_pub_pkcs1_hex: Option<&str>,
    touch_id_available: bool,
) -> bool {
    send_command(
        handle,
        ServiceCommand::UpdateTrustCapability {
            rsa_pub_pkcs1_hex: rsa_pub_pkcs1_hex.map(str::to_owned),
            touch_id_available,
        },
    )
    .is_ok()
}

fn service_submit_trust_response(
    handle: &McServiceHandle,
    request_id: u64,
    ok: bool,
    data_hex: &str,
    error_code: i32,
) -> bool {
    send_command(
        handle,
        ServiceCommand::SubmitTrustResponse {
            request_id,
            ok,
            data_hex: data_hex.to_owned(),
            error_code,
        },
    )
    .is_ok()
}

fn parse_mirror_options(raw: &str) -> Result<MirrorOptions, String> {
    let req: MirrorStartRequest =
        serde_json::from_str(raw).map_err(|e| format!("invalid mirror options JSON: {e}"))?;
    let (identity, identity_bundle) = resolve_local_identity(req.use_account)?;
    let peer: SocketAddr = match req
        .target
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(spec) => match spec.parse::<SocketAddr>() {
            Ok(addr) => addr,
            Err(_) => {
                discover_peer(identity, Some(spec), Duration::from_secs(5))
                    .map_err(|e| e.to_string())?
                    .1
            }
        },
        None => {
            discover_peer(identity, None, Duration::from_secs(5))
                .map_err(|e| e.to_string())?
                .1
        }
    };
    let trust_rsa_pub_pkcs1 = req
        .trust_rsa_pub_pkcs1_hex
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .and_then(|s| mc_identity::trust::hex_to_bytes(s).ok())
        .filter(|b| b.len() == 270);
    Ok(MirrorOptions {
        identity,
        name: req.device_name,
        peer,
        identity_bundle,
        width: req.width.max(360),
        height: req.height.max(640),
        duration: None,
        trust_rsa_pub_pkcs1,
        touch_id_available: req.touch_id_available,
        inbox_dir: None,
        on_file_received: None,
        file_router: None,
        sync_clipboard: req.sync_clipboard,
    })
}

fn map_mouse_action(action: i32) -> Option<mc_mirror::wire::MouseAction> {
    use mc_mirror::wire::MouseAction;
    match action {
        0 => Some(MouseAction::LeftDown),
        1 => Some(MouseAction::LeftUp),
        2 => Some(MouseAction::RightDown),
        3 => Some(MouseAction::RightUp),
        4 => Some(MouseAction::LeftDoubleClick),
        5 => Some(MouseAction::Move),
        6 => Some(MouseAction::WheelForward),
        7 => Some(MouseAction::WheelBackward),
        8 => Some(MouseAction::WheelLeft),
        9 => Some(MouseAction::WheelRight),
        _ => None,
    }
}

fn map_touch_action(action: i32) -> Option<mc_mirror::wire::TouchAction> {
    use mc_mirror::wire::TouchAction;
    match action {
        0 => Some(TouchAction::Down),
        1 => Some(TouchAction::Up),
        2 => Some(TouchAction::Move),
        3 => Some(TouchAction::Cancel),
        _ => None,
    }
}

fn map_command_type(command_type: i32) -> Option<mc_mirror::wire::CommandType> {
    use mc_mirror::wire::CommandType;
    match command_type {
        0 => Some(CommandType::Home),
        1 => Some(CommandType::Back),
        2 => Some(CommandType::Menu),
        _ => None,
    }
}

fn map_drag_action(action: i32) -> Option<mc_mirror::wire::DragAction> {
    u32::try_from(action)
        .ok()
        .and_then(mc_mirror::wire::DragAction::from_u32)
}

#[derive(Debug, Default, Deserialize)]
struct MirrorDragPayloadDto {
    #[serde(default)]
    files: Vec<mc_daemon::native_mirror::DragFileEntry>,
    #[serde(default)]
    text: Option<String>,
}

fn wrap_ok(value: &Value) -> String {
    json!({ "ok": value }).to_string()
}

fn wrap_err(message: &str) -> String {
    json!({ "error": message }).to_string()
}

fn run_json<F>(op: F) -> String
where
    F: FnOnce() -> Result<Value, String>,
{
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(op)) {
        Ok(Ok(val)) => wrap_ok(&val),
        Ok(Err(err)) => wrap_err(&err),
        Err(_) => wrap_err("internal panic in mc-ffi"),
    }
}

/// Generates a unique diagnostic identifier suffix (used internally/tests).
#[must_use]
pub fn next_trace_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

#[allow(unsafe_code)]
mod capi {
    use mc_mirror::wire::{FingerCoord, ProtoFinger};
    use std::ffi::{CStr, CString, c_char, c_void};
    use std::sync::atomic::Ordering;

    use super::{
        McMirrorHandle, McServiceHandle, MirrorController, MirrorDragPayloadDto,
        MirrorInputCommand, account_logout_value, account_status_value, cert_enroll_value,
        discover_peers_value, map_command_type, map_drag_action, map_mouse_action,
        map_touch_action, notification_config_path_value, nudge_service_socket,
        parse_mirror_options, probe_peer_value, qr_login_poll_value, qr_login_start_value,
        run_json, send_files_value, service_connect_clipboard_value, service_poll_events_value,
        service_push_clipboard_text_value, service_status_value, service_submit_trust_response,
        service_update_trust_capability, start_service_inner, stop_outbound_clipboard, wrap_err,
    };

    /// Callback receiving Annex-B H.264 (`codec = 0`) or HEVC (`codec = 1`) access units.
    pub type McMirrorVideoCallback = Option<
        unsafe extern "C" fn(
            data: *const u8,
            len: usize,
            codec: u8,
            pts_90khz: u64,
            has_pts: bool,
            is_keyframe: bool,
            user_data: *mut c_void,
        ),
    >;

    /// Callback receiving JSON-encoded `MirrorStateEvent` updates.
    pub type McMirrorStateCallback =
        Option<unsafe extern "C" fn(state_json: *const c_char, user_data: *mut c_void)>;

    /// Callback receiving raw AAC-LC (`codec = 0`) or S16LE PCM (`codec = 1`).
    pub type McMirrorAudioCallback = Option<
        unsafe extern "C" fn(
            data: *const u8,
            len: usize,
            codec: u8,
            sample_rate: u32,
            channels: u8,
            frame_count: u32,
            pts_90khz: u64,
            has_pts: bool,
            user_data: *mut c_void,
        ),
    >;

    #[derive(Clone, Copy)]
    struct SendUserData(usize);

    impl SendUserData {
        fn from_ptr(ptr: *mut c_void) -> Self {
            Self(ptr as usize)
        }

        fn as_ptr(self) -> *mut c_void {
            self.0 as *mut c_void
        }
    }

    fn into_c_char(json: String) -> *mut c_char {
        CString::new(json).map_or_else(
            |_| {
                CString::new(r#"{"error":"response contained interior NUL byte"}"#)
                    .map_or(std::ptr::null_mut(), CString::into_raw)
            },
            CString::into_raw,
        )
    }

    unsafe fn read_c_str<'a>(ptr: *const c_char, name: &str) -> Result<&'a str, String> {
        if ptr.is_null() {
            return Err(format!("null pointer for `{name}`"));
        }
        // SAFETY: caller guarantees `ptr` is a valid NUL-terminated UTF-8 C string.
        unsafe { CStr::from_ptr(ptr) }
            .to_str()
            .map_err(|e| format!("invalid UTF-8 in `{name}`: {e}"))
    }

    /// Frees a heap-allocated string returned by any `mc_*` function.
    ///
    /// # Safety
    /// `ptr` must be null or a pointer previously returned by an `mc_*` function
    /// in this crate and not yet freed.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn mc_string_free(ptr: *mut c_char) {
        if !ptr.is_null() {
            // SAFETY: `ptr` was created by `CString::into_raw`.
            let _ = unsafe { CString::from_raw(ptr) };
        }
    }

    /// Returns the local Xiaomi account and certificate status JSON envelope.
    #[unsafe(no_mangle)]
    pub extern "C" fn mc_account_status() -> *mut c_char {
        into_c_char(run_json(account_status_value))
    }

    /// Starts a Xiaomi Passport QR login session.
    #[unsafe(no_mangle)]
    pub extern "C" fn mc_qr_login_start() -> *mut c_char {
        into_c_char(run_json(qr_login_start_value))
    }

    /// Polls a Passport QR login session until confirmed or expired.
    ///
    /// # Safety
    /// `session_json` must be a valid NUL-terminated UTF-8 C string.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn mc_qr_login_poll(
        session_json: *const c_char,
        auto_enroll: bool,
    ) -> *mut c_char {
        let out = run_json(|| {
            // SAFETY: caller passes valid NUL-terminated string or NULL.
            let raw = unsafe { read_c_str(session_json, "session_json") }?;
            qr_login_poll_value(raw, auto_enroll)
        });
        into_c_char(out)
    }

    /// Enrolls or refreshes Xiaomi-signed Cert2/Cert3.
    #[unsafe(no_mangle)]
    pub extern "C" fn mc_cert_enroll(force: bool) -> *mut c_char {
        into_c_char(run_json(|| cert_enroll_value(force)))
    }

    /// Removes stored standalone account credentials and optionally enrolled certificates.
    #[unsafe(no_mangle)]
    pub extern "C" fn mc_account_logout(remove_cert: bool) -> *mut c_char {
        into_c_char(run_json(|| account_logout_value(remove_cert)))
    }

    /// Applies shared discovery policy to a JSON request.
    ///
    /// # Safety
    /// The request must be a readable, NUL-terminated UTF-8 string.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn mc_peer_request(request: *const c_char) -> *mut c_char {
        into_c_char(run_json(|| {
            // SAFETY: the caller supplies a valid C string for this call.
            super::peer_request_value(unsafe { read_c_str(request, "request") }?)
        }))
    }

    /// Applies shared clipboard retry or automatic-connect policy to a JSON request.
    ///
    /// # Safety
    /// The request must be a readable, NUL-terminated UTF-8 string.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn mc_clipboard_policy_request(request: *const c_char) -> *mut c_char {
        into_c_char(run_json(|| {
            // SAFETY: the caller supplies a valid C string for this call.
            super::clipboard_policy_request_value(unsafe { read_c_str(request, "request") }?)
        }))
    }

    /// Runs the shared file-receive notification coalescing batcher (`push` or `poll`).
    ///
    /// # Safety
    /// The request must be a readable, NUL-terminated UTF-8 string.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn mc_file_notification_request(request: *const c_char) -> *mut c_char {
        into_c_char(run_json(|| {
            // SAFETY: the caller supplies a valid C string for this call.
            super::file_notification_request_value(unsafe { read_c_str(request, "request") }?)
        }))
    }

    /// Evaluates shared notification preferences and updates notification history.
    ///
    /// # Safety
    /// The request must be a readable, NUL-terminated UTF-8 string.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn mc_notification_center_request(request: *const c_char) -> *mut c_char {
        into_c_char(run_json(|| {
            // SAFETY: the caller supplies a valid C string for this call.
            super::notification_center_request_value(unsafe { read_c_str(request, "request") }?)
        }))
    }

    /// Queries or updates the active `lyraDeviceType` identifier (`options`, `set`, or `enroll`).
    ///
    /// # Safety
    /// The request must be a readable, NUL-terminated UTF-8 string.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn mc_device_identity_request(request: *const c_char) -> *mut c_char {
        into_c_char(run_json(|| {
            // SAFETY: the caller supplies a valid C string for this call.
            super::device_identity_request_value(unsafe { read_c_str(request, "request") }?)
        }))
    }

    /// Evaluates GitHub release responses and semantic version comparisons via `mc-core::update`.
    ///
    /// # Safety
    /// The request must be a readable, NUL-terminated UTF-8 string.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn mc_update_request(request: *const c_char) -> *mut c_char {
        into_c_char(run_json(|| {
            // SAFETY: the caller supplies a valid C string for this call.
            super::update_request_value(unsafe { read_c_str(request, "request") }?)
        }))
    }

    /// Decodes FC66 service bytes into a discovery hint. Invalid adverts return null.
    ///
    /// # Safety
    /// A non-null pointer must be readable for `len` bytes during this call.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn mc_ble_parse_fc66(data: *const u8, len: usize) -> *mut c_char {
        if data.is_null() || len > isize::MAX as usize {
            return std::ptr::null_mut();
        }
        // SAFETY: the caller supplies a readable buffer for the duration of this call.
        let bytes = unsafe { std::slice::from_raw_parts(data, len) };
        let Some(hint) = mc_ble::parse_fc66(bytes) else {
            return std::ptr::null_mut();
        };
        into_c_char(run_json(|| {
            serde_json::to_value(hint).map_err(|e| e.to_string())
        }))
    }

    /// Discovers nearby Xiaomi / Lyra devices on `_lyra-mdns._udp`.
    #[unsafe(no_mangle)]
    pub extern "C" fn mc_discover_peers(timeout_ms: u32) -> *mut c_char {
        into_c_char(run_json(|| discover_peers_value(timeout_ms)))
    }

    /// Probes a remembered `ip:port` directly via a UDP/KCP `Hello` handshake.
    ///
    /// # Safety
    /// `peer_addr` and `device_name` must be valid NUL-terminated UTF-8 C strings.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn mc_probe_peer(
        peer_addr: *const c_char,
        device_name: *const c_char,
        timeout_ms: u32,
    ) -> *mut c_char {
        let out = run_json(|| {
            // SAFETY: caller passes valid NUL-terminated strings or NULL.
            let addr = unsafe { read_c_str(peer_addr, "peer_addr") }?;
            let name = if device_name.is_null() {
                "MiConnectLite"
            } else {
                // SAFETY: non-null caller pointer is NUL-terminated UTF-8.
                unsafe { read_c_str(device_name, "device_name") }?
            };
            probe_peer_value(addr, name, timeout_ms)
        });
        into_c_char(out)
    }

    /// Sends one or more local files to a nearby Xiaomi device.
    ///
    /// # Safety
    /// `request_json` must be a valid NUL-terminated UTF-8 C string.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn mc_send_files(request_json: *const c_char) -> *mut c_char {
        let out = run_json(|| {
            // SAFETY: caller passes valid NUL-terminated string or NULL.
            let raw = unsafe { read_c_str(request_json, "request_json") }?;
            send_files_value(raw)
        });
        into_c_char(out)
    }

    /// Starts the native background receiver handle.
    ///
    /// # Safety
    /// `config_json` must be null or a valid NUL-terminated UTF-8 C string, and
    /// `out_error_json` must be null or a valid writable pointer.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn mc_service_start(
        config_json: *const c_char,
        out_error_json: *mut *mut c_char,
    ) -> *mut McServiceHandle {
        let raw = if config_json.is_null() {
            Ok("{}")
        } else {
            // SAFETY: caller passes valid NUL-terminated string.
            unsafe { read_c_str(config_json, "config_json") }
        };
        let res = raw.and_then(start_service_inner);
        match res {
            Ok(handle) => {
                if !out_error_json.is_null() {
                    // SAFETY: `out_error_json` is a valid writable pointer.
                    unsafe { *out_error_json = std::ptr::null_mut() };
                }
                Box::into_raw(handle)
            }
            Err(err) => {
                if !out_error_json.is_null() {
                    // SAFETY: `out_error_json` is a valid writable pointer.
                    unsafe { *out_error_json = into_c_char(wrap_err(&err)) };
                }
                std::ptr::null_mut()
            }
        }
    }

    /// Returns a monotonically increasing atomic sequence counter for status/event changes.
    ///
    /// Allows the UI poller to skip JSON serialization completely while idle.
    ///
    /// # Safety
    /// `handle` must be null or a live pointer returned by [`mc_service_start`].
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn mc_service_event_seq(handle: *const McServiceHandle) -> u64 {
        // SAFETY: caller passes a valid live handle or NULL.
        let Some(handle) = (unsafe { handle.as_ref() }) else {
            return 0;
        };
        handle.event_seq.load(Ordering::Acquire)
    }

    /// Returns a JSON snapshot of the running service status.
    ///
    /// # Safety
    /// `handle` must be null or a live pointer returned by [`mc_service_start`].
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn mc_service_status(handle: *const McServiceHandle) -> *mut c_char {
        let out = run_json(|| {
            // SAFETY: caller passes a valid live handle or NULL.
            let handle =
                unsafe { handle.as_ref() }.ok_or_else(|| "null service handle".to_owned())?;
            service_status_value(handle)
        });
        into_c_char(out)
    }

    /// Drains queued runtime events from the running service handle.
    ///
    /// # Safety
    /// `handle` must be null or a live pointer returned by [`mc_service_start`].
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn mc_service_poll_events(handle: *const McServiceHandle) -> *mut c_char {
        let out = run_json(|| {
            // SAFETY: caller passes a valid live handle or NULL.
            let handle =
                unsafe { handle.as_ref() }.ok_or_else(|| "null service handle".to_owned())?;
            service_poll_events_value(handle)
        });
        into_c_char(out)
    }

    /// Connects proactive `00150323` Mesh / `universalClipboard` sync to `peer_addr`.
    ///
    /// # Safety
    /// `handle` must be a live pointer from [`mc_service_start`] and `peer_addr` must
    /// be a valid NUL-terminated UTF-8 C string.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn mc_service_connect_clipboard(
        handle: *const McServiceHandle,
        peer_addr: *const c_char,
    ) -> *mut c_char {
        let out = run_json(|| {
            // SAFETY: caller passes valid handle and NUL-terminated peer address.
            let handle =
                unsafe { handle.as_ref() }.ok_or_else(|| "null service handle".to_owned())?;
            // SAFETY: caller passes valid NUL-terminated string.
            let raw = unsafe { read_c_str(peer_addr, "peer_addr") }?;
            service_connect_clipboard_value(handle, raw)
        });
        into_c_char(out)
    }

    /// Ensures `notification-apps.json` exists in the per-user `mcl` configuration
    /// directory with the default common
    /// apps list and returns its absolute path in a JSON envelope.
    #[unsafe(no_mangle)]
    pub extern "C" fn mc_notification_config_path() -> *mut c_char {
        into_c_char(run_json(notification_config_path_value))
    }

    /// Changes notification subscriptions without restarting other services.
    ///
    /// # Safety
    /// The handle must be null or a live service handle.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn mc_service_set_notification_sync(
        handle: *const McServiceHandle,
        enabled: bool,
    ) -> bool {
        // SAFETY: the caller retains the handle during this call.
        unsafe { handle.as_ref() }.is_some_and(|handle| {
            super::send_command(
                handle,
                super::ServiceCommand::SetNotificationSync { enabled },
            )
            .is_ok()
        })
    }

    /// Reloads `notification-apps.json` in the per-user `mcl` configuration directory
    /// and updates active phone
    /// notification subscriptions without restarting the service.
    ///
    /// # Safety
    /// The handle must be null or a live service handle.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn mc_service_reload_notification_config(
        handle: *const McServiceHandle,
    ) -> bool {
        // SAFETY: the caller retains the handle during this call.
        unsafe { handle.as_ref() }.is_some_and(|handle| {
            super::send_command(handle, super::ServiceCommand::ReloadNotificationConfig).is_ok()
        })
    }

    /// Enables or disables interactive computer-side approval for incoming file offers.
    ///
    /// # Safety
    /// The handle must be null or a live service handle.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn mc_service_set_transfer_approval(
        handle: *const McServiceHandle,
        require_approval: bool,
    ) -> bool {
        // SAFETY: the caller retains the handle during this call.
        unsafe { handle.as_ref() }.is_some_and(|handle| {
            super::send_command(
                handle,
                super::ServiceCommand::SetTransferApproval { require_approval },
            )
            .is_ok()
        })
    }

    /// Accepts or rejects a pending `file_transfer_approval_requested` offer.
    ///
    /// # Safety
    /// The handle must be null or a live service handle.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn mc_service_respond_file_offer(
        handle: *const McServiceHandle,
        offer_id: u64,
        accept: bool,
    ) -> bool {
        // SAFETY: the caller retains the handle during this call.
        unsafe { handle.as_ref() }.is_some_and(|handle| {
            super::send_command(
                handle,
                super::ServiceCommand::RespondFileOffer { offer_id, accept },
            )
            .is_ok()
        })
    }

    /// Adds a verified same-account peer IP (or `ip:port`) to the running
    /// receiver's unicast mDNS allowlist when `discoverable_by_everyone` is off.
    ///
    /// # Safety
    /// `handle` must be null or a live service handle, and `peer_ip` must be a
    /// valid NUL-terminated UTF-8 C string.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn mc_service_allow_peer_ip(
        handle: *const McServiceHandle,
        peer_ip: *const c_char,
    ) -> bool {
        // SAFETY: the caller retains the handle during this call.
        let Some(handle) = (unsafe { handle.as_ref() }) else {
            return false;
        };
        // SAFETY: caller passes a valid NUL-terminated C string.
        let Ok(raw) = (unsafe { read_c_str(peer_ip, "peer_ip") }) else {
            return false;
        };
        let trimmed = raw.trim();
        let ip = trimmed.parse::<std::net::IpAddr>().ok().or_else(|| {
            trimmed
                .parse::<std::net::SocketAddr>()
                .ok()
                .map(|addr| addr.ip())
        });
        let Some(ip) = ip else {
            return false;
        };
        super::send_command(handle, super::ServiceCommand::AllowPeerIp(ip)).is_ok()
    }

    /// Stops any active outbound clipboard worker thread.
    ///
    /// # Safety
    /// `handle` must be null or a live pointer returned by [`mc_service_start`].
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn mc_service_disconnect_clipboard(
        handle: *const McServiceHandle,
    ) -> *mut c_char {
        let out = run_json(|| {
            // SAFETY: caller passes valid live handle or NULL.
            let handle =
                unsafe { handle.as_ref() }.ok_or_else(|| "null service handle".to_owned())?;
            stop_outbound_clipboard(handle);
            service_status_value(handle)
        });
        into_c_char(out)
    }

    /// Pushes host-observed local clipboard text into the running service without
    /// spawning `pbpaste` / `osascript` subprocesses.
    ///
    /// # Safety
    /// `handle` must be a live pointer from [`mc_service_start`] and `text` must
    /// be a valid NUL-terminated UTF-8 C string.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn mc_service_push_clipboard_text(
        handle: *const McServiceHandle,
        text: *const c_char,
    ) -> *mut c_char {
        let out = run_json(|| {
            // SAFETY: caller passes valid handle and NUL-terminated text.
            let handle =
                unsafe { handle.as_ref() }.ok_or_else(|| "null service handle".to_owned())?;
            // SAFETY: caller passes valid NUL-terminated string.
            let raw = unsafe { read_c_str(text, "text") }?;
            service_push_clipboard_text_value(handle, raw)
        });
        into_c_char(out)
    }

    /// Updates local Touch ID capability and cached RSA-2048 PKCS#1 public key (hex)
    /// used when phones query `com.xiaomi.trustservice:mitrustservice`.
    ///
    /// # Safety
    /// `handle` must be null or a live pointer returned by [`mc_service_start`], and
    /// `rsa_pub_pkcs1_hex` must be null or a valid NUL-terminated UTF-8 string.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn mc_service_update_trust_capability(
        handle: *const McServiceHandle,
        rsa_pub_pkcs1_hex: *const c_char,
        touch_id_available: bool,
    ) -> bool {
        // SAFETY: caller passes valid live handle or NULL.
        let Some(handle) = (unsafe { handle.as_ref() }) else {
            return false;
        };
        let pub_hex = if rsa_pub_pkcs1_hex.is_null() {
            None
        } else {
            // SAFETY: caller passes valid NUL-terminated string.
            let Ok(s) = (unsafe { read_c_str(rsa_pub_pkcs1_hex, "rsa_pub_pkcs1_hex") }) else {
                return false;
            };
            Some(s)
        };
        service_update_trust_capability(handle, pub_hex, touch_id_available)
    }

    /// Submits the host's response to a queued `TrustAuthRequest` event (`bind` or `auth`).
    ///
    /// # Safety
    /// `handle` must be null or a live pointer returned by [`mc_service_start`], and
    /// `data_hex` must be null or a valid NUL-terminated UTF-8 string.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn mc_service_submit_trust_response(
        handle: *const McServiceHandle,
        request_id: u64,
        ok: bool,
        data_hex: *const c_char,
        error_code: i32,
    ) -> bool {
        // SAFETY: caller passes valid live handle or NULL.
        let Some(handle) = (unsafe { handle.as_ref() }) else {
            return false;
        };
        let hex_str = if data_hex.is_null() {
            ""
        } else {
            // SAFETY: caller passes valid NUL-terminated string.
            let Ok(s) = (unsafe { read_c_str(data_hex, "data_hex") }) else {
                return false;
            };
            s
        };
        service_submit_trust_response(handle, request_id, ok, hex_str, error_code)
    }

    /// Stops all worker threads, withdraws mDNS advertisements, and frees the handle.
    ///
    /// # Safety
    /// `handle` must be null or a live pointer returned by [`mc_service_start`] that
    /// has not yet been freed.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn mc_service_stop(handle: *mut McServiceHandle) {
        if handle.is_null() {
            return;
        }
        // SAFETY: `handle` was created by `Box::into_raw` in `mc_service_start`.
        let mut boxed = unsafe { Box::from_raw(handle) };
        stop_outbound_clipboard(&boxed);
        boxed.stop.store(true, Ordering::SeqCst);
        nudge_service_socket(&boxed);
        if let Some(worker) = boxed.worker.take() {
            let _ = worker.join();
        }
    }

    /// Starts a native `PhoneMirror` (秒享桌面) session to a peer.
    ///
    /// # Safety
    /// `options_json` must be null or a valid NUL-terminated UTF-8 C string,
    /// `out_error_json` must be null or writable, and `user_data` must outlive
    /// [`mc_mirror_stop`].
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn mc_mirror_start(
        options_json: *const c_char,
        video_cb: McMirrorVideoCallback,
        state_cb: McMirrorStateCallback,
        user_data: *mut c_void,
        out_error_json: *mut *mut c_char,
    ) -> *mut McMirrorHandle {
        // SAFETY: this entry point has the same pointer contract as the audio-enabled version.
        unsafe {
            mc_mirror_start_with_audio(
                options_json,
                video_cb,
                None,
                state_cb,
                user_data,
                out_error_json,
            )
        }
    }

    /// Computes the cross-platform virtual display viewport and density for an application window.
    ///
    /// Returns a JSON envelope `{"ok":{"width":...,"height":...,"density":...,"scale":"..."}}`.
    /// Free the returned string with [`mc_string_free`].
    ///
    /// # Safety
    /// `scale_mode` may be null (defaults to `"tablet"`) or a valid UTF-8 C string.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn mc_mirror_app_viewport_json(
        logical_width: f64,
        logical_height: f64,
        scale_mode: *const c_char,
    ) -> *mut c_char {
        into_c_char(run_json(|| {
            let scale = if scale_mode.is_null() {
                mc_core::mirror::AppDisplayScale::default()
            } else {
                let raw = unsafe { read_c_str(scale_mode, "scale_mode") }?;
                mc_core::mirror::AppDisplayScale::parse(raw)
                    .ok_or_else(|| format!("不支持的应用窗口缩放模式: {raw}"))?
            };
            let viewport = mc_core::mirror::app_viewport_for_logical_size(
                logical_width,
                logical_height,
                scale,
            );
            serde_json::to_value(viewport).map_err(|e| e.to_string())
        }))
    }

    /// Requests a new viewport on an application display using phone-default density (`0`).
    ///
    /// # Safety
    /// Handle must be null or live until this call returns.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn mc_mirror_resize_window(
        handle: *const McMirrorHandle,
        width: u32,
        height: u32,
    ) -> bool {
        // SAFETY: forwards the handle pointer contract unchanged.
        unsafe { mc_mirror_resize_window_with_density(handle, width, height, 0) }
    }

    /// Requests a new pixel viewport and density (`0` = phone default) on an application display.
    ///
    /// # Safety
    /// Handle must be null or live until this call returns.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn mc_mirror_resize_window_with_density(
        handle: *const McMirrorHandle,
        width: u32,
        height: u32,
        density: u32,
    ) -> bool {
        let Some(handle) = (unsafe { handle.as_ref() }) else {
            return false;
        };
        width > 0
            && height > 0
            && handle
                .controller
                .send_input(MirrorInputCommand::ResizeApplication {
                    width,
                    height,
                    density,
                })
    }

    /// Lists native camera lenses without starting a video session.
    ///
    /// # Safety
    /// The options pointer must reference a valid UTF-8 C string for this call.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn mc_camera_capabilities(options_json: *const c_char) -> *mut c_char {
        into_c_char(run_json(|| {
            let options =
                parse_mirror_options(unsafe { read_c_str(options_json, "options_json") }?)?;
            mc_daemon::native_camera::capabilities(&options)
                .map(serde_json::Value::Array)
                .map_err(|e| e.to_string())
        }))
    }

    /// Opaque FFI handle owning a running native phone camera streaming session.
    pub struct McCameraHandle {
        stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
        commands: std::sync::mpsc::Sender<mc_daemon::native_camera::CameraSessionCommand>,
        worker: Option<std::thread::JoinHandle<()>>,
    }

    unsafe fn parse_camera_options(
        options_json: *const c_char,
    ) -> Result<
        (
            super::MirrorOptions,
            mc_identity::cloud_cert::IdentityCertBundle,
        ),
        String,
    > {
        let raw = unsafe { read_c_str(options_json, "options_json") }?;
        let request: super::MirrorStartRequest =
            serde_json::from_str(raw).map_err(|e| e.to_string())?;
        if !request.use_account
            || request
                .target
                .as_deref()
                .is_none_or(|t| t.trim().is_empty())
        {
            return Err("请指定同账号手机".into());
        }
        let options = parse_mirror_options(raw)?;
        let bundle = options
            .identity_bundle
            .clone()
            .ok_or_else(|| "请先登录同一小米账号".to_owned())?;
        Ok((options, bundle))
    }

    /// Tests one advertised lens, verifies video frame receipt, and closes it before returning.
    ///
    /// # Safety
    /// The options pointer must reference a valid UTF-8 C string for this call.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn mc_camera_test_lens(
        options_json: *const c_char,
        camera_id: u32,
    ) -> *mut c_char {
        into_c_char(run_json(|| {
            let (options, bundle) = unsafe { parse_camera_options(options_json) }?;
            mc_daemon::native_camera::probe(
                options.identity,
                &options.name,
                options.peer,
                &bundle,
                None,
                Some(mc_daemon::native_camera::Lens::Id(camera_id)),
            )
            .map_err(|e| e.to_string())
        }))
    }

    /// Starts a live native phone camera streaming session on `camera_id`.
    ///
    /// # Safety
    /// `options_json` must be a valid NUL-terminated UTF-8 C string, `out_error_json`
    /// must be null or writable, and `user_data` must outlive [`mc_camera_stop`].
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn mc_camera_start(
        options_json: *const c_char,
        camera_id: u32,
        video_cb: McMirrorVideoCallback,
        state_cb: McMirrorStateCallback,
        user_data: *mut c_void,
        out_error_json: *mut *mut c_char,
    ) -> *mut McCameraHandle {
        let (options, bundle) = match unsafe { parse_camera_options(options_json) } {
            Ok(pair) => pair,
            Err(err) => {
                if !out_error_json.is_null() {
                    // SAFETY: caller guarantees `out_error_json` is writable when non-null.
                    unsafe { *out_error_json = into_c_char(wrap_err(&err)) };
                }
                return std::ptr::null_mut();
            }
        };

        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop_bg = std::sync::Arc::clone(&stop);
        let (cmd_tx, cmd_rx) =
            std::sync::mpsc::channel::<mc_daemon::native_camera::CameraSessionCommand>();
        let ud = SendUserData::from_ptr(user_data);

        let worker = match std::thread::Builder::new()
            .name("mcl-camera-session".to_owned())
            .spawn(move || {
                let video = move |au: mc_mirror::ts_demux::VideoAccessUnit| {
                    if let Some(cb) = video_cb {
                        let codec_byte = match au.codec {
                            mc_mirror::ts_demux::VideoCodec::H264 => 0_u8,
                            mc_mirror::ts_demux::VideoCodec::Hevc => 1_u8,
                        };
                        let (pts, has_pts) = match au.pts_90khz {
                            Some(p) => (p, true),
                            None => (0, false),
                        };
                        // SAFETY: `ud` outlives `mc_camera_stop` and `au.annex_b` is live during call.
                        unsafe {
                            cb(
                                au.annex_b.as_ptr(),
                                au.annex_b.len(),
                                codec_byte,
                                pts,
                                has_pts,
                                au.is_keyframe,
                                ud.as_ptr(),
                            );
                        }
                    }
                };
                let state = move |ev: mc_daemon::native_camera::CameraStreamEvent| {
                    if let Some(cb) = state_cb
                        && let Ok(json_str) = serde_json::to_string(&ev)
                        && let Ok(cstr) = CString::new(json_str)
                    {
                        // SAFETY: `ud` outlives `mc_camera_stop` and `cstr` is NUL-terminated.
                        unsafe { cb(cstr.as_ptr(), ud.as_ptr()) };
                    }
                };
                let lens = if camera_id == u32::MAX {
                    mc_daemon::native_camera::Lens::Auto
                } else {
                    mc_daemon::native_camera::Lens::Id(camera_id)
                };
                let _ = mc_daemon::native_camera::run_stream(
                    options.identity,
                    &options.name,
                    options.peer,
                    &bundle,
                    lens,
                    &stop_bg,
                    &cmd_rx,
                    video,
                    state,
                );
            }) {
            Ok(worker) => worker,
            Err(err) => {
                if !out_error_json.is_null() {
                    // SAFETY: caller guarantees `out_error_json` is writable when non-null.
                    unsafe {
                        *out_error_json =
                            into_c_char(wrap_err(&format!("无法启动相机线程: {err}")));
                    }
                }
                return std::ptr::null_mut();
            }
        };

        Box::into_raw(Box::new(McCameraHandle {
            stop,
            commands: cmd_tx,
            worker: Some(worker),
        }))
    }

    /// Switches an active native camera stream to another advertised `camera_id`.
    ///
    /// # Safety
    /// `handle` must be null or live until this call returns.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn mc_camera_switch_lens(
        handle: *const McCameraHandle,
        camera_id: u32,
    ) -> bool {
        let Some(handle) = (unsafe { handle.as_ref() }) else {
            return false;
        };
        handle
            .commands
            .send(mc_daemon::native_camera::CameraSessionCommand::SwitchLens(
                camera_id,
            ))
            .is_ok()
    }

    /// Enables or disables the loopback HTTP MPEG-TS bridge (`127.0.0.1`) for OBS Media Source.
    ///
    /// # Safety
    /// `handle` must be null or live until this call returns.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn mc_camera_set_local_stream(
        handle: *const McCameraHandle,
        enabled: bool,
    ) -> bool {
        let Some(handle) = (unsafe { handle.as_ref() }) else {
            return false;
        };
        handle
            .commands
            .send(mc_daemon::native_camera::CameraSessionCommand::SetLocalStream(enabled))
            .is_ok()
    }

    /// Sets the framing orientation mode (`"auto"`, `"portrait"`, or `"landscape"`).
    ///
    /// # Safety
    /// `handle` and `mode` must be null or valid pointers until this call returns.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn mc_camera_set_orientation_mode(
        handle: *const McCameraHandle,
        mode: *const c_char,
    ) -> bool {
        let Some(handle) = (unsafe { handle.as_ref() }) else {
            return false;
        };
        let Ok(mode_str) = (unsafe { read_c_str(mode, "mode") }) else {
            return false;
        };
        let Some(parsed) = mc_core::camera::CameraOrientationMode::parse(mode_str) else {
            return false;
        };
        handle
            .commands
            .send(mc_daemon::native_camera::CameraSessionCommand::SetOrientationMode(parsed))
            .is_ok()
    }

    /// Advances manual clockwise rotation by 90 degrees (`0 -> 90 -> 180 -> 270 -> 0`).
    ///
    /// # Safety
    /// `handle` must be null or live until this call returns.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn mc_camera_rotate_clockwise(handle: *const McCameraHandle) -> bool {
        let Some(handle) = (unsafe { handle.as_ref() }) else {
            return false;
        };
        handle
            .commands
            .send(mc_daemon::native_camera::CameraSessionCommand::RotateClockwise)
            .is_ok()
    }

    /// Resets manual rotation back to 0 degrees.
    ///
    /// # Safety
    /// `handle` must be null or live until this call returns.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn mc_camera_reset_rotation(handle: *const McCameraHandle) -> bool {
        let Some(handle) = (unsafe { handle.as_ref() }) else {
            return false;
        };
        handle
            .commands
            .send(mc_daemon::native_camera::CameraSessionCommand::ResetRotation)
            .is_ok()
    }

    /// Stops the native camera stream, releases phone camera hardware, and frees the handle.
    ///
    /// # Safety
    /// `handle` must be null or a live pointer returned by [`mc_camera_start`]
    /// that has not yet been freed.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn mc_camera_stop(handle: *mut McCameraHandle) {
        if handle.is_null() {
            return;
        }
        // SAFETY: `handle` was allocated by `Box::into_raw` in `mc_camera_start`.
        let mut boxed = unsafe { Box::from_raw(handle) };
        boxed.stop.store(true, std::sync::atomic::Ordering::Release);
        let _ = boxed
            .commands
            .send(mc_daemon::native_camera::CameraSessionCommand::Stop);
        if let Some(worker) = boxed.worker.take() {
            let _ = worker.join();
        }
    }

    /// Reads recent applications from a trusted phone.
    ///
    /// # Safety
    /// The options pointer must reference a valid UTF-8 C string for this call.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn mc_mirror_recent_apps(options_json: *const c_char) -> *mut c_char {
        into_c_char(run_json(|| {
            let options =
                parse_mirror_options(unsafe { read_c_str(options_json, "options_json") }?)?;
            let apps =
                mc_daemon::native_mirror::query_recent(&options).map_err(|e| e.to_string())?;
            Ok(serde_json::json!(apps))
        }))
    }

    /// Starts a mirror session with an optional host playback callback.
    ///
    /// # Safety
    /// The pointers and callback context must satisfy the contract of [`mc_mirror_start`].
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn mc_mirror_start_with_audio(
        options_json: *const c_char,
        video_cb: McMirrorVideoCallback,
        audio_cb: McMirrorAudioCallback,
        state_cb: McMirrorStateCallback,
        user_data: *mut c_void,
        out_error_json: *mut *mut c_char,
    ) -> *mut McMirrorHandle {
        let raw = if options_json.is_null() {
            Ok("{}")
        } else {
            // SAFETY: caller passes valid NUL-terminated string.
            unsafe { read_c_str(options_json, "options_json") }
        };
        // SAFETY: forward the callback lifetime and error pointer contract.
        unsafe {
            start_display(
                raw.and_then(parse_mirror_options)
                    .map(Box::new)
                    .map(Display::Main),
                video_cb,
                audio_cb,
                state_cb,
                user_data,
                out_error_json,
            )
        }
    }

    enum Display<'a> {
        Main(Box<super::MirrorOptions>),
        Window(&'a MirrorController, String, mc_core::mirror::AppViewport),
    }

    /// Opens a separate application display on an existing authenticated connection using the
    /// default tablet-like virtual display viewport.
    ///
    /// # Safety
    /// Parent must be live during this call. Package must be a C string, empty for
    /// current task. Callbacks follow the same lifetime rules as [`mc_mirror_start`].
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn mc_mirror_open_window(
        parent: *const McMirrorHandle,
        package: *const c_char,
        video_cb: McMirrorVideoCallback,
        audio_cb: McMirrorAudioCallback,
        state_cb: McMirrorStateCallback,
        user_data: *mut c_void,
        out_error_json: *mut *mut c_char,
    ) -> *mut McMirrorHandle {
        let default_vp =
            mc_core::mirror::initial_app_viewport(mc_core::mirror::AppDisplayScale::default());
        // SAFETY: forwards the exact pointer and callback lifetime contract.
        unsafe {
            mc_mirror_open_window_with_config(
                parent,
                package,
                default_vp.width,
                default_vp.height,
                default_vp.density,
                video_cb,
                audio_cb,
                state_cb,
                user_data,
                out_error_json,
            )
        }
    }

    /// Opens a separate application display with an explicit initial viewport and density.
    ///
    /// Passing `width == 0` or `height == 0` falls back to the default tablet viewport.
    ///
    /// # Safety
    /// Parent must be live during this call. Package must be a C string, empty for
    /// current task. Callbacks follow the same lifetime rules as [`mc_mirror_start`].
    #[unsafe(no_mangle)]
    #[allow(clippy::too_many_arguments)]
    pub unsafe extern "C" fn mc_mirror_open_window_with_config(
        parent: *const McMirrorHandle,
        package: *const c_char,
        width: u32,
        height: u32,
        density: u32,
        video_cb: McMirrorVideoCallback,
        audio_cb: McMirrorAudioCallback,
        state_cb: McMirrorStateCallback,
        user_data: *mut c_void,
        out_error_json: *mut *mut c_char,
    ) -> *mut McMirrorHandle {
        // SAFETY: parent and package are borrowed only during this call.
        let request = unsafe { parent.as_ref() }
            .ok_or_else(|| "主投屏已断开".to_owned())
            .and_then(|handle| {
                let name = unsafe { read_c_str(package, "package") }?;
                let viewport = if width == 0 || height == 0 {
                    mc_core::mirror::initial_app_viewport(
                        mc_core::mirror::AppDisplayScale::default(),
                    )
                } else {
                    mc_core::mirror::normalize_app_viewport(width, height, density)
                };
                Ok(Display::Window(
                    &handle.controller,
                    name.to_owned(),
                    viewport,
                ))
            });
        // SAFETY: forward the callback lifetime and error pointer contract.
        unsafe {
            start_display(
                request,
                video_cb,
                audio_cb,
                state_cb,
                user_data,
                out_error_json,
            )
        }
    }

    unsafe fn start_display(
        request: Result<Display<'_>, String>,
        video_cb: McMirrorVideoCallback,
        audio_cb: McMirrorAudioCallback,
        state_cb: McMirrorStateCallback,
        user_data: *mut c_void,
        out_error_json: *mut *mut c_char,
    ) -> *mut McMirrorHandle {
        let result = request.and_then(|display| {
            let ud = SendUserData::from_ptr(user_data);
            let video = move |au: mc_mirror::ts_demux::VideoAccessUnit| {
                if let Some(cb) = video_cb {
                    let codec_byte = match au.codec {
                        mc_mirror::ts_demux::VideoCodec::H264 => 0_u8,
                        mc_mirror::ts_demux::VideoCodec::Hevc => 1_u8,
                    };
                    let (pts, has_pts) = match au.pts_90khz {
                        Some(p) => (p, true),
                        None => (0, false),
                    };
                    // SAFETY: `ud` outlives `mc_mirror_stop` and `au.annex_b` is live during call.
                    unsafe {
                        cb(
                            au.annex_b.as_ptr(),
                            au.annex_b.len(),
                            codec_byte,
                            pts,
                            has_pts,
                            au.is_keyframe,
                            ud.as_ptr(),
                        );
                    }
                }
            };
            let audio = move |au: mc_mirror::audio::AudioAccessUnit| {
                if let Some(cb) = audio_cb {
                    // SAFETY: the packet and context both live for the synchronous callback.
                    unsafe {
                        cb(
                            au.data.as_ptr(),
                            au.data.len(),
                            au.codec as u8,
                            au.sample_rate,
                            au.channels,
                            au.frame_count,
                            au.pts_90khz.unwrap_or_default(),
                            au.pts_90khz.is_some(),
                            ud.as_ptr(),
                        );
                    }
                }
            };
            let state = move |state: mc_daemon::native_mirror::MirrorStateEvent| {
                if let Some(cb) = state_cb
                    && let Ok(json_str) = serde_json::to_string(&state)
                    && let Ok(cstr) = CString::new(json_str)
                {
                    // SAFETY: `ud` outlives `mc_mirror_stop` and `cstr` is NUL-terminated.
                    unsafe { cb(cstr.as_ptr(), ud.as_ptr()) };
                }
            };

            match display {
                Display::Main(options) => Ok(MirrorController::start_with_audio(
                    *options, video, audio, state,
                )),
                Display::Window(parent, package, viewport) => {
                    parent.open_window_with_viewport(package, viewport, video, audio, state)
                }
            }
        });
        match result {
            Ok(controller) => {
                if !out_error_json.is_null() {
                    unsafe { *out_error_json = std::ptr::null_mut() };
                }
                Box::into_raw(Box::new(McMirrorHandle { controller }))
            }
            Err(err) => {
                if !out_error_json.is_null() {
                    // SAFETY: `out_error_json` is a valid writable pointer.
                    unsafe { *out_error_json = into_c_char(wrap_err(&err)) };
                }
                std::ptr::null_mut()
            }
        }
    }

    /// Sends a mouse event to the mirrored phone screen.
    ///
    /// # Safety
    /// `handle` must be null or a live pointer returned by [`mc_mirror_start`].
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn mc_mirror_send_mouse(
        handle: *mut McMirrorHandle,
        action: i32,
        x: i32,
        y: i32,
        scroll_delta: i32,
    ) -> i32 {
        // SAFETY: caller passes a valid live handle or NULL.
        let Some(handle) = (unsafe { handle.as_ref() }) else {
            return -1;
        };
        let Some(action) = map_mouse_action(action) else {
            return -1;
        };
        if handle.controller.send_input(MirrorInputCommand::Mouse {
            action,
            x,
            y,
            scroll_delta,
        }) {
            0
        } else {
            -1
        }
    }

    /// Sends a single-finger touch event to the mirrored phone screen.
    ///
    /// # Safety
    /// `handle` must be null or a live pointer returned by [`mc_mirror_start`].
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn mc_mirror_send_touch(
        handle: *mut McMirrorHandle,
        action: i32,
        x: i32,
        y: i32,
    ) -> i32 {
        // SAFETY: caller passes a valid live handle or NULL.
        let Some(handle) = (unsafe { handle.as_ref() }) else {
            return -1;
        };
        let Some(action) = map_touch_action(action) else {
            return -1;
        };
        if handle
            .controller
            .send_input(MirrorInputCommand::Touch { action, x, y })
        {
            0
        } else {
            -1
        }
    }

    /// Sends all active pointers for one Android touch event.
    ///
    /// # Safety
    /// `handle` must be null or a live pointer returned by [`mc_mirror_start`].
    /// `points` must be null or point to `count` initialized, aligned coordinates
    /// readable for the duration of this call.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn mc_mirror_send_touch_frame(
        handle: *mut McMirrorHandle,
        action: u32,
        points: *const FingerCoord,
        count: usize,
    ) -> i32 {
        // SAFETY: the caller provides a live handle or null.
        let Some(handle) = (unsafe { handle.as_ref() }) else {
            return -1;
        };
        if points.is_null() || !(1..=ProtoFinger::MAX_POINTERS).contains(&count) {
            return -1;
        }
        // SAFETY: count is bounded above and the caller guarantees a readable buffer.
        let coords = unsafe { std::slice::from_raw_parts(points, count) };
        let Some(frame) = ProtoFinger::from_pointers(action, coords) else {
            return -1;
        };
        if handle
            .controller
            .send_input(MirrorInputCommand::TouchFrame(frame))
        {
            0
        } else {
            -1
        }
    }

    /// Sends a navigation button command (`0=Home`, `1=Back`, `2=Menu`).
    ///
    /// # Safety
    /// `handle` must be null or a live pointer returned by [`mc_mirror_start`].
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn mc_mirror_send_command(
        handle: *mut McMirrorHandle,
        command_type: i32,
        down: bool,
    ) -> i32 {
        // SAFETY: caller passes a valid live handle or NULL.
        let Some(handle) = (unsafe { handle.as_ref() }) else {
            return -1;
        };
        let Some(command_type) = map_command_type(command_type) else {
            return -1;
        };
        if handle
            .controller
            .send_input(MirrorInputCommand::Command { command_type, down })
        {
            0
        } else {
            -1
        }
    }

    /// Sends a keyboard key event or UTF-8 text string to the mirrored phone.
    ///
    /// # Safety
    /// `handle` must be null or a live pointer returned by [`mc_mirror_start`],
    /// and `text_utf8` must be null or a valid NUL-terminated UTF-8 string.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn mc_mirror_send_key(
        handle: *mut McMirrorHandle,
        key_code: i32,
        meta: i32,
        down: bool,
        text_utf8: *const c_char,
    ) -> i32 {
        // SAFETY: caller passes a valid live handle or NULL.
        let Some(handle) = (unsafe { handle.as_ref() }) else {
            return -1;
        };
        let text = if text_utf8.is_null() {
            String::new()
        } else {
            // SAFETY: caller passes a valid NUL-terminated string.
            let Ok(s) = (unsafe { read_c_str(text_utf8, "text_utf8") }) else {
                return -1;
            };
            s.to_owned()
        };
        if handle.controller.send_input(MirrorInputCommand::Key {
            code: key_code,
            meta,
            down,
            text,
        }) {
            0
        } else {
            -1
        }
    }

    /// Sends a `duo.screen.ProtoDrag` event (`action`: `0..=9`) over the active mirror channel.
    ///
    /// `payload_json` may be null or a JSON object `{ "files": [{ "path", "name", "size" }], "text": "..." }`.
    ///
    /// # Safety
    /// `handle` must be null or a live pointer returned by [`mc_mirror_start`] or [`mc_mirror_open_window`],
    /// and `payload_json` must be null or a valid NUL-terminated UTF-8 string.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn mc_mirror_send_drag(
        handle: *mut McMirrorHandle,
        session_id: u64,
        action: i32,
        x: i32,
        y: i32,
        payload_json: *const c_char,
    ) -> i32 {
        // SAFETY: caller passes a valid live handle or NULL.
        let Some(handle) = (unsafe { handle.as_ref() }) else {
            return -1;
        };
        let Some(action) = map_drag_action(action) else {
            return -1;
        };
        let payload = if payload_json.is_null() {
            MirrorDragPayloadDto::default()
        } else {
            // SAFETY: caller passes a valid NUL-terminated string.
            let Ok(raw) = (unsafe { read_c_str(payload_json, "payload_json") }) else {
                return -1;
            };
            if raw.trim().is_empty() {
                MirrorDragPayloadDto::default()
            } else {
                let Ok(parsed) = serde_json::from_str::<MirrorDragPayloadDto>(raw) else {
                    return -1;
                };
                parsed
            }
        };
        if handle.controller.send_input(MirrorInputCommand::Drag {
            session_id,
            action,
            x,
            y,
            files: payload.files,
            text: payload.text,
        }) {
            0
        } else {
            -1
        }
    }

    /// Sends a `Duo_Screen_Trust` action (`action`: `1 = bind`, `2 = unlock`) over the
    /// active mirror control channel.
    ///
    /// # Safety
    /// `handle` must be null or a live pointer returned by [`mc_mirror_start`].
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn mc_mirror_send_trust_action(
        handle: *mut McMirrorHandle,
        action: u32,
        unlock_ui: bool,
    ) -> bool {
        // SAFETY: caller passes a valid live handle or NULL.
        let Some(handle) = (unsafe { handle.as_ref() }) else {
            return false;
        };
        let cmd = match action {
            1 => MirrorInputCommand::TrustBind { unlock_ui },
            2 => MirrorInputCommand::TrustUnlock { unlock_ui },
            _ => return false,
        };
        handle.controller.send_input(cmd)
    }

    /// Delivers a host Touch ID / RSA key response to the mirror session's embedded
    /// `MiTrustService` handler (`bind` 270B PKCS#1 pubkey hex or `auth` 256B RSA sig hex).
    ///
    /// # Safety
    /// `handle` must be null or live; `data_hex` must be null or NUL-terminated UTF-8.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn mc_mirror_submit_trust_response(
        handle: *mut McMirrorHandle,
        request_id: u64,
        ok: bool,
        data_hex: *const c_char,
        error_code: i32,
    ) -> bool {
        // SAFETY: caller passes a valid live handle or NULL.
        let Some(handle) = (unsafe { handle.as_ref() }) else {
            return false;
        };
        let hex_str = if data_hex.is_null() {
            String::new()
        } else {
            // SAFETY: caller passes a valid NUL-terminated string.
            let Ok(s) = (unsafe { read_c_str(data_hex, "data_hex") }) else {
                return false;
            };
            s.to_owned()
        };
        handle
            .controller
            .send_input(MirrorInputCommand::SubmitTrustResponse {
                request_id,
                ok,
                data_hex: hex_str,
                error_code,
            })
    }

    /// Updates local Touch ID availability and cached RSA-2048 public key inside the mirror
    /// session's embedded `MiTrustService` handler.
    ///
    /// # Safety
    /// `handle` must be null or live; `rsa_pub_pkcs1_hex` must be null or NUL-terminated UTF-8.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn mc_mirror_update_trust_capability(
        handle: *mut McMirrorHandle,
        rsa_pub_pkcs1_hex: *const c_char,
        touch_id_available: bool,
    ) -> bool {
        // SAFETY: caller passes a valid live handle or NULL.
        let Some(handle) = (unsafe { handle.as_ref() }) else {
            return false;
        };
        let pub_hex = if rsa_pub_pkcs1_hex.is_null() {
            None
        } else {
            // SAFETY: caller passes a valid NUL-terminated string.
            let Ok(s) = (unsafe { read_c_str(rsa_pub_pkcs1_hex, "rsa_pub_pkcs1_hex") }) else {
                return false;
            };
            Some(s.to_owned())
        };
        handle
            .controller
            .send_input(MirrorInputCommand::UpdateTrustCapability {
                rsa_pub_pkcs1_hex: pub_hex,
                touch_id_available,
            })
    }

    /// Stops the mirror session, joins worker/RTSP threads, and frees the handle.
    ///
    /// # Safety
    /// `handle` must be null or a live pointer returned by [`mc_mirror_start`]
    /// that has not yet been freed.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn mc_mirror_stop(handle: *mut McMirrorHandle) {
        if handle.is_null() {
            return;
        }
        // SAFETY: `handle` was allocated by `Box::into_raw` in `mc_mirror_start`.
        let mut boxed = unsafe { Box::from_raw(handle) };
        boxed.controller.stop();
    }

    /// Returns the shared jitter buffer frame limit for the given sample rate.
    #[unsafe(no_mangle)]
    pub extern "C" fn mc_mirror_audio_max_queued_frames(sample_rate: u32) -> u32 {
        mc_mirror::audio::max_queued_audio_frames(sample_rate)
    }

    /// Returns the shared maximum number of pending host audio submissions.
    #[unsafe(no_mangle)]
    pub extern "C" fn mc_mirror_audio_max_submissions() -> u32 {
        u32::try_from(mc_mirror::audio::MAX_AUDIO_SUBMISSIONS).unwrap_or(u32::MAX)
    }

    /// Smoothly soft-limits normalized float PCM samples into `(-1.0, 1.0)` in place.
    ///
    /// # Safety
    /// When `samples` is non-null, it must point to `count` initialized `f32` values.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn mc_mirror_audio_soft_limit_f32(samples: *mut f32, count: usize) {
        if samples.is_null() || count == 0 || count > isize::MAX as usize / size_of::<f32>() {
            return;
        }
        // SAFETY: caller guarantees `samples` points to `count` valid mutable floats.
        let slice = unsafe { std::slice::from_raw_parts_mut(samples, count) };
        mc_mirror::audio::soft_limit_f32_in_place(slice);
    }
}

pub use capi::*;

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::{CStr, CString};

    #[test]
    fn json_envelopes_round_trip() {
        let ok: Value = serde_json::from_str(&wrap_ok(&json!({"count": 3}))).unwrap();
        assert_eq!(ok["ok"]["count"], 3);
        let err: Value = serde_json::from_str(&wrap_err("boom")).unwrap();
        assert_eq!(err["error"], "boom");
    }

    #[test]
    fn clipboard_policy_changes_retry_state_and_gates_auto_connect() {
        let failed = clipboard_policy_request_value(
            &json!({
                "operation": "apply",
                "state": {"backoffSecs": 8.0, "nextRetryAt": 0.0},
                "event": "connectFailed",
                "now": 100.0
            })
            .to_string(),
        )
        .unwrap();
        assert_eq!(failed["backoffSecs"], 16.0);
        assert_eq!(failed["nextRetryAt"], 108.0);

        let request = json!({
            "operation": "auto_connect",
            "state": {"backoffSecs": 16.0, "nextRetryAt": 108.0},
            "conditions": {
                "connectionDemand": "clipboardOnly",
                "serviceRunning": true,
                "mirrorOpen": false,
                "attempt": {
                    "connecting": false,
                    "userDisconnected": false
                },
                "account": {
                    "useAccount": true,
                    "certEnrolled": true
                },
                "serviceLink": {
                    "clipboardActive": false,
                    "meshSynced": false
                }
            },
            "now": 107.9
        });
        assert_eq!(
            clipboard_policy_request_value(&request.to_string()).unwrap(),
            json!(false)
        );
        let request_now_allowed = json!({
            "operation": "auto_connect",
            "state": {"backoffSecs": 16.0, "nextRetryAt": 108.0},
            "conditions": {
                "connectionDemand": "clipboardOnly",
                "serviceRunning": true,
                "mirrorOpen": false,
                "attempt": {
                    "connecting": false,
                    "userDisconnected": false
                },
                "account": {
                    "useAccount": true,
                    "certEnrolled": true
                },
                "serviceLink": {
                    "clipboardActive": false,
                    "meshSynced": false
                }
            },
            "now": 108.0
        });
        assert_eq!(
            clipboard_policy_request_value(&request_now_allowed.to_string()).unwrap(),
            json!(true)
        );
    }

    #[test]
    fn file_notification_request_coalesces_burst_and_resolves_targets() {
        let pushed_first = file_notification_request_value(
            &json!({
                "operation": "push",
                "state": {},
                "item": {
                    "path": "/Users/test/Downloads/a.jpg",
                    "filename": "a.jpg",
                    "bytes": 1024
                },
                "now": 100.0
            })
            .to_string(),
        )
        .unwrap();
        assert!(pushed_first["notification"].is_null());
        assert!(pushed_first["nextFlushDelaySecs"].as_f64().unwrap() > 1.0);

        let pushed_second = file_notification_request_value(
            &json!({
                "operation": "push",
                "state": pushed_first["state"],
                "item": {
                    "path": "/Users/test/Downloads/b.jpg",
                    "filename": "b.jpg",
                    "bytes": 2048
                },
                "now": 100.4
            })
            .to_string(),
        )
        .unwrap();

        let early_poll = file_notification_request_value(
            &json!({
                "operation": "poll",
                "state": pushed_second["state"],
                "now": 101.0
            })
            .to_string(),
        )
        .unwrap();
        assert!(early_poll["notification"].is_null());

        let flushed = file_notification_request_value(
            &json!({
                "operation": "poll",
                "state": early_poll["state"],
                "now": 101.7
            })
            .to_string(),
        )
        .unwrap();
        let notif = &flushed["notification"];
        assert_eq!(notif["notificationId"], "mcl-rx-1");
        assert_eq!(notif["title"], "已接收 2 个文件");
        assert_eq!(notif["body"], "a.jpg、b.jpg（共 3.0 KB）");
        assert_eq!(notif["primaryPath"], "/Users/test/Downloads/a.jpg");
        assert_eq!(notif["fallbackDir"], "/Users/test/Downloads");
        assert_eq!(
            notif["paths"],
            json!(["/Users/test/Downloads/a.jpg", "/Users/test/Downloads/b.jpg"])
        );
        assert_eq!(notif["isUpdate"], false);
        assert!(flushed["nextFlushDelaySecs"].is_null());
    }

    #[test]
    fn notification_center_request_evaluates_prefs_and_updates_history() {
        let eval = notification_center_request_value(
            &json!({
                "operation": "evaluate",
                "prefs": {
                    "style": "custom",
                    "sound_enabled": true,
                    "sound": { "kind": "system", "value": "mail" },
                    "duration_secs": 99,
                    "require_transfer_approval": true,
                    "sound_file": false
                },
                "category": "file_approval"
            })
            .to_string(),
        )
        .unwrap();
        assert_eq!(eval["category_enabled"], true);
        assert_eq!(eval["should_show_popup"], true);
        assert_eq!(eval["should_play_sound"], false);
        assert_eq!(eval["effective_duration_secs"], 30);
        assert_eq!(eval["macos_sound_name"], "Ping");

        let recorded = notification_center_request_value(
            &json!({
                "operation": "history_record",
                "history": { "items": [] },
                "item": {
                    "id": "offer-9",
                    "category": "file_approval",
                    "title": "Xiaomi 16 请求发送文件",
                    "subtitle": "等待电脑端批准",
                    "body": "demo.pdf",
                    "time_label": "18:30",
                    "success": false,
                    "unread": true,
                    "action": { "kind": "approve_transfer", "offer_id": 9 },
                    "approval": "pending"
                }
            })
            .to_string(),
        )
        .unwrap();
        assert_eq!(recorded["unread_count"], 1);

        let resolved = notification_center_request_value(
            &json!({
                "operation": "history_resolve_approval",
                "history": recorded["history"],
                "offer_id": 9,
                "accepted": true
            })
            .to_string(),
        )
        .unwrap();
        assert_eq!(resolved["history"]["items"][0]["approval"], "accepted");
    }

    #[test]
    fn device_identity_request_lists_all_options() {
        let catalog =
            device_identity_request_value(&json!({ "operation": "options" }).to_string()).unwrap();
        assert_eq!(
            catalog["defaultDeviceType"].as_u64(),
            Some(u64::from(mc_proto::platform::default_lyra_device_type()))
        );
        let options = catalog["options"].as_array().unwrap();
        let types: Vec<u64> = options
            .iter()
            .filter_map(|opt| opt["deviceType"].as_u64())
            .collect();
        assert_eq!(types, vec![21, 14, 13, 15, 16, 17]);
    }

    fn queued_clipboard_event(sequence: u64) -> NativeEvent {
        NativeEvent::ClipboardSent {
            sequence,
            channel: "test".to_owned(),
            preview: format!("clipboard {sequence}"),
        }
    }

    #[test]
    fn peer_store_file_round_trips_and_reports_corruption() {
        let dir = std::env::temp_dir().join(format!(
            "mcl-ffi-peer-store-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("system clock")
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        let path = dir.join("peers.json");
        let path = path.to_str().expect("UTF-8 temp path").to_owned();
        let peer = json!({
            "did": "9160C327",
            "name": "Xiaomi 16",
            "ip": "192.168.1.2",
            "port": 38911,
            "uid_hash_hex": "AF5F",
            "same_account": true
        });

        let save = peer_request_value(
            &json!({"operation": "save_file", "path": path, "peers": [peer.clone()]}).to_string(),
        )
        .expect("save peer cache");
        assert_eq!(save, json!(true));
        let loaded =
            peer_request_value(&json!({"operation": "load_file", "path": path}).to_string())
                .expect("load peer cache");
        assert_eq!(loaded, json!([peer]));

        std::fs::write(&path, b"{not json").expect("corrupt cache");
        let error =
            peer_request_value(&json!({"operation": "load_file", "path": path}).to_string())
                .expect_err("corrupt cache should be reported");
        assert!(error.contains("invalid peer cache"), "{error}");
        std::fs::remove_dir_all(&dir).expect("remove temp dir");
    }

    #[test]
    fn probe_batch_reports_bad_addresses_and_accepts_an_empty_plan() {
        assert!(parse_peer_socket_address("not-an-address").is_err());
        assert_eq!(
            parse_peer_socket_address(" 127.0.0.1:38911 ").unwrap(),
            "127.0.0.1:38911".parse::<SocketAddr>().unwrap()
        );
        assert_eq!(
            peer_request_value(
                &json!({
                    "operation": "probe",
                    "targets": [],
                    "device_name": "TestMac",
                    "timeout_ms": 1500
                })
                .to_string()
            )
            .unwrap(),
            json!({"peers": [], "failures": [], "evicted_targets": []})
        );
    }

    #[test]
    fn event_queue_reserves_a_slot_for_the_loss_notice() {
        let mut queue = VecDeque::new();
        for sequence in 0..(MAX_QUEUED_EVENTS as u64 - 1) {
            enqueue_event(&mut queue, queued_clipboard_event(sequence));
        }
        assert_eq!(queue.len(), MAX_QUEUED_EVENTS - 1);
        assert!(!matches!(
            queue.back(),
            Some(NativeEvent::EventsDropped { .. })
        ));

        enqueue_event(&mut queue, queued_clipboard_event(1_000));
        assert_eq!(queue.len(), MAX_QUEUED_EVENTS);
        assert!(matches!(
            queue.front(),
            Some(NativeEvent::ClipboardSent { sequence: 1, .. })
        ));
        assert_eq!(
            queue.back(),
            Some(&NativeEvent::EventsDropped { count: 1 }),
            "the dropped oldest event must be accounted for"
        );
    }

    #[test]
    fn event_queue_merges_unread_loss_notices() {
        let mut queue = VecDeque::new();
        for sequence in 0..(MAX_QUEUED_EVENTS as u64 + 3) {
            enqueue_event(&mut queue, queued_clipboard_event(sequence));
        }
        assert_eq!(queue.len(), MAX_QUEUED_EVENTS);
        assert_eq!(queue.back(), Some(&NativeEvent::EventsDropped { count: 4 }));
        assert_eq!(
            queue.front(),
            Some(&queued_clipboard_event(4)),
            "only the four oldest events may be replaced by the notice"
        );

        let dropped_notices = queue
            .iter()
            .filter(|event| matches!(event, NativeEvent::EventsDropped { .. }))
            .count();
        assert_eq!(dropped_notices, 1, "a burst must coalesce into one notice");
    }

    #[test]
    #[allow(unsafe_code)]
    fn c_abi_camera_start_rejects_missing_target_and_null_handles_are_safe() {
        let mut err_ptr: *mut std::ffi::c_char = std::ptr::null_mut();
        let bad = CString::new(r#"{"use_account":true}"#).unwrap();
        let handle = unsafe {
            mc_camera_start(
                bad.as_ptr(),
                1,
                None,
                None,
                std::ptr::null_mut(),
                &raw mut err_ptr,
            )
        };
        assert!(handle.is_null());
        assert!(!err_ptr.is_null());
        let err_json = unsafe { CStr::from_ptr(err_ptr) }
            .to_str()
            .unwrap()
            .to_owned();
        unsafe { mc_string_free(err_ptr) };
        assert!(
            err_json.contains("请指定同账号手机"),
            "unexpected: {err_json}"
        );

        assert!(!unsafe { mc_camera_switch_lens(std::ptr::null(), 0) });
        assert!(!unsafe { mc_camera_set_local_stream(std::ptr::null(), true) });
        assert!(!unsafe { mc_camera_set_orientation_mode(std::ptr::null(), std::ptr::null()) });
        assert!(!unsafe { mc_camera_rotate_clockwise(std::ptr::null()) });
        assert!(!unsafe { mc_camera_reset_rotation(std::ptr::null()) });
        unsafe { mc_camera_stop(std::ptr::null_mut()) };
    }

    #[test]
    fn mask_id_redacts_middle_characters() {
        assert_eq!(mask_id("1234567890"), "12****90");
        assert_eq!(mask_id("123"), "***");
    }

    #[test]
    #[allow(unsafe_code)]
    fn c_abi_account_status_and_service_lifecycle() {
        let status_ptr = mc_account_status();
        assert!(!status_ptr.is_null());
        let status_json = unsafe { CStr::from_ptr(status_ptr) }
            .to_str()
            .unwrap()
            .to_owned();
        unsafe { mc_string_free(status_ptr) };
        let parsed: Value = serde_json::from_str(&status_json).unwrap();
        assert!(
            parsed.get("ok").is_some(),
            "expected ok envelope: {status_json}"
        );

        let inbox = std::env::temp_dir().join(format!("mcl-ffi-test-{}", next_trace_id()));
        let cfg = json!({
            "device_name": "FFI Test Mac",
            "inbox_dir": inbox.display().to_string(),
            "auto_accept": true,
            "clipboard_enabled": true,
            "external_clipboard": true,
            "use_account": false,
            "port": 0
        })
        .to_string();
        let cfg_c = CString::new(cfg).unwrap();
        let mut err_ptr: *mut std::ffi::c_char = std::ptr::null_mut();
        let handle = unsafe { mc_service_start(cfg_c.as_ptr(), &raw mut err_ptr) };
        if !err_ptr.is_null() {
            let err_json = unsafe { CStr::from_ptr(err_ptr) }
                .to_str()
                .unwrap()
                .to_owned();
            unsafe { mc_string_free(err_ptr) };
            panic!("service failed to start: {err_json}");
        }
        assert!(!handle.is_null());
        let seq_after_start = unsafe { mc_service_event_seq(handle) };
        assert!(seq_after_start >= 1);
        assert_eq!(unsafe { mc_service_event_seq(std::ptr::null()) }, 0);

        let svc_status_ptr = unsafe { mc_service_status(handle) };
        let svc_status = unsafe { CStr::from_ptr(svc_status_ptr) }
            .to_str()
            .unwrap()
            .to_owned();
        unsafe { mc_string_free(svc_status_ptr) };
        let status_val: Value = serde_json::from_str(&svc_status).unwrap();
        assert_eq!(status_val["ok"]["running"], true);
        assert!(status_val["ok"]["listen_port"].as_u64().unwrap_or(0) > 0);

        let ev_ptr = unsafe { mc_service_poll_events(handle) };
        let events_json = unsafe { CStr::from_ptr(ev_ptr) }
            .to_str()
            .unwrap()
            .to_owned();
        unsafe { mc_string_free(ev_ptr) };
        let ev_val: Value = serde_json::from_str(&events_json).unwrap();
        let arr = ev_val["ok"].as_array().unwrap();
        assert!(
            arr.iter().any(|item| item["kind"] == "server_started"),
            "expected server_started event in {events_json}"
        );

        let clip_c = CString::new("hello MiConnectLite clipboard").unwrap();
        let push_ptr = unsafe { mc_service_push_clipboard_text(handle, clip_c.as_ptr()) };
        let push_json = unsafe { CStr::from_ptr(push_ptr) }
            .to_str()
            .unwrap()
            .to_owned();
        unsafe { mc_string_free(push_ptr) };
        let push_val: Value = serde_json::from_str(&push_json).unwrap();
        assert_eq!(push_val["ok"], true);

        // A rejected clipboard handshake must not create a failed file transfer.
        let service = unsafe { &*handle };
        let error = service_connect_clipboard_value(service, "127.0.0.1:12345").unwrap_err();
        assert!(error.contains("剪贴板"));
        let status = service_status_value(service).unwrap();
        assert_eq!(status["clipboard_active"], false);
        assert!(status["last_error"].is_null());
        let events = service_poll_events_value(service).unwrap();
        let events = events.as_array().unwrap();
        assert!(events.iter().any(|e| e["kind"] == "clipboard_failed"));
        assert!(!events.iter().any(|e| e["kind"] == "file_receive_failed"));

        let t0 = Instant::now();
        unsafe { mc_service_stop(handle) };
        assert!(
            t0.elapsed() < Duration::from_millis(300),
            "expected prompt wake on stop, took {:?}",
            t0.elapsed()
        );
        let _ = std::fs::remove_dir_all(&inbox);
    }

    #[test]
    #[allow(unsafe_code)]
    fn c_abi_mirror_null_safety_and_options_parsing() {
        let opts = parse_mirror_options(
            r#"{"target":"127.0.0.1:38911","device_name":"TestMac","width":1200,"height":2600,"use_account":false}"#,
        )
        .expect("parse mirror options");
        assert_eq!(opts.peer.to_string(), "127.0.0.1:38911");
        assert_eq!(opts.width, 1200);
        assert_eq!(opts.height, 2600);
        assert!(!opts.sync_clipboard);

        let clipboard_opts = parse_mirror_options(
            r#"{"target":"127.0.0.1:38912","device_name":"TestMac","sync_clipboard":true}"#,
        )
        .expect("parse mirror options with clipboard");
        assert!(clipboard_opts.sync_clipboard);

        assert_eq!(
            unsafe { mc_mirror_send_mouse(std::ptr::null_mut(), 0, 10, 20, 0) },
            -1
        );
        assert_eq!(
            unsafe { mc_mirror_send_touch(std::ptr::null_mut(), 0, 10, 20) },
            -1
        );
        assert_eq!(
            unsafe { mc_mirror_send_command(std::ptr::null_mut(), 0, true) },
            -1
        );
        assert_eq!(
            unsafe { mc_mirror_send_key(std::ptr::null_mut(), 0, 0, true, std::ptr::null()) },
            -1
        );
        assert!(!unsafe {
            mc_service_update_trust_capability(std::ptr::null(), std::ptr::null(), true)
        });
        assert!(!unsafe { mc_service_reload_notification_config(std::ptr::null()) });
        assert!(!unsafe {
            mc_service_submit_trust_response(std::ptr::null(), 1, false, std::ptr::null(), 2)
        });
        assert!(!unsafe { mc_mirror_send_trust_action(std::ptr::null_mut(), 1, true) });
        assert!(!unsafe {
            mc_mirror_submit_trust_response(std::ptr::null_mut(), 1, false, std::ptr::null(), 2)
        });
        assert!(!unsafe {
            mc_mirror_update_trust_capability(std::ptr::null_mut(), std::ptr::null(), true)
        });
        assert!(!unsafe {
            mc_mirror_resize_window_with_density(std::ptr::null(), 1920, 1280, 280)
        });

        let default_raw = unsafe { mc_mirror_app_viewport_json(1080.0, 720.0, std::ptr::null()) };
        let default_text = unsafe { CStr::from_ptr(default_raw) }
            .to_str()
            .unwrap()
            .to_owned();
        unsafe { mc_string_free(default_raw) };
        let vp_json: serde_json::Value = serde_json::from_str(&default_text).unwrap();
        assert_eq!(vp_json["ok"]["width"], 3840);
        assert_eq!(vp_json["ok"]["height"], 2560);
        assert_eq!(vp_json["ok"]["density"], 180);
        assert_eq!(vp_json["ok"]["scale"], "compact");

        let hi_mode = CString::new("high_res").unwrap();
        let high_res_raw = unsafe { mc_mirror_app_viewport_json(1080.0, 720.0, hi_mode.as_ptr()) };
        let high_res_text = unsafe { CStr::from_ptr(high_res_raw) }
            .to_str()
            .unwrap()
            .to_owned();
        unsafe { mc_string_free(high_res_raw) };
        let hi_json: serde_json::Value = serde_json::from_str(&high_res_text).unwrap();
        assert_eq!(hi_json["ok"]["width"], 4096);
        assert_eq!(hi_json["ok"]["height"], 2736);
        assert_eq!(hi_json["ok"]["density"], 160);
        assert_eq!(hi_json["ok"]["scale"], "high_res");

        unsafe { mc_mirror_stop(std::ptr::null_mut()) };
    }

    #[test]
    fn clipboard_connect_timeout_releases_the_active_latch() {
        let state = Arc::new(Mutex::new(ServiceState {
            running: true,
            listen_port: 0,
            did_short: "02F72D77".to_owned(),
            uid_hash_hex: "0000".to_owned(),
            peer_did: None,
            peer_connected: false,
            mesh_synced: false,
            received_count: 0,
            clipboard_active: false,
            clipboard_peer_addr: None,
            last_error: None,
            clipboard_error: None,
        }));
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let handle = McServiceHandle {
            stop: Arc::new(AtomicBool::new(false)),
            worker: None,
            state: Arc::clone(&state),
            events: Arc::new(Mutex::new(VecDeque::new())),
            event_seq: Arc::new(AtomicU64::new(0)),
            cmd_tx: Mutex::new(cmd_tx),
            wake_socket: None,
        };

        let started = Instant::now();
        let error = service_connect_clipboard_value_with_timeout(
            &handle,
            "127.0.0.1:9",
            Duration::from_millis(40),
        )
        .unwrap_err();
        assert!(error.contains("超时"), "unexpected error: {error}");
        assert!(started.elapsed() < Duration::from_secs(1));

        let guard = state.lock().unwrap();
        assert!(!guard.clipboard_active, "timeout must roll back the latch");
        assert!(guard.clipboard_peer_addr.is_none());
        assert_eq!(guard.clipboard_error.as_deref(), Some(error.as_str()));
        assert!(matches!(
            cmd_rx.try_recv(),
            Ok(ServiceCommand::ConnectMesh(_))
        ));
        assert!(matches!(
            cmd_rx.try_recv(),
            Ok(ServiceCommand::DisconnectMesh)
        ));
    }

    #[test]
    fn clipboard_connect_succeeds_without_mutex_self_deadlock() {
        let state = Arc::new(Mutex::new(ServiceState {
            running: true,
            listen_port: 0,
            did_short: "02F72D77".to_owned(),
            uid_hash_hex: "AF5F".to_owned(),
            peer_did: None,
            peer_connected: false,
            mesh_synced: false,
            received_count: 0,
            clipboard_active: false,
            clipboard_peer_addr: None,
            last_error: None,
            clipboard_error: None,
        }));
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let handle = McServiceHandle {
            stop: Arc::new(AtomicBool::new(false)),
            worker: None,
            state: Arc::clone(&state),
            events: Arc::new(Mutex::new(VecDeque::new())),
            event_seq: Arc::new(AtomicU64::new(0)),
            cmd_tx: Mutex::new(cmd_tx),
            wake_socket: None,
        };

        let worker_state = Arc::clone(&state);
        let worker = thread::spawn(move || {
            let cmd = cmd_rx.recv_timeout(Duration::from_secs(1)).unwrap();
            assert!(matches!(cmd, ServiceCommand::ConnectMesh(_)));
            if let Ok(mut guard) = worker_state.lock() {
                guard.mesh_synced = true;
                guard.peer_did = Some("9160C327".to_owned());
            }
        });

        let value = service_connect_clipboard_value_with_timeout(
            &handle,
            "127.0.0.1:47759",
            Duration::from_secs(1),
        )
        .expect("synced clipboard connect must return status without deadlocking");
        worker.join().unwrap();

        assert_eq!(value["mesh_synced"], json!(true));
        assert_eq!(value["clipboard_active"], json!(true));
        assert_eq!(value["peer_did"], json!("9160C327"));
    }
}
